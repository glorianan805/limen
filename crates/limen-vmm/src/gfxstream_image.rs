//! Shared linear storage used by both real presenters. GPU readiness is a
//! separate acquisition lease; mapping storage alone never makes pixels ready.
#![allow(unsafe_code)]

use crate::virtio::{
    FrameSink, MetalFrame, MetalFramePath, PresentationRectangle, SourceReadCompletion,
};
use anyhow::{Context, Result, bail};
use block2::RcBlock;
use limen_renderer_protocol::image::ImageGeneration;
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_metal::{
    MTLBuffer, MTLCreateSystemDefaultDevice, MTLDevice, MTLPixelFormat, MTLResourceOptions,
    MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};
use std::{
    ffi::c_void,
    os::fd::{AsRawFd, OwnedFd},
    ptr::NonNull,
    sync::Arc,
    time::Instant,
};

#[derive(Debug, Clone, Copy)]
struct LinearLayout {
    width: u32,
    height: u32,
    pitch: usize,
    offset: usize,
    size: usize,
}

fn layout(bytes: &[u8; 128]) -> Result<LinearLayout> {
    let word =
        |offset| u32::from_ne_bytes(bytes[offset..offset + 4].try_into().expect("fixed field"));
    let wide =
        |offset| u64::from_ne_bytes(bytes[offset..offset + 8].try_into().expect("fixed field"));
    if word(0) != 1
        || word(4) != 128
        || word(8) != 44
        || word(12) != 1
        || word(24) != 1
        || word(28) != 1
        || word(32) != 1
        || word(36) != 1
        || wide(72) != 0
    {
        bail!("gfxstream presenter requires queried single-plane linear BGRA8 layout");
    }
    let result = LinearLayout {
        width: word(16),
        height: word(20),
        pitch: wide(48).try_into()?,
        offset: wide(56).try_into()?,
        size: wide(80).try_into()?,
    };
    let span = result
        .pitch
        .checked_mul(result.height as usize)
        .and_then(|span| span.checked_add(result.offset))
        .context("image layout overflow")?;
    if result.width == 0
        || result.height == 0
        || result.size > 256 * 1024 * 1024
        || result.pitch < result.width as usize * 4
        || span > result.size
        || result.size == 0
    {
        bail!("invalid gfxstream linear storage bounds");
    }
    Ok(result)
}

struct Mapping {
    address: usize,
    length: usize,
    _fd: OwnedFd,
}
impl Drop for Mapping {
    fn drop(&mut self) {
        // The Metal buffer's deallocator and source-read callback retain this
        // mapping. Unmapping therefore cannot race an outstanding GPU read.
        unsafe {
            libc::munmap(self.address as *mut c_void, self.length);
        }
    }
}

pub(crate) struct SharedImage {
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    _buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    mapping: Arc<Mapping>,
    dimensions: LinearLayout,
    generation: ImageGeneration,
}

impl SharedImage {
    /// The caller owns a successful GPU-release acquisition for this token and
    /// keeps its lease until source completion. An FD is never readiness proof.
    pub(crate) fn from_acquired(
        fd: OwnedFd,
        bytes: &[u8; 128],
        generation: ImageGeneration,
    ) -> Result<Self> {
        if !generation.valid() {
            bail!("invalid image release generation");
        }
        let dimensions = layout(bytes)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if unsafe { stat.assume_init() }.st_size < i64::try_from(dimensions.size)? {
            bail!("shared image FD is smaller than its layout");
        }
        let pointer = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                dimensions.size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if pointer == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        let mapping = Arc::new(Mapping {
            address: pointer as usize,
            length: dimensions.size,
            _fd: fd,
        });
        let held = Arc::clone(&mapping);
        let deallocator = RcBlock::new(move |_: NonNull<c_void>, _: usize| {
            let _ = &held;
        });
        let device = MTLCreateSystemDefaultDevice().context("Metal unavailable")?;
        let buffer = unsafe {
            device.newBufferWithBytesNoCopy_length_options_deallocator(
                NonNull::new(pointer).context("null image mapping")?,
                dimensions.size,
                MTLResourceOptions::StorageModeShared,
                Some(&deallocator),
            )
        }
        .context("Metal SHM buffer wrapping failed")?;
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                dimensions.width as usize,
                dimensions.height as usize,
                false,
            )
        };
        descriptor.setStorageMode(MTLStorageMode::Shared);
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        let texture = buffer
            .newTextureWithDescriptor_offset_bytesPerRow(
                &descriptor,
                dimensions.offset,
                dimensions.pitch,
            )
            .context("Metal linear image wrapping failed")?;
        Ok(Self {
            texture,
            _buffer: buffer,
            mapping,
            dimensions,
            generation,
        })
    }

    pub(crate) fn present(&self, sink: &mut dyn FrameSink) -> Result<SourceReadCompletion> {
        // Both sinks already retain encoded resources and finish this callback
        // on success/error (or a skipped read). Keep the FD/mmap independently
        // of renderer/resource teardown until that callback is dropped.
        let held = Arc::clone(&self.mapping);
        let completion = SourceReadCompletion::with_wakeup(move || {
            let _ = &held;
        });
        let frame = MetalFrame {
            texture: Retained::as_ptr(&self.texture).cast_mut().cast(),
            width: self.dimensions.width,
            height: self.dimensions.height,
            source: PresentationRectangle {
                x: 0,
                y: 0,
                width: self.dimensions.width,
                height: self.dimensions.height,
            },
            flush_received_at: Instant::now(),
            path: MetalFramePath::Direct,
            source_generation: self.generation.instance,
        };
        sink.present_metal_with_release(frame, completion.clone())?;
        Ok(completion)
    }
}

