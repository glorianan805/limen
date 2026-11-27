#![allow(unsafe_code)]

use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr::NonNull,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use block2::RcBlock;
use limen_core::DisplayPreferences;
use limen_xpc::{
    FrameDescription, InputEvent, PixelFormat, PresentationClient, PresentationSurface, VmmEvent,
    VmmEventPump,
};
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLEvent, MTLOrigin, MTLPixelFormat,
    MTLRegion, MTLSharedEvent, MTLSharedEventListener, MTLSize, MTLTexture, MTLTextureDescriptor,
};
use objc2_quartz_core::CACurrentMediaTime;

use crate::{
    angle_copy::AngleCopy,
    virtio::{
        CpuFrame, CursorFrame, CursorPosition, FrameSink, HostInputEvent, HostPresentationEvent,
        MetalFrame, MetalFramePath, PresentationReceipt, PresentationRectangle,
        SourceReadCompletion,
    },
};

// Three shared slots normally turn over within a frame or two. A transient
// AppKit stall (Space transition, toolbar reveal, debugger pause) must not be
// misclassified as a dead renderer after only a few frames. Drop transiently
// blocked samples without blocking the coordinator; retain the longer watchdog.
const PRESENTATION_STALL_LIMIT: Duration = Duration::from_secs(2);

fn publish_frame(
    client: &PresentationClient,
    session_id: &str,
    configuration_id: &str,
    slot: u8,
    generation: u64,
    frame: &FrameDescription,
    flush_received_at: Instant,
) -> Result<(), String> {
    static TRACE: OnceLock<bool> = OnceLock::new();
    let trace = *TRACE.get_or_init(|| std::env::var_os("LIMEN_PRESENTATION_TRACE").is_some());
    let stages = trace.then(|| {
        let publish_at = CACurrentMediaTime();
        // Project the flush's elapsed time onto the Mac media clock used in
        // Home. Both samples are taken together before the broker call.
        let flush_at = publish_at - flush_received_at.elapsed().as_secs_f64();
        (flush_at, publish_at)
    });
    let result = client.frame_ready(session_id, configuration_id, slot, generation, frame);
    if let Some((flush_at, publish_at)) = stages {
        let returned_at = CACurrentMediaTime();
        let published = result.is_ok();
        eprintln!(
            "Embedded frame publication: session={session_id}, configuration={configuration_id}, slot={slot}, generation={generation}, flush={flush_at:.9}, publish_start={publish_at:.9}, publish_end={returned_at:.9}, published={published}"
        );
    }
    result
}

fn claim_available_slot(
    next_slot: &mut usize,
    available: &[Arc<AtomicBool>],
    writing: impl Fn(usize) -> bool,
) -> Option<usize> {
    for offset in 0..available.len() {
        let index = (*next_slot + offset) % available.len();
        if writing(index) || !available[index].load(Ordering::Acquire) {
            continue;
        }
        available[index].store(false, Ordering::Release);
        *next_slot = (index + 1) % available.len();
        return Some(index);
    }
    None
}

fn encode_diagnostic_read_wait(
    device: &ProtocolObject<dyn MTLDevice>,
    command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    delay: Duration,
    has_source_read: bool,
) -> Result<Option<Retained<ProtocolObject<dyn MTLSharedEvent>>>> {
    if !has_source_read || delay.is_zero() {
        return Ok(None);
    }
    let event = device
        .newSharedEvent()
        .context("Metal could not create embedded diagnostic GPU event")?;
    let metal_event: &ProtocolObject<dyn MTLEvent> = ProtocolObject::from_ref(&*event);
    command_buffer.encodeWaitForEvent_value(metal_event, 1);
    Ok(Some(event))
}

/// Copies allowed to fail in a row (about half a second at 60 Hz) before the
/// display is treated as broken.
const MAX_CONSECUTIVE_FAILED_FRAMES: u64 = 30;

struct SharedSlot {
    surface: PresentationSurface,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    generation: u64,
    writing: Arc<AtomicBool>,
    copy_event: Option<Retained<ProtocolObject<dyn MTLSharedEvent>>>,
}

#[derive(Default)]
struct PublicationOrder {
    epoch: u64,
    last_frame: u64,
}

impl PublicationOrder {
    fn permits(&self, epoch: u64, frame: u64) -> bool {
        self.epoch == epoch && frame > self.last_frame
    }
}

