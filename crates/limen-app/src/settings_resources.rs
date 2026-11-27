//! Host inventory and independent Settings resource limits.

use anyhow::Result;

#[derive(Debug, Clone, Copy)]
pub(crate) struct HostResources {
    pub cores: usize,
    pub memory_mib: u64,
    /// Metal's `recommendedMaxWorkingSetSize`: the most GPU memory macOS
    /// suggests one app keep resident. A cap for graphics memory only.
    pub gpu_working_set_mib: u64,
}

/// Explicit graphics memory sizes offered in Settings, in MiB.
const GRAPHICS_MEMORY_PRESETS: [u32; 16] = [
    512, 1024, 1536, 2048, 3072, 4096, 6144, 8192, 12_288, 16_384, 24_576, 32_768, 49_152, 65_536,
    98_304, 131_072,
];
/// Automatic sizing gives games at least this much when it fits.
const MIN_AUTOMATIC_GRAPHICS_MIB: u64 = 1024;

/// Base Apple chips have 8 (4 fast + 4 efficiency) or 10 (4 + 6) cores; Pro
/// and Max chips have more.
const BASE_CHIP_MAX_CORES: usize = 10;

impl HostResources {
    /// Physical inventory, never current free RAM or a performance recommendation.
    /// Inventory failures are errors; no guessed host capacity is substituted.
    #[cfg(all(target_os = "macos", not(test)))]
    pub fn detect() -> Result<Self> {
        let info = objc2_foundation::NSProcessInfo::processInfo();
        let memory_mib = info.physicalMemory() / (1024 * 1024);
        // A Mac without a Metal device can't run Limen's graphics at all;
        // two thirds of RAM (Metal's figure on base Macs) only caps a choice.
        let gpu_working_set_mib =
            objc2_metal::MTLCreateSystemDefaultDevice().map_or(memory_mib * 2 / 3, |device| {
                use objc2_metal::MTLDevice;
                device.recommendedMaxWorkingSetSize() / (1024 * 1024)
            });
        let host = Self {
            cores: info.processorCount(),
            memory_mib,
            gpu_working_set_mib,
        };
        anyhow::ensure!(
            host.cores > 0 && host.memory_mib > 0,
            "Limen couldn’t read this Mac’s CPU and memory."
        );
        Ok(host)
    }

