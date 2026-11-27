//! Device-wide quotas for resources owned by the live virtio-gpu device.
//! A reservation moves into the resource/context owner and releases on drop;
//! mappings and attachments do not charge the same payload a second time.
//! Host blobs also carry a per-context ledger entry so a refusal or a context
//! teardown can name which context holds the host bytes.
//!
//! This file depends only on `std` (and `libc` on macOS) so its tests run on
//! Linux with `rustc --edition 2024 --test`.

#[cfg(any(test, feature = "venus"))]
use std::fmt;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

const GIB: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
// Read only by the Venus/VirGL device paths.
#[cfg_attr(not(any(test, feature = "venus")), allow(dead_code))]
pub(super) struct Limits {
    pub bytes: u64,
    /// Host bytes one renderer context may hold through its blobs. It equals
    /// `bytes` until live measurements justify a tighter per-context share:
    /// Venus places all mappable device memory in blobs of one game context.
    pub context_bytes: u64,
    pub resources: usize,
    pub contexts: usize,
    pub backing_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        // CPU fixtures and standalone device callers still have a finite limit.
        // The boot path replaces this before servicing any guest commands.
        Self {
            bytes: 512 * 1024 * 1024,
            context_bytes: 512 * 1024 * 1024,
            resources: 16_384,
            contexts: 256,
            backing_entries: 262_144,
        }
    }
}

impl Limits {
    /// Linux RAM and graphics memory share the Mac's unified memory. Limen
    /// Settings allows any graphics memory size up to physical RAM minus
    /// guest RAM minus max(2 GiB, RAM / 8) for macOS
    /// (`settings_resources::HostResources::graphics_memory_limit_mib`), and
    /// the guest's Vulkan heaps report the chosen size. The device quota is
    /// that same ceiling, so a size the player chose never meets a refusal
    /// below it, and nothing beyond it reaches the renderer.
    fn for_host(host_bytes: u64, guest_bytes: u64) -> Self {
        let reserve = host_bytes.div_ceil(8).max(2 * GIB);
        let bytes = host_bytes
            .saturating_sub(guest_bytes)
            .saturating_sub(reserve);
        Self {
            bytes,
            context_bytes: bytes,
            ..Self::default()
        }
    }
}

/// Read physical capacity once at boot, never in the command service path.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) fn host_limits(guest_bytes: u64) -> std::io::Result<Limits> {
    let mut bytes = 0_u64;
    let mut length = std::mem::size_of_val(&bytes);
    // SAFETY: hw.memsize returns a u64 into this correctly sized live buffer.
    // The null new-value pointer makes this a read-only sysctl.
    let status = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            std::ptr::from_mut(&mut bytes).cast(),
            &raw mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if length != std::mem::size_of_val(&bytes) || bytes == 0 {
        return Err(std::io::Error::other("invalid host physical memory size"));
    }
    Ok(Limits::for_host(bytes, guest_bytes))
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub(super) fn host_limits(_guest_bytes: u64) -> std::io::Result<Limits> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// A lower bound on native storage for a classic virgl 3D resource.
///
/// The renderer allocates the texture privately and reports no size, so this
/// charges what the guest-supplied shape must at least occupy: buffers by
/// bytes, textures by their full mip chain at half a byte per texel (the
/// smallest block-compressed formats). It never exceeds the real allocation,
/// so it bounds abuse without refusing a legitimate workload that fits.
/// `None` means the shape overflows `u64` and the caller must refuse it.
#[cfg(any(test, feature = "venus"))]
pub(super) fn classic_storage_lower_bound(
    target: u32,
    width: u32,
    height: u32,
    depth: u32,
    array_size: u32,
    last_level: u32,
    samples: u32,
) -> Option<u64> {
    const PIPE_BUFFER: u32 = 0;
    if target == PIPE_BUFFER {
        return Some(u64::from(width));
    }
    let layers = u64::from(array_size.max(1)).checked_mul(u64::from(samples.max(1)))?;
    let mut texels = 0_u64;
    // Dimensions are u32, so every level past 31 is 1x1x1.
    for level in 0..=last_level.min(31) {
        let w = u64::from((width >> level).max(1));
        let h = u64::from((height >> level).max(1));
        let d = u64::from((depth >> level).max(1));
        texels = texels.checked_add(w.checked_mul(h)?.checked_mul(d)?)?;
    }
    texels = texels.checked_add(u64::from(last_level.saturating_sub(31)))?;
    Some(texels.checked_mul(layers)?.div_ceil(2))
}