/// The normal Limen.app sink. It has no `AppKit` ownership: it copies the
/// final scanout into Home-provisioned `IOSurface`s and exchanges only bounded
/// frame/input state through the app-private XPC service.
pub(crate) struct EmbeddedPresentationSink {
    client: PresentationClient,
    events: VmmEventPump,
    session_id: String,
    configuration_id: String,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    diagnostic_gpu_read_delay: Duration,
    slots: Vec<SharedSlot>,
    slot_available: Vec<Arc<AtomicBool>>,
    next_slot: usize,
    deferred_events: VecDeque<VmmEvent>,
    backpressure_since: Option<Instant>,
    angle_copy: Option<AngleCopy>,
    angle_listener: Option<Retained<MTLSharedEventListener>>,
    visible: bool,
    epoch: Instant,
    frame_count: u64,
    async_error: Arc<Mutex<Option<String>>>,
    /// Consecutive copies that failed or couldn't be published.
    failed_frames: Arc<AtomicU64>,
    publication_epoch: Arc<Mutex<PublicationOrder>>,
}

impl EmbeddedPresentationSink {
    pub(crate) fn create(
        configuration: &DisplayPreferences,
        session_id: String,
        configuration_id: String,
    ) -> Result<Box<dyn FrameSink>> {
        let client = PresentationClient::connect()
            .map_err(anyhow::Error::msg)
            .context("could not connect to Home's presentation broker")?;
        let device =
            MTLCreateSystemDefaultDevice().context("Metal is unavailable for embedded display")?;
        let queue = device
            .newCommandQueue()
            .context("Metal could not create the embedded presentation queue")?;

        let mut slots = Vec::new();
        for slot in 0_u8..3 {
            match client.acquire_surface(&session_id, slot) {
                Ok(surface) => {
                    if surface.width() < u32::from(configuration.width)
                        || surface.height() < u32::from(configuration.height)
                    {
                        bail!(
                            "Home IOSurface slot {slot} is {}x{}, smaller than initial {}x{}",
                            surface.width(),
                            surface.height(),
                            configuration.width,
                            configuration.height
                        );
                    }
                    let texture = wrap_surface_texture(&device, &surface)?;
                    slots.push(SharedSlot {
                        surface,
                        texture,
                        generation: 0,
                        writing: Arc::new(AtomicBool::new(false)),
                        copy_event: None,
                    });
                }
                Err(error) if slots.len() >= 2 => {
                    eprintln!(
                        "embedded presentation pool contains {} slots ({error})",
                        slots.len()
                    );
                    break;
                }
                Err(error) => {
                    return Err(anyhow::Error::msg(error))
                        .context("Home did not provide the required presentation surface pool");
                }
            }
        }
        if slots.len() < 2 {
            bail!("Home presentation requires at least two IOSurface slots");
        }

        eprintln!(
            "embedded Home presentation active: session={}, slots={}, {}x{}",
            session_id,
            slots.len(),
            configuration.width,
            configuration.height
        );
        let slot_count = slots.len();
        let events =
            VmmEventPump::start(client.clone(), session_id.clone()).map_err(anyhow::Error::msg)?;
        Ok(Box::new(Self {
            client,
            events,
            session_id,
            configuration_id,
            device,
            queue,
            diagnostic_gpu_read_delay: crate::presentation::diagnostic_release_delay(
                std::env::var("LIMEN_PRESENTATION_DIAGNOSTIC_GPU_READ_DELAY_MS")
                    .ok()
                    .as_deref(),
            )?,
            slots,
            slot_available: (0..slot_count)
                .map(|_| Arc::new(AtomicBool::new(true)))
                .collect(),
            next_slot: 0,
            deferred_events: VecDeque::new(),
            backpressure_since: None,
            angle_copy: None,
            angle_listener: (!cfg!(feature = "virgl-cgl")
                && std::env::var_os("LIMEN_VIRGL_ASYNC_PRESENT").is_some_and(|v| v == "1"))
            .then(MTLSharedEventListener::new),
            visible: true,
            epoch: Instant::now(),
            frame_count: 0,
            async_error: Arc::new(Mutex::new(None)),
            failed_frames: Arc::new(AtomicU64::new(0)),
            publication_epoch: Arc::new(Mutex::new(PublicationOrder::default())),
        }))
    }

    fn take_async_error(&self) -> Result<()> {
        if let Ok(mut error) = self.async_error.lock()
            && let Some(error) = error.take()
        {
            bail!("{error}");
        }
        Ok(())
    }

    fn observe_slot_release(&mut self, slot: u8) -> Result<()> {
        let index = usize::from(slot);
        let available = self
            .slot_available
            .get_mut(index)
            .context("presentation broker released an unknown slot")?;
        available.store(true, Ordering::Release);
        Ok(())
    }

