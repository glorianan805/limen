//! Release order for guest-visible renderer mappings.
//!
//! A host-visible blob has two mapping owners: the Hypervisor.framework
//! stage-2 alias that lets every vCPU reach it, and the renderer's own host
//! mapping that keeps the backing alive. Release always revokes the guest
//! alias first, then the renderer mapping, and only then may the native
//! renderer free the resource. The pinned virglrenderer reset destroys
//! contexts and resources without unmapping (`virgl_resource_destroy_func`
//! closes the FD but never calls `munmap`), so the device must finish both
//! steps before `virgl_renderer_reset`.
//!
//! This file depends only on `std` so its tests run on Linux with
//! `rustc --edition 2024 --test`.

use std::{collections::BTreeMap, fmt};

/// A guest-physical range aliasing a renderer host mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BlobMapping {
    pub guest_address: u64,
    pub length: usize,
}

/// A live resource that may hold both mapping owners.
pub(super) trait MappedResource {
    fn mapping_owners(&mut self) -> (&mut Option<BlobMapping>, &mut bool);
}

/// Release one resource's mappings in the fixed order. A failed step leaves
/// its owner recorded, so the caller keeps the resource (and its budget
/// charge) and a later UNMAP, UNREF or reset can retry the remainder.
pub(super) fn release_mapping<E>(
    guest: &mut Option<BlobMapping>,
    renderer_mapped: &mut bool,
    unmap_guest: impl FnOnce(BlobMapping) -> Result<(), E>,
    unmap_renderer: impl FnOnce() -> Result<(), E>,
) -> Result<(), E> {
    if let Some(mapping) = *guest {
        unmap_guest(mapping)?;
        *guest = None;
    }
    if *renderer_mapped {
        unmap_renderer()?;
        *renderer_mapped = false;
    }
    Ok(())
}

/// What a reset-time release left behind.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ResetRelease {
    pub guest_unmapped: usize,
    pub renderer_unmapped: usize,
    /// Still reachable by the guest. Native reset must not run, because it
    /// would free backing behind a live stage-2 alias.
    pub guest_retained: Vec<u32>,
    /// Unreachable by the guest, but the renderer still maps the backing.
    /// Native reset leaks that host mapping; the caller keeps it charged.
    pub renderer_retained: Vec<u32>,
}

impl ResetRelease {
    pub fn native_reset_is_safe(&self) -> bool {
        self.guest_retained.is_empty()
    }
}

impl fmt::Display for ResetRelease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "guest_unmapped={}, renderer_unmapped={}, guest_retained={:?}, renderer_retained={:?}",
            self.guest_unmapped,
            self.renderer_unmapped,
            self.guest_retained,
            self.renderer_retained
        )
    }
}

