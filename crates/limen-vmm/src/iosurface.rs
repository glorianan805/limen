#![allow(
    unsafe_code,
    dead_code,
    clippy::ptr_as_ptr,
    clippy::borrow_as_ptr,
    clippy::ref_as_ptr,
    clippy::inconsistent_struct_constructor
)]

use objc2_core_foundation::{CFDictionary, CFNumber, CFNumberType, CFRetained, CFString};
use objc2_io_surface::{
    IOSurfaceLockOptions, IOSurfaceRef as ObjcIOSurfaceRef, kIOSurfaceBytesPerElement,
    kIOSurfaceBytesPerRow, kIOSurfaceHeight, kIOSurfacePixelFormat, kIOSurfaceWidth,
};
use std::{ffi::c_void, ptr};

pub type IOSurfaceRef = *mut c_void;

#[link(name = "System")]
unsafe extern "C" {
    static mach_task_self_: libc::mach_port_t;
    fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::c_int;
}

const IOSURFACE_PIXEL_FORMAT_BGRA: i32 = 0x4247_5241; // 'BGRA'

fn cf_i32(value: i32) -> Option<CFRetained<CFNumber>> {
    unsafe {
        CFNumber::new(
            None,
            CFNumberType::SInt32Type,
            &value as *const i32 as *const c_void,
        )
    }
}

fn bgra_properties(
    width: u32,
    height: u32,
) -> Option<CFRetained<CFDictionary<CFString, CFNumber>>> {
    let width_i32 = i32::try_from(width).ok()?;
    let height_i32 = i32::try_from(height).ok()?;
    // Metal rejects IOSurface textures whose rows its GPU can't address (5880
    // bytes for a 1470 px row aborts on an M2), so let IOSurface align them.
    let tight = usize::try_from(width.checked_mul(4)?).ok()?;
    let aligned = ObjcIOSurfaceRef::align_property(unsafe { kIOSurfaceBytesPerRow }, tight);
    let bytes_per_row_i32 = i32::try_from(aligned.max(tight)).ok()?;

    let width = cf_i32(width_i32)?;
    let height = cf_i32(height_i32)?;
    let pixel_format = cf_i32(IOSURFACE_PIXEL_FORMAT_BGRA)?;
    let bytes_per_element = cf_i32(4)?;
    let bytes_per_row = cf_i32(bytes_per_row_i32)?;

    let keys: [&CFString; 5] = unsafe {
        [
            kIOSurfaceWidth,
            kIOSurfaceHeight,
            kIOSurfacePixelFormat,
            kIOSurfaceBytesPerElement,
            kIOSurfaceBytesPerRow,
        ]
    };

    let values: [&CFNumber; 5] = [
        width.as_ref(),
        height.as_ref(),
        pixel_format.as_ref(),
        bytes_per_element.as_ref(),
        bytes_per_row.as_ref(),
    ];

    Some(CFDictionary::from_slices(&keys, &values))
}

pub struct ScopedIOSurface {
    surface: CFRetained<ObjcIOSurfaceRef>,
    id: u32,
    width: u32,
    height: u32,
}

/// An owning send right for an `IOSurface` capability.
///
/// The numeric name is meaningful only in this task. A production bridge
/// transfers the right itself in a Mach/XPC message; it must never publish the
/// number and ask another process to perform a global `IOSurface` lookup.
pub struct IOSurfaceMachPort {
    port: libc::mach_port_t,
}

impl IOSurfaceMachPort {
    fn from_surface(surface: &ScopedIOSurface) -> Option<Self> {
        let port = surface.as_objc_ref().create_mach_port();
        (port != libc::MACH_PORT_NULL as libc::mach_port_t).then_some(Self { port })
    }

    fn lookup(&self, width: u32, height: u32) -> Option<ScopedIOSurface> {
        let surface = ObjcIOSurfaceRef::lookup_from_mach_port(self.port)?;
        Some(ScopedIOSurface {
            surface,
            width,
            height,
            id: 0,
        })
    }
}