    fn drain_events_for_slot_reuse(&mut self) -> Result<()> {
        for _ in 0..64 {
            let Some(event) = self.events.try_next().map_err(anyhow::Error::msg)? else {
                break;
            };
            match event {
                VmmEvent::SlotReleased { slot } => self.observe_slot_release(slot)?,
                VmmEvent::VisibilityChanged { visible } => self.visible = visible,
                other => self.deferred_events.push_back(other),
            }
        }
        Ok(())
    }

    fn select_slot(&mut self) -> Result<Option<usize>> {
        self.take_async_error()?;
        self.drain_events_for_slot_reuse()?;
        let slot = claim_available_slot(&mut self.next_slot, &self.slot_available, |index| {
            self.slots[index].writing.load(Ordering::Acquire)
        });
        if slot.is_some() {
            self.backpressure_since = None;
            return Ok(slot);
        }
        let now = Instant::now();
        let pressure_started = *self.backpressure_since.get_or_insert(now);
        if now.duration_since(pressure_started) >= PRESENTATION_STALL_LIMIT {
            bail!("Home did not release a presentation slot for 2 seconds");
        }
        // Reuse remains gated by both the copy completion and Home's release.
        // Skip this sample without sleeping the device coordinator; later
        // frames consume release events and try again. No source read began.
        Ok(None)
    }

    #[allow(clippy::too_many_lines)]
    fn enqueue_copy(
        &mut self,
        source: &ProtocolObject<dyn MTLTexture>,
        source_rect: PresentationRectangle,
        flush_received_at: Instant,
        source_read: Option<SourceReadCompletion>,
    ) -> Result<PresentationReceipt> {
        if source_rect.width == 0 || source_rect.height == 0 {
            bail!("cannot publish an empty embedded frame");
        }
        if source.pixelFormat() != MTLPixelFormat::BGRA8Unorm {
            bail!(
                "embedded presentation requires a BGRA8 final scanout, got {:?}",
                source.pixelFormat()
            );
        }

        let Some(index) = self.select_slot()? else {
            if let Some(completion) = source_read {
                // A skipped sample never reads the guest's backing.
                completion.finish(true);
            }
            self.frame_count = self.frame_count.saturating_add(1);
            return Ok(PresentationReceipt {
                frame_number: self.frame_count,
                enqueued_after: self.epoch.elapsed(),
            });
        };
        let slot = &mut self.slots[index];
        if u64::from(source_rect.x) + u64::from(source_rect.width) > source.width() as u64
            || u64::from(source_rect.y) + u64::from(source_rect.height) > source.height() as u64
            || source_rect.width as usize > slot.texture.width()
            || source_rect.height as usize > slot.texture.height()
        {
            bail!("guest scanout does not fit its negotiated presentation surface");
        }
        slot.generation = slot.generation.saturating_add(1);
        slot.writing.store(true, Ordering::Release);

        let command_buffer = self
            .queue
            .commandBuffer()
            .context("Metal could not create an embedded presentation command buffer")?;
        if source_read.is_some() && !command_buffer.retainedReferences() {
            bail!("scanout source read requires Metal to retain its backing resources");
        }
        let delayed_read_event = encode_diagnostic_read_wait(
            &self.device,
            &command_buffer,
            self.diagnostic_gpu_read_delay,
            source_read.is_some(),
        )?;
        let encoder = command_buffer
            .blitCommandEncoder()
            .context("Metal could not create an embedded presentation blit encoder")?;
        unsafe {
            encoder.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                source,
                0,
                0,
                MTLOrigin {
                    x: source_rect.x as usize,
                    y: source_rect.y as usize,
                    z: 0,
                },
                MTLSize {
                    width: source_rect.width as usize,
                    height: source_rect.height as usize,
                    depth: 1,
                },
                &slot.texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        encoder.endEncoding();

        let completion =
            self.copy_completion(index, source_rect, flush_received_at, source_read)?;
        let block = RcBlock::new(
            move |buffer: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                let status = unsafe { buffer.as_ref() }.status();
                completion(if status == MTLCommandBufferStatus::Completed {
                    Ok(())
                } else {
                    Err(format!(
                        "embedded presentation Metal copy ended with {status:?}"
                    ))
                });
            },
        );
        unsafe { command_buffer.addCompletedHandler(RcBlock::as_ptr(&block)) };
        if let Some(event) = delayed_read_event {
            let delay = self.diagnostic_gpu_read_delay;
            let frame_number = self.frame_count.saturating_add(1);
            // Spawn before commit: failure must never strand a GPU wait. The
            // signal survives clear/worker death; only actual GPU completion
            // releases the source, and the publication epoch suppresses it.
            thread::Builder::new()
                .name("embedded-gpu-read-probe".into())
                .spawn(move || {
                    thread::sleep(delay);
                    eprintln!("embedded GPU-read diagnostic signal: frame={frame_number}");
                    event.setSignaledValue(1);
                })
                .context("cannot start embedded diagnostic GPU-read signal thread")?;
            command_buffer.commit();
            eprintln!(
                "embedded GPU-read diagnostic pending: frame={frame_number}, delay_ms={}, command_status={:?}",
                delay.as_millis(),
                command_buffer.status()
            );
        } else {
            command_buffer.commit();
        }

        if cfg!(feature = "virgl-cgl") {
            // The CGL producer may reuse its IOSurface after this call. Until
            // cross-API GPU fences are available, complete Metal's source read
            // before allowing the device dispatcher to accept another write.
            command_buffer.waitUntilCompleted();
            if command_buffer.status() != MTLCommandBufferStatus::Completed {
                bail!("CGL IOSurface embedded Metal copy failed");
            }
        }

        self.frame_count = self.frame_count.saturating_add(1);
        Ok(PresentationReceipt {
            frame_number: self.frame_count,
            enqueued_after: self.epoch.elapsed(),
        })
    }