#[cfg(feature = "venus")]
pub(crate) mod acquisition {
    use super::{
        Arc, FrameSink, ImageGeneration, Instant, MetalFrame, MetalFramePath, OwnedFd,
        PresentationRectangle, Result, Retained, SharedImage, SourceReadCompletion, bail, c_void,
    };
    use std::os::fd::FromRawFd;

    type Begin = unsafe extern "C" fn(u32, u32, u64, *mut ImageGeneration) -> i32;
    type Acquire = unsafe extern "C" fn(*const ImageGeneration, *mut Acquisition) -> i32;
    type Release = unsafe extern "C" fn(*const ImageGeneration, u64) -> i32;

    #[repr(C)]
    struct Acquisition {
        dependency: ImageGeneration,
        layout: [u8; 128],
        fd_type: u32,
        reserved: u32,
        lease: u64,
        fd: i32,
    }

    pub(crate) struct Api {
        begin: Begin,
        acquire: Acquire,
        release: Release,
    }

    struct Lease {
        token: ImageGeneration,
        id: u64,
        release: Release,
        released: std::sync::atomic::AtomicBool,
    }

    impl Lease {
        fn finish(&self) -> bool {
            if self
                .released
                .swap(true, std::sync::atomic::Ordering::AcqRel)
            {
                return false;
            }
            // The loaded renderer lives for the process lifetime; its broker
            // retains outstanding leases across resource removal and reset.
            let status = unsafe { (self.release)(&raw const self.token, self.id) };
            if status != 0 {
                eprintln!("gfxstream source lease release failed: {status}");
            }
            status == 0
        }
    }

    impl Drop for Lease {
        fn drop(&mut self) {
            self.finish();
        }
    }

    impl Api {
        pub(crate) fn load() -> Result<Self> {
            let symbol = |name: &std::ffi::CStr| -> Result<*mut c_void> {
                let pointer = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
                if pointer.is_null() {
                    bail!(
                        "selected renderer lacks gfxstream acquisition ABI: {}",
                        name.to_string_lossy()
                    );
                }
                Ok(pointer)
            };
            // Exact local ABI; resolve only when the explicit option is used.
            Ok(unsafe {
                Self {
                    begin: std::mem::transmute::<*mut c_void, Begin>(symbol(
                        c"virgl_renderer_image_begin",
                    )?),
                    acquire: std::mem::transmute::<*mut c_void, Acquire>(symbol(
                        c"virgl_renderer_image_acquire",
                    )?),
                    release: std::mem::transmute::<*mut c_void, Release>(symbol(
                        c"virgl_renderer_image_release",
                    )?),
                }
            })
        }

        pub(crate) fn begin(
            &self,
            resource: u32,
            producer: u32,
            fence: u64,
        ) -> Result<ImageGeneration> {
            let mut token = ImageGeneration {
                version: 0,
                resource: 0,
                producer: 0,
                reserved: 0,
                instance: 0,
                generation: 0,
                fence: 0,
            };
            let status = unsafe { (self.begin)(resource, producer, fence, &raw mut token) };
            if status != 0 || !token.valid() {
                bail!("gfxstream image begin failed: {status}");
            }
            Ok(token)
        }