/// Release every mapping before a native renderer reset.
///
/// Pass 1 revokes every guest alias, so no vCPU can reach any renderer
/// mapping while pass 2 unmaps them. A resource whose alias could not be
/// revoked keeps its renderer mapping. The records stay in `resources`; the
/// caller decides from the result whether native reset may run.
pub(super) fn release_for_reset<R: MappedResource, E: fmt::Display>(
    resources: &mut BTreeMap<u32, R>,
    mut unmap_guest: impl FnMut(BlobMapping) -> Result<(), E>,
    mut unmap_renderer: impl FnMut(u32) -> Result<(), E>,
) -> ResetRelease {
    let mut release = ResetRelease::default();
    for (&resource_id, resource) in resources.iter_mut() {
        let (guest, _) = resource.mapping_owners();
        let Some(mapping) = *guest else {
            continue;
        };
        match unmap_guest(mapping) {
            Ok(()) => {
                *guest = None;
                release.guest_unmapped += 1;
            }
            Err(error) => {
                eprintln!(
                    "virtio-gpu reset could not revoke guest mapping for resource {resource_id}: {error:#}"
                );
                release.guest_retained.push(resource_id);
            }
        }
    }
    for (&resource_id, resource) in resources.iter_mut() {
        let (guest, renderer_mapped) = resource.mapping_owners();
        if guest.is_some() || !*renderer_mapped {
            continue;
        }
        match unmap_renderer(resource_id) {
            Ok(()) => {
                *renderer_mapped = false;
                release.renderer_unmapped += 1;
            }
            Err(error) => {
                eprintln!(
                    "virtio-gpu reset could not release renderer mapping for resource {resource_id}: {error:#}"
                );
                release.renderer_retained.push(resource_id);
            }
        }
    }
    release
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::BTreeSet};

    #[derive(Default)]
    struct Blob {
        guest: Option<BlobMapping>,
        renderer: bool,
    }

    impl MappedResource for Blob {
        fn mapping_owners(&mut self) -> (&mut Option<BlobMapping>, &mut bool) {
            (&mut self.guest, &mut self.renderer)
        }
    }

    fn mapped(address: u64) -> Blob {
        Blob {
            guest: Some(BlobMapping {
                guest_address: address,
                length: 4096,
            }),
            renderer: true,
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Guest(u64),
        Renderer(u32),
    }

    #[test]
    fn single_release_revokes_guest_alias_before_renderer_mapping() {
        let events = RefCell::new(Vec::new());
        let mut blob = mapped(0x1000);
        release_mapping::<()>(
            &mut blob.guest,
            &mut blob.renderer,
            |mapping| {
                events
                    .borrow_mut()
                    .push(Event::Guest(mapping.guest_address));
                Ok(())
            },
            || {
                events.borrow_mut().push(Event::Renderer(1));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(*events.borrow(), [Event::Guest(0x1000), Event::Renderer(1)]);
        assert!(blob.guest.is_none() && !blob.renderer);
    }

    #[test]
    fn failed_guest_revocation_keeps_both_owners_for_retry() {
        let mut blob = mapped(0x1000);
        let result = release_mapping(
            &mut blob.guest,
            &mut blob.renderer,
            |_| Err("hv_vm_unmap failed"),
            || panic!("renderer mapping released behind a live guest alias"),
        );
        assert!(result.is_err());
        assert!(blob.guest.is_some() && blob.renderer);
        release_mapping::<()>(&mut blob.guest, &mut blob.renderer, |_| Ok(()), || Ok(())).unwrap();
        assert!(blob.guest.is_none() && !blob.renderer);
    }

    #[test]
    fn reset_revokes_every_guest_alias_before_any_renderer_unmap() {
        let events = RefCell::new(Vec::new());
        let mut resources = BTreeMap::from([
            (1, mapped(0x1000)),
            (2, mapped(0x2000)),
            // Renderer-mapped but never installed in the guest.
            (
                3,
                Blob {
                    guest: None,
                    renderer: true,
                },
            ),
            (4, Blob::default()),
        ]);
        let release = release_for_reset::<_, &str>(
            &mut resources,
            |mapping| {
                events
                    .borrow_mut()
                    .push(Event::Guest(mapping.guest_address));
                Ok(())
            },
            |resource_id| {
                events.borrow_mut().push(Event::Renderer(resource_id));
                Ok(())
            },
        );
        assert_eq!(
            *events.borrow(),
            [
                Event::Guest(0x1000),
                Event::Guest(0x2000),
                Event::Renderer(1),
                Event::Renderer(2),
                Event::Renderer(3),
            ]
        );
        assert_eq!(release.guest_unmapped, 2);
        assert_eq!(release.renderer_unmapped, 3);
        assert!(release.native_reset_is_safe());
        assert!(release.renderer_retained.is_empty());
        assert!(
            resources
                .values()
                .all(|blob| blob.guest.is_none() && !blob.renderer)
        );
    }

    #[test]
    fn reset_with_a_live_guest_alias_forbids_native_reset_and_keeps_backing() {
        let renderer_unmapped = RefCell::new(BTreeSet::new());
        let mut resources = BTreeMap::from([(1, mapped(0x1000)), (2, mapped(0x2000))]);
        let release = release_for_reset(
            &mut resources,
            |mapping| {
                if mapping.guest_address == 0x2000 {
                    Err("hv_vm_unmap failed")
                } else {
                    Ok(())
                }
            },
            |resource_id| {
                renderer_unmapped.borrow_mut().insert(resource_id);
                Ok(())
            },
        );
        assert!(!release.native_reset_is_safe());
        assert_eq!(release.guest_retained, [2]);
        // Resource 2 is still guest-reachable, so its backing stays mapped.
        assert_eq!(*renderer_unmapped.borrow(), BTreeSet::from([1]));
        assert!(resources[&2].guest.is_some() && resources[&2].renderer);
        assert!(resources[&1].guest.is_none() && !resources[&1].renderer);

        // A retried reset releases only what is left.
        let retry = release_for_reset::<_, &str>(&mut resources, |_| Ok(()), |_| Ok(()));
        assert_eq!(retry.guest_unmapped, 1);
        assert_eq!(retry.renderer_unmapped, 1);
        assert!(retry.native_reset_is_safe());
    }

    #[test]
    fn renderer_unmap_failure_is_reported_for_charged_retention() {
        let mut resources = BTreeMap::from([(5, mapped(0x5000))]);
        let release = release_for_reset(&mut resources, |_| Ok(()), |_| Err("munmap failed"));
        // The guest can no longer reach it, so native reset is safe, but the
        // caller must keep the host mapping charged.
        assert!(release.native_reset_is_safe());
        assert_eq!(release.renderer_retained, [5]);
        assert!(resources[&5].guest.is_none() && resources[&5].renderer);
        assert_eq!(
            release.to_string(),
            "guest_unmapped=1, renderer_unmapped=0, guest_retained=[], renderer_retained=[5]"
        );
    }
}