    fn copy_completion(
        &self,
        index: usize,
        source_rect: PresentationRectangle,
        flush_received_at: Instant,
        source_read: Option<SourceReadCompletion>,
    ) -> Result<impl Fn(Result<(), String>) + use<>> {
        let slot = &self.slots[index];
        let generation = slot.generation;
        let frame_number = self.frame_count.saturating_add(1);
        let client = self.client.clone();
        let session_id = self.session_id.clone();
        let configuration_id = self.configuration_id.clone();
        let slot_id = u8::try_from(index).context("presentation slot index overflowed")?;
        let width = slot.surface.width();
        let height = slot.surface.height();
        let frame = FrameDescription {
            width,
            height,
            source_x: 0,
            source_y: 0,
            source_width: source_rect.width,
            source_height: source_rect.height,
            pixel_format: PixelFormat::Bgra8Unorm,
        };
        let writing = Arc::clone(&slot.writing);
        let async_error = Arc::clone(&self.async_error);
        let failed_frames = Arc::clone(&self.failed_frames);
        let publication_epoch = Arc::clone(&self.publication_epoch);
        let submitted_epoch = publication_epoch
            .lock()
            .map_err(|_| anyhow::anyhow!("presentation epoch poisoned"))?
            .epoch;
        let available = Arc::clone(&self.slot_available[index]);
        Ok(move |status: Result<(), String>| {
            if let Some(completion) = &source_read {
                // The app owns the destination slot. Once this copy ends,
                // it can display that slot without reading guest backing.
                completion.finish(status.is_ok());
            }
            let result = if status.is_ok() {
                match publication_epoch.lock() {
                    Ok(mut order) if order.permits(submitted_epoch, frame_number) => {
                        let result = publish_frame(
                            &client,
                            &session_id,
                            &configuration_id,
                            slot_id,
                            generation,
                            &frame,
                            flush_received_at,
                        );
                        if result.is_ok() {
                            order.last_frame = frame_number;
                        }
                        result
                    }
                    Ok(_) => {
                        // A clear or newer frame superseded this copy. Home
                        // never saw it, so the slot can be reused now.
                        available.store(true, Ordering::Release);
                        Ok(())
                    }
                    Err(_) => Err("presentation epoch poisoned".to_owned()),
                }
            } else {
                status
            };
            match result {
                Ok(()) => failed_frames.store(0, Ordering::Release),
                Err(error) => {
                    // A game's GPU reset fails other processes' in-flight
                    // work, and a broker call can miss its deadline once.
                    // Drop this frame and reuse its slot; only a lasting
                    // failure ends the display (2026-11-16, M2 Air).
                    available.store(true, Ordering::Release);
                    let failures = failed_frames.fetch_add(1, Ordering::AcqRel) + 1;
                    if failures < MAX_CONSECUTIVE_FAILED_FRAMES {
                        eprintln!("embedded presentation dropped a frame: {error}");
                    } else if let Ok(mut slot) = async_error.lock() {
                        *slot = Some(format!("{error} ({failures} consecutive failed frames)"));
                    }
                }
            }
            writing.store(false, Ordering::Release);
        })
    }