        pub(crate) fn present(
            &self,
            token: ImageGeneration,
            source: PresentationRectangle,
            expected_layout: (u32, u32, u32, u32),
            sink: &mut dyn FrameSink,
            wakeup: impl Fn() + Send + Sync + 'static,
        ) -> Result<Option<SourceReadCompletion>> {
            let mut acquired = std::mem::MaybeUninit::<Acquisition>::uninit();
            let status = unsafe { (self.acquire)(&raw const token, acquired.as_mut_ptr()) };
            if status == libc::EAGAIN {
                return Ok(None);
            }
            if status != 0 {
                bail!("gfxstream image acquisition failed: {status}");
            }
            let acquired = unsafe { acquired.assume_init() };
            let lease = Arc::new(Lease {
                token,
                id: acquired.lease,
                release: self.release,
                released: std::sync::atomic::AtomicBool::new(false),
            });
            if acquired.fd < 0 {
                bail!("gfxstream acquisition returned no storage FD");
            }
            let fd = unsafe { OwnedFd::from_raw_fd(acquired.fd) };
            if acquired.dependency != token
                || acquired.reserved != 0
                || acquired.lease == 0
                || acquired.fd_type != 3
            // Public VIRGL_RENDERER_BLOB_FD_TYPE_SHM.
            {
                bail!("gfxstream acquisition identity mismatch");
            }
            let image = SharedImage::from_acquired(fd, &acquired.layout, token)?;
            if expected_layout
                != (
                    image.dimensions.width,
                    image.dimensions.height,
                    u32::try_from(image.dimensions.pitch)?,
                    u32::try_from(image.dimensions.offset)?,
                )
            {
                bail!(
                    "gfxstream queried layout differs from guest scanout dimensions/pitch/offset"
                );
            }
            if source.width == 0
                || source.height == 0
                || source
                    .x
                    .checked_add(source.width)
                    .is_none_or(|x| x > image.dimensions.width)
                || source
                    .y
                    .checked_add(source.height)
                    .is_none_or(|y| y > image.dimensions.height)
            {
                bail!("gfxstream scanout rectangle exceeds queried image");
            }
            let held = Arc::clone(&image.mapping);
            let completion = SourceReadCompletion::with_before_finish(
                move || {
                    let _ = &held;
                    lease.finish()
                },
                wakeup,
            );
            let frame = MetalFrame {
                texture: Retained::as_ptr(&image.texture).cast_mut().cast(),
                width: image.dimensions.width,
                height: image.dimensions.height,
                source,
                flush_received_at: Instant::now(),
                path: MetalFramePath::Direct,
                source_generation: token.instance,
            };
            sink.present_metal_with_release(frame, completion.clone())?;
            Ok(Some(completion))
        }
    }
}