/// Live host bytes and resources one renderer context created.
// Read only by the Venus/VirGL device paths.
#[cfg_attr(not(any(test, feature = "venus")), allow(dead_code))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct ContextUsage {
    pub bytes: u64,
    pub resources: usize,
    /// Highest `bytes` while this entry stayed live.
    pub peak_bytes: u64,
}

type ContextLedger = Rc<RefCell<BTreeMap<u32, ContextUsage>>>;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Usage {
    bytes: u64,
    resources: usize,
    contexts: usize,
    backing_entries: usize,
}

#[derive(Debug)]
// Read only by the Venus/VirGL device paths.
#[cfg_attr(not(any(test, feature = "venus")), allow(dead_code))]
pub(super) struct Budget {
    limits: Limits,
    used: Rc<Cell<Usage>>,
    peak_bytes: Rc<Cell<u64>>,
    refusals: Cell<u64>,
    contexts: ContextLedger,
}

#[derive(Debug)]
pub(super) struct Reservation {
    used: Rc<Cell<Usage>>,
    charge: Usage,
    context: Option<(u32, ContextLedger)>,
}

#[cfg(any(test, feature = "venus"))]
impl Reservation {
    /// Host bytes this owner currently holds against the budget.
    pub fn bytes(&self) -> u64 {
        self.charge.bytes
    }
}

/// One-line device and context usage for refusal and teardown logs.
#[cfg(any(test, feature = "venus"))]
pub(super) struct UsageReport<'a> {
    budget: &'a Budget,
    context: Option<u32>,
}

#[cfg(any(test, feature = "venus"))]
impl fmt::Display for UsageReport<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let used = self.budget.used.get();
        let limits = self.budget.limits;
        write!(
            formatter,
            "device bytes={}/{} peak={} resources={}/{} contexts={}/{} backing_entries={}/{} refusals={}",
            used.bytes,
            limits.bytes,
            self.budget.peak_bytes.get(),
            used.resources,
            limits.resources,
            used.contexts,
            limits.contexts,
            used.backing_entries,
            limits.backing_entries,
            self.budget.refusals.get(),
        )?;
        if let Some(context) = self.context {
            let usage = self.budget.context_usage(context);
            write!(
                formatter,
                "; context {context} bytes={}/{} peak={} resources={}",
                usage.bytes, limits.context_bytes, usage.peak_bytes, usage.resources,
            )?;
        }
        Ok(())
    }
}