    fn present_classic_virgl(
        &mut self,
        frame: MetalFrame,
        completion: Option<SourceReadCompletion>,
    ) -> Result<PresentationReceipt> {
        let Some(index) = self.select_slot()? else {
            if let Some(completion) = completion {
                completion.finish(true);
            }
            self.frame_count = self.frame_count.saturating_add(1);
            return Ok(PresentationReceipt {
                frame_number: self.frame_count,
                enqueued_after: self.epoch.elapsed(),
            });
        };
        let result = self.copy_classic_slot(index, frame, completion);
        if result.is_err() {
            self.slots[index].writing.store(false, Ordering::Release);
            self.slot_available[index].store(true, Ordering::Release);
        }
        result?;
        self.frame_count = self.frame_count.saturating_add(1);
        Ok(PresentationReceipt {
            frame_number: self.frame_count,
            enqueued_after: self.epoch.elapsed(),
        })
    }

    fn copy_classic_slot(
        &mut self,
        index: usize,
        frame: MetalFrame,
        completion: Option<SourceReadCompletion>,
    ) -> Result<()> {
        let slot = &mut self.slots[index];
        if frame.source.width > slot.surface.width() || frame.source.height > slot.surface.height()
        {
            bail!("guest VirGL scanout does not fit its negotiated presentation surface");
        }
        slot.generation = slot.generation.saturating_add(1);
        let generation = slot.generation;
        let surface_ptr = slot.surface.as_ptr();
        slot.writing.store(true, Ordering::Release);

        let deferred = if let Some(completion) = completion {
            let listener = self
                .angle_listener
                .as_ref()
                .context("ANGLE completion listener")?;
            if slot.copy_event.is_none() {
                slot.copy_event = Some(
                    self.device
                        .newSharedEvent()
                        .context("could not allocate ANGLE copy event")?,
                );
            }
            let event = slot.copy_event.as_ref().expect("event initialized").clone();
            let target = slot.texture.clone();
            let finish = self.copy_completion(
                index,
                frame.source,
                frame.flush_received_at,
                Some(completion),
            )?;
            let callback = RcBlock::new(
                move |_: NonNull<ProtocolObject<dyn MTLSharedEvent>>, _: u64| {
                    // Retain the target through the ANGLE write, including teardown.
                    let _retained_target = &target;
                    finish(Ok(()));
                },
            );
            Some((listener.clone(), event, callback))
        } else {
            None
        };

        // Creating a new context eagerly for get_or_insert would rebuild and
        // destroy an ANGLE session on every frame, even when one is cached.
        if self.angle_copy.is_none() {
            self.angle_copy = Some(
                AngleCopy::new()
                    .context("ANGLE could not create the embedded VirGL copy session")?,
            );
        }
        let angle_copy = self.angle_copy.as_mut().expect("copy session initialized");
        if !angle_copy.copy_native_texture_to_iosurface(
            frame.texture,
            frame.source_generation,
            (frame.width, frame.height),
            surface_ptr,
            (
                frame.source.x,
                frame.source.y,
                frame.source.width,
                frame.source.height,
            ),
            deferred
                .as_ref()
                .map(|(_, event, _)| (&**event, generation)),
        ) {
            bail!("ANGLE could not copy the VirGL scanout into an embedded IOSurface");
        }

        if let Some((listener, event, callback)) = deferred {
            unsafe {
                event.notifyListener_atValue_block(
                    &listener,
                    generation,
                    RcBlock::as_ptr(&callback),
                );
            };
            return Ok(());
        }

        self.publish_classic_slot(index, frame)
    }

    // The synchronous fallback has already finished the IOSurface write.
    fn publish_classic_slot(&self, index: usize, frame: MetalFrame) -> Result<()> {
        let slot = &self.slots[index];
        let description = FrameDescription {
            width: slot.surface.width(),
            height: slot.surface.height(),
            source_x: 0,
            source_y: 0,
            source_width: frame.source.width,
            source_height: frame.source.height,
            pixel_format: PixelFormat::Bgra8Unorm,
        };
        let slot_id = u8::try_from(index).context("presentation slot index overflowed")?;
        let mut order = self
            .publication_epoch
            .lock()
            .map_err(|_| anyhow::anyhow!("presentation epoch poisoned"))?;
        publish_frame(
            &self.client,
            &self.session_id,
            &self.configuration_id,
            slot_id,
            slot.generation,
            &description,
            frame.flush_received_at,
        )
        .map_err(anyhow::Error::msg)?;
        order.last_frame = self.frame_count.saturating_add(1);
        slot.writing.store(false, Ordering::Release);
        Ok(())
    }
}