#[allow(clippy::too_many_lines)] // Native end-to-end fixture, not a runtime hot path.
pub(crate) fn check_presenter(fd: i32, metadata: &std::path::Path) -> Result<()> {
    use std::{collections::VecDeque, os::fd::FromRawFd, time::Duration};
    if std::env::var_os("LIMEN_BACKGROUND_WINDOW").is_none() {
        bail!("native presenter fixture requires LIMEN_BACKGROUND_WINDOW");
    }
    let bytes: [u8; 128] = std::fs::read(metadata)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("layout must be 128 bytes"))?;
    let dependency = std::fs::read(metadata.with_file_name("metal-dependency"))?;
    if dependency.len() != 40 {
        bail!("generation must be 40 bytes");
    }
    let word = |offset| {
        u32::from_ne_bytes(
            dependency[offset..offset + 4]
                .try_into()
                .expect("fixed field"),
        )
    };
    let wide = |offset| {
        u64::from_ne_bytes(
            dependency[offset..offset + 8]
                .try_into()
                .expect("fixed field"),
        )
    };
    let token = ImageGeneration {
        version: word(0),
        resource: word(4),
        producer: word(8),
        reserved: word(12),
        instance: wide(16),
        generation: wide(24),
        fence: wide(32),
    };
    let duplicate = unsafe { libc::dup(fd) };
    if duplicate < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let image =
        SharedImage::from_acquired(unsafe { OwnedFd::from_raw_fd(duplicate) }, &bytes, token)?;
    let preferences = limen_core::DisplayPreferences {
        width: 640,
        height: 480,
        ..Default::default()
    };
    let embedded = std::env::var_os("LIMEN_GFXSTREAM_CHECK_EMBEDDED").is_some();
    let session = format!("gfxstream-native-{}", std::process::id());
    let client = embedded
        .then(limen_xpc::PresentationClient::connect)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    let surfaces = if let Some(client) = &client {
        let surfaces = (0..3)
            .map(|_| limen_xpc::PresentationSurface::new_bgra(640, 480))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(anyhow::Error::msg)?;
        client
            .register_session(&session, &surfaces)
            .map_err(anyhow::Error::msg)?;
        surfaces
    } else {
        Vec::new()
    };
    let mut sink = if embedded {
        crate::embedded_presentation::EmbeddedPresentationSink::create(
            &preferences,
            session.clone(),
            "gfxstream-native".into(),
        )?
    } else {
        crate::presentation::MetalWindowSink::create(&preferences)?
    };
    let completion = image.present(sink.as_mut())?;
    drop(image); // exercise immediate owner release while GPU source read is pending
    let mut input = VecDeque::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    while completion.result().is_none() && Instant::now() < deadline {
        sink.pump_events(&mut input)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    if completion.result() != Some(true) {
        bail!("gfxstream presenter source read failed");
    }
    if let Some(client) = &client {
        let mut ready = None;
        while ready.is_none() && Instant::now() < deadline {
            ready = client.poll_frame(&session).map_err(anyhow::Error::msg)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        let ready = ready.context("embedded broker did not publish the copied frame")?;
        let surface = &surfaces[usize::from(ready.slot)];
        let raw = unsafe { &*surface.as_ptr().cast::<objc2_io_surface::IOSurfaceRef>() };
        let options = objc2_io_surface::IOSurfaceLockOptions::ReadOnly;
        if unsafe { raw.lock(options, std::ptr::null_mut()) } != 0 {
            bail!("IOSurface lock failed");
        }
        let mut pixels = Vec::new();
        for y in 0..ready.frame.source_height as usize {
            let row = unsafe {
                std::slice::from_raw_parts(
                    raw.base_address()
                        .as_ptr()
                        .cast::<u8>()
                        .add(y * raw.bytes_per_row()),
                    ready.frame.source_width as usize * 4,
                )
            };
            pixels.extend_from_slice(row);
        }
        unsafe {
            raw.unlock(options, std::ptr::null_mut());
        }
        if !pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == [0, 0, 255, 255])
        {
            bail!("embedded IOSurface pixels mismatch");
        }
        std::fs::write(
            metadata.with_file_name("embedded-present.png"),
            crate::png::encode_bgra_as_rgb(
                ready.frame.source_width,
                ready.frame.source_height,
                &pixels,
            )?,
        )?;
        client
            .frame_consumed(&session, ready.slot, ready.generation)
            .map_err(anyhow::Error::msg)?;
        println!("gfxstream embedded presenter: exact IOSurface pixels and broker generation");
        let duplicate = unsafe { libc::dup(fd) };
        if duplicate < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let pending =
            SharedImage::from_acquired(unsafe { OwnedFd::from_raw_fd(duplicate) }, &bytes, token)?;
        let read = pending.present(sink.as_mut())?;
        drop(pending);
        if read.result().is_some() {
            bail!("pending-read fixture didn't hold the GPU read");
        }
        sink.clear()?;
        let deadline = Instant::now() + Duration::from_secs(15);
        while read.result().is_none() && Instant::now() < deadline {
            sink.pump_events(&mut input)?;
            std::thread::sleep(Duration::from_millis(10));
        }
        if read.result() != Some(true)
            || client
                .poll_frame(&session)
                .map_err(anyhow::Error::msg)?
                .is_some()
        {
            bail!("cleared embedded generation published stale pixels or failed its source read");
        }
        println!("gfxstream embedded presenter: pending-read clear suppressed stale generation");
    }
    println!(
        "gfxstream actual presenter: GPU source read complete; mapping owner dropped before completion"
    );
    // Correctness-only capture opportunity; no FPS/CPU samples are taken.
    for _ in 0..200 {
        sink.pump_events(&mut input)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    sink.clear()?;
    if let Some(client) = client {
        client
            .unregister_session(&session)
            .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_optimal_and_overflowing_layouts_without_mapping() {
        let mut bytes = [0_u8; 128];
        for (offset, value) in [
            (0, 1_u32),
            (4, 128),
            (8, 44),
            (12, 1),
            (16, 17),
            (20, 7),
            (24, 1),
            (28, 1),
            (32, 1),
            (36, 1),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
        }
        bytes[48..56].copy_from_slice(&80_u64.to_ne_bytes());
        bytes[80..88].copy_from_slice(&16384_u64.to_ne_bytes());
        assert!(layout(&bytes).is_ok());
        bytes[12..16].copy_from_slice(&0_u32.to_ne_bytes());
        assert!(layout(&bytes).is_err());
        bytes[12..16].copy_from_slice(&1_u32.to_ne_bytes());
        bytes[56..64].copy_from_slice(&u64::MAX.to_ne_bytes());
        assert!(layout(&bytes).is_err());
    }
}