impl Budget {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            used: Rc::new(Cell::new(Usage::default())),
            peak_bytes: Rc::new(Cell::new(0)),
            refusals: Cell::new(0),
            contexts: Rc::new(RefCell::new(BTreeMap::new())),
        }
    }

    #[cfg(any(test, feature = "venus"))]
    /// Count one refused guest request. Returns the running count when the
    /// caller should log it (the 1st, 2nd, 4th, 8th, ...), so a guest that
    /// retries in a loop stays visible without growing the log per attempt.
    pub fn note_refusal(&self) -> Option<u64> {
        let count = self.refusals.get().saturating_add(1);
        self.refusals.set(count);
        count.is_power_of_two().then_some(count)
    }

    #[cfg(any(test, feature = "venus"))]
    /// Usage for logs; `context` adds that context's ledger entry.
    pub fn report(&self, context: Option<u32>) -> UsageReport<'_> {
        UsageReport {
            budget: self,
            context,
        }
    }

    #[cfg(any(test, feature = "venus"))]
    /// Live usage of one context. Entries outlive the context while its
    /// blobs do, and disappear once the last one is released.
    pub fn context_usage(&self, context: u32) -> ContextUsage {
        self.contexts
            .borrow()
            .get(&context)
            .copied()
            .unwrap_or_default()
    }

    /// Reserve a host blob created by `context`, within both the device and
    /// the per-context byte limits.
    #[cfg(any(test, feature = "venus"))]
    pub fn context_resource(&self, context: u32, bytes: u64) -> Option<Reservation> {
        let held = self.context_usage(context).bytes;
        if held.checked_add(bytes)? > self.limits.context_bytes {
            return None;
        }
        let mut reservation = self.resource(bytes)?;
        let mut ledger = self.contexts.borrow_mut();
        let entry = ledger.entry(context).or_default();
        entry.bytes += bytes;
        entry.resources += 1;
        entry.peak_bytes = entry.peak_bytes.max(entry.bytes);
        drop(ledger);
        reservation.context = Some((context, Rc::clone(&self.contexts)));
        Some(reservation)
    }

    pub fn is_empty(&self) -> bool {
        self.used.get() == Usage::default()
    }

    pub fn resource(&self, bytes: u64) -> Option<Reservation> {
        self.reserve(Usage {
            bytes,
            resources: 1,
            ..Usage::default()
        })
    }

    #[cfg(any(test, feature = "venus"))]
    pub fn context(&self) -> Option<Reservation> {
        self.reserve(Usage {
            contexts: 1,
            ..Usage::default()
        })
    }

    pub fn backing(&self, entries: usize) -> Option<Reservation> {
        self.reserve(Usage {
            backing_entries: entries,
            ..Usage::default()
        })
    }

    /// Account a renderer mapping larger than the requested blob size.
    #[cfg(any(test, feature = "venus"))]
    pub fn grow(&self, reservation: &mut Reservation, bytes: u64) -> bool {
        debug_assert!(Rc::ptr_eq(&self.used, &reservation.used));
        if bytes <= reservation.charge.bytes {
            return true;
        }
        let extra = bytes - reservation.charge.bytes;
        let mut used = self.used.get();
        let Some(next) = used.bytes.checked_add(extra) else {
            return false;
        };
        if next > self.limits.bytes {
            return false;
        }
        if let Some((context, ledger)) = &reservation.context {
            let mut ledger = ledger.borrow_mut();
            let entry = ledger.entry(*context).or_default();
            match entry.bytes.checked_add(extra) {
                Some(held) if held <= self.limits.context_bytes => {
                    entry.bytes = held;
                    entry.peak_bytes = entry.peak_bytes.max(held);
                }
                _ => return false,
            }
        }
        used.bytes = next;
        self.used.set(used);
        self.peak_bytes.set(self.peak_bytes.get().max(next));
        reservation.charge.bytes = bytes;
        true
    }

    fn reserve(&self, charge: Usage) -> Option<Reservation> {
        let used = self.used.get();
        let next = Usage {
            bytes: used.bytes.checked_add(charge.bytes)?,
            resources: used.resources.checked_add(charge.resources)?,
            contexts: used.contexts.checked_add(charge.contexts)?,
            backing_entries: used.backing_entries.checked_add(charge.backing_entries)?,
        };
        if next.bytes > self.limits.bytes
            || next.resources > self.limits.resources
            || next.contexts > self.limits.contexts
            || next.backing_entries > self.limits.backing_entries
        {
            return None;
        }
        self.used.set(next);
        self.peak_bytes.set(self.peak_bytes.get().max(next.bytes));
        Some(Reservation {
            used: Rc::clone(&self.used),
            charge,
            context: None,
        })
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let used = self.used.get();
        self.used.set(Usage {
            bytes: used.bytes - self.charge.bytes,
            resources: used.resources - self.charge.resources,
            contexts: used.contexts - self.charge.contexts,
            backing_entries: used.backing_entries - self.charge.backing_entries,
        });
        if let Some((context, ledger)) = &self.context {
            let mut ledger = ledger.borrow_mut();
            if let Some(entry) = ledger.get_mut(context) {
                entry.bytes -= self.charge.bytes;
                entry.resources -= 1;
                if entry.resources == 0 {
                    ledger.remove(context);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_budget() -> Budget {
        Budget::new(Limits {
            bytes: 100,
            context_bytes: 100,
            resources: 2,
            contexts: 1,
            backing_entries: 4,
        })
    }

    #[test]
    fn mixed_resource_owners_share_bytes_and_release_only_on_drop() {
        let budget = small_budget();
        let surface = budget.resource(60).unwrap();
        let exported_blob = budget.resource(40).unwrap();
        assert!(budget.resource(1).is_none());
        // References to one owner, as with mapping/scanout/attachment aliases,
        // have no independent payload reservation.
        let _mapping_alias = &exported_blob;
        assert_eq!(budget.used.get().bytes, 100);
        drop(surface);
        let replacement = budget.resource(60).unwrap();
        assert!(budget.resource(0).is_none());
        drop(replacement);
        drop(exported_blob);
        assert!(budget.is_empty());
    }

    #[test]
    fn contexts_and_guest_backing_have_independent_aggregate_limits() {
        let budget = small_budget();
        let context = budget.context().unwrap();
        let backing = budget.backing(3).unwrap();
        assert!(budget.context().is_none());
        assert!(budget.backing(2).is_none());
        let tail = budget.backing(1).unwrap();
        drop(context);
        assert!(budget.context().is_some());
        drop(backing);
        assert!(budget.backing(3).is_some());
        drop(tail);
        assert!(budget.is_empty());
    }

    #[test]
    fn failed_creation_returns_reservations_and_overflow_cannot_wrap() {
        let budget = Budget::new(Limits {
            bytes: u64::MAX,
            ..Limits::default()
        });
        {
            let _uncommitted = budget.resource(u64::MAX).unwrap();
            assert!(budget.resource(1).is_none());
        }
        assert!(budget.is_empty());
        assert!(budget.resource(u64::MAX).is_some());
    }

    #[test]
    fn a_larger_renderer_mapping_must_fit_and_failed_growth_keeps_the_charge() {
        let budget = small_budget();
        let mut blob = budget.resource(60).unwrap();
        assert!(!budget.grow(&mut blob, 101));
        assert_eq!(budget.used.get().bytes, 60);
        assert!(budget.grow(&mut blob, 100));
        assert!(!budget.grow(&mut blob, u64::MAX));
        drop(blob);
        assert!(budget.is_empty());
    }

    #[test]
    fn physical_capacity_subtracts_guest_and_host_reserve_without_a_floor() {
        const MIB: u64 = 1024 * 1024;
        // Matches the largest graphics memory Settings offers.
        assert_eq!(Limits::for_host(8 * GIB, 3584 * MIB).bytes, 2560 * MIB);
        assert_eq!(Limits::for_host(16 * GIB, 8 * GIB).bytes, 6 * GIB);
        assert_eq!(Limits::for_host(8 * GIB, 7 * GIB).bytes, 0);
        assert_eq!(Limits::for_host(64 * GIB, 16 * GIB).bytes, 40 * GIB);
        assert_eq!(Limits::for_host(0, u64::MAX).bytes, 0);
    }

    #[test]
    fn per_context_ledger_bounds_names_and_releases_host_blobs() {
        let budget = Budget::new(Limits {
            bytes: 100,
            context_bytes: 60,
            ..Limits::default()
        });
        let mut game = budget.context_resource(7, 40).unwrap();
        // The context limit refuses before the device limit is reached, and a
        // refusal leaves both ledgers unchanged.
        assert!(budget.context_resource(7, 21).is_none());
        assert_eq!(budget.context_usage(7).bytes, 40);
        let desktop = budget.context_resource(9, 40).unwrap();
        assert!(!budget.grow(&mut game, 61));
        assert_eq!(budget.context_usage(7).bytes, 40);
        assert!(budget.grow(&mut game, 60));
        assert_eq!(game.bytes(), 60);
        assert_eq!(
            budget.context_usage(7),
            ContextUsage {
                bytes: 60,
                resources: 1,
                peak_bytes: 60,
            }
        );
        // Device-wide exhaustion is still enforced across contexts.
        assert!(budget.context_resource(9, 1).is_none());
        let report = budget.report(Some(7)).to_string();
        assert!(report.contains("device bytes=100/100 peak=100"), "{report}");
        assert!(
            report.contains("context 7 bytes=60/60 peak=60 resources=1"),
            "{report}"
        );
        drop(game);
        assert_eq!(budget.context_usage(7), ContextUsage::default());
        assert_eq!(budget.context_usage(9).bytes, 40);
        drop(desktop);
        assert!(budget.is_empty());
        assert!(budget.contexts.borrow().is_empty());
    }

    #[test]
    fn refusal_logging_is_counted_and_rate_limited() {
        let budget = small_budget();
        let logged: Vec<u64> = (0..9).filter_map(|_| budget.note_refusal()).collect();
        assert_eq!(logged, [1, 2, 4, 8]);
        assert!(budget.report(None).to_string().ends_with("refusals=9"));
    }

    #[test]
    fn classic_storage_estimate_is_a_lower_bound_and_rejects_overflow() {
        // Buffers are charged by their byte width.
        assert_eq!(
            classic_storage_lower_bound(0, 4096, 1, 1, 1, 0, 0),
            Some(4096)
        );
        // 1280x720 single level, half a byte per texel.
        assert_eq!(
            classic_storage_lower_bound(2, 1280, 720, 1, 1, 0, 0),
            Some(1280 * 720 / 2)
        );
        // A full 4x4 chain: 16 + 4 + 1 texels, times 6 cube faces and 4 samples.
        assert_eq!(
            classic_storage_lower_bound(4, 4, 4, 1, 6, 2, 4),
            Some(21 * 24 / 2)
        );
        // Guest-chosen mip counts past the 32-bit dimension range stay finite.
        assert_eq!(
            classic_storage_lower_bound(2, 1, 1, 1, 1, u32::MAX, 1),
            Some((u64::from(u32::MAX) + 1).div_ceil(2))
        );
        assert!(
            classic_storage_lower_bound(3, u32::MAX, u32::MAX, u32::MAX, u32::MAX, 0, u32::MAX)
                .is_none()
        );
        // The estimate must fit the real RGBA8 storage of the same shape.
        let rgba8 = 256_u64 * 256 * 4;
        assert!(classic_storage_lower_bound(2, 256, 256, 1, 1, 0, 1).unwrap() <= rgba8);
    }
}