impl FrameSink for EmbeddedPresentationSink {
    fn present_cpu(&mut self, frame: CpuFrame<'_>) -> Result<PresentationReceipt> {
        if !self.visible {
            self.frame_count = self.frame_count.saturating_add(1);
            return Ok(PresentationReceipt {
                frame_number: self.frame_count,
                enqueued_after: self.epoch.elapsed(),
            });
        }
        if !matches!(frame.format, 1..=4) {
            bail!(
                "embedded CPU presentation requires a BGRA8 scanout, format {} is unsupported",
                frame.format
            );
        }
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                frame.width as usize,
                frame.height as usize,
                false,
            )
        };
        let texture = self
            .device
            .newTextureWithDescriptor(&descriptor)
            .context("Metal could not allocate the embedded CPU scanout texture")?;
        let bytes = NonNull::new(frame.pixels.as_ptr().cast_mut().cast::<c_void>())
            .context("CPU frame has a null pixel pointer")?;
        unsafe {
            texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                MTLRegion {
                    origin: MTLOrigin { x: 0, y: 0, z: 0 },
                    size: MTLSize {
                        width: frame.width as usize,
                        height: frame.height as usize,
                        depth: 1,
                    },
                },
                0,
                bytes,
                frame.stride,
            );
        }
        self.enqueue_copy(&texture, frame.source, frame.flush_received_at, None)
    }

    fn present_metal(&mut self, frame: MetalFrame) -> Result<PresentationReceipt> {
        if !self.visible {
            self.frame_count = self.frame_count.saturating_add(1);
            return Ok(PresentationReceipt {
                frame_number: self.frame_count,
                enqueued_after: self.epoch.elapsed(),
            });
        }
        if frame.texture.is_null() {
            bail!("renderer returned a null Metal scanout texture");
        }
        if frame.path == MetalFramePath::ClassicVirgl && !cfg!(feature = "virgl-cgl") {
            return self.present_classic_virgl(frame, None);
        }
        let texture = unsafe { &*frame.texture.cast::<ProtocolObject<dyn MTLTexture>>() };
        self.enqueue_copy(texture, frame.source, frame.flush_received_at, None)
    }

    #[cfg(feature = "venus")]
    fn supports_classic_source_release(&self) -> bool {
        self.angle_listener.is_some()
    }

    fn present_metal_with_release(
        &mut self,
        frame: MetalFrame,
        completion: SourceReadCompletion,
    ) -> Result<PresentationReceipt> {
        if !self.visible {
            completion.finish(true);
            self.frame_count = self.frame_count.saturating_add(1);
            return Ok(PresentationReceipt {
                frame_number: self.frame_count,
                enqueued_after: self.epoch.elapsed(),
            });
        }
        if frame.texture.is_null() {
            bail!("renderer returned a null Metal scanout texture");
        }
        if frame.path == MetalFramePath::ClassicVirgl && self.angle_listener.is_some() {
            static DIRECT_METAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            static REJECTED: std::sync::Once = std::sync::Once::new();
            if *DIRECT_METAL.get_or_init(|| {
                std::env::var_os("LIMEN_DIAG_VIRGL_DIRECT_METAL").is_some_and(|value| value == "1")
            }) {
                // The classic producer fence has retired. Keep its resource
                // until the native copy reports that it finished reading.
                let texture = unsafe { &*frame.texture.cast::<ProtocolObject<dyn MTLTexture>>() };
                if texture.pixelFormat() == MTLPixelFormat::BGRA8Unorm
                    && texture.sampleCount() == 1
                    && !texture.isFramebufferOnly()
                {
                    let _profile = crate::profiling::span("present.virgl_direct_metal", 0);
                    return self.enqueue_copy(
                        texture,
                        frame.source,
                        frame.flush_received_at,
                        Some(completion),
                    );
                }
                REJECTED.call_once(|| {
                    eprintln!(
                        "VirGL direct Metal diagnostic ineligible: format={:?}, samples={}, framebuffer-only={}",
                        texture.pixelFormat(),
                        texture.sampleCount(),
                        texture.isFramebufferOnly(),
                    );
                });
            }
            return self.present_classic_virgl(frame, Some(completion));
        }
        if frame.path != MetalFramePath::Direct {
            bail!("source-release presentation requires a native Metal blob texture");
        }
        // SAFETY: The VMM retains the source handle until our callback; the
        // default command buffer also retains its encoded source texture.
        let texture = unsafe { &*frame.texture.cast::<ProtocolObject<dyn MTLTexture>>() };
        self.enqueue_copy(
            texture,
            frame.source,
            frame.flush_received_at,
            Some(completion),
        )
    }

    fn update_cursor(&mut self, frame: CursorFrame<'_>) -> Result<()> {
        if !matches!(frame.format, 1 | 2) {
            bail!(
                "virtio-gpu cursor format {} is not a supported BGRA8 layout",
                frame.format
            );
        }
        let byte_len = usize::try_from(frame.width)
            .ok()
            .and_then(|width| width.checked_mul(4))
            .and_then(|stride| stride.checked_mul(frame.height as usize))
            .context("cursor byte length overflows")?;
        if frame.pixels.len() < byte_len {
            bail!("virtio-gpu cursor pixel buffer is too short");
        }
        self.client
            .cursor_update(
                &self.session_id,
                frame.width,
                frame.height,
                frame.hot_x,
                frame.hot_y,
                frame.x,
                frame.y,
                &frame.pixels[..byte_len],
            )
            .map_err(anyhow::Error::msg)
    }

    fn move_cursor(&mut self, position: CursorPosition) -> Result<()> {
        self.client
            .cursor_move(
                &self.session_id,
                position.x,
                position.y,
                position.hot_x,
                position.hot_y,
            )
            .map_err(anyhow::Error::msg)
    }

    fn clear_cursor(&mut self) -> Result<()> {
        self.client
            .cursor_clear(&self.session_id)
            .map_err(anyhow::Error::msg)
    }

    fn clear(&mut self) -> Result<()> {
        // Serialize invalidation with completed-copy publication. Never cancel
        // the actual GPU read or release its source backing early.
        let mut epoch = self
            .publication_epoch
            .lock()
            .map_err(|_| anyhow::anyhow!("presentation epoch poisoned"))?;
        epoch.epoch = epoch
            .epoch
            .checked_add(1)
            .context("presentation epoch exhausted")?;
        self.client
            .clear_presentation(&self.session_id)
            .map_err(anyhow::Error::msg)
    }

    fn pump_events(
        &mut self,
        input: &mut VecDeque<HostInputEvent>,
    ) -> Result<HostPresentationEvent> {
        self.take_async_error()?;
        let mut resize = None;
        let mut clipboard_mode = None;
        let mut refresh_rate = None;
        for _ in 0..64 {
            let event = if let Some(event) = self.deferred_events.pop_front() {
                Some(event)
            } else {
                self.events.try_next().map_err(anyhow::Error::msg)?
            };
            let Some(event) = event else {
                break;
            };
            match event {
                VmmEvent::Input(event) => input.push_back(match event {
                    InputEvent::Key { code, value } => HostInputEvent::Key {
                        code,
                        value: i32::from(value),
                    },
                    InputEvent::PointerMotion { dx, dy } => {
                        HostInputEvent::PointerMotion { dx, dy }
                    }
                    InputEvent::PointerAbsolute { x, y } => {
                        HostInputEvent::PointerAbsolute { x, y }
                    }
                    InputEvent::PointerButton { button, pressed } => {
                        HostInputEvent::PointerButton { button, pressed }
                    }
                    InputEvent::PointerWheel { value, horizontal } => {
                        HostInputEvent::PointerWheel { value, horizontal }
                    }
                }),
                VmmEvent::FocusChanged {
                    focused,
                    pointer_captured,
                } => {
                    // Home releases what it knows is held before reporting
                    // focus loss. Releasing again here is the authoritative
                    // backstop if any of those releases were lost (VM-07).
                    if !focused {
                        input.push_back(HostInputEvent::ReleaseAll);
                    }
                    input.push_back(HostInputEvent::PointerMode {
                        captured: pointer_captured,
                    });
                }
                VmmEvent::VisibilityChanged { visible } => {
                    if !visible {
                        input.push_back(HostInputEvent::ReleaseAll);
                    }
                    self.visible = visible;
                }
                VmmEvent::SlotReleased { slot } => self.observe_slot_release(slot)?,
                VmmEvent::Resize { width, height } => resize = Some((width, height)),
                VmmEvent::RefreshRate { hz } => refresh_rate = Some(hz),
                VmmEvent::ClipboardMode { mode } => clipboard_mode = Some(mode),
                VmmEvent::CloseRequested => return Ok(HostPresentationEvent::CloseRequested),
            }
        }
        if let Some(hz) = refresh_rate {
            if let Some((width, height)) = resize {
                self.deferred_events
                    .push_back(VmmEvent::Resize { width, height });
            }
            if let Some(mode) = clipboard_mode {
                self.deferred_events
                    .push_back(VmmEvent::ClipboardMode { mode });
            }
            return Ok(HostPresentationEvent::RefreshRate { hz });
        }
        if let Some(mode) = clipboard_mode {
            if let Some((width, height)) = resize {
                self.deferred_events
                    .push_back(VmmEvent::Resize { width, height });
            }
            return Ok(HostPresentationEvent::ClipboardMode { mode });
        }
        Ok(
            resize.map_or(HostPresentationEvent::Continue, |(width, height)| {
                HostPresentationEvent::Resize { width, height }
            }),
        )
    }
}