    #[cfg(all(not(target_os = "macos"), not(test)))]
    pub fn detect() -> Result<Self> {
        use anyhow::Context;
        let memory = std::fs::read_to_string("/proc/meminfo")?;
        let kib = memory
            .lines()
            .find_map(|line| {
                line.strip_prefix("MemTotal:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .context("Could not read host physical memory")?;
        Ok(Self {
            cores: std::thread::available_parallelism()?.get(),
            memory_mib: kib / 1024,
            gpu_working_set_mib: kib / 1024 * 2 / 3,
        })
    }

    /// Unit tests see one fixed Mac, not the machine running them, so a small
    /// CI runner and a large workstation check the same choices.
    #[cfg(test)]
    #[expect(
        clippy::unnecessary_wraps,
        reason = "same signature as the real inventory"
    )]
    pub fn detect() -> Result<Self> {
        Ok(Self {
            cores: 16,
            memory_mib: 65_536,
            gpu_working_set_mib: 49_152,
        })
    }

    /// Leave two cores to macOS (one guest core on hosts with <=2 cores).
    /// The preferences/VMM contract currently supports at most 64 vCPUs.
    pub fn max_cpus(self) -> u32 {
        u32::try_from(self.cores.saturating_sub(2).clamp(1, 64)).expect("at most 64 cores")
    }

    /// Leave max(4 GiB, ceil(25% physical RAM)) to macOS. Round down to
    /// whole MiB; don't raise the limit to make an unchanged default fit.
    pub fn max_memory_mib(self) -> u32 {
        let reserved = 4096.max(self.memory_mib.div_ceil(4));
        u32::try_from(self.memory_mib.saturating_sub(reserved)).unwrap_or(u32::MAX)
    }

    /// First-launch vCPUs: the limit above, capped at 8. Apple's core tiers
    /// differ by generation (M5 Pro/Max have no efficiency tier), so count
    /// all cores rather than one performance level. Base chips (M1-M5, at
    /// most 10 cores) have four fast cores: 4 vCPUs used about 35% less Mac
    /// CPU than 8 at nearly the same DX12 frame rate (capacity audit,
    /// 2026-11-14), leaving the fast cores to macOS and the renderer.
    pub fn default_cpus(self) -> u8 {
        let cap = if self.cores <= BASE_CHIP_MAX_CORES {
            4
        } else {
            8
        };
        u8::try_from(self.max_cpus().min(cap)).expect("at most 8")
    }

    /// First-launch memory: half of physical RAM in whole GiB, kept within
    /// 8-16 GiB and never above the limit above. Linux RAM and graphics
    /// memory share the Mac's unified memory, so it also leaves the macOS
    /// reserve and 2 GiB of graphics memory: 3.5 GiB on an 8 GB Mac, where
    /// 4 GiB of Linux plus a game's 2.7 GiB of graphics memory swapped
    /// (M2 Air, 2026-11-17).
    pub fn default_memory_mib(self) -> u32 {
        let half = u32::try_from(self.memory_mib / 2 / 1024 * 1024).unwrap_or(u32::MAX);
        let shared = self
            .memory_mib
            .saturating_sub(self.macos_reserve_mib())
            .saturating_sub(2048)
            / 512
            * 512;
        half.clamp(8192, 16_384)
            .min(u32::try_from(shared).unwrap_or(u32::MAX))
            .min(self.max_memory_mib())
            .max(1024)
    }

    /// What automatic sizing leaves to macOS and other apps: max(2.5 GiB,
    /// 25% of RAM).
    pub fn macos_reserve_mib(self) -> u64 {
        2560.max(self.memory_mib.div_ceil(4))
    }

    /// The least any choice leaves to macOS: max(2 GiB, 12.5% of RAM). The
    /// VMM's graphics quota uses the same rule (`gpu_budget::Limits`).
    pub fn minimum_macos_mib(self) -> u64 {
        2048.max(self.memory_mib.div_ceil(8))
    }

    /// The largest graphics memory that fits beside `guest_mib` of Linux
    /// RAM, in 256 MiB steps and within Metal's working set. It can be below
    /// the smallest choice when Linux RAM is set too high.
    pub fn graphics_memory_limit_mib(self, guest_mib: u32) -> u32 {
        let limit = self
            .memory_mib
            .saturating_sub(self.minimum_macos_mib())
            .saturating_sub(u64::from(guest_mib))
            .min(self.gpu_working_set_mib)
            / 256
            * 256;
        u32::try_from(limit)
            .unwrap_or(u32::MAX)
            .min(limen_core::MAX_GRAPHICS_MEMORY_MIB)
    }

    /// Automatic graphics memory: what the macOS reserve and Linux RAM leave,
    /// at least 1 GiB when that fits, never above the limit.
    pub fn automatic_graphics_memory_mib(self, guest_mib: u32) -> u32 {
        let left = self
            .memory_mib
            .saturating_sub(self.macos_reserve_mib())
            .saturating_sub(u64::from(guest_mib))
            / 256
            * 256;
        let automatic = u32::try_from(left.max(MIN_AUTOMATIC_GRAPHICS_MIB)).unwrap_or(u32::MAX);
        automatic.min(self.graphics_memory_limit_mib(guest_mib))
    }

    /// The graphics memory a boot uses for a saved choice (0 = Automatic).
    pub fn effective_graphics_memory_mib(self, guest_mib: u32, saved: u32) -> u32 {
        if saved == limen_core::AUTOMATIC_GRAPHICS_MEMORY {
            self.automatic_graphics_memory_mib(guest_mib)
        } else {
            saved
        }
    }

    /// Whether Linux RAM and graphics memory together leave macOS its
    /// minimum.
    pub fn memory_pair_fits(self, guest_mib: u32, saved_graphics: u32) -> bool {
        let graphics = self.effective_graphics_memory_mib(guest_mib, saved_graphics);
        graphics >= limen_core::MIN_GRAPHICS_MEMORY_MIB
            && graphics <= self.graphics_memory_limit_mib(guest_mib)
    }

    /// Explicit sizes that fit beside `guest_mib`; a saved size is included
    /// by `choices` even when it no longer fits.
    pub fn graphics_memory_presets(self, guest_mib: u32) -> Vec<u32> {
        let limit = self.graphics_memory_limit_mib(guest_mib);
        GRAPHICS_MEMORY_PRESETS
            .iter()
            .copied()
            .filter(|size| *size <= limit)
            .collect()
    }
}

/// Include any valid saved value exactly, even a nonstandard memory size.
/// Invalid saved values get their own selected warning row, never a default.
pub(crate) fn choices(
    mut values: Vec<u32>,
    saved: u32,
    invalid: Option<&str>,
) -> (Vec<String>, Vec<u32>, usize) {
    if invalid.is_none() && !values.contains(&saved) {
        values.push(saved);
        values.sort_unstable();
    }
    let mut labels: Vec<_> = values.iter().map(ToString::to_string).collect();
    let selected = if let Some(raw) = invalid {
        labels.push(format!("Saved: {raw} — choose a valid value"));
        values.len()
    } else {
        values
            .iter()
            .position(|value| *value == saved)
            .expect("saved choice included")
    };
    (labels, values, selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_reserve_host_headroom_and_respect_schema_limits() {
        for (cores, memory_mib, max_cpus, max_memory) in [
            (1, 4096, 1, 0),
            (2, 8192, 1, 4096),
            (4, 8192, 2, 4096),
            (8, 16384, 6, 12288),
            (16, 65536, 14, 49152),
            (100, 65537, 64, 49152),
        ] {
            let host = HostResources {
                cores,
                memory_mib,
                gpu_working_set_mib: memory_mib * 2 / 3,
            };
            assert_eq!(host.max_cpus(), max_cpus);
            assert_eq!(host.max_memory_mib(), max_memory);
            assert!(u64::from(max_memory) <= memory_mib);
        }
    }

    #[test]
    fn first_launch_defaults_scale_with_the_mac_within_its_limits() {
        // 8 GB M1 Air, 16 GB M2, 24 GB M3, 16 GB M4/M5, 36 GB M3 Pro,
        // 128 GB M5 Max.
        for (cores, memory_mib, cpus, memory) in [
            (8, 8192, 4, 3584),
            (8, 16_384, 4, 8192),
            (8, 24_576, 4, 12_288),
            (10, 16_384, 4, 8192),
            (12, 36_864, 8, 16_384),
            (18, 131_072, 8, 16_384),
        ] {
            let host = HostResources {
                cores,
                memory_mib,
                gpu_working_set_mib: memory_mib * 2 / 3,
            };
            assert_eq!(
                (host.default_cpus(), host.default_memory_mib()),
                (cpus, memory)
            );
            assert!(u32::from(host.default_cpus()) <= host.max_cpus());
            assert!(host.default_memory_mib() <= host.max_memory_mib());
        }
    }

    /// Physical RAM, Metal working set (measured on the 8 GB M2 Air and the
    /// 128 GB M5 Max; others two thirds) -> default Linux RAM, automatic
    /// graphics memory, largest graphics choice.
    const BUDGETS: [(u64, u64, u32, u32, u32); 7] = [
        (8192, 5461, 3584, 2048, 2560),
        (16_384, 10_922, 8192, 4096, 6144),
        (24_576, 16_384, 12_288, 6144, 9216),
        (32_768, 21_845, 16_384, 8192, 12_288),
        (36_864, 24_576, 16_384, 11_264, 15_872),
        (65_536, 49_152, 16_384, 32_768, 40_960),
        (131_072, 110_100, 16_384, 81_920, 98_304),
    ];

    #[test]
    fn linux_ram_and_graphics_memory_share_one_budget() {
        for (memory_mib, gpu_working_set_mib, guest, automatic, limit) in BUDGETS {
            let host = HostResources {
                cores: 8,
                memory_mib,
                gpu_working_set_mib,
            };
            assert_eq!(host.default_memory_mib(), guest, "{memory_mib}");
            let auto = host.automatic_graphics_memory_mib(guest);
            assert_eq!(auto.min(limit), auto);
            assert_eq!(
                (auto, host.graphics_memory_limit_mib(guest)),
                (
                    automatic.min(u32::try_from(gpu_working_set_mib / 256 * 256).unwrap()),
                    limit
                ),
                "{memory_mib}"
            );
            assert!(host.memory_pair_fits(guest, 0));
            // Automatic plus Linux RAM never cuts into the macOS reserve.
            assert!(u64::from(guest) + u64::from(auto) + host.macos_reserve_mib() <= memory_mib);
            // Every choice offered leaves macOS its minimum.
            for size in host.graphics_memory_presets(guest) {
                assert!(host.memory_pair_fits(guest, size));
                assert!(
                    u64::from(guest) + u64::from(size) + host.minimum_macos_mib() <= memory_mib
                );
            }
        }
    }

    #[test]
    fn the_largest_linux_ram_still_leaves_graphics_memory_and_too_much_does_not_fit() {
        for (memory_mib, gpu_working_set_mib, ..) in BUDGETS {
            let host = HostResources {
                cores: 8,
                memory_mib,
                gpu_working_set_mib,
            };
            let largest = host.max_memory_mib();
            assert!(host.memory_pair_fits(largest, 0), "{memory_mib}");
            assert!(host.graphics_memory_limit_mib(largest) >= 2048);
            let too_much = host.graphics_memory_limit_mib(largest) + 256;
            assert!(!host.memory_pair_fits(largest, too_much));
        }
        // An 8 GB Mac kept at the old 4 GiB Linux default gets 1.5 GiB.
        let air = HostResources {
            cores: 8,
            memory_mib: 8192,
            gpu_working_set_mib: 5461,
        };
        assert_eq!(air.automatic_graphics_memory_mib(4096), 1536);
        assert_eq!(air.graphics_memory_presets(4096).last(), Some(&2048));
        assert!(!air.memory_pair_fits(4096, 3072));
        assert!(air.memory_pair_fits(4096, 2048));
        assert_eq!(air.effective_graphics_memory_mib(4096, 1024), 1024);
    }
}