impl Drop for IOSurfaceMachPort {
    fn drop(&mut self) {
        // SAFETY: `port` is the owning send right returned by
        // IOSurfaceCreateMachPort. Releasing it in this task balances that
        // create rule; a received right will get its own wrapper and drop.
        unsafe {
            let _ = mach_port_deallocate(mach_task_self_, self.port);
        }
    }
}

impl ScopedIOSurface {
    pub fn lookup(id: u32, width: u32, height: u32) -> Option<Self> {
        let surface = ObjcIOSurfaceRef::lookup(id)?;

        Some(Self {
            surface,
            width,
            height,
            id,
        })
    }

    pub fn new_bgra(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }

        let properties = bgra_properties(width, height)?;

        let surface = unsafe { ObjcIOSurfaceRef::new(properties.as_ref())? };
        let id = surface.id();

        Some(Self {
            surface,
            id,
            width,
            height,
        })
    }

    pub fn as_ptr(&self) -> IOSurfaceRef {
        self.as_objc_ref() as *const ObjcIOSurfaceRef as IOSurfaceRef
    }

    pub fn as_objc_ref(&self) -> &ObjcIOSurfaceRef {
        self.surface.as_ref()
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// Create a transferable Mach capability for this `IOSurface`.
    pub fn mach_port(&self) -> Option<IOSurfaceMachPort> {
        IOSurfaceMachPort::from_surface(self)
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Copies the surface into a tightly packed BGRA buffer.
    ///
    /// The caller is responsible for having synchronized every GPU write to
    /// the surface before reading it.
    pub fn read_bgra(&self) -> Option<Vec<u8>> {
        let width = usize::try_from(self.width).ok()?;
        let height = usize::try_from(self.height).ok()?;
        let row_bytes = width.checked_mul(4)?;
        let total_bytes = row_bytes.checked_mul(height)?;

        // SAFETY: The surface is retained by `self`, and a read-only lock with
        // a null seed pointer is the documented way to map it for the CPU.
        if unsafe {
            self.surface
                .lock(IOSurfaceLockOptions::ReadOnly, ptr::null_mut())
        } != 0
        {
            return None;
        }

        let stride = self.surface.bytes_per_row();
        let base = self.surface.base_address().as_ptr().cast::<u8>();
        let mut pixels = Vec::with_capacity(total_bytes);
        if stride >= row_bytes {
            for row in 0..height {
                // SAFETY: IOSurface guarantees `stride * height` readable bytes
                // while the surface is locked, and `row_bytes <= stride`.
                let line = unsafe { std::slice::from_raw_parts(base.add(row * stride), row_bytes) };
                pixels.extend_from_slice(line);
            }
        }

        // SAFETY: Balances the lock taken above with the same options.
        unsafe {
            let _ = self
                .surface
                .unlock(IOSurfaceLockOptions::ReadOnly, ptr::null_mut());
        }

        (pixels.len() == total_bytes).then_some(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mach_capability_reimports_an_iosurface_without_global_lookup() {
        let source = ScopedIOSurface::new_bgra(64, 32).expect("source surface");
        let capability = source.mach_port().expect("IOSurface Mach capability");
        let imported = capability.lookup(64, 32).expect("import from capability");
        assert_eq!(imported.width(), 64);
        assert_eq!(imported.height(), 32);
    }

    #[test]
    fn rows_are_aligned_for_metal_at_widths_that_are_not_multiples_of_four() {
        // 1470 and 1710 px: 13.6- and 15-inch Airs at standard scale.
        for width in [1470, 1710, 1366] {
            let surface = ScopedIOSurface::new_bgra(width, 8).expect("surface");
            let row = surface.as_objc_ref().bytes_per_row();
            assert!(row >= width as usize * 4, "{width}: {row}");
            assert_eq!(row % 16, 0, "{width}: {row}");
        }
    }
}