fn wrap_surface_texture(
    device: &ProtocolObject<dyn MTLDevice>,
    surface: &PresentationSurface,
) -> Result<Retained<ProtocolObject<dyn MTLTexture>>> {
    let descriptor = unsafe {
        MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
            MTLPixelFormat::BGRA8Unorm,
            surface.width() as usize,
            surface.height() as usize,
            false,
        )
    };
    let typed_surface = unsafe { &*surface.as_ptr().cast::<IOSurfaceRef>() };
    device
        .newTextureWithDescriptor_iosurface_plane(&descriptor, typed_surface, 0)
        .context("Metal could not wrap Home's IOSurface")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_classic_copy_cannot_replace_a_newer_frame_or_restore_a_cleared_image() {
        let mut order = PublicationOrder::default();
        assert!(order.permits(0, 2));
        order.last_frame = 2;
        assert!(!order.permits(0, 1));
        assert!(!order.permits(0, 2));
        assert!(order.permits(0, 3));
        order.epoch += 1;
        assert!(!order.permits(0, 3));
        assert!(order.permits(1, 4));
    }

    #[test]
    fn busy_presentation_slots_require_copy_completion_and_host_release() {
        let available: Vec<_> = (0..3).map(|_| Arc::new(AtomicBool::new(false))).collect();
        let mut next = 0;
        assert_eq!(claim_available_slot(&mut next, &available, |_| false), None);
        assert_eq!(next, 0);
        available[0].store(true, Ordering::Release);
        assert_eq!(
            claim_available_slot(&mut next, &available, |index| index == 0),
            None
        );
        available[2].store(true, Ordering::Release);
        assert_eq!(
            claim_available_slot(&mut next, &available, |index| index == 0),
            Some(2)
        );
        assert!(!available[2].load(Ordering::Acquire));
        assert_eq!(
            claim_available_slot(&mut next, &available, |_| false),
            Some(0)
        );
        assert!(!available[0].load(Ordering::Acquire));
        assert_eq!(next, 1);
        assert_eq!(claim_available_slot(&mut next, &available, |_| false), None);
    }

    #[test]
    fn embedded_gpu_read_wait_requires_signal_and_survives_owner_drop() {
        let device = MTLCreateSystemDefaultDevice().expect("native Metal device");
        let queue = device.newCommandQueue().unwrap();
        let buffer = queue.commandBuffer().unwrap();
        assert!(
            encode_diagnostic_read_wait(&device, &buffer, Duration::ZERO, true)
                .unwrap()
                .is_none()
        );
        assert!(
            encode_diagnostic_read_wait(&device, &buffer, Duration::from_millis(750), false)
                .unwrap()
                .is_none()
        );
        let event = encode_diagnostic_read_wait(&device, &buffer, Duration::from_millis(750), true)
            .unwrap()
            .unwrap();
        let completed = Arc::new(AtomicBool::new(false));
        let callback_completed = completed.clone();
        let callback = RcBlock::new(
            move |command: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                assert_eq!(
                    unsafe { command.as_ref() }.status(),
                    MTLCommandBufferStatus::Completed
                );
                callback_completed.store(true, Ordering::Release);
            },
        );
        unsafe { buffer.addCompletedHandler(RcBlock::as_ptr(&callback)) };
        buffer.commit();
        thread::sleep(Duration::from_millis(30));
        assert!(!completed.load(Ordering::Acquire));
        assert_ne!(buffer.status(), MTLCommandBufferStatus::Completed);
        // Clear/teardown may drop the sink; the signalling capability remains
        // independent of it and the command buffer retains the dependency.
        drop(device);
        drop(queue);
        event.setSignaledValue(1);
        buffer.waitUntilCompleted();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !completed.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(completed.load(Ordering::Acquire));
    }
}
