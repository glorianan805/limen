#[cfg(all(target_os = "macos", feature = "venus"))]
use std::collections::BTreeSet;
#[cfg(all(target_os = "macos", feature = "venus"))]
use std::rc::Rc;
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::c_void,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

use super::{
    Descriptor, DescriptorChain, GuestAddressSpace, HostInputEvent, MmioAction, MmioTransport,
};

#[cfg(all(target_os = "macos", feature = "venus"))]
use super::gpu_sync::{FenceRetirement, FenceRetirementPolicy, FenceRetirementStatus};
#[cfg(all(target_os = "macos", feature = "venus"))]
#[path = "gpu_context_policy.rs"]
mod context_policy;
#[cfg(all(target_os = "macos", feature = "venus"))]
use super::mmio::SharedMemoryRegion;
#[cfg(all(target_os = "macos", feature = "venus"))]
use crate::virgl::{
    GuestIovec, MetalScanoutHandle, RendererResource3d, RendererTransfer3d, VirglRenderer,
};

#[path = "gpu_budget.rs"]
mod budget;
#[cfg(all(target_os = "macos", feature = "venus"))]
#[path = "gpu_reset.rs"]
mod reset;
#[cfg(all(target_os = "macos", feature = "venus"))]
use reset::BlobMapping;

const DEVICE_ID: u32 = 16;

#[cfg(all(target_os = "macos", feature = "venus"))]
fn emit_renderer_activity(
    context: u32,
    kind: limen_core::RendererActivityKind,
    name: String,
    ring: u8,
    fence: u64,
    command: u32,
) {
    let event = limen_core::RendererActivity {
        context,
        kind,
        name,
        ring,
        fence,
        command,
    };
    if let Ok(event) = serde_json::to_string(&event) {
        use std::io::Write as _;
        // Workers share this pipe but not Rust's stderr lock. Send the whole
        // record in one write so a pipeline event cannot split our JSON.
        // Context names are at most 64 input bytes; records fit PIPE_BUF.
        let line = format!("{}{event}\n", limen_core::RENDERER_ACTIVITY_PREFIX);
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }
}
const CONTROL_QUEUE: u16 = 0;
const CURSOR_QUEUE: u16 = 1;
const CONTROL_QUEUE_SIZE: u16 = 256;
const CURSOR_QUEUE_SIZE: u16 = 16;
const MAX_QUEUE_CHAINS_PER_SERVICE: usize = 64;
const QUEUE_SERVICE_BUDGET: Duration = Duration::from_millis(2);
#[cfg(all(target_os = "macos", feature = "venus"))]
const RENDERER_PROBE_INTERVAL: Duration = Duration::from_millis(100);
const HEADER_BYTES: usize = 24;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_RESOURCE_BYTES: usize = 256 * 1024 * 1024;
const MAX_BACKING_ENTRIES: usize = 16_384;
#[cfg(all(target_os = "macos", feature = "venus"))]
const MAX_BLOB_BYTES: u64 = 1024 * 1024 * 1024;
const DISPLAY_WIDTH: u32 = 1280;
const DISPLAY_HEIGHT: u32 = 720;
const MAX_DISPLAY_DIMENSION: u32 = 16_384;
const EVENT_DISPLAY: u32 = 1;
const BYTES_PER_PIXEL: usize = 4;
#[cfg(any(test, all(target_os = "macos", feature = "venus")))]
const BYTES_PER_PIXEL_U32: u32 = 4;

const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_RESOURCE_UNREF: u32 = 0x0102;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const CMD_RESOURCE_DETACH_BACKING: u32 = 0x0107;
const CMD_GET_CAPSET_INFO: u32 = 0x0108;
const CMD_GET_CAPSET: u32 = 0x0109;
const CMD_GET_EDID: u32 = 0x010a;
const FEATURE_EDID: u64 = 1 << 1;
#[path = "gpu_edid.rs"]
mod edid;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_RESOURCE_CREATE_BLOB: u32 = 0x010c;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_SET_SCANOUT_BLOB: u32 = 0x010d;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_CTX_CREATE: u32 = 0x0200;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_CTX_DESTROY: u32 = 0x0201;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_TRANSFER_TO_HOST_3D: u32 = 0x0205;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x0206;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_SUBMIT_3D: u32 = 0x0207;
// Presentation fences share the renderer's legacy fence namespace with the
// guest's own. Guest identifiers start from zero and count up, so Limen's
// are taken from the top of the 31-bit legacy range instead.
#[cfg(all(target_os = "macos", feature = "venus"))]
const SCANOUT_FENCE_ID_BASE: u64 = 0x4000_0000;
// Below this the renderer had already finished and the wait was free.
#[cfg(all(target_os = "macos", feature = "venus"))]
const SCANOUT_FENCE_STALL_THRESHOLD: Duration = Duration::from_micros(50);
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_RESOURCE_MAP_BLOB: u32 = 0x0208;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CMD_RESOURCE_UNMAP_BLOB: u32 = 0x0209;
const CMD_UPDATE_CURSOR: u32 = 0x0300;
const CMD_MOVE_CURSOR: u32 = 0x0301;
const CURSOR_SIZE: u32 = 64;

const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const RESP_OK_CAPSET_INFO: u32 = 0x1102;
const RESP_OK_CAPSET: u32 = 0x1103;
const RESP_OK_EDID: u32 = 0x1104;
#[cfg(all(target_os = "macos", feature = "venus"))]
const RESP_OK_MAP_INFO: u32 = 0x1106;
const RESP_ERR_UNSPEC: u32 = 0x1200;
const RESP_ERR_OUT_OF_MEMORY: u32 = 0x1201;
const RESP_ERR_INVALID_SCANOUT_ID: u32 = 0x1202;
const RESP_ERR_INVALID_RESOURCE_ID: u32 = 0x1203;
#[cfg(all(target_os = "macos", feature = "venus"))]
const RESP_ERR_INVALID_CONTEXT_ID: u32 = 0x1204;
const RESP_ERR_INVALID_PARAMETER: u32 = 0x1205;

const FLAG_FENCE: u32 = 1;
#[cfg(all(target_os = "macos", feature = "venus"))]
const FLAG_INFO_RING_INDEX: u32 = 1 << 1;
#[cfg(all(target_os = "macos", feature = "venus"))]
const SUPPORTED_HEADER_FLAGS: u32 = FLAG_FENCE | FLAG_INFO_RING_INDEX;
#[cfg(not(all(target_os = "macos", feature = "venus")))]
const SUPPORTED_HEADER_FLAGS: u32 = FLAG_FENCE;
#[cfg(all(target_os = "macos", feature = "venus"))]
const FEATURE_VIRGL: u64 = 1;
#[cfg(all(target_os = "macos", feature = "venus"))]
const FEATURE_RESOURCE_BLOB: u64 = 1 << 3;
#[cfg(all(target_os = "macos", feature = "venus"))]
const FEATURE_CONTEXT_INIT: u64 = 1 << 4;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CAPSET_VIRGL: u32 = 1;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CAPSET_VIRGL2: u32 = 2;
#[cfg(any(test, all(target_os = "macos", feature = "venus")))]
const CAPSET_VENUS: u32 = 4;
#[cfg(all(target_os = "macos", feature = "venus"))]
const CAPSET_NEPTUNE: u32 = 7;
#[cfg(all(target_os = "macos", feature = "venus"))]
const BLOB_MEMORY_GUEST: u32 = 1;
#[cfg(all(target_os = "macos", feature = "venus"))]
const BLOB_MEMORY_HOST_3D: u32 = 2;
#[cfg(all(target_os = "macos", feature = "venus"))]
const BLOB_MEMORY_HOST_3D_GUEST: u32 = 3;
#[cfg(all(target_os = "macos", feature = "venus"))]
const BLOB_FLAG_MAPPABLE: u32 = 1;
#[cfg(all(target_os = "macos", feature = "venus"))]
const BLOB_FLAGS_VALID: u32 = 0x7;
#[cfg(all(target_os = "macos", feature = "venus"))]
const HOST_VISIBLE_REGION_ID: u32 = 1;
#[cfg(all(target_os = "macos", feature = "venus"))]
// Keep the sparse host-visible aperture well above normal guest RAM and large
// enough for modern Vulkan/D3D upload heaps. This reserves guest physical
// address space only; individual renderer blobs are mapped on demand.
const HOST_VISIBLE_START: u64 = 0xE_0000_0000;
#[cfg(all(target_os = "macos", feature = "venus"))]
const HOST_VISIBLE_LENGTH: u64 = 4 * 1024 * 1024 * 1024;
const SUPPORTED_FORMATS: [u32; 8] = [1, 2, 3, 4, 67, 68, 121, 134];

#[cfg(all(target_os = "macos", feature = "venus"))]
fn graphics_trace_enabled() -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("LIMEN_GRAPHICS_TRACE").is_some())
}

/// Per-frame presentation lines cost a pipe write each, hundreds a second,
/// on the GPU command path. Log the first frames, all of them only when
/// `LIMEN_GRAPHICS_TRACE` is set.
#[cfg(all(target_os = "macos", feature = "venus"))]
fn frame_detail_logged(presented: u64) -> bool {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    presented <= 2 || *TRACE.get_or_init(|| std::env::var_os("LIMEN_GRAPHICS_TRACE").is_some())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PresentationRectangle {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

pub(crate) struct CpuFrame<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: usize,
    pub(crate) format: u32,
    pub(crate) source: PresentationRectangle,
    pub(crate) pixels: &'a [u8],
    pub(crate) flush_received_at: Instant,
    pub(crate) path: PresentationPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum PresentationPath {
    TwoDimensional,
    GuestBlob,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum MetalFramePath {
    Direct,
    ClassicVirgl,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct MetalFrame {
    pub(crate) texture: *mut c_void,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) source: PresentationRectangle,
    pub(crate) flush_received_at: Instant,
    pub(crate) path: MetalFramePath,
    /// Identifies the retained scanout handle behind `texture`. Handles are
    /// released and reallocated as the guest reconfigures its scanout, so a
    /// recycled address alone cannot tell a presentation cache that the
    /// underlying texture is still the same one.
    pub(crate) source_generation: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PresentationReceipt {
    pub(crate) frame_number: u64,
    pub(crate) enqueued_after: Duration,
}

/// Completion of the GPU read from guest-owned scanout backing. This is
/// deliberately independent of renderer fences and drawable presentation.
#[derive(Clone)]
pub(crate) struct SourceReadCompletion {
    state: Arc<AtomicU8>,
    wakeup: SourceReadWakeup,
    before_finish: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

#[derive(Clone, Default)]
struct SourceReadWakeup(Arc<Mutex<Option<CompletionCallback>>>);

type CompletionCallback = Box<dyn Fn() + Send + Sync>;

impl SourceReadWakeup {
    fn wake(&self) {
        if let Some(wakeup) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            wakeup();
        }
    }
}

impl SourceReadCompletion {
    #[cfg(target_os = "macos")]
    pub(crate) fn with_wakeup(callback: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            state: Arc::new(AtomicU8::new(0)),
            wakeup: SourceReadWakeup(Arc::new(Mutex::new(Some(Box::new(callback))))),
            before_finish: None,
        }
    }
    #[cfg(all(target_os = "macos", feature = "venus"))]
    pub(crate) fn with_before_finish(
        release: impl Fn() -> bool + Send + Sync + 'static,
        wakeup: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        let mut completion = Self::with_wakeup(wakeup);
        completion.before_finish = Some(Arc::new(release));
        completion
    }
    #[cfg(any(test, all(target_os = "macos", feature = "venus")))]
    fn new(wakeup: SourceReadWakeup) -> Self {
        Self {
            state: Arc::new(AtomicU8::new(0)),
            wakeup,
            before_finish: None,
        }
    }

    pub(crate) fn finish(&self, success: bool) {
        if self
            .state
            .compare_exchange(
                0,
                3, // Claimed by one callback, but not released/published yet.
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            let released = self.before_finish.as_ref().is_none_or(|release| release());
            self.state
                .store(if success && released { 1 } else { 2 }, Ordering::Release);
            self.wakeup.wake();
        }
    }

    #[cfg(any(test, target_os = "macos"))]
    pub(crate) fn result(&self) -> Option<bool> {
        match self.state.load(Ordering::Acquire) {
            0 | 3 => None,
            1 => Some(true),
            _ => Some(false),
        }
    }
}

pub(crate) struct CursorFrame<'a> {
    pub(crate) pixels: &'a [u8],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: u32,
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) hot_x: u32,
    pub(crate) hot_y: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CursorPosition {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) hot_x: u32,
    pub(crate) hot_y: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostPresentationEvent {
    Continue,
    Resize { width: u32, height: u32 },
    RefreshRate { hz: u16 },
    ClipboardMode { mode: u8 },
    CloseRequested,
}

pub(crate) trait FrameSink {
    fn update_guest_display(&mut self, _report: &limen_core::GuestDisplayReport) {}
    fn present_cpu(&mut self, frame: CpuFrame<'_>) -> Result<PresentationReceipt>;
    #[allow(dead_code)]
    fn present_metal(&mut self, frame: MetalFrame) -> Result<PresentationReceipt>;
    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn supports_classic_source_release(&self) -> bool {
        false
    }
    /// A successful enqueue must eventually finish `completion`, including
    /// GPU errors. The encoder must retain its source texture/backing through
    /// that completion even if the device is reset in the meantime.
    /// An error must mean no source read was submitted. Callers may release
    /// protection on that error; asynchronous GPU failures use the callback.
    #[allow(dead_code)]
    fn present_metal_with_release(
        &mut self,
        _frame: MetalFrame,
        _completion: SourceReadCompletion,
    ) -> Result<PresentationReceipt> {
        bail!("presentation sink has no scanout source-release contract")
    }
    fn update_cursor(&mut self, frame: CursorFrame<'_>) -> Result<()>;
    fn move_cursor(&mut self, position: CursorPosition) -> Result<()>;
    fn clear_cursor(&mut self) -> Result<()>;
    fn clear(&mut self) -> Result<()>;
    fn pump_events(
        &mut self,
        input: &mut VecDeque<HostInputEvent>,
    ) -> Result<HostPresentationEvent>;
}

pub(crate) struct NullFrameSink {
    epoch: Instant,
    frame_count: u64,
}

impl NullFrameSink {
    pub(crate) fn boxed() -> Box<dyn FrameSink> {
        Box::new(Self {
            epoch: Instant::now(),
            frame_count: 0,
        })
    }

    fn receipt(&mut self) -> PresentationReceipt {
        self.frame_count = self.frame_count.saturating_add(1);
        PresentationReceipt {
            frame_number: self.frame_count,
            enqueued_after: self.epoch.elapsed(),
        }
    }
}

impl FrameSink for NullFrameSink {
    fn present_cpu(&mut self, _frame: CpuFrame<'_>) -> Result<PresentationReceipt> {
        Ok(self.receipt())
    }

    fn present_metal(&mut self, _frame: MetalFrame) -> Result<PresentationReceipt> {
        Ok(self.receipt())
    }

    fn present_metal_with_release(
        &mut self,
        frame: MetalFrame,
        completion: SourceReadCompletion,
    ) -> Result<PresentationReceipt> {
        let receipt = self.present_metal(frame)?;
        completion.finish(true);
        Ok(receipt)
    }

    fn update_cursor(&mut self, _frame: CursorFrame<'_>) -> Result<()> {
        Ok(())
    }

    fn move_cursor(&mut self, _position: CursorPosition) -> Result<()> {
        Ok(())
    }

    fn clear_cursor(&mut self) -> Result<()> {
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        Ok(())
    }

    fn pump_events(
        &mut self,
        _input: &mut VecDeque<HostInputEvent>,
    ) -> Result<HostPresentationEvent> {
        Ok(HostPresentationEvent::Continue)
    }
}

#[derive(Debug, Clone, Copy)]
struct ControlHeader {
    flags: u32,
    fence_id: u64,
    context_id: u32,
    ring_index: u8,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
fn fence_timeline(header: ControlHeader) -> Option<(u32, u8)> {
    (header.flags & FLAG_FENCE != 0).then(|| header_timeline(header))
}

#[cfg(all(target_os = "macos", feature = "venus"))]
fn header_timeline(header: ControlHeader) -> (u32, u8) {
    if header.flags & FLAG_INFO_RING_INDEX != 0 {
        (header.context_id, header.ring_index)
    } else {
        // Without INFO_RING_IDX, virglrenderer uses the legacy global fence
        // namespace. A different ctx_id does not create a new timeline.
        (0, 0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rectangle {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, Copy)]
struct MemoryEntry {
    address: u64,
    length: u32,
}

#[derive(Debug)]
struct Resource {
    format: u32,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    backing: Vec<MemoryEntry>,
    _budget: budget::Reservation,
    backing_budget: Option<budget::Reservation>,
}

impl Resource {
    fn rectangle_is_valid(&self, rectangle: Rectangle) -> bool {
        rectangle.width != 0
            && rectangle.height != 0
            && rectangle
                .x
                .checked_add(rectangle.width)
                .is_some_and(|right| right <= self.width)
            && rectangle
                .y
                .checked_add(rectangle.height)
                .is_some_and(|bottom| bottom <= self.height)
    }

    fn byte_len(&self) -> usize {
        self.pixels.len()
    }
}

#[derive(Debug, Clone, Copy)]
struct Scanout {
    resource_id: u32,
    rectangle: Rectangle,
}

#[derive(Debug, Clone, Copy, Default)]
struct CursorState {
    resource_id: u32,
    position: Option<CursorPosition>,
}

/// Minimum correct virtio-gpu 2D device used to validate Linux transport and
/// resource lifetime before accelerated capsets are enabled.
pub(crate) struct GpuDevice {
    transport: MmioTransport,
    resources: BTreeMap<u32, Resource>,
    budget: budget::Budget,
    scanout: Option<Scanout>,
    cursor: CursorState,
    events_read: u32,
    flush_count: u64,
    last_traced_flush: Option<Instant>,
    last_frame_checksum: Option<u64>,
    /// Last successful delivery to the host presentation sink. This is host
    /// observation, not a guest fence or an assumption that a flush was seen.
    last_presentation_at: Option<Instant>,
    /// When the renderer's worker and context sockets were last probed.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    last_renderer_probe: Option<Instant>,
    /// Initial mode advertised to Linux by `GET_DISPLAY_INFO`. This is a guest
    /// display contract, distinct from the `AppKit` point scale in the frame sink.
    display_width: u32,
    pending_host_resize: Option<(u32, u32)>,
    display_height: u32,
    display_refresh_hz: u16,
    frame_sink: Box<dyn FrameSink>,
    graphics_failed: bool,
    queue_service_pending: [bool; 2],
    profile_queue_notified: [Option<Instant>; 2],
    #[cfg(all(target_os = "macos", feature = "venus"))]
    pending_renderer_completions: VecDeque<PendingRendererCompletion>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    pending_presenter_completions: BTreeMap<u32, Vec<PendingPresenterCompletion>>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    cancelled_source_reads: Vec<SourceRead>,
    /// Last "slow scanout read" warning, to rate-limit it.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    slow_read_warned: Option<Instant>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    source_read_wakeup: SourceReadWakeup,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    blob_scanout_generation: u64,
    /// Popped commands waiting on resource/context/timeline dependencies.
    /// Independent commands may pass; conflicting successors may not.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    blocked_control_chains: VecDeque<BlockedControlChain>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    last_control_stall_trace: Option<Instant>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    context_resources: BTreeMap<u32, BTreeSet<u32>>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    blob_scanout: Option<BlobScanout>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    classic_scanout_generation: u64,
    /// The classic 3D context that last submitted rendering commands. Its GPU
    /// work has to complete before the scanout texture may be sampled.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    classic_render_context: Option<u32>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    scanout_fence_id: u64,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    scanout_fence_stalls: u64,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    scanout_fence_stall_us: u128,
    graphics: Option<GraphicsState>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
#[path = "gpu_scanout_check.rs"]
pub(crate) mod scanout_check;

struct GraphicsState {
    #[cfg(all(target_os = "macos", feature = "venus"))]
    image_api: Option<crate::gfxstream_image::acquisition::Api>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    gfxstream_contexts: BTreeSet<u32>,
    capsets: Vec<GraphicsCapset>,
    /// Opt-in command-lifecycle trace used to diagnose guest/renderer protocol
    /// mismatches without making ordinary launches noisy.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    trace_classic_resources: bool,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    renderer: VirglRenderer,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    contexts: BTreeMap<u32, budget::Reservation>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    classic_contexts: BTreeSet<u32>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    context_policy: context_policy::ContextPolicy,
    /// Contexts whose renderer worker exited. The guest still owns their IDs
    /// until it destroys them; commands for them fail instead of the session.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    lost_contexts: BTreeSet<u32>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    resources: BTreeMap<u32, BlobResource>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    classic_resources: BTreeMap<u32, ClassicResource>,
    /// Budget charges for host mappings a reset could not release. The
    /// renderer reset frees the resource without unmapping, so the bytes stay
    /// charged for the rest of the VMM process instead of disappearing.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    leaked_mappings: Vec<budget::Reservation>,
}

struct GraphicsCapset {
    id: u32,
    name: &'static str,
    version: u32,
    capset: Vec<u8>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct BlobResource {
    producer: u32,
    size: u64,
    flags: u32,
    blob_memory: u32,
    backing: Vec<MemoryEntry>,
    mapping: Option<BlobMapping>,
    renderer_mapped: bool,
    allocation: budget::Reservation,
    _backing_budget: budget::Reservation,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
impl BlobResource {
    fn unmap(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        unmap_renderer: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        reset::release_mapping(
            &mut self.mapping,
            &mut self.renderer_mapped,
            |mapping| memory.unmap_external(mapping.guest_address, mapping.length),
            unmap_renderer,
        )
    }
}

#[cfg(all(target_os = "macos", feature = "venus"))]
impl reset::MappedResource for BlobResource {
    fn mapping_owners(&mut self) -> (&mut Option<BlobMapping>, &mut bool) {
        (&mut self.mapping, &mut self.renderer_mapped)
    }
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct ClassicResource {
    width: u32,
    height: u32,
    scanout_handle: Option<Rc<MetalScanoutHandle>>,
    scanout_generation: u64,
    backing: Vec<MemoryEntry>,
    _budget: budget::Reservation,
    backing_budget: Option<budget::Reservation>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
impl ClassicResource {
    fn rectangle_is_valid(&self, rectangle: Rectangle) -> bool {
        rectangle.width != 0
            && rectangle.height != 0
            && rectangle
                .x
                .checked_add(rectangle.width)
                .is_some_and(|right| right <= self.width)
            && rectangle
                .y
                .checked_add(rectangle.height)
                .is_some_and(|bottom| bottom <= self.height)
    }
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct BlobScanout {
    resource_id: u32,
    rectangle: Rectangle,
    width: u32,
    height: u32,
    format: u32,
    stride: u32,
    offset: u32,
    byte_len: usize,
    source: BlobScanoutSource,
    generation: u64,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
enum BlobScanoutSource {
    Guest,
    Gfxstream,
    Metal(Rc<MetalScanoutHandle>),
}

enum ChainCompletion {
    Immediate(u32),
    #[cfg(all(target_os = "macos", feature = "venus"))]
    PendingRenderer(Box<PendingRendererCompletion>),
    #[cfg(all(target_os = "macos", feature = "venus"))]
    PendingPresenter(Box<PendingPresenterCompletion>),
    #[cfg(all(target_os = "macos", feature = "venus"))]
    Blocked,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct PendingClassicPresentation {
    resource_id: u32,
    producer: u32,
    handle: Rc<MetalScanoutHandle>,
    frame: MetalFrame,
    fence_started_at: Instant,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
enum PendingPresentation {
    Classic(PendingClassicPresentation),
    Gfxstream {
        token: limen_renderer_protocol::image::ImageGeneration,
        source: PresentationRectangle,
        layout: (u32, u32, u32, u32),
        generation: u64,
        started: Instant,
    },
}

#[cfg(all(target_os = "macos", feature = "venus"))]
enum DeferredRendererWork {
    Renderer {
        retirement: FenceRetirement,
        presentation: Option<PendingPresentation>,
    },
    Presenter(SourceRead),
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct SourceRead {
    producer: u32,
    completion: SourceReadCompletion,
    resource_id: u32,
    generation: u64,
    started: Instant,
    mapping: Option<BlobMapping>,
    // Production reads always retain a handle. Unit controls can exercise the
    // queue contract without allocating a native renderer resource.
    _handle: Option<Rc<MetalScanoutHandle>>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct PendingPresenterCompletion {
    header: ControlHeader,
    read: SourceRead,
    continues_renderer_timeline: bool,
    head: u16,
    writable: Vec<Descriptor>,
    response: Vec<u8>,
    error_response: Vec<u8>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct BlockedControlChain {
    chain: DescriptorChain,
    request: Vec<u8>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
#[derive(Default, Clone, Copy)]
struct CommandDependencies {
    resource: Option<u32>,
    all_resources_of: Option<u32>,
    context: Option<u32>,
    presentation_producer: Option<u32>,
    timeline: Option<(u32, u8)>,
    read_only: bool,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
enum ResourceDependencies<'a> {
    Explicit(Option<u32>),
    Context(&'a BTreeSet<u32>),
}

#[cfg(all(target_os = "macos", feature = "venus"))]
impl ResourceDependencies<'_> {
    fn contains(&self, resource: u32) -> bool {
        match self {
            Self::Explicit(explicit) => *explicit == Some(resource),
            Self::Context(resources) => resources.contains(&resource),
        }
    }

    fn is_disjoint(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Context(left), Self::Context(right)) => left.is_disjoint(right),
            (Self::Explicit(resource), set) | (set, Self::Explicit(resource)) => {
                resource.is_none_or(|id| !set.contains(id))
            }
        }
    }

    fn trace_sample(&self) -> (Vec<u32>, usize) {
        match self {
            Self::Explicit(resource) => (
                resource.iter().copied().collect(),
                usize::from(resource.is_some()),
            ),
            Self::Context(resources) => {
                (resources.iter().take(8).copied().collect(), resources.len())
            }
        }
    }
}

#[cfg(all(target_os = "macos", feature = "venus"))]
impl CommandDependencies {
    fn contexts(&self) -> impl Iterator<Item = u32> {
        [self.context, self.presentation_producer]
            .into_iter()
            .flatten()
    }

    fn references_context(&self, context: u32) -> bool {
        self.context == Some(context) || self.presentation_producer == Some(context)
    }

    fn resources_in<'a>(
        &self,
        contexts: &'a BTreeMap<u32, BTreeSet<u32>>,
    ) -> ResourceDependencies<'a> {
        self.all_resources_of
            .and_then(|id| contexts.get(&id))
            .map_or(
                ResourceDependencies::Explicit(self.resource),
                ResourceDependencies::Context,
            )
    }

    fn conflicts(&self, other: &Self, contexts: &BTreeMap<u32, BTreeSet<u32>>) -> bool {
        (self.timeline.is_some() && self.timeline == other.timeline)
            || self.contexts().any(|id| other.references_context(id))
            || ((!self.read_only || !other.read_only)
                && !self
                    .resources_in(contexts)
                    .is_disjoint(&other.resources_in(contexts)))
    }
}

#[cfg(not(all(target_os = "macos", feature = "venus")))]
enum DeferredRendererWork {}

struct CommandExecution {
    response: Vec<u8>,
    #[cfg(all(target_os = "macos", feature = "venus"))]
    deferred_renderer_work: Option<DeferredRendererWork>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
struct PendingRendererCompletion {
    fence_ready: bool,
    context_lost: bool,
    dependencies: CommandDependencies,
    profile_started: Option<Instant>,
    command: u32,
    header: ControlHeader,
    head: u16,
    writable: Vec<Descriptor>,
    response: Vec<u8>,
    error_response: Vec<u8>,
    retirement: FenceRetirement,
    presentation: Option<PendingPresentation>,
}

#[cfg(all(target_os = "macos", feature = "venus"))]
impl PendingRendererCompletion {
    fn can_pipeline_submit(&self, is_submit: bool) -> bool {
        // Dispatch order already orders ordinary renderer submissions; waiting
        // for each one's GPU fence serializes the queue. Test each predecessor
        // separately: an unrelated pending transfer/presentation must not turn
        // this pair into a GPU-completion dependency. Source reads and actual
        // transfer/presentation conflicts are still checked by the caller.
        is_submit && self.command == CMD_SUBMIT_3D && self.presentation.is_none()
    }

    fn timeline(&self) -> (u32, u8) {
        header_timeline(self.header)
    }

    fn belongs_to_context(&self, context_id: u32) -> bool {
        self.header.context_id == context_id
            || matches!(&self.presentation,
                Some(PendingPresentation::Gfxstream { token, .. })
                    if token.producer == context_id)
            || matches!(&self.presentation,
                Some(PendingPresentation::Classic(frame)) if frame.producer == context_id)
    }
}

impl GpuDevice {
    pub(crate) fn new() -> Self {
        Self::new_with_frame_sink(NullFrameSink::boxed())
    }

    pub(crate) fn new_with_frame_sink(frame_sink: Box<dyn FrameSink>) -> Self {
        Self {
            transport: MmioTransport::new(
                DEVICE_ID,
                FEATURE_EDID,
                &[CONTROL_QUEUE_SIZE, CURSOR_QUEUE_SIZE],
            ),
            resources: BTreeMap::new(),
            budget: budget::Budget::new(budget::Limits::default()),
            scanout: None,
            cursor: CursorState::default(),
            events_read: 0,
            flush_count: 0,
            last_traced_flush: None,
            last_frame_checksum: None,
            last_presentation_at: None,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            last_renderer_probe: None,
            display_width: DISPLAY_WIDTH,
            pending_host_resize: None,
            display_height: DISPLAY_HEIGHT,
            display_refresh_hz: 60,
            frame_sink,
            graphics_failed: false,
            queue_service_pending: [false; 2],
            profile_queue_notified: [None; 2],
            #[cfg(all(target_os = "macos", feature = "venus"))]
            pending_renderer_completions: VecDeque::new(),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            pending_presenter_completions: BTreeMap::new(),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            cancelled_source_reads: Vec::new(),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            slow_read_warned: None,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            source_read_wakeup: SourceReadWakeup::default(),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            blob_scanout_generation: 0,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            blocked_control_chains: VecDeque::new(),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            last_control_stall_trace: None,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            context_resources: BTreeMap::new(),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            blob_scanout: None,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            classic_scanout_generation: 0,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            classic_render_context: None,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            scanout_fence_id: SCANOUT_FENCE_ID_BASE,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            scanout_fence_stalls: 0,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            scanout_fence_stall_us: 0,
            graphics: None,
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    pub(crate) fn new_graphics() -> Result<Self> {
        Self::new_graphics_with_frame_sink(NullFrameSink::boxed())
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    pub(crate) fn new_graphics_with_frame_sink(frame_sink: Box<dyn FrameSink>) -> Result<Self> {
        let renderer = VirglRenderer::initialize()?;
        let mut requested_capsets = vec![
            (CAPSET_VIRGL, "VirGL"),
            (CAPSET_VIRGL2, "VirGL2"),
            (CAPSET_VENUS, "Venus"),
            (CAPSET_NEPTUNE, "Neptune"),
        ];
        // Developer bring-up only: the experimental renderer must return the
        // capset generated by its isolated probe. Never substitute Venus.
        if std::env::var_os("LIMEN_GFXSTREAM_CAPSET_FILE").is_some() {
            requested_capsets.push((3, "gfxstream"));
        }
        let mut capsets = Vec::with_capacity(requested_capsets.len());
        for (id, name) in requested_capsets {
            let (version, capset) = VirglRenderer::capset(id, name)?;
            eprintln!(
                "virtio-gpu {name} enabled: capset version {version}, {} bytes",
                capset.len()
            );
            capsets.push(GraphicsCapset {
                id,
                name,
                version,
                capset,
            });
        }
        let mut device = Self::new_with_frame_sink(frame_sink);
        device.transport = MmioTransport::new(
            DEVICE_ID,
            FEATURE_EDID | FEATURE_VIRGL | FEATURE_RESOURCE_BLOB | FEATURE_CONTEXT_INIT,
            &[CONTROL_QUEUE_SIZE, CURSOR_QUEUE_SIZE],
        )
        .with_shared_memory_region(SharedMemoryRegion {
            id: HOST_VISIBLE_REGION_ID,
            base: HOST_VISIBLE_START,
            length: HOST_VISIBLE_LENGTH,
        });
        device.graphics = Some(GraphicsState {
            image_api: if std::env::var_os("LIMEN_GFXSTREAM_SCANOUT").as_deref()
                == Some(std::ffi::OsStr::new("1"))
            {
                Some(crate::gfxstream_image::acquisition::Api::load()?)
            } else {
                None
            },
            gfxstream_contexts: BTreeSet::new(),
            capsets,
            trace_classic_resources: std::env::var_os("LIMEN_VIRGL_TRACE").is_some(),
            renderer,
            contexts: BTreeMap::new(),
            classic_contexts: BTreeSet::new(),
            context_policy: context_policy::ContextPolicy::new(
                &std::env::var("LIMEN_DESKTOP_CONTEXT_NAMES").unwrap_or_default(),
            ),
            lost_contexts: BTreeSet::new(),
            resources: BTreeMap::new(),
            classic_resources: BTreeMap::new(),
            leaked_mappings: Vec::new(),
        });
        Ok(device)
    }

    pub(crate) fn pump_host_events(
        &mut self,
        input: &mut VecDeque<HostInputEvent>,
    ) -> Result<HostPresentationEvent> {
        match self.frame_sink.pump_events(input)? {
            HostPresentationEvent::Resize { width, height } => {
                // Wait for the next compositor observation, even if the last
                // one said desktop. Fullscreen may have started since then.
                self.pending_host_resize = Some((width, height));
                Ok(HostPresentationEvent::Continue)
            }
            HostPresentationEvent::RefreshRate { hz } => {
                self.set_runtime_refresh_rate(hz)?;
                Ok(HostPresentationEvent::Continue)
            }
            event => Ok(event),
        }
    }

    /// Set the initial mode reported before guest boot. Runtime mode changes
    /// need a separate virtio display-event and Xorg reconfiguration contract.
    pub(crate) fn set_initial_display_mode(&mut self, width: u32, height: u32) {
        self.display_width = width;
        self.display_height = height;
    }

    pub(crate) fn set_display_refresh_hz(&mut self, hz: u16) {
        self.display_refresh_hz = hz;
        eprintln!(
            "LIMEN_DISPLAY_REQUEST:guest={}x{}@{hz},presenter_target_hz={hz}",
            self.display_width, self.display_height
        );
    }

    pub(crate) fn update_guest_display(&mut self, report: &limen_core::GuestDisplayReport) {
        self.frame_sink.update_guest_display(report);
    }

    pub(crate) fn update_display_ownership(&mut self, owned: Option<bool>) -> Result<()> {
        if owned == Some(false)
            && let Some((width, height)) = self.pending_host_resize.take()
        {
            self.set_runtime_display_mode(width, height)?;
        }
        Ok(())
    }

    fn set_runtime_refresh_rate(&mut self, hz: u16) -> Result<()> {
        if !matches!(hz, 30 | 60 | 120) {
            bail!("invalid runtime guest refresh rate {hz}");
        }
        if self.display_refresh_hz != hz {
            self.set_display_refresh_hz(hz);
            // A rate-only change must re-request EDID too. Geometry is unchanged.
            self.events_read |= EVENT_DISPLAY;
            self.transport.raise_config_change_interrupt();
        }
        Ok(())
    }

    fn set_runtime_display_mode(&mut self, width: u32, height: u32) -> Result<()> {
        if width == 0
            || height == 0
            || width > MAX_DISPLAY_DIMENSION
            || height > MAX_DISPLAY_DIMENSION
        {
            bail!("invalid runtime guest display mode {width}x{height}");
        }
        if (self.display_width, self.display_height) == (width, height) {
            return Ok(());
        }
        self.display_width = width;
        self.display_height = height;
        self.events_read |= EVENT_DISPLAY;
        self.transport.raise_config_change_interrupt();
        eprintln!("virtio-gpu display mode changed to {width}x{height}");
        Ok(())
    }

    #[allow(clippy::unnecessary_wraps, clippy::unused_self, unused_variables)]
    pub(crate) fn check_graphics_health(&mut self) -> Result<()> {
        #[cfg(all(target_os = "macos", feature = "venus"))]
        {
            // A game saturating or resetting the GPU, or a Mac waking, can hold
            // one blit for seconds; that is not a broken display. Warn at 2 s
            // and fail only at 20 s (2026-11-16 audit: 2 s ended sessions).
            const SLOW_READ: Duration = Duration::from_secs(2);
            const FAILED_READ: Duration = Duration::from_secs(20);
            let mut slowest: Option<(u32, u64, Duration)> = None;
            for read in self
                .pending_presenter_completions
                .values()
                .flatten()
                .map(|p| &p.read)
                .chain(self.cancelled_source_reads.iter())
            {
                let elapsed = read.started.elapsed();
                if read.completion.result().is_none() && elapsed > SLOW_READ {
                    if elapsed > FAILED_READ {
                        // Use the existing controlled graphics-failure shutdown
                        // path. Timing out does not mean the GPU released the
                        // source backing.
                        bail!(
                            "Metal scanout source read timed out: resource={}, generation={}",
                            read.resource_id,
                            read.generation
                        );
                    }
                    if slowest.is_none_or(|(_, _, longest)| elapsed > longest) {
                        slowest = Some((read.resource_id, read.generation, elapsed));
                    }
                }
            }
            if let Some((resource, generation, elapsed)) = slowest
                && self
                    .slow_read_warned
                    .is_none_or(|warned| warned.elapsed() > SLOW_READ)
            {
                eprintln!(
                    "Metal scanout source read is slow: resource={resource}, generation={generation}, {} ms",
                    elapsed.as_millis()
                );
                self.slow_read_warned = Some(Instant::now());
            }
        }
        // The coordinator calls this after every vCPU event. Probing costs one
        // poll(2) per live context, so with a Chromium launcher's dozens of
        // contexts it saturated the coordinator and stalled every vCPU
        // (GTA IV's Social Club, 2026-10-14). A worker loss only has to be
        // noticed before its context's fences time out, so probe at most
        // every RENDERER_PROBE_INTERVAL.
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self.graphics.is_some() {
            let now = Instant::now();
            if self
                .last_renderer_probe
                .is_some_and(|last| now.saturating_duration_since(last) < RENDERER_PROBE_INTERVAL)
            {
                return Ok(());
            }
            self.last_renderer_probe = Some(now);
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if let Some(graphics) = self.graphics.as_ref() {
            graphics.renderer.check_worker_health()?;
            let lost: Vec<u32> = graphics
                .contexts
                .keys()
                .filter(|id| !graphics.lost_contexts.contains(id))
                .copied()
                .filter(|context_id| graphics.renderer.check_context_health(*context_id).is_err())
                .collect();
            for context_id in lost {
                self.contain_lost_context(context_id)?;
            }
        }
        Ok(())
    }

    /// A worker exit loses one guest context, including a compositor context.
    /// Pending fences and future submits fail for that context. A renderer
    /// command-stream failure also sets the shared ring's fatal bit; an
    /// externally killed worker is detected through its disconnected socket.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn contain_lost_context(&mut self, context_id: u32) -> Result<()> {
        let graphics = self.graphics.as_mut().context("graphics state")?;
        graphics.lost_contexts.insert(context_id);
        // Join the dead worker's local callback thread and release its native
        // context now. Keep guest resource IDs/backing until normal unref:
        // another context or a pending scanout copy may still be reading them.
        graphics.renderer.destroy_context(context_id);
        self.fail_context_responses(context_id);
        let failure = limen_core::GraphicsContextFailure {
            context: context_id,
            message: format!("renderer worker disconnected for context {context_id}"),
        };
        eprintln!(
            "{}{}",
            limen_core::GRAPHICS_CONTEXT_FAILURE_PREFIX,
            serde_json::to_string(&failure)?
        );
        eprintln!(
            "virtio-gpu renderer worker for context {context_id} exited; failing only that context"
        );
        Ok(())
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn fail_context_responses(&mut self, context_id: u32) {
        let mut cancelled = 0;
        for pending in &mut self.pending_renderer_completions {
            if pending.belongs_to_context(context_id) && !pending.context_lost {
                pending.context_lost = true;
                cancelled += 1;
            }
        }
        crate::virgl::trace_context_fence("context_cancel", context_id, 0, 0, cancelled);
    }

    /// Returns elapsed host time since a frame reached the presentation sink.
    /// `None` deliberately means that this VM has not presented yet, so a
    /// stall watchdog cannot mistake a long first load for a frozen scene.
    pub(crate) fn presentation_idle_for(&self, now: Instant) -> Option<Duration> {
        self.last_presentation_at
            .map(|last| now.saturating_duration_since(last))
    }

    fn note_presentation(&mut self) {
        self.last_presentation_at = Some(Instant::now());
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        let config = self.config_bytes();
        read_config(&config, offset - 0x100, size)
    }

    pub(crate) fn write(
        &mut self,
        offset: u64,
        size: usize,
        value: u64,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if offset >= 0x100 {
            return self.write_config(offset - 0x100, size, value);
        }
        let value: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-gpu MMIO control write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None => {}
            MmioAction::Reset => self.reset(memory)?,
            MmioAction::Notify(queue) => {
                self.mark_queue_for_service(queue)?;
                self.service_queue(queue, memory)?;
            }
        }
        Ok(())
    }

    fn mark_queue_for_service(&mut self, queue_index: u16) -> Result<()> {
        if !matches!(queue_index, CONTROL_QUEUE | CURSOR_QUEUE) {
            bail!("virtio-gpu queue {queue_index} does not exist");
        }
        if crate::profiling::enabled()
            && self.profile_queue_notified[usize::from(queue_index)].is_none()
        {
            self.profile_queue_notified[usize::from(queue_index)] = Some(Instant::now());
        }
        self.queue_service_pending[usize::from(queue_index)] = true;
        Ok(())
    }

    pub(crate) fn has_pending_work(&self) -> bool {
        self.queue_service_pending.iter().any(|pending| *pending) || {
            #[cfg(all(target_os = "macos", feature = "venus"))]
            {
                !self.pending_renderer_completions.is_empty()
                    || !self.pending_presenter_completions.is_empty()
                    || !self.cancelled_source_reads.is_empty()
            }
            #[cfg(not(all(target_os = "macos", feature = "venus")))]
            {
                false
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    pub(crate) fn set_renderer_wakeup(&self, wakeup: Option<Box<dyn Fn() + Send + Sync>>) {
        let enabled = wakeup.is_some();
        *self
            .source_read_wakeup
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = wakeup;
        if let Some(graphics) = &self.graphics {
            let signal = self.source_read_wakeup.clone();
            graphics.renderer.set_completion_wakeup(
                enabled.then(|| Box::new(move || signal.wake()) as Box<dyn Fn() + Send + Sync>),
            );
        }
    }

    pub(crate) fn service_pending_work(
        &mut self,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        #[cfg(all(target_os = "macos", feature = "venus"))]
        self.service_renderer_completions(memory)?;
        #[cfg(all(target_os = "macos", feature = "venus"))]
        self.service_presenter_completion(memory)?;

        if self.queue_service_pending[usize::from(CONTROL_QUEUE)] {
            self.service_queue(CONTROL_QUEUE, memory)?;
        }
        if self.queue_service_pending[usize::from(CURSOR_QUEUE)] {
            self.service_queue(CURSOR_QUEUE, memory)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn interrupt_asserted(&self) -> bool {
        self.transport.interrupt_asserted()
    }

    pub(crate) fn interrupt_line(&self) -> std::sync::Arc<super::InterruptLine> {
        std::sync::Arc::clone(self.transport.interrupt_line())
    }

    fn config_bytes(&self) -> [u8; 20] {
        let mut config = [0_u8; 20];
        config[0..4].copy_from_slice(&self.events_read.to_le_bytes());
        config[8..12].copy_from_slice(&1_u32.to_le_bytes());
        let capset_count = self.graphics.as_ref().map_or(0, |graphics| {
            u32::try_from(graphics.capsets.len()).unwrap_or(u32::MAX)
        });
        config[12..16].copy_from_slice(&capset_count.to_le_bytes());
        if self.graphics.is_some() {
            config[16..20].copy_from_slice(&(16 * 1024_u32).to_le_bytes());
        }
        config
    }

    fn write_config(&mut self, offset: u64, size: usize, value: u64) -> Result<()> {
        if offset != 4 || size != 4 {
            bail!("virtio-gpu configuration only permits 32-bit events_clear writes");
        }
        let clear: u32 = value
            .try_into()
            .map_err(|_| anyhow::anyhow!("virtio-gpu events_clear does not fit u32"))?;
        self.events_read &= !clear;
        Ok(())
    }

    #[allow(clippy::unnecessary_wraps, unused_variables)]
    fn reset(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        #[cfg(all(target_os = "macos", feature = "venus"))]
        self.cancel_presenter_response();
        self.resources.clear();
        self.scanout = None;
        #[cfg(all(target_os = "macos", feature = "venus"))]
        {
            self.blob_scanout = None;
        }
        self.frame_sink.clear()?;
        self.frame_sink.clear_cursor()?;
        self.cursor = CursorState::default();
        self.events_read = 0;
        self.last_frame_checksum = None;
        self.last_presentation_at = None;
        self.last_traced_flush = None;
        self.queue_service_pending = [false; 2];
        self.profile_queue_notified = [None; 2];
        #[cfg(all(target_os = "macos", feature = "venus"))]
        {
            self.pending_renderer_completions.clear();
            self.blocked_control_chains.clear();
            self.context_resources.clear();
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        self.reset_renderer(memory)?;
        Ok(())
    }

    #[allow(clippy::unnecessary_wraps, clippy::unused_self, unused_variables)]
    pub(crate) fn shutdown(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        #[cfg(all(target_os = "macos", feature = "venus"))]
        self.cancel_presenter_response();
        self.frame_sink.clear()?;
        #[cfg(all(target_os = "macos", feature = "venus"))]
        {
            // Teardown cancels responses; it never writes descriptors after
            // the guest has stopped. Renderer reset joins producer work.
            self.reset_renderer(memory)?;
            self.pending_renderer_completions.clear();
            self.blocked_control_chains.clear();
            self.context_resources.clear();
            self.queue_service_pending = [false; 2];
        }
        Ok(())
    }

    /// Stop publishing frames before controlled shutdown. Retain descriptors
    /// so queue service can return failures and unblock guest teardown. Source
    /// reads still hold backing until their actual completion.
    pub(crate) fn fail_graphics_session(&mut self) -> Result<()> {
        self.graphics_failed = true;
        self.frame_sink.clear_cursor()?;
        self.frame_sink.clear()
    }

    fn service_queue(
        &mut self,
        queue_index: u16,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        let _profile = crate::profiling::span("gpu.queue_service", 0);
        if !matches!(queue_index, CONTROL_QUEUE | CURSOR_QUEUE) {
            bail!("virtio-gpu queue {queue_index} does not exist");
        }
        if let Some(notified) = self.profile_queue_notified[usize::from(queue_index)].take() {
            crate::profiling::observe("gpu.notify_to_service", notified.elapsed(), 0);
        }
        self.queue_service_pending[usize::from(queue_index)] = true;

        let started = Instant::now();
        for _ in 0..MAX_QUEUE_CHAINS_PER_SERVICE {
            if started.elapsed() >= QUEUE_SERVICE_BUDGET {
                return Ok(());
            }
            #[cfg(all(target_os = "macos", feature = "venus"))]
            let held = if queue_index == CONTROL_QUEUE {
                self.take_ready_control_chain()
            } else {
                None
            };
            #[cfg(not(all(target_os = "macos", feature = "venus")))]
            let held: Option<DescriptorChain> = None;
            let retrying = held.is_some();
            let chain = if retrying {
                held
            } else {
                #[cfg(all(target_os = "macos", feature = "venus"))]
                if queue_index == CONTROL_QUEUE
                    && self.blocked_control_chains.len() >= usize::from(CONTROL_QUEUE_SIZE)
                {
                    self.trace_control_stall("held-capacity", None);
                    return Ok(());
                }
                self.transport
                    .queue_mut(queue_index)?
                    .pop_available(memory)?
            };
            let Some(chain) = chain else {
                #[cfg(all(target_os = "macos", feature = "venus"))]
                if queue_index == CONTROL_QUEUE && !self.blocked_control_chains.is_empty() {
                    self.trace_control_stall("held-wait", None);
                    return Ok(());
                }
                self.queue_service_pending[usize::from(queue_index)] = false;
                return Ok(());
            };
            match self.process_chain_ordered(queue_index, memory, &chain, !retrying)? {
                ChainCompletion::Immediate(written) => {
                    self.complete_chain(queue_index, chain.head, written, memory)?;
                }
                #[cfg(all(target_os = "macos", feature = "venus"))]
                ChainCompletion::PendingRenderer(pending) => {
                    debug_assert_eq!(queue_index, CONTROL_QUEUE);
                    self.pending_renderer_completions.push_back(*pending);
                }
                #[cfg(all(target_os = "macos", feature = "venus"))]
                ChainCompletion::PendingPresenter(pending) => {
                    debug_assert_eq!(queue_index, CONTROL_QUEUE);
                    let resource = pending.read.resource_id;
                    self.pending_presenter_completions
                        .entry(resource)
                        .or_default()
                        .push(*pending);
                }
                #[cfg(all(target_os = "macos", feature = "venus"))]
                ChainCompletion::Blocked => {
                    debug_assert_eq!(queue_index, CONTROL_QUEUE);
                    let first_writable = chain
                        .descriptors
                        .iter()
                        .position(|d| d.writable)
                        .context("blocked request lost response descriptor")?;
                    let request = read_descriptors(memory, &chain.descriptors[..first_writable])?;
                    self.blocked_control_chains
                        .push_back(BlockedControlChain { chain, request });
                }
            }
        }
        Ok(())
    }

    fn complete_chain(
        &mut self,
        queue_index: u16,
        head: u16,
        written: u32,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        let notify = self
            .transport
            .queue_mut(queue_index)?
            .add_used(memory, head, written)?;
        if notify {
            self.transport.raise_used_interrupt();
        }
        Ok(())
    }

    #[cfg(test)]
    fn process_chain(
        &mut self,
        queue_index: u16,
        memory: &mut impl GuestAddressSpace,
        chain: &DescriptorChain,
    ) -> Result<ChainCompletion> {
        self.process_chain_ordered(queue_index, memory, chain, true)
    }

    #[allow(clippy::too_many_lines)]
    fn process_chain_ordered(
        &mut self,
        queue_index: u16,
        memory: &mut impl GuestAddressSpace,
        chain: &DescriptorChain,
        check_predecessors: bool,
    ) -> Result<ChainCompletion> {
        #[cfg(not(all(target_os = "macos", feature = "venus")))]
        let _ = check_predecessors;
        let first_writable = chain
            .descriptors
            .iter()
            .position(|descriptor| descriptor.writable);
        if queue_index == CURSOR_QUEUE && first_writable.is_none() {
            // The virtio-gpu cursor queue is fire-and-forget: UPDATE_CURSOR
            // and MOVE_CURSOR have no response descriptor. Completion is
            // reported only by placing the request in the used ring.
            let request = read_descriptors(memory, &chain.descriptors)?;
            let _ = self.command(queue_index, memory, &request);
            return Ok(ChainCompletion::Immediate(0));
        }
        let first_writable =
            first_writable.context("virtio-gpu request has no writable response descriptor")?;
        if first_writable == 0 {
            bail!("virtio-gpu request has no readable command descriptor");
        }
        let request = read_descriptors(memory, &chain.descriptors[..first_writable])?;
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if queue_index == CONTROL_QUEUE
            && check_predecessors
            && let Some(context) = context_destroy_id(&request)
        {
            crate::virgl::trace_context_fence("destroy_enqueue", context, 0, 0, 0);
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if queue_index == CONTROL_QUEUE
            && (self.control_command_blocked(&request)
                || (check_predecessors
                    && self
                        .blocked_control_chains
                        .iter()
                        .any(|held| self.control_predecessor_conflicts(&request, &held.request))))
        {
            self.trace_control_stall(
                if self.renderer_response_capacity_blocked(&request) {
                    "renderer-capacity"
                } else if self.control_command_blocked(&request) {
                    "dependency"
                } else {
                    "held-predecessor"
                },
                Some(&request),
            );
            if check_predecessors && let Some(context) = context_destroy_id(&request) {
                crate::virgl::trace_context_fence("destroy_held", context, 0, 0, 0);
            }
            return Ok(ChainCompletion::Blocked);
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if let Ok((command, header)) = parse_header(&request)
            && header.flags & FLAG_FENCE != 0
        {
            crate::virgl::trace_context_fence(
                "received",
                header.context_id,
                u32::from(header.ring_index),
                header.fence_id,
                command as usize,
            );
        }
        let writable = &chain.descriptors[first_writable..];
        #[cfg(all(target_os = "macos", feature = "venus"))]
        let dependencies = self.command_dependencies(&request);
        let execution = self.command(queue_index, memory, &request);
        let response = execution.response;

        #[cfg(all(target_os = "macos", feature = "venus"))]
        if let Some(deferred) = execution.deferred_renderer_work {
            let (command, header) = parse_header(&request)?;
            return Ok(match deferred {
                DeferredRendererWork::Presenter(read) => {
                    ChainCompletion::PendingPresenter(Box::new(PendingPresenterCompletion {
                        header,
                        read,
                        continues_renderer_timeline: false,
                        head: chain.head,
                        writable: writable.to_vec(),
                        error_response: response_header(RESP_ERR_UNSPEC, Some(header)),
                        response,
                    }))
                }
                DeferredRendererWork::Renderer {
                    retirement,
                    presentation,
                } => {
                    let mut dependencies = dependencies;
                    if let Some(PendingPresentation::Gfxstream { token, .. }) = &presentation {
                        dependencies.presentation_producer = Some(token.producer);
                    }
                    if let Some(PendingPresentation::Classic(frame)) = &presentation
                        && self.frame_sink.supports_classic_source_release()
                    {
                        dependencies.presentation_producer = Some(frame.producer);
                    }
                    ChainCompletion::PendingRenderer(Box::new(PendingRendererCompletion {
                        fence_ready: false,
                        context_lost: false,
                        dependencies,
                        profile_started: crate::profiling::enabled().then(Instant::now),
                        command,
                        header,
                        head: chain.head,
                        writable: writable.to_vec(),
                        error_response: response_header(RESP_ERR_UNSPEC, Some(header)),
                        response,
                        retirement,
                        presentation,
                    }))
                }
            });
        }

        // A fenced virtqueue response is the guest-visible completion point.
        // Keep the descriptor out of the used ring until the renderer retires
        // the matching timeline fence, but do not block the VMM coordinator.
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if queue_index == CONTROL_QUEUE
            && serialized_response_is_success(&response)
            && let Ok((command, header)) = parse_header(&request)
            && requires_renderer_fence(command)
            && header.flags & FLAG_FENCE != 0
        {
            match self.begin_renderer_fence(header, FenceRetirementPolicy::DeferredGuestResponse) {
                Ok(retirement) => {
                    return Ok(ChainCompletion::PendingRenderer(Box::new(
                        PendingRendererCompletion {
                            fence_ready: false,
                            context_lost: false,
                            dependencies,
                            profile_started: crate::profiling::enabled().then(Instant::now),
                            command,
                            header,
                            head: chain.head,
                            writable: writable.to_vec(),
                            error_response: response_header(RESP_ERR_UNSPEC, Some(header)),
                            response,
                            retirement,
                            presentation: None,
                        },
                    )));
                }
                Err(error) => {
                    eprintln!("virtio-gpu could not create renderer fence: {error:#}");
                    let response = response_header(RESP_ERR_UNSPEC, Some(header));
                    write_descriptors(memory, writable, &response)?;
                    let written = response
                        .len()
                        .try_into()
                        .context("virtio-gpu response length exceeds u32")?;
                    return Ok(ChainCompletion::Immediate(written));
                }
            }
        }

        write_descriptors(memory, writable, &response)?;
        let written = response
            .len()
            .try_into()
            .context("virtio-gpu response length exceeds u32")?;
        Ok(ChainCompletion::Immediate(written))
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn control_command_blocked(&self, request: &[u8]) -> bool {
        if self.graphics_failed {
            // Failed commands only return an error; they cannot mutate backing.
            return false;
        }
        if self.renderer_response_capacity_blocked(request) {
            return true;
        }
        let dependencies = self.command_dependencies(request);
        let writes_resource = !dependencies.read_only;
        if self
            .pending_presenter_completions
            .values()
            .flatten()
            .any(|pending| {
                (pending.read.producer != 0
                    && (dependencies.references_context(pending.read.producer)
                        || dependencies
                            .resources_in(&self.context_resources)
                            .contains(pending.read.resource_id)))
                    || (writes_resource
                        && dependencies
                            .resources_in(&self.context_resources)
                            .contains(pending.read.resource_id))
                    || (dependencies.timeline.is_some()
                        && dependencies.timeline == fence_timeline(pending.header))
            })
        {
            return true;
        }
        // Cancelled reads belong to the old device namespace. Their retained
        // handles keep backing alive; they must not block new IDs after reset.
        // A failed enqueue can still have an unreleased live mapping before
        // the next service pass; don't let that address be rebound first.
        if writes_resource
            && self.cancelled_source_reads.iter().any(|read| {
                read.mapping.is_some()
                    && dependencies
                        .resources_in(&self.context_resources)
                        .contains(read.resource_id)
            })
        {
            return true;
        }
        // Destruction terminates the worker and joins its callback thread. Its
        // own renderer fences are cancelled by that operation, so waiting on
        // them here creates a teardown cycle after device loss. Source reads
        // above and another context's renderer work must still finish first.
        let destroyed_context = context_destroy_id(request);
        let is_submit = parse_header(request).is_ok_and(|(command, _)| command == CMD_SUBMIT_3D);
        if !self.pending_renderer_completions.iter().any(|p| {
            !destroyed_context.is_some_and(|id| p.belongs_to_context(id))
                && !p.can_pipeline_submit(is_submit)
                && dependencies.conflicts(&p.dependencies, &self.context_resources)
        }) {
            return false;
        }
        if let Ok((command, header)) = parse_header(request) {
            crate::virgl::trace_context_fence(
                "queue_held",
                header.context_id,
                u32::from(header.ring_index),
                header.fence_id,
                command as usize,
            );
        }
        true
    }

    /// Reserve renderer-response capacity without stopping commands that can
    /// supply shared ring memory or create an independent context. Holding the
    /// entire control queue here can prevent the pending submissions retiring.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn renderer_response_capacity_blocked(&self, request: &[u8]) -> bool {
        if self.graphics_failed
            || self.pending_renderer_completions.len() < MAX_QUEUE_CHAINS_PER_SERVICE
        {
            return false;
        }
        let Ok((command, header)) = parse_header(request) else {
            return false;
        };
        if requires_renderer_fence(command) && header.flags & FLAG_FENCE != 0 {
            return true;
        }
        if command != CMD_RESOURCE_FLUSH {
            return false;
        }
        let resource = get_u32(request, 40).unwrap_or(0);
        self.graphics.as_ref().is_some_and(|graphics| {
            (graphics.classic_resources.contains_key(&resource)
                && self
                    .scanout
                    .is_some_and(|scanout| scanout.resource_id == resource)
                && self
                    .classic_render_context
                    .is_some_and(|context| graphics.contexts.contains_key(&context)))
                || self.blob_scanout.as_ref().is_some_and(|scanout| {
                    scanout.resource_id == resource
                        && matches!(scanout.source, BlobScanoutSource::Gfxstream)
                })
        })
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn trace_control_stall(&mut self, reason: &str, request: Option<&[u8]>) {
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*TRACE.get_or_init(|| {
            std::env::var_os("LIMEN_FENCE_TRACE").is_some()
                || std::env::var_os("LIMEN_GRAPHICS_TRACE").is_some()
        }) {
            return;
        }
        let now = Instant::now();
        if self
            .last_control_stall_trace
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            return;
        }
        self.last_control_stall_trace = Some(now);
        let describe = |bytes: &[u8]| {
            parse_header(bytes).ok().map(|(command, header)| {
                let dependencies = self.command_dependencies(bytes);
                let (resources, resource_count) = dependencies.resources_in(&self.context_resources).trace_sample();
                format!(
                    "cmd={command:#x}/ctx={}/fence={}/resources_first={resources:?}/resource_count={resource_count}",
                    header.context_id, header.fence_id
                )
            })
        };
        let held: Vec<_> = self
            .blocked_control_chains
            .iter()
            .take(8)
            .filter_map(|held| describe(&held.request))
            .collect();
        let pending: Vec<_> = self
            .pending_renderer_completions
            .iter()
            .take(8)
            .map(|pending| {
                (
                    pending.command,
                    pending.header.context_id,
                    pending.timeline(),
                    pending.header.fence_id,
                )
            })
            .collect();
        // Renderer fences alone cannot explain a source-read stall. Include
        // the bounded set of actual scanout readers so retained traces can
        // distinguish a shared resource from an unrelated in-flight submit.
        let source_reads: Vec<_> = self
            .pending_presenter_completions
            .values()
            .flatten()
            .take(8)
            .map(|pending| {
                (
                    pending.read.resource_id,
                    pending.read.producer,
                    fence_timeline(pending.header),
                    pending.read.started.elapsed().as_micros(),
                )
            })
            .collect();
        eprintln!(
            "LIMEN_GPU_CONTROL_STALL:reason={reason} request={:?} pending_count={} held_count={} pending_first={pending:?} held_first={held:?} source_reads_resource_producer_timeline_age_us={source_reads:?}",
            request.and_then(describe),
            self.pending_renderer_completions.len(),
            self.blocked_control_chains.len()
        );
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn take_ready_control_chain(&mut self) -> Option<DescriptorChain> {
        let ready = self
            .blocked_control_chains
            .iter()
            .enumerate()
            .find_map(|(index, held)| {
                (!self.control_command_blocked(&held.request)
                    && self
                        .blocked_control_chains
                        .iter()
                        .take(index)
                        .all(|earlier| {
                            !self.control_predecessor_conflicts(&held.request, &earlier.request)
                        }))
                .then_some(index)
            })?;
        self.blocked_control_chains
            .remove(ready)
            .map(|held| held.chain)
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn control_predecessor_conflicts(&self, request: &[u8], earlier: &[u8]) -> bool {
        let access = self.command_dependencies(request);
        let predecessor = self.command_dependencies(earlier);
        if !access.conflicts(&predecessor, &self.context_resources) {
            return false;
        }
        let Some(context) = context_destroy_id(request) else {
            return true;
        };
        // A queued create/destroy defines a context lifetime. Never move
        // teardown across it, or invalidate work belonging to another context.
        if parse_header(earlier)
            .is_ok_and(|(command, _)| matches!(command, CMD_CTX_CREATE | CMD_CTX_DESTROY))
            || predecessor.contexts().any(|id| id != context)
        {
            return true;
        }
        // Held submits/detaches and global resource cleanup can themselves be
        // waiting on the worker we must terminate. Destroy does not free those
        // global resources. Leave the held descriptors queued; after native
        // teardown and failed-fence retirement they can fail or clean up in
        // their original order, before any new lifetime reuses the context ID.
        !predecessor.references_context(context)
            && access
                .resources_in(&self.context_resources)
                .is_disjoint(&predecessor.resources_in(&self.context_resources))
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn command_dependencies(&self, request: &[u8]) -> CommandDependencies {
        let mut access = CommandDependencies::default();
        let Ok((command, header)) = parse_header(request) else {
            return access;
        };
        access.timeline = fence_timeline(header);
        access.read_only = matches!(
            command,
            CMD_RESOURCE_FLUSH | CMD_SET_SCANOUT | CMD_SET_SCANOUT_BLOB
        );
        let offset = match command {
            CMD_RESOURCE_FLUSH => Some(40),
            CMD_SET_SCANOUT | CMD_SET_SCANOUT_BLOB => Some(44),
            CMD_TRANSFER_TO_HOST_2D => Some(48),
            CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D => Some(56),
            CMD_RESOURCE_CREATE_2D
            | CMD_RESOURCE_CREATE_3D
            | CMD_RESOURCE_CREATE_BLOB
            | CMD_RESOURCE_UNREF
            | CMD_RESOURCE_ATTACH_BACKING
            | CMD_RESOURCE_DETACH_BACKING
            | CMD_RESOURCE_MAP_BLOB
            | CMD_RESOURCE_UNMAP_BLOB
            | CMD_CTX_ATTACH_RESOURCE
            | CMD_CTX_DETACH_RESOURCE => Some(24),
            _ => None,
        };
        access.resource = offset
            .and_then(|offset| get_u32(request, offset))
            .filter(|id| *id != 0);
        if matches!(
            command,
            CMD_SUBMIT_3D
                | CMD_CTX_CREATE
                | CMD_CTX_DESTROY
                | CMD_CTX_ATTACH_RESOURCE
                | CMD_CTX_DETACH_RESOURCE
                | CMD_TRANSFER_TO_HOST_3D
                | CMD_TRANSFER_FROM_HOST_3D
                | CMD_RESOURCE_CREATE_BLOB
        ) {
            access.context = Some(header.context_id);
        }
        // Opaque translator streams cannot be decoded safely by the device.
        // Treat a submit/destroy as touching every resource visible to that context.
        if matches!(command, CMD_SUBMIT_3D | CMD_CTX_DESTROY) {
            access.all_resources_of = self
                .context_resources
                .contains_key(&header.context_id)
                .then_some(header.context_id);
        }
        access
    }

    fn command(
        &mut self,
        queue_index: u16,
        memory: &mut impl GuestAddressSpace,
        request: &[u8],
    ) -> CommandExecution {
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let Ok((command, header)) = parse_header(request) else {
            return CommandExecution {
                response: response_header(RESP_ERR_UNSPEC, None),
                #[cfg(all(target_os = "macos", feature = "venus"))]
                deferred_renderer_work: None,
            };
        };
        let trace = *TRACE.get_or_init(|| std::env::var_os("LIMEN_GRAPHICS_TRACE").is_some());
        let _profile = crate::profiling::span(
            match command {
                #[cfg(all(target_os = "macos", feature = "venus"))]
                CMD_SUBMIT_3D => "gpu.submit_3d",
                #[cfg(all(target_os = "macos", feature = "venus"))]
                CMD_RESOURCE_MAP_BLOB => "gpu.map_blob",
                #[cfg(all(target_os = "macos", feature = "venus"))]
                CMD_RESOURCE_UNMAP_BLOB => "gpu.unmap_blob",
                #[cfg(all(target_os = "macos", feature = "venus"))]
                CMD_RESOURCE_CREATE_BLOB => "gpu.create_blob",
                CMD_RESOURCE_FLUSH => "gpu.resource_flush",
                _ => "gpu.other_command",
            },
            request.len() as u64,
        );
        let started = Instant::now();
        if trace {
            #[cfg(all(target_os = "macos", feature = "venus"))]
            if !self.pending_presenter_completions.is_empty() {
                eprintln!(
                    "gpu independent command during presenter read: command={command:#x}, context={}, pending_resources={:?}",
                    header.context_id,
                    self.pending_presenter_completions
                        .keys()
                        .collect::<Vec<_>>()
                );
            }
            eprintln!(
                "gpu command begin: command={command:#x}, context={}, fence={}, flags={:#x}, bytes={}",
                header.context_id,
                header.fence_id,
                header.flags,
                request.len()
            );
        }
        #[allow(unused_mut)]
        let mut deferred_renderer_work = None;
        let response_type = if self.graphics_failed {
            CommandResponse::Header(RESP_ERR_UNSPEC)
        } else if queue_index == CURSOR_QUEUE {
            CommandResponse::Header(self.cursor_command(command, request))
        } else {
            self.control_command_with_deferred(
                command,
                memory,
                request,
                &mut deferred_renderer_work,
            )
        };
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if queue_index == CONTROL_QUEUE && response_type.is_success() {
            self.track_context_resources(command, header.context_id, request);
        }
        if trace {
            eprintln!(
                "gpu command end: command={command:#x}, context={}, fence={}, elapsed_us={}, success={}",
                header.context_id,
                header.fence_id,
                started.elapsed().as_micros(),
                response_type.is_success()
            );
        }
        let response = match response_type {
            CommandResponse::Header(kind) => response_header(kind, Some(header)),
            CommandResponse::DisplayInfo => self.display_info_response(header),
            CommandResponse::Edid => self.edid_response(header),
            CommandResponse::CapsetInfo {
                capset_id,
                version,
                size,
            } => capset_info_response(header, capset_id, version, size),
            CommandResponse::Capset(capset) => capset_response(header, &capset),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CommandResponse::MapInfo(map_info) => map_info_response(header, map_info),
        };
        CommandExecution {
            response,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            deferred_renderer_work,
        }
    }

    #[cfg(test)]
    fn control_command(
        &mut self,
        command: u32,
        memory: &mut impl GuestAddressSpace,
        request: &[u8],
    ) -> CommandResponse {
        let mut deferred_renderer_work = None;
        let response = self.control_command_with_deferred(
            command,
            memory,
            request,
            &mut deferred_renderer_work,
        );
        debug_assert!(deferred_renderer_work.is_none());
        response
    }

    fn control_command_with_deferred(
        &mut self,
        command: u32,
        memory: &mut impl GuestAddressSpace,
        request: &[u8],
        deferred_renderer_work: &mut Option<DeferredRendererWork>,
    ) -> CommandResponse {
        if self.graphics_failed {
            return CommandResponse::Header(RESP_ERR_UNSPEC);
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if let Some(graphics) = self.graphics.as_ref() {
            // virglrenderer requires a current host GL context for synchronous
            // resource allocation. Mirror upstream QEMU's per-control-command
            // transition instead of inheriting whichever guest context last
            // submitted work.
            graphics.renderer.force_context_0();
        }
        let kind = match command {
            CMD_GET_DISPLAY_INFO if request.len() >= HEADER_BYTES => {
                return CommandResponse::DisplayInfo;
            }
            CMD_GET_EDID => {
                return match get_u32(request, HEADER_BYTES) {
                    Some(0) if request.len() >= HEADER_BYTES + 8 => CommandResponse::Edid,
                    Some(_) if request.len() >= HEADER_BYTES + 8 => {
                        CommandResponse::Header(RESP_ERR_INVALID_SCANOUT_ID)
                    }
                    _ => CommandResponse::Header(RESP_ERR_INVALID_PARAMETER),
                };
            }
            CMD_RESOURCE_CREATE_2D => self.create_resource(request),
            CMD_RESOURCE_UNREF => self.unref_resource(memory, request),
            CMD_SET_SCANOUT => self.set_scanout(request),
            CMD_RESOURCE_FLUSH => self.flush_resource(memory, request, deferred_renderer_work),
            CMD_TRANSFER_TO_HOST_2D => self.transfer_to_host(memory, request),
            CMD_RESOURCE_ATTACH_BACKING => self.attach_backing(memory, request),
            CMD_RESOURCE_DETACH_BACKING => self.detach_backing(request),
            CMD_GET_CAPSET_INFO => {
                return self.capset_info(request);
            }
            CMD_GET_CAPSET => {
                return self.capset(request);
            }
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_RESOURCE_CREATE_BLOB => self.create_blob(memory, request),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_SET_SCANOUT_BLOB => self.set_scanout_blob(request),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_CTX_CREATE => self.create_context(request),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_CTX_DESTROY => self.destroy_context(request),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_CTX_ATTACH_RESOURCE => self.context_resource(request, true),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_CTX_DETACH_RESOURCE => self.context_resource(request, false),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_RESOURCE_CREATE_3D => self.create_resource_3d(request),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_TRANSFER_TO_HOST_3D => self.transfer_3d(request, false),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_TRANSFER_FROM_HOST_3D => self.transfer_3d(request, true),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_SUBMIT_3D => self.submit_3d(request),
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_RESOURCE_MAP_BLOB => {
                return self.map_blob(memory, request);
            }
            #[cfg(all(target_os = "macos", feature = "venus"))]
            CMD_RESOURCE_UNMAP_BLOB => self.unmap_blob(memory, request),
            _ => RESP_ERR_UNSPEC,
        };
        CommandResponse::Header(kind)
    }

    fn display_info_response(&self, header: ControlHeader) -> Vec<u8> {
        display_info_response(header, self.display_width, self.display_height)
    }

    fn edid_response(&self, header: ControlHeader) -> Vec<u8> {
        let edid = edid::build(
            self.display_width,
            self.display_height,
            self.display_refresh_hz,
        );
        let mut response = response_header(RESP_OK_EDID, Some(header));
        response.resize(HEADER_BYTES + 8 + 1024, 0);
        response[HEADER_BYTES..HEADER_BYTES + 4].copy_from_slice(
            &u32::try_from(edid.len())
                .expect("bounded EDID")
                .to_le_bytes(),
        );
        response[HEADER_BYTES + 8..HEADER_BYTES + 8 + edid.len()].copy_from_slice(&edid);
        response
    }

    fn capset_info(&self, request: &[u8]) -> CommandResponse {
        let Some(index) = get_u32(request, 24) else {
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        };
        let Some(capset) = self
            .graphics
            .as_ref()
            .and_then(|graphics| graphics.capsets.get(index as usize))
        else {
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        };
        let Ok(size) = u32::try_from(capset.capset.len()) else {
            return CommandResponse::Header(RESP_ERR_OUT_OF_MEMORY);
        };
        CommandResponse::CapsetInfo {
            capset_id: capset.id,
            version: capset.version,
            size,
        }
    }

    fn capset(&self, request: &[u8]) -> CommandResponse {
        let (Some(capset_id), Some(version)) = (get_u32(request, 24), get_u32(request, 28)) else {
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        };
        let Some(capset) = self
            .graphics
            .as_ref()
            .and_then(|graphics| {
                graphics
                    .capsets
                    .iter()
                    .find(|capset| capset.id == capset_id)
            })
            .filter(|capset| version <= capset.version)
        else {
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        };
        eprintln!(
            "virtio-gpu guest requested {} capset version {version}: {} bytes",
            capset.name,
            capset.capset.len()
        );
        CommandResponse::Capset(capset.capset.clone())
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn create_context(&mut self, request: &[u8]) -> u32 {
        if request.len() < 96 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let (Some(context_id), Some(name_length), Some(context_flags)) = (
            get_u32(request, 16),
            get_u32(request, 24),
            get_u32(request, 28),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Ok(name_length) = usize::try_from(name_length) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if context_id == 0
            || name_length > 64
            || self.graphics.as_ref().is_none_or(|graphics| {
                !context_capset_is_supported(
                    context_flags,
                    graphics.capsets.iter().map(|capset| capset.id),
                )
            })
            || self
                .graphics
                .as_ref()
                .is_none_or(|graphics| graphics.contexts.contains_key(&context_id))
        {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let Some(reservation) = self.budget.context() else {
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let name = &request[32..32 + name_length];
        let graphics = self.graphics.as_mut().expect("validated graphics state");
        let requested_capset = context_flags & 0xff;
        let renderer_flags = if requested_capset == 0 {
            (context_flags & !0xff) | CAPSET_VIRGL2
        } else {
            context_flags
        };
        if let Err(error) = graphics
            .renderer
            .create_context(context_id, renderer_flags, name)
        {
            eprintln!("virtio-gpu could not create accelerated context {context_id}: {error:#}");
            return RESP_ERR_UNSPEC;
        }
        graphics.contexts.insert(context_id, reservation);
        let identity = graphics.context_policy.created(context_id, name);
        emit_renderer_activity(
            context_id,
            limen_core::RendererActivityKind::Created,
            String::from_utf8_lossy(name.strip_suffix(&[0]).unwrap_or(name))
                .chars()
                .filter(|ch| !ch.is_control())
                .take(255)
                .collect(),
            0,
            0,
            0,
        );
        // Only accepted context creation emits identity diagnostics. Repeated
        // submits/polls and rejected duplicate creates must not repeat them;
        // destroying and reusing an ID starts a new context lifetime.
        if let Some(reason) = identity.unknown_reason {
            eprintln!("LIMEN_GRAPHICS_CONTEXT_ROLE_UNKNOWN:context={context_id}:{reason}");
        }
        let desktop = graphics.context_policy.lost_desktop(context_id);
        let role = if identity.process.is_none() {
            "unknown"
        } else if desktop {
            "desktop"
        } else {
            "application"
        };
        eprintln!(
            "LIMEN_GRAPHICS_CONTEXT_OWNER:{}",
            serde_json::json!({
                "context": context_id,
                "owner": identity.process,
                "lane": identity.lane,
                "role": role,
            })
        );
        if requested_capset == 3 {
            graphics.gfxstream_contexts.insert(context_id);
        }
        if matches!(requested_capset, 0 | CAPSET_VIRGL | CAPSET_VIRGL2) {
            graphics.classic_contexts.insert(context_id);
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn destroy_context(&mut self, request: &[u8]) -> u32 {
        let Some(context_id) = get_u32(request, 16) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(graphics) = self.graphics.as_mut() else {
            return RESP_ERR_INVALID_CONTEXT_ID;
        };
        let Some(_reservation) = graphics.contexts.remove(&context_id) else {
            return RESP_ERR_INVALID_CONTEXT_ID;
        };
        graphics.lost_contexts.remove(&context_id);
        graphics.classic_contexts.remove(&context_id);
        graphics.context_policy.destroyed(context_id);
        graphics.gfxstream_contexts.remove(&context_id);
        crate::virgl::trace_context_fence("destroy_dispatch", context_id, 0, 0, 0);
        graphics.renderer.destroy_context(context_id);
        crate::virgl::trace_context_fence("destroy_joined", context_id, 0, 0, 0);
        let usage = self.budget.context_usage(context_id);
        if usage.resources != 0 {
            // Blobs may outlive their creating context; name what remains so a
            // leaked allocation is visible rather than silently unattributed.
            eprintln!(
                "virtio-gpu context {context_id} destroyed with {} live blobs holding {} host bytes (peak {})",
                usage.resources, usage.bytes, usage.peak_bytes
            );
        }
        emit_renderer_activity(
            context_id,
            limen_core::RendererActivityKind::Destroyed,
            String::new(),
            0,
            0,
            0,
        );
        self.fail_context_responses(context_id);
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self.classic_render_context == Some(context_id) {
            self.classic_render_context = None;
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn context_resource(&mut self, request: &[u8], attach: bool) -> u32 {
        let (Some(context_id), Some(resource_id)) = (get_u32(request, 16), get_u32(request, 24))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(graphics) = self.graphics.as_ref() else {
            return RESP_ERR_INVALID_CONTEXT_ID;
        };
        if !graphics.contexts.contains_key(&context_id) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        if !graphics.resources.contains_key(&resource_id)
            && !graphics.classic_resources.contains_key(&resource_id)
        {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        let result = if attach {
            graphics.renderer.attach_resource(context_id, resource_id)
        } else {
            graphics.renderer.detach_resource(context_id, resource_id)
        };
        if let Err(error) = result {
            eprintln!("virtio-gpu accelerated context/resource operation failed: {error:#}");
            return RESP_ERR_UNSPEC;
        }
        if graphics.trace_classic_resources {
            eprintln!(
                "virtio-gpu classic resource {}: context={context_id}, resource={resource_id}",
                if attach { "attach" } else { "detach" }
            );
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn track_context_resources(&mut self, command: u32, context: u32, request: &[u8]) {
        let resource = get_u32(request, 24).unwrap_or(0);
        match command {
            CMD_CTX_ATTACH_RESOURCE | CMD_RESOURCE_CREATE_BLOB if context != 0 => {
                self.context_resources
                    .entry(context)
                    .or_default()
                    .insert(resource);
            }
            CMD_CTX_DETACH_RESOURCE => {
                if let Some(resources) = self.context_resources.get_mut(&context) {
                    resources.remove(&resource);
                }
            }
            CMD_CTX_DESTROY => {
                self.context_resources.remove(&context);
            }
            CMD_RESOURCE_UNREF => {
                for resources in self.context_resources.values_mut() {
                    resources.remove(&resource);
                }
            }
            _ => {}
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn create_resource_3d(&mut self, request: &[u8]) -> u32 {
        if request.len() < 72 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let (
            Some(resource_id),
            Some(target),
            Some(format),
            Some(bind),
            Some(width),
            Some(height),
            Some(depth),
            Some(array_size),
            Some(last_level),
            Some(samples),
            Some(flags),
        ) = (
            get_u32(request, 24),
            get_u32(request, 28),
            get_u32(request, 32),
            get_u32(request, 36),
            get_u32(request, 40),
            get_u32(request, 44),
            get_u32(request, 48),
            get_u32(request, 52),
            get_u32(request, 56),
            get_u32(request, 60),
            get_u32(request, 64),
        )
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(graphics) = self.graphics.as_mut() else {
            return RESP_ERR_UNSPEC;
        };
        if resource_id == 0
            || width == 0
            || height == 0
            || depth == 0
            || self.resources.contains_key(&resource_id)
            || graphics.resources.contains_key(&resource_id)
            || graphics.classic_resources.contains_key(&resource_id)
        {
            return RESP_ERR_INVALID_PARAMETER;
        }
        // Native texture storage is private to the renderer. Charge a lower
        // bound of its size so classic textures cannot grow host memory
        // without limit; the ID also consumes the device-wide object budget.
        let Some(storage_bytes) = budget::classic_storage_lower_bound(
            target, width, height, depth, array_size, last_level, samples,
        ) else {
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let Some(reservation) = self.budget.resource(storage_bytes) else {
            if let Some(count) = self.budget.note_refusal() {
                eprintln!(
                    "virtio-gpu refused classic 3D resource {resource_id} (refusal {count}): estimated_bytes={storage_bytes}: GPU memory limit reached; {}",
                    self.budget.report(None)
                );
            }
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let info = RendererResource3d {
            target,
            format,
            bind,
            width,
            height,
            depth,
            array_size,
            last_level,
            samples,
            flags,
        };
        if let Err(error) = graphics.renderer.create_resource_3d(resource_id, info) {
            eprintln!("virtio-gpu could not create classic 3D resource {resource_id}: {error:#}");
            return RESP_ERR_UNSPEC;
        }
        if graphics.trace_classic_resources {
            eprintln!(
                "virtio-gpu classic resource create: resource={resource_id}, target={target}, format={format}, bind={bind}, {width}x{height}x{depth}, array={array_size}, level={last_level}, samples={samples}, flags={flags}"
            );
        }
        graphics.classic_resources.insert(
            resource_id,
            ClassicResource {
                width,
                height,
                scanout_handle: None,
                scanout_generation: 0,
                backing: Vec::new(),
                _budget: reservation,
                backing_budget: None,
            },
        );
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn transfer_3d(&mut self, request: &[u8], read: bool) -> u32 {
        if request.len() < 72 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let Some(context_id) = get_u32(request, 16) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let (
            Some(x),
            Some(y),
            Some(z),
            Some(width),
            Some(height),
            Some(depth),
            Some(offset),
            Some(resource_id),
            Some(level),
            Some(stride),
            Some(layer_stride),
        ) = (
            get_u32(request, 24),
            get_u32(request, 28),
            get_u32(request, 32),
            get_u32(request, 36),
            get_u32(request, 40),
            get_u32(request, 44),
            get_u64(request, 48),
            get_u32(request, 56),
            get_u32(request, 60),
            get_u32(request, 64),
            get_u32(request, 68),
        )
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(graphics) = self.graphics.as_ref() else {
            return RESP_ERR_UNSPEC;
        };
        if !graphics.classic_resources.contains_key(&resource_id)
            || (context_id != 0 && !graphics.contexts.contains_key(&context_id))
            || width == 0
            || height == 0
            || depth == 0
        {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let transfer = RendererTransfer3d {
            x,
            y,
            z,
            width,
            height,
            depth,
            level,
            stride,
            layer_stride,
            offset,
        };
        let result = if read {
            graphics
                .renderer
                .transfer_from_host_3d(context_id, resource_id, transfer)
        } else {
            graphics
                .renderer
                .transfer_to_host_3d(context_id, resource_id, transfer)
        };
        if let Err(error) = result {
            eprintln!(
                "virtio-gpu classic 3D transfer failed: resource={resource_id}, context={context_id}, read={read}: {error:#}"
            );
            return RESP_ERR_UNSPEC;
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn submit_3d(&mut self, request: &[u8]) -> u32 {
        let (Some(context_id), Some(size)) = (get_u32(request, 16), get_u32(request, 24)) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Ok(size) = usize::try_from(size) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(end) = 32_usize.checked_add(size) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if !size.is_multiple_of(4) || end != request.len() {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let Some(graphics) = self.graphics.as_ref() else {
            return RESP_ERR_INVALID_CONTEXT_ID;
        };
        if !graphics.contexts.contains_key(&context_id) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }
        if graphics.lost_contexts.contains(&context_id) {
            return RESP_ERR_UNSPEC;
        }
        if let Err(error) = graphics.renderer.submit(context_id, &request[32..end]) {
            eprintln!("virtio-gpu accelerated submission failed: {error:#}");
            return RESP_ERR_UNSPEC;
        }
        if graphics.classic_contexts.contains(&context_id) {
            self.classic_render_context = Some(context_id);
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[allow(clippy::too_many_lines)]
    fn create_blob(&mut self, memory: &impl GuestAddressSpace, request: &[u8]) -> u32 {
        if request.len() < 56 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let (
            Some(context_id),
            Some(resource_id),
            Some(blob_memory),
            Some(blob_flags),
            Some(entry_count),
            Some(blob_id),
            Some(size),
        ) = (
            get_u32(request, 16),
            get_u32(request, 24),
            get_u32(request, 28),
            get_u32(request, 32),
            get_u32(request, 36),
            get_u64(request, 40),
            get_u64(request, 48),
        )
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Ok(entry_count) = usize::try_from(entry_count) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(expected_length) = entry_count
            .checked_mul(16)
            .and_then(|entries| 56_usize.checked_add(entries))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if resource_id == 0
            || size == 0
            || size > MAX_BLOB_BYTES
            || entry_count > MAX_BACKING_ENTRIES
            || expected_length != request.len()
            || !matches!(
                blob_memory,
                BLOB_MEMORY_GUEST | BLOB_MEMORY_HOST_3D | BLOB_MEMORY_HOST_3D_GUEST
            )
            || blob_flags & !BLOB_FLAGS_VALID != 0
            || (blob_memory == BLOB_MEMORY_HOST_3D && entry_count != 0)
            || (blob_memory != BLOB_MEMORY_HOST_3D && entry_count == 0)
            || self.resources.contains_key(&resource_id)
            || self
                .graphics
                .as_ref()
                .is_some_and(|graphics| graphics.classic_resources.contains_key(&resource_id))
        {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let Some(graphics) = self.graphics.as_ref() else {
            return RESP_ERR_UNSPEC;
        };
        let context_is_valid = if blob_memory == BLOB_MEMORY_GUEST {
            context_id == 0
        } else {
            graphics.contexts.contains_key(&context_id)
        };
        if !context_is_valid || graphics.resources.contains_key(&resource_id) {
            return RESP_ERR_INVALID_CONTEXT_ID;
        }

        // Guest-only backing already belongs to the configured guest RAM.
        // HOST_3D_GUEST has host storage plus a guest shadow: charge host once.
        let host_bytes = if blob_memory == BLOB_MEMORY_GUEST {
            0
        } else {
            size
        };
        let reservation = if blob_memory == BLOB_MEMORY_GUEST {
            self.budget.resource(0)
        } else {
            self.budget.context_resource(context_id, host_bytes)
        };
        let Some(reservation) = reservation else {
            if let Some(count) = self.budget.note_refusal() {
                eprintln!(
                    "virtio-gpu refused blob {resource_id} (refusal {count}): context={context_id}, bytes={host_bytes}: GPU memory limit reached; {}",
                    self.budget.report(Some(context_id))
                );
            }
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let Some(backing_reservation) = self.budget.backing(entry_count) else {
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let mut iovecs = Vec::with_capacity(entry_count);
        let mut backing = Vec::with_capacity(entry_count);
        let mut total_length = 0_u64;
        for index in 0..entry_count {
            let offset = 56 + index * 16;
            let (Some(address), Some(length)) =
                (get_u64(request, offset), get_u32(request, offset + 8))
            else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            let Ok(length) = usize::try_from(length) else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            if length == 0 {
                return RESP_ERR_INVALID_PARAMETER;
            }
            let Ok(host_address) = memory.host_address(address, length) else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            total_length = match total_length.checked_add(length as u64) {
                Some(total) => total,
                None => return RESP_ERR_INVALID_PARAMETER,
            };
            iovecs.push(GuestIovec {
                host_address,
                length,
            });
            backing.push(MemoryEntry {
                address,
                length: length
                    .try_into()
                    .expect("entry length originated in a guest u32"),
            });
        }
        if blob_memory != BLOB_MEMORY_HOST_3D && total_length < size {
            return RESP_ERR_INVALID_PARAMETER;
        }
        if let Err(error) = graphics.renderer.create_blob(
            resource_id,
            context_id,
            blob_memory,
            blob_flags,
            blob_id,
            size,
            &iovecs,
        ) {
            eprintln!(
                "virtio-gpu could not create accelerated blob {resource_id}: context={context_id}, memory={blob_memory}, flags={blob_flags:#x}, blob_id={blob_id}, bytes={size}, backing_entries={entry_count}: {error:#}"
            );
            return RESP_ERR_UNSPEC;
        }
        self.graphics
            .as_mut()
            .expect("validated graphics state")
            .resources
            .insert(
                resource_id,
                BlobResource {
                    producer: context_id,
                    size,
                    flags: blob_flags,
                    blob_memory,
                    backing,
                    mapping: None,
                    renderer_mapped: false,
                    allocation: reservation,
                    _backing_budget: backing_reservation,
                },
            );
        if self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.trace_classic_resources)
        {
            eprintln!(
                "virtio-gpu created blob {resource_id}: memory={blob_memory}, bytes={size}, backing_entries={entry_count}"
            );
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[allow(clippy::too_many_lines)]
    fn set_scanout_blob(&mut self, request: &[u8]) -> u32 {
        if request.len() < 96 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let (
            Some(rectangle),
            Some(scanout_id),
            Some(resource_id),
            Some(width),
            Some(height),
            Some(format),
            Some(padding),
            Some(stride),
            Some(offset),
        ) = (
            parse_rectangle(request, 24),
            get_u32(request, 40),
            get_u32(request, 44),
            get_u32(request, 48),
            get_u32(request, 52),
            get_u32(request, 56),
            get_u32(request, 60),
            get_u32(request, 64),
            get_u32(request, 80),
        )
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if scanout_id != 0 {
            return RESP_ERR_INVALID_SCANOUT_ID;
        }
        if resource_id == 0 {
            self.blob_scanout = None;
            if let Err(error) = self.frame_sink.clear() {
                eprintln!("virtio-gpu could not clear Metal scanout: {error:#}");
                return RESP_ERR_UNSPEC;
            }
            eprintln!("virtio-gpu cleared blob scanout");
            return RESP_OK_NODATA;
        }
        let valid_rectangle = rectangle.width != 0
            && rectangle.height != 0
            && rectangle
                .x
                .checked_add(rectangle.width)
                .is_some_and(|right| right <= width)
            && rectangle
                .y
                .checked_add(rectangle.height)
                .is_some_and(|bottom| bottom <= height);
        let Some(graphics) = self.graphics.as_ref() else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        let Some(resource) = graphics.resources.get(&resource_id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        let byte_len = blob_scanout_byte_len(width, height, stride, offset, resource.size);
        if width < 16
            || height < 16
            || !valid_rectangle
            || !SUPPORTED_FORMATS.contains(&format)
            || byte_len.is_none()
            // Only a single packed plane is supported. Ignoring extra plane
            // layout would present a different buffer than the guest described.
            || padding != 0
            || request[68..80].iter().any(|byte| *byte != 0)
            || request[84..96].iter().any(|byte| *byte != 0)
        {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let source = if resource.blob_memory == BLOB_MEMORY_GUEST {
            BlobScanoutSource::Guest
        } else if graphics.image_api.is_some()
            && graphics.gfxstream_contexts.contains(&resource.producer)
        {
            if !matches!(format, 1 | 2) {
                eprintln!("gfxstream scanout requires BGRA8/XRGB8, received format {format}");
                return RESP_ERR_INVALID_PARAMETER;
            }
            BlobScanoutSource::Gfxstream
        } else {
            match graphics.renderer.create_scanout_handle(
                resource_id,
                width,
                height,
                format,
                padding,
                stride,
                offset,
            ) {
                Ok(handle) => BlobScanoutSource::Metal(Rc::new(handle)),
                Err(error) => {
                    eprintln!("virtio-gpu could not create Metal scanout: {error:#}");
                    return RESP_ERR_UNSPEC;
                }
            }
        };
        self.scanout = None;
        self.blob_scanout_generation = self.blob_scanout_generation.saturating_add(1);
        self.blob_scanout = Some(BlobScanout {
            generation: self.blob_scanout_generation,
            resource_id,
            rectangle,
            width,
            height,
            format,
            stride,
            offset,
            byte_len: byte_len.expect("validated scanout byte range"),
            source,
        });
        if frame_detail_logged(self.flush_count) {
            eprintln!(
                "virtio-gpu selected blob scanout: resource={resource_id}, format={format}, {width}x{height}, stride={stride}"
            );
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[allow(clippy::too_many_lines)]
    fn flush_blob(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        request: &[u8],
        resource_id: u32,
        deferred_renderer_work: &mut Option<DeferredRendererWork>,
    ) -> u32 {
        let Some(rectangle) = parse_rectangle(request, 24) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(graphics) = self.graphics.as_ref() else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        let Some(resource) = graphics.resources.get(&resource_id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        let Some(scanout) = self
            .blob_scanout
            .as_ref()
            .filter(|scanout| scanout.resource_id == resource_id)
        else {
            eprintln!(
                "virtio-gpu ignored blob flush without an active scanout: resource={resource_id}"
            );
            return RESP_OK_NODATA;
        };
        let damage_is_valid = rectangle.width != 0
            && rectangle.height != 0
            && rectangle
                .x
                .checked_add(rectangle.width)
                .is_some_and(|right| right <= scanout.width)
            && rectangle
                .y
                .checked_add(rectangle.height)
                .is_some_and(|bottom| bottom <= scanout.height);
        if !damage_is_valid {
            eprintln!(
                "virtio-gpu rejected blob damage: resource={resource_id}, {}x{}+{},{}",
                rectangle.width, rectangle.height, rectangle.x, rectangle.y
            );
            return RESP_ERR_INVALID_PARAMETER;
        }
        let started = Instant::now();
        if matches!(scanout.source, BlobScanoutSource::Gfxstream) {
            let result = (|| -> Result<_> {
                self.scanout_fence_id = self
                    .scanout_fence_id
                    .checked_add(1)
                    .context("gfxstream scanout fence ID exhausted")?
                    .max(SCANOUT_FENCE_ID_BASE);
                let token = graphics
                    .image_api
                    .as_ref()
                    .context("gfxstream acquisition disabled")?
                    .begin(resource_id, resource.producer, self.scanout_fence_id)?;
                let fence =
                    graphics
                        .renderer
                        .create_fence(resource.producer, 0, token.fence, true)?;
                Ok((token, fence))
            })();
            return match result {
                Ok((token, fence)) => {
                    *deferred_renderer_work = Some(DeferredRendererWork::Renderer {
                        retirement: FenceRetirement::new(
                            fence,
                            FenceRetirementPolicy::PresentationReadiness,
                        ),
                        presentation: Some(PendingPresentation::Gfxstream {
                            token,
                            source: scanout.rectangle.into(),
                            layout: (
                                scanout.width,
                                scanout.height,
                                scanout.stride,
                                scanout.offset,
                            ),
                            generation: scanout.generation,
                            started,
                        }),
                    });
                    RESP_OK_NODATA
                }
                Err(error) => {
                    eprintln!("gfxstream scanout release failed: {error:#}");
                    RESP_ERR_UNSPEC
                }
            };
        }
        let mut source_read = None;
        let presentation = match &scanout.source {
            BlobScanoutSource::Gfxstream => unreachable!("deferred above"),
            BlobScanoutSource::Guest => {
                let mut pixels = vec![0_u8; scanout.byte_len];
                if read_backing(
                    memory,
                    &resource.backing,
                    u64::from(scanout.offset),
                    &mut pixels,
                )
                .is_err()
                {
                    eprintln!(
                        "virtio-gpu could not read guest blob backing: resource={resource_id}, offset={}, bytes={}",
                        scanout.offset, scanout.byte_len
                    );
                    return RESP_ERR_INVALID_PARAMETER;
                }
                self.last_frame_checksum = Some(checksum(&pixels));
                self.frame_sink.present_cpu(CpuFrame {
                    width: scanout.width,
                    height: scanout.height,
                    stride: scanout.stride as usize,
                    format: scanout.format,
                    source: scanout.rectangle.into(),
                    pixels: &pixels,
                    flush_received_at: started,
                    path: PresentationPath::GuestBlob,
                })
            }
            BlobScanoutSource::Metal(handle) => {
                // Guest-backed aliases cannot be protected with the host-visible
                // aperture. Reject rather than race a guest CPU producer.
                if resource.blob_memory != BLOB_MEMORY_HOST_3D {
                    eprintln!("virtio-gpu refuses asynchronous Metal read of guest-backed blob");
                    return RESP_ERR_UNSPEC;
                }
                if let Some(mapping) = resource.mapping
                    && let Err(error) =
                        memory.protect_external(mapping.guest_address, mapping.length, 1)
                {
                    eprintln!("virtio-gpu could not protect presenter source: {error:#}");
                    return RESP_ERR_UNSPEC;
                }
                self.last_frame_checksum = None;
                let completion = SourceReadCompletion::new(self.source_read_wakeup.clone());
                source_read = Some(SourceRead {
                    producer: 0,
                    completion: completion.clone(),
                    resource_id,
                    generation: scanout.generation,
                    started,
                    mapping: resource.mapping,
                    _handle: Some(Rc::clone(handle)),
                });
                self.frame_sink.present_metal_with_release(
                    MetalFrame {
                        texture: handle.as_ptr(),
                        width: scanout.width,
                        height: scanout.height,
                        source: scanout.rectangle.into(),
                        flush_received_at: started,
                        path: MetalFramePath::Direct,
                        source_generation: scanout.generation,
                    },
                    completion,
                )
            }
        };
        match presentation {
            Ok(receipt) => {
                if let Some(read) = source_read {
                    if frame_detail_logged(self.flush_count) {
                        eprintln!(
                            "virtio-gpu blob source read queued: resource={}, generation={}",
                            read.resource_id, read.generation
                        );
                    }
                    *deferred_renderer_work = Some(DeferredRendererWork::Presenter(read));
                }
                self.flush_count = self.flush_count.saturating_add(1);
                self.note_presentation();
                if frame_detail_logged(receipt.frame_number) {
                    eprintln!(
                        "virtio-gpu presented blob frame {}: enqueue_us={}, sink_clock_us={}, checksum={}",
                        receipt.frame_number,
                        started.elapsed().as_micros(),
                        receipt.enqueued_after.as_micros(),
                        self.last_frame_checksum.map_or_else(
                            || "native-metal".to_owned(),
                            |value| format!("{value:#018x}")
                        ),
                    );
                }
                RESP_OK_NODATA
            }
            Err(error) => {
                if let Some(read) = source_read {
                    read.completion.finish(false);
                    self.cancelled_source_reads.push(read);
                }
                eprintln!("virtio-gpu Metal presentation failed: {error:#}");
                RESP_ERR_UNSPEC
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn map_blob(&mut self, memory: &mut impl GuestAddressSpace, request: &[u8]) -> CommandResponse {
        let (Some(resource_id), Some(offset)) = (get_u32(request, 24), get_u64(request, 32)) else {
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        };
        let Some(graphics) = self.graphics.as_mut() else {
            return CommandResponse::Header(RESP_ERR_INVALID_RESOURCE_ID);
        };
        let Some(resource) = graphics.resources.get(&resource_id) else {
            return CommandResponse::Header(RESP_ERR_INVALID_RESOURCE_ID);
        };
        if resource.mapping.is_some()
            || resource.renderer_mapped
            || resource.flags & BLOB_FLAG_MAPPABLE == 0
        {
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        }
        let resource_size = resource.size;
        let mapping = match graphics.renderer.map_resource(resource_id) {
            Ok(mapping) => mapping,
            Err(error) => {
                eprintln!("virtio-gpu could not map accelerated blob {resource_id}: {error:#}");
                return CommandResponse::Header(RESP_ERR_UNSPEC);
            }
        };
        let resource = graphics
            .resources
            .get_mut(&resource_id)
            .expect("live resource");
        resource.renderer_mapped = true;
        if resource.blob_memory != BLOB_MEMORY_GUEST
            && !self.budget.grow(&mut resource.allocation, mapping.length)
        {
            if let Some(count) = self.budget.note_refusal() {
                eprintln!(
                    "virtio-gpu refused mapping of blob {resource_id} (refusal {count}): bytes={}: GPU memory limit reached; {}",
                    mapping.length,
                    self.budget.report(Some(resource.producer))
                );
            }
            let _ = Self::release_blob_mapping(graphics, memory, resource_id);
            return CommandResponse::Header(RESP_ERR_OUT_OF_MEMORY);
        }
        let Ok(logical_length) = usize::try_from(mapping.length) else {
            let _ = Self::release_blob_mapping(graphics, memory, resource_id);
            return CommandResponse::Header(RESP_ERR_OUT_OF_MEMORY);
        };
        let Some(length) = align_up(logical_length, 4 * 1024) else {
            let _ = Self::release_blob_mapping(graphics, memory, resource_id);
            return CommandResponse::Header(RESP_ERR_OUT_OF_MEMORY);
        };
        let Some(guest_address) = HOST_VISIBLE_START.checked_add(offset) else {
            let _ = Self::release_blob_mapping(graphics, memory, resource_id);
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        };
        let range_is_valid = offset
            .checked_add(length as u64)
            .is_some_and(|end| end <= HOST_VISIBLE_LENGTH)
            && mapping.length >= resource_size
            && resource_size > 0
            && resource_size.is_multiple_of(4096);
        if !range_is_valid {
            let _ = Self::release_blob_mapping(graphics, memory, resource_id);
            return CommandResponse::Header(RESP_ERR_INVALID_PARAMETER);
        }
        if let Err(error) = memory.map_external(guest_address, mapping.host_address, length) {
            let _ = Self::release_blob_mapping(graphics, memory, resource_id);
            eprintln!("virtio-gpu could not install accelerated blob mapping: {error:#}");
            return CommandResponse::Header(RESP_ERR_UNSPEC);
        }
        graphics
            .resources
            .get_mut(&resource_id)
            .expect("resource stayed live")
            .mapping = Some(BlobMapping {
            guest_address,
            length,
        });
        CommandResponse::MapInfo(mapping.map_info)
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn unmap_blob(&mut self, memory: &mut impl GuestAddressSpace, request: &[u8]) -> u32 {
        let Some(resource_id) = get_u32(request, 24) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(graphics) = self.graphics.as_mut() else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if graphics
            .resources
            .get(&resource_id)
            .is_none_or(|resource| resource.mapping.is_none() && !resource.renderer_mapped)
        {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        if let Err(error) = Self::release_blob_mapping(graphics, memory, resource_id) {
            eprintln!("virtio-gpu could not unmap accelerated blob: {error:#}");
            return RESP_ERR_UNSPEC;
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn release_blob_mapping(
        graphics: &mut GraphicsState,
        memory: &mut impl GuestAddressSpace,
        resource_id: u32,
    ) -> Result<()> {
        let resource = graphics
            .resources
            .get_mut(&resource_id)
            .context("missing blob")?;
        resource.unmap(memory, || graphics.renderer.unmap_resource(resource_id))
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn unref_blob(&mut self, memory: &mut impl GuestAddressSpace, resource_id: u32) -> u32 {
        if self
            .blob_scanout
            .as_ref()
            .is_some_and(|scanout| scanout.resource_id == resource_id)
        {
            self.blob_scanout = None;
            if let Err(error) = self.frame_sink.clear() {
                eprintln!("virtio-gpu could not clear released Metal scanout: {error:#}");
                return RESP_ERR_UNSPEC;
            }
        }
        let Some(graphics) = self.graphics.as_mut() else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if !graphics.resources.contains_key(&resource_id) {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        if let Err(error) = Self::release_blob_mapping(graphics, memory, resource_id) {
            // Keep the resource and quota charge until both mapping owners
            // release successfully. A later UNMAP/UNREF can retry the remainder.
            eprintln!("virtio-gpu could not release accelerated blob mapping: {error:#}");
            return RESP_ERR_UNSPEC;
        }
        graphics.renderer.unref_resource(resource_id);
        graphics.resources.remove(&resource_id);
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn begin_renderer_fence(
        &self,
        header: ControlHeader,
        policy: FenceRetirementPolicy,
    ) -> Result<FenceRetirement> {
        let graphics = self
            .graphics
            .as_ref()
            .context("accelerated renderer is disabled")?;
        let has_explicit_ring = header.flags & FLAG_INFO_RING_INDEX != 0;
        if header.context_id == 0 && has_explicit_ring {
            bail!("legacy context-zero fence cannot name a context ring");
        }
        if header.context_id != 0 && !graphics.contexts.contains_key(&header.context_id) {
            bail!(
                "renderer fence references missing context {}",
                header.context_id
            );
        }
        let fence = graphics.renderer.create_fence(
            header.context_id,
            header.ring_index,
            header.fence_id,
            has_explicit_ring,
        )?;
        Ok(FenceRetirement::new(fence, policy))
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn service_renderer_completions(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        let mut index = 0;
        while index < self.pending_renderer_completions.len() {
            if self.response_has_predecessor(index)
                || !self.service_renderer_completion(index, memory)?
            {
                index += 1;
            }
        }
        Ok(())
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn cancel_presenter_response(&mut self) {
        for pending in std::mem::take(&mut self.pending_presenter_completions)
            .into_values()
            .flatten()
        {
            // Reset cancels the guest descriptor, not the Metal read. Keep the
            // source handle alive until its callback reports completion.
            self.cancelled_source_reads.push(pending.read);
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn service_presenter_completion(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        let mut index = 0;
        while index < self.cancelled_source_reads.len() {
            let read = &self.cancelled_source_reads[index];
            if read.completion.result().is_some() {
                let other_cancelled_reader =
                    self.cancelled_source_reads
                        .iter()
                        .enumerate()
                        .any(|(other_index, other)| {
                            other_index != index
                                && other.resource_id == read.resource_id
                                && other.mapping.is_some()
                        });
                if !self
                    .pending_presenter_completions
                    .contains_key(&read.resource_id)
                    && !other_cancelled_reader
                {
                    Self::release_source_mapping(read, memory)?;
                }
                self.cancelled_source_reads.remove(index);
            } else {
                index += 1;
            }
        }
        let resources: Vec<_> = self.pending_presenter_completions.keys().copied().collect();
        for resource in resources {
            while let Some(index) =
                self.pending_presenter_completions
                    .get(&resource)
                    .and_then(|readers| {
                        readers
                            .iter()
                            .position(|pending| pending.read.completion.result().is_some())
                    })
            {
                let pending = self
                    .pending_presenter_completions
                    .get_mut(&resource)
                    .expect("observed resource")
                    .remove(index);
                if self.pending_presenter_completions[&resource].is_empty() {
                    Self::release_source_mapping(&pending.read, memory)?;
                    self.pending_presenter_completions.remove(&resource);
                }
                let success = !self.graphics_failed
                    && pending
                        .read
                        .completion
                        .result()
                        .expect("observed source read");
                let response = if success {
                    &pending.response
                } else {
                    &pending.error_response
                };
                write_descriptors(memory, &pending.writable, response)?;
                let written = response
                    .len()
                    .try_into()
                    .context("presenter response length exceeds u32")?;
                self.complete_chain(CONTROL_QUEUE, pending.head, written, memory)?;
                // A failed read is always worth a line.
                if !success || frame_detail_logged(self.flush_count) {
                    let lane = if pending.continues_renderer_timeline {
                        "classic"
                    } else {
                        "blob"
                    };
                    eprintln!(
                        "virtio-gpu {lane} source released: resource={}, generation={}, source_read_us={}, success={success}",
                        pending.read.resource_id,
                        pending.read.generation,
                        pending.read.started.elapsed().as_micros()
                    );
                }
            }
        }
        Ok(())
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn release_source_mapping(
        read: &SourceRead,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if let Some(mapping) = read.mapping {
            memory.protect_external(mapping.guest_address, mapping.length, 3)?;
        }
        Ok(())
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    pub(crate) fn presenter_write_blocked(&self, address: u64) -> bool {
        self.pending_presenter_completions
            .values()
            .flatten()
            .map(|p| &p.read)
            .chain(self.cancelled_source_reads.iter())
            .any(|read| {
                read.mapping.is_some_and(|mapping| {
                    address >= mapping.guest_address
                        && address - mapping.guest_address < mapping.length as u64
                })
            })
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    pub(crate) fn is_blob_mapping_address(address: u64) -> bool {
        (HOST_VISIBLE_START..HOST_VISIBLE_START + HOST_VISIBLE_LENGTH).contains(&address)
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn response_has_predecessor(&self, index: usize) -> bool {
        let timeline = self.pending_renderer_completions[index].timeline();
        if self
            .pending_presenter_completions
            .values()
            .flatten()
            .any(|pending| {
                pending.continues_renderer_timeline && header_timeline(pending.header) == timeline
            })
        {
            return true;
        }
        for earlier in self.pending_renderer_completions.iter().take(index) {
            if earlier.timeline() == timeline {
                return true;
            }
        }
        false
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[allow(clippy::too_many_lines)] // One deferred descriptor's renderer/presenter state transition.
    fn service_renderer_completion(
        &mut self,
        index: usize,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<bool> {
        let pending = &mut self.pending_renderer_completions[index];
        let expected_policy = if pending.presentation.is_some() {
            FenceRetirementPolicy::PresentationReadiness
        } else {
            FenceRetirementPolicy::DeferredGuestResponse
        };
        if pending.retirement.policy() != expected_policy {
            bail!("renderer completion carries a mismatched fence retirement policy");
        }
        let context_lost = self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.lost_contexts.contains(&pending.header.context_id));
        let mut response_failed = if self.graphics_failed || context_lost || pending.context_lost {
            true
        } else if pending.fence_ready {
            false
        } else {
            let graphics = self
                .graphics
                .as_ref()
                .context("accelerated renderer disappeared with a pending fence")?;
            match pending.retirement.poll(&graphics.renderer) {
                Ok(status) if status.permits_new_presentation() => {
                    if pending.retirement.take_wait_end() {
                        emit_renderer_activity(
                            pending.header.context_id,
                            limen_core::RendererActivityKind::Resumed,
                            String::new(),
                            pending.header.ring_index,
                            pending.header.fence_id,
                            pending.command,
                        );
                    }
                    pending.fence_ready = true;
                    false
                }
                Ok(FenceRetirementStatus::Pending) => {
                    if pending.retirement.take_long_wait(Instant::now()) {
                        emit_renderer_activity(
                            pending.header.context_id,
                            limen_core::RendererActivityKind::Waiting,
                            String::new(),
                            pending.header.ring_index,
                            pending.header.fence_id,
                            pending.command,
                        );
                        eprintln!(
                            "LIMEN_RENDERER_WAIT:context={} ring={} fence={} command={:#x}; still waiting, guest response remains pending",
                            pending.header.context_id,
                            pending.header.ring_index,
                            pending.header.fence_id,
                            pending.command
                        );
                    }
                    return Ok(false);
                }
                Ok(FenceRetirementStatus::Complete) => {
                    unreachable!("completed renderer fences permit presentation")
                }
                Err(error) => {
                    eprintln!("virtio-gpu renderer fence retirement failed: {error:#}");
                    true
                }
            }
        };

        if let Some(PendingPresentation::Gfxstream {
            token, generation, ..
        }) = &pending.presentation
            && self.blob_scanout.as_ref().is_none_or(|scanout| {
                scanout.resource_id != token.resource || scanout.generation != *generation
            })
        {
            response_failed = true;
        }
        if !response_failed
            && let Some(PendingPresentation::Gfxstream {
                token,
                source,
                layout,
                generation,
                started,
            }) = &pending.presentation
        {
            let token = *token;
            let resource_id = token.resource;
            let signal = self.source_read_wakeup.clone();
            let result = self
                .graphics
                .as_ref()
                .context("renderer disappeared")?
                .image_api
                .as_ref()
                .context("gfxstream acquisition disabled")?
                .present(
                    token,
                    *source,
                    *layout,
                    self.frame_sink.as_mut(),
                    move || {
                        signal.wake();
                    },
                );
            match result {
                Ok(None) => return Ok(false), // Retry only on the renderer's callback wakeup.
                Ok(Some(completion)) => {
                    let read = SourceRead {
                        producer: token.producer,
                        completion,
                        resource_id,
                        generation: *generation,
                        started: *started,
                        mapping: None,
                        _handle: None,
                    };
                    let pending = self
                        .pending_renderer_completions
                        .remove(index)
                        .expect("observed pending release");
                    self.pending_presenter_completions
                        .entry(resource_id)
                        .or_default()
                        .push(PendingPresenterCompletion {
                            header: pending.header,
                            read,
                            continues_renderer_timeline: false,
                            head: pending.head,
                            writable: pending.writable,
                            response: pending.response,
                            error_response: pending.error_response,
                        });
                    self.flush_count = self.flush_count.saturating_add(1);
                    self.note_presentation();
                    return Ok(true);
                }
                Err(error) => {
                    eprintln!("gfxstream scanout acquisition/presentation failed: {error:#}");
                    response_failed = true;
                }
            }
        }
        let mut pending = self
            .pending_renderer_completions
            .remove(index)
            .expect("pending fence was observed above");
        if pending.retirement.take_wait_end() {
            emit_renderer_activity(
                pending.header.context_id,
                limen_core::RendererActivityKind::Resumed,
                String::new(),
                pending.header.ring_index,
                pending.header.fence_id,
                pending.command,
            );
        }
        if let Some(started) = pending.profile_started {
            crate::profiling::observe("renderer.deferred_fence_retirement", started.elapsed(), 0);
        }
        if !response_failed
            && let Some(PendingPresentation::Classic(presentation)) = pending.presentation
        {
            let waited = presentation.fence_started_at.elapsed();
            self.record_classic_fence_wait(waited);
            self.last_frame_checksum = None;
            let still_active = self
                .scanout
                .is_some_and(|scanout| scanout.resource_id == presentation.resource_id)
                && self
                    .graphics
                    .as_ref()
                    .and_then(|graphics| graphics.classic_resources.get(&presentation.resource_id))
                    .is_some_and(|resource| {
                        resource.scanout_generation == presentation.frame.source_generation
                    });
            let source_read = self
                .frame_sink
                .supports_classic_source_release()
                .then(|| SourceReadCompletion::new(self.source_read_wakeup.clone()));
            let result = if !still_active {
                Ok(None)
            } else if let Some(completion) = &source_read {
                self.frame_sink
                    .present_metal_with_release(presentation.frame, completion.clone())
                    .map(Some)
            } else {
                self.frame_sink.present_metal(presentation.frame).map(Some)
            };
            match result {
                Ok(None) => {}
                Ok(Some(receipt)) => {
                    self.flush_count = self.flush_count.saturating_add(1);
                    self.note_presentation();
                    if receipt.frame_number <= 2 {
                        eprintln!(
                            "virtio-gpu presented classic 3D frame {}: resource={}, texture={}x{}, fence_wait_us={}, sink_clock_us={}",
                            receipt.frame_number,
                            presentation.resource_id,
                            presentation.frame.width,
                            presentation.frame.height,
                            waited.as_micros(),
                            receipt.enqueued_after.as_micros()
                        );
                    }
                    if let Some(completion) = source_read {
                        self.pending_presenter_completions
                            .entry(presentation.resource_id)
                            .or_default()
                            .push(PendingPresenterCompletion {
                                header: pending.header,
                                read: SourceRead {
                                    producer: presentation.producer,
                                    completion,
                                    resource_id: presentation.resource_id,
                                    generation: presentation.frame.source_generation,
                                    started: Instant::now(),
                                    mapping: None,
                                    _handle: Some(presentation.handle),
                                },
                                continues_renderer_timeline: true,
                                head: pending.head,
                                writable: pending.writable,
                                response: pending.response,
                                error_response: pending.error_response,
                            });
                        return Ok(true);
                    }
                }
                Err(error) => {
                    eprintln!(
                        "virtio-gpu classic 3D Metal presentation failed resource={}: {error:#}",
                        presentation.resource_id
                    );
                    response_failed = true;
                }
            }
        }
        let response = if response_failed {
            &pending.error_response
        } else {
            &pending.response
        };
        write_descriptors(memory, &pending.writable, response)?;
        let written = response
            .len()
            .try_into()
            .context("virtio-gpu deferred response length exceeds u32")?;
        self.complete_chain(CONTROL_QUEUE, pending.head, written, memory)?;
        if let Ok((_, header)) = parse_header(response) {
            crate::virgl::trace_context_fence(
                "response",
                header.context_id,
                u32::from(header.ring_index),
                header.fence_id,
                usize::from(response_failed),
            );
        }
        Ok(true)
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn reset_renderer(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        self.blob_scanout = None;
        // Reset owns the mapping teardown. Late callbacks must not restore
        // permissions at addresses a subsequent device generation may reuse.
        for read in &mut self.cancelled_source_reads {
            read.mapping = None;
        }
        let Some(graphics) = self.graphics.as_mut() else {
            return Ok(());
        };
        // Revoke every guest alias, then release renderer mappings while the
        // native resources still own them. Native reset destroys contexts and
        // resources without unmapping, so it must come last. Reset/shutdown
        // never acknowledge the cancelled responses.
        let renderer = &graphics.renderer;
        let release = reset::release_for_reset(
            &mut graphics.resources,
            |mapping| memory.unmap_external(mapping.guest_address, mapping.length),
            |resource_id| renderer.unmap_resource(resource_id),
        );
        if !release.native_reset_is_safe() {
            // Fail closed: keep every record, charge and native resource so the
            // guest-reachable backing stays valid and teardown can retry.
            bail!(
                "virtio-gpu reset could not revoke guest mappings ({release}); renderer reset withheld"
            );
        }
        for resource_id in &release.renderer_retained {
            if let Some(resource) = graphics.resources.remove(resource_id) {
                eprintln!(
                    "virtio-gpu reset leaves renderer mapping of resource {resource_id} live; keeping {} host bytes charged",
                    resource.allocation.bytes()
                );
                graphics.leaked_mappings.push(resource.allocation);
            }
        }
        graphics.renderer.reset();
        graphics.resources.clear();
        graphics.classic_resources.clear();
        graphics.contexts.clear();
        graphics.classic_contexts.clear();
        graphics.context_policy = context_policy::ContextPolicy::new(
            &std::env::var("LIMEN_DESKTOP_CONTEXT_NAMES").unwrap_or_default(),
        );
        graphics.lost_contexts.clear();
        graphics.gfxstream_contexts.clear();
        let leaked_bytes: u64 = graphics
            .leaked_mappings
            .iter()
            .map(budget::Reservation::bytes)
            .sum();
        eprintln!(
            "virtio-gpu renderer reset: {release}, leaked_mappings={} ({leaked_bytes} bytes); {}",
            graphics.leaked_mappings.len(),
            self.budget.report(None)
        );
        Ok(())
    }

    /// Configure the aggregate GPU budget before the first guest command.
    pub(crate) fn set_guest_memory_budget(&mut self, guest_bytes: u64) -> Result<()> {
        if !self.budget.is_empty() {
            bail!("cannot replace a GPU budget while resources are live");
        }
        let limits = budget::host_limits(guest_bytes).context("read host memory for GPU budget")?;
        eprintln!(
            "virtio-gpu host resource budget: bytes={}, resources={}, contexts={}, backing_entries={}",
            limits.bytes, limits.resources, limits.contexts, limits.backing_entries
        );
        self.budget = budget::Budget::new(limits);
        Ok(())
    }

    fn resource_id_is_live(&self, resource_id: u32) -> bool {
        if self.resources.contains_key(&resource_id) {
            return true;
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self.graphics.as_ref().is_some_and(|graphics| {
            graphics.resources.contains_key(&resource_id)
                || graphics.classic_resources.contains_key(&resource_id)
        }) {
            return true;
        }
        false
    }

    fn create_resource(&mut self, request: &[u8]) -> u32 {
        let Some(resource_id) = get_u32(request, 24) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let (Some(format), Some(width), Some(height)) = (
            get_u32(request, 28),
            get_u32(request, 32),
            get_u32(request, 36),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if resource_id == 0
            || self.resource_id_is_live(resource_id)
            || width == 0
            || height == 0
            || !SUPPORTED_FORMATS.contains(&format)
        {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let Some(byte_len) = resource_byte_len(width, height) else {
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let Some(reservation) = self.budget.resource(byte_len as u64) else {
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let mut pixels = Vec::new();
        if pixels.try_reserve_exact(byte_len).is_err() {
            return RESP_ERR_OUT_OF_MEMORY;
        }
        pixels.resize(byte_len, 0);
        self.resources.insert(
            resource_id,
            Resource {
                format,
                width,
                height,
                pixels,
                backing: Vec::new(),
                _budget: reservation,
                backing_budget: None,
            },
        );
        RESP_OK_NODATA
    }

    #[allow(unused_variables)]
    fn unref_resource(&mut self, memory: &mut impl GuestAddressSpace, request: &[u8]) -> u32 {
        let Some(resource_id) = get_u32(request, 24) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.resources.contains_key(&resource_id))
        {
            let response = self.unref_blob(memory, resource_id);
            return if response == RESP_OK_NODATA {
                self.clear_released_cursor(resource_id)
            } else {
                response
            };
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.classic_resources.contains_key(&resource_id))
        {
            let was_scanout = self
                .scanout
                .is_some_and(|scanout| scanout.resource_id == resource_id);
            {
                let graphics = self.graphics.as_mut().expect("validated graphics state");
                let _resource = graphics.classic_resources.remove(&resource_id);
                graphics.renderer.unref_resource(resource_id);
                if graphics.trace_classic_resources {
                    eprintln!("virtio-gpu classic resource unref: resource={resource_id}");
                }
            }
            if was_scanout {
                self.scanout = None;
                if let Err(error) = self.frame_sink.clear() {
                    eprintln!("virtio-gpu could not clear released classic 3D scanout: {error:#}");
                    return RESP_ERR_UNSPEC;
                }
            }
            return RESP_OK_NODATA;
        }
        if self.resources.remove(&resource_id).is_none() {
            return RESP_ERR_INVALID_RESOURCE_ID;
        }
        if self
            .scanout
            .is_some_and(|scanout| scanout.resource_id == resource_id)
        {
            self.scanout = None;
        }
        self.clear_released_cursor(resource_id)
    }

    fn clear_released_cursor(&mut self, resource_id: u32) -> u32 {
        if self.cursor.resource_id == resource_id {
            self.cursor = CursorState::default();
            if let Err(error) = self.frame_sink.clear_cursor() {
                eprintln!("virtio-gpu could not clear released cursor: {error:#}");
                return RESP_ERR_UNSPEC;
            }
        }
        RESP_OK_NODATA
    }

    fn attach_backing(&mut self, memory: &impl GuestAddressSpace, request: &[u8]) -> u32 {
        #[cfg(not(all(target_os = "macos", feature = "venus")))]
        let _ = memory;
        let (Some(resource_id), Some(entry_count)) = (get_u32(request, 24), get_u32(request, 28))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Ok(entry_count) = usize::try_from(entry_count) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if entry_count == 0 || entry_count > MAX_BACKING_ENTRIES {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let Some(expected) = entry_count
            .checked_mul(16)
            .and_then(|bytes| 32_usize.checked_add(bytes))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if request.len() < expected {
            return RESP_ERR_INVALID_PARAMETER;
        }

        let Some(backing_reservation) = self.budget.backing(entry_count) else {
            return RESP_ERR_OUT_OF_MEMORY;
        };
        let mut entries = Vec::with_capacity(entry_count);
        let mut total = 0_u64;
        for index in 0..entry_count {
            let offset = 32 + index * 16;
            let (Some(address), Some(length)) =
                (get_u64(request, offset), get_u32(request, offset + 8))
            else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            if address == 0 || length == 0 {
                return RESP_ERR_INVALID_PARAMETER;
            }
            let Some(next_total) = total.checked_add(u64::from(length)) else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            total = next_total;
            entries.push(MemoryEntry { address, length });
        }

        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.classic_resources.contains_key(&resource_id))
        {
            let graphics = self.graphics.as_mut().expect("validated graphics state");
            let resource = graphics
                .classic_resources
                .get_mut(&resource_id)
                .expect("validated classic resource");
            if !resource.backing.is_empty() {
                return RESP_ERR_INVALID_PARAMETER;
            }
            let mut iovecs = Vec::with_capacity(entries.len());
            for entry in &entries {
                let Ok(length) = usize::try_from(entry.length) else {
                    return RESP_ERR_INVALID_PARAMETER;
                };
                let Ok(host_address) = memory.host_address(entry.address, length) else {
                    return RESP_ERR_INVALID_PARAMETER;
                };
                iovecs.push(GuestIovec {
                    host_address,
                    length,
                });
            }
            if let Err(error) = graphics.renderer.attach_backing(resource_id, &iovecs) {
                eprintln!("virtio-gpu could not attach classic 3D backing: {error:#}");
                return RESP_ERR_UNSPEC;
            }
            resource.backing = entries;
            resource.backing_budget = Some(backing_reservation);
            return RESP_OK_NODATA;
        }

        let Some(resource) = self.resources.get_mut(&resource_id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if !resource.backing.is_empty() || total < resource.byte_len() as u64 {
            return RESP_ERR_INVALID_PARAMETER;
        }
        resource.backing = entries;
        resource.backing_budget = Some(backing_reservation);
        RESP_OK_NODATA
    }

    fn detach_backing(&mut self, request: &[u8]) -> u32 {
        let Some(resource_id) = get_u32(request, 24) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.classic_resources.contains_key(&resource_id))
        {
            let graphics = self.graphics.as_mut().expect("validated graphics state");
            let resource = graphics
                .classic_resources
                .get_mut(&resource_id)
                .expect("validated classic resource");
            if resource.backing.is_empty() {
                return RESP_ERR_INVALID_PARAMETER;
            }
            if let Err(error) = graphics.renderer.detach_backing(resource_id) {
                eprintln!("virtio-gpu could not detach classic 3D backing: {error:#}");
                return RESP_ERR_UNSPEC;
            }
            resource.backing.clear();
            resource.backing_budget = None;
            return RESP_OK_NODATA;
        }
        let Some(resource) = self.resources.get_mut(&resource_id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if resource.backing.is_empty() {
            return RESP_ERR_INVALID_PARAMETER;
        }
        resource.backing.clear();
        resource.backing_budget = None;
        RESP_OK_NODATA
    }

    fn transfer_to_host(&mut self, memory: &impl GuestAddressSpace, request: &[u8]) -> u32 {
        let (Some(rectangle), Some(offset), Some(resource_id)) = (
            parse_rectangle(request, 24),
            get_u64(request, 40),
            get_u32(request, 48),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let Some(resource) = self.resources.get_mut(&resource_id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if resource.backing.is_empty() || !resource.rectangle_is_valid(rectangle) {
            return RESP_ERR_INVALID_PARAMETER;
        }
        let stride = usize::try_from(resource.width)
            .ok()
            .and_then(|width| width.checked_mul(BYTES_PER_PIXEL));
        let row_bytes = usize::try_from(rectangle.width)
            .ok()
            .and_then(|width| width.checked_mul(BYTES_PER_PIXEL));
        let (Some(stride), Some(row_bytes)) = (stride, row_bytes) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        for row in 0..rectangle.height {
            let Some(source_offset) = offset.checked_add(u64::from(row) * stride as u64) else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            let destination = (rectangle.y as usize + row as usize)
                .checked_mul(stride)
                .and_then(|start| start.checked_add(rectangle.x as usize * BYTES_PER_PIXEL));
            let Some(destination) = destination else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            if read_backing(
                memory,
                &resource.backing,
                source_offset,
                &mut resource.pixels[destination..destination + row_bytes],
            )
            .is_err()
            {
                return RESP_ERR_INVALID_PARAMETER;
            }
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn clear_classic_scanout_handles(&mut self) {
        if let Some(graphics) = self.graphics.as_mut() {
            for resource in graphics.classic_resources.values_mut() {
                resource.scanout_handle = None;
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn select_classic_scanout(&mut self, rectangle: Rectangle, resource_id: u32) -> Option<u32> {
        let graphics = self.graphics.as_ref()?;
        let resource = graphics.classic_resources.get(&resource_id)?;
        if !resource.rectangle_is_valid(rectangle) {
            return Some(RESP_ERR_INVALID_PARAMETER);
        }

        let (handle, native_width, native_height) = match graphics
            .renderer
            .create_classic_scanout_handle(resource_id)
        {
            Ok(scanout) => scanout,
            Err(error) => {
                eprintln!(
                    "virtio-gpu could not create classic 3D scanout handle for resource {resource_id}: {error:#}"
                );
                return Some(RESP_ERR_UNSPEC);
            }
        };

        let generation = self.classic_scanout_generation.saturating_add(1);
        self.classic_scanout_generation = generation;
        let graphics = self.graphics.as_mut().expect("validated graphics state");
        for resource in graphics.classic_resources.values_mut() {
            resource.scanout_handle = None;
        }
        let resource = graphics
            .classic_resources
            .get_mut(&resource_id)
            .expect("validated classic resource");
        if resource.width != native_width || resource.height != native_height {
            eprintln!(
                "virtio-gpu classic scanout size mismatch: resource={resource_id}, guest={}x{}, renderer={}x{}",
                resource.width, resource.height, native_width, native_height
            );
            return Some(RESP_ERR_UNSPEC);
        }
        resource.scanout_handle = Some(Rc::new(handle));
        resource.scanout_generation = generation;

        self.scanout = Some(Scanout {
            resource_id,
            rectangle,
        });
        self.blob_scanout = None;
        if graphics.trace_classic_resources || generation <= 2 {
            eprintln!(
                "virtio-gpu selected classic 3D scanout: resource={resource_id}, {}x{}+{},{}",
                rectangle.width, rectangle.height, rectangle.x, rectangle.y
            );
        }
        Some(RESP_OK_NODATA)
    }
    fn set_scanout(&mut self, request: &[u8]) -> u32 {
        let (Some(rectangle), Some(scanout_id), Some(resource_id)) = (
            parse_rectangle(request, 24),
            get_u32(request, 40),
            get_u32(request, 44),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if scanout_id != 0 {
            return RESP_ERR_INVALID_SCANOUT_ID;
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if graphics_trace_enabled() {
            eprintln!(
                "virtio-gpu scanout request: resource={resource_id}, {}x{}+{},{}",
                rectangle.width, rectangle.height, rectangle.x, rectangle.y
            );
        }
        if resource_id == 0 {
            self.scanout = None;
            #[cfg(all(target_os = "macos", feature = "venus"))]
            {
                self.blob_scanout = None;
                self.clear_classic_scanout_handles();
            }
            if let Err(error) = self.frame_sink.clear() {
                eprintln!("virtio-gpu could not clear scanout: {error:#}");
                return RESP_ERR_UNSPEC;
            }
            eprintln!("virtio-gpu cleared scanout");
            return RESP_OK_NODATA;
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if let Some(response) = self.select_classic_scanout(rectangle, resource_id) {
            return response;
        }

        let Some(resource) = self.resources.get(&resource_id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if !resource.rectangle_is_valid(rectangle) {
            return RESP_ERR_INVALID_PARAMETER;
        }
        self.scanout = Some(Scanout {
            resource_id,
            rectangle,
        });
        #[cfg(all(target_os = "macos", feature = "venus"))]
        {
            self.blob_scanout = None;
            self.clear_classic_scanout_handles();
        }
        RESP_OK_NODATA
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    /// Starts a fence that must retire before the scanout texture is sampled.
    ///
    /// `SUBMIT_3D` only makes vrend *issue* the guest's GL calls; they sit in
    /// the renderer's command buffer until something submits them. Sampling
    /// the scanout texture before then reads a half-drawn frame, which shows
    /// up as flat regions with tile-aligned edges — worst under pointer
    /// motion, when Xorg floods small damage flushes. The fence is polled by
    /// the coordinator; this function never waits for GPU completion itself.
    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn begin_classic_rendering_retirement(&mut self) -> Result<Option<FenceRetirement>> {
        let Some(context_id) = self.classic_render_context else {
            return Ok(None);
        };
        let fence_id = self
            .scanout_fence_id
            .wrapping_add(1)
            .max(SCANOUT_FENCE_ID_BASE);
        self.scanout_fence_id = fence_id;
        let Some(graphics) = self.graphics.as_ref() else {
            return Ok(None);
        };
        if !graphics.contexts.contains_key(&context_id) {
            self.classic_render_context = None;
            return Ok(None);
        }
        let fence = graphics
            .renderer
            .create_fence(context_id, 0, fence_id, false)
            .with_context(|| {
                format!("could not create classic 3D presentation fence for context {context_id}")
            })?;
        Ok(Some(FenceRetirement::new(
            fence,
            FenceRetirementPolicy::PresentationReadiness,
        )))
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn record_classic_fence_wait(&mut self, waited: Duration) {
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        crate::profiling::observe("present.classic_producer_fence", waited, 0);
        if waited >= SCANOUT_FENCE_STALL_THRESHOLD {
            self.scanout_fence_stalls = self.scanout_fence_stalls.saturating_add(1);
            self.scanout_fence_stall_us = self
                .scanout_fence_stall_us
                .saturating_add(waited.as_micros());
            let trace = *TRACE.get_or_init(|| std::env::var_os("LIMEN_GRAPHICS_TRACE").is_some());
            if trace {
                eprintln!(
                    "virtio-gpu waited for classic 3D rendering: stalls={}, this_wait_us={}, mean_wait_us={}",
                    self.scanout_fence_stalls,
                    waited.as_micros(),
                    self.scanout_fence_stall_us / u128::from(self.scanout_fence_stalls),
                );
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn classic_scanout_frame(
        &self,
        rectangle: Rectangle,
        resource_id: u32,
        started: Instant,
    ) -> std::result::Result<Option<(MetalFrame, Rc<MetalScanoutHandle>)>, u32> {
        let Some(scanout) = self
            .scanout
            .filter(|scanout| scanout.resource_id == resource_id)
        else {
            // Off-screen DRI3 pixmaps are flushed routinely. They only need
            // host presentation after KMS selects them as the active scanout.
            return Ok(None);
        };

        let Some(graphics) = self.graphics.as_ref() else {
            return Err(RESP_ERR_INVALID_RESOURCE_ID);
        };
        let Some(resource) = graphics.classic_resources.get(&resource_id) else {
            return Err(RESP_ERR_INVALID_RESOURCE_ID);
        };
        if !resource.rectangle_is_valid(rectangle) {
            return Err(RESP_ERR_INVALID_PARAMETER);
        }
        let Some(handle) = resource.scanout_handle.as_ref() else {
            eprintln!(
                "virtio-gpu classic 3D resource {resource_id} is active without a retained scanout handle"
            );
            return Err(RESP_ERR_UNSPEC);
        };

        let source_right = scanout.rectangle.x.checked_add(scanout.rectangle.width);
        let source_bottom = scanout.rectangle.y.checked_add(scanout.rectangle.height);
        if source_right.is_none_or(|right| right > resource.width)
            || source_bottom.is_none_or(|bottom| bottom > resource.height)
        {
            eprintln!(
                "virtio-gpu classic scanout exceeds native texture: resource={resource_id}, texture={}x{}, source={}x{}+{},{}",
                resource.width,
                resource.height,
                scanout.rectangle.width,
                scanout.rectangle.height,
                scanout.rectangle.x,
                scanout.rectangle.y
            );
            return Err(RESP_ERR_INVALID_PARAMETER);
        }

        Ok(Some((
            MetalFrame {
                texture: handle.as_ptr(),
                width: resource.width,
                height: resource.height,
                source: scanout.rectangle.into(),
                flush_received_at: started,
                path: MetalFramePath::ClassicVirgl,
                source_generation: resource.scanout_generation,
            },
            Rc::clone(handle),
        )))
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn flush_classic_resource(
        &mut self,
        rectangle: Rectangle,
        resource_id: u32,
        deferred_renderer_work: &mut Option<DeferredRendererWork>,
    ) -> u32 {
        let started = Instant::now();
        let (frame, handle) = match self.classic_scanout_frame(rectangle, resource_id, started) {
            Ok(Some(frame)) => frame,
            Ok(None) => return RESP_OK_NODATA,
            Err(response) => return response,
        };
        let texture_width = frame.width;
        let texture_height = frame.height;
        match self.begin_classic_rendering_retirement() {
            Ok(Some(retirement)) => {
                debug_assert!(deferred_renderer_work.is_none());
                *deferred_renderer_work = Some(DeferredRendererWork::Renderer {
                    retirement,
                    presentation: Some(PendingPresentation::Classic(PendingClassicPresentation {
                        resource_id,
                        producer: self
                            .classic_render_context
                            .expect("classic fence has a producer"),
                        handle,
                        frame,
                        fence_started_at: started,
                    })),
                });
                return RESP_OK_NODATA;
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!(
                    "virtio-gpu refused to present unfinished classic 3D resource {resource_id}: {error:#}"
                );
                return RESP_ERR_UNSPEC;
            }
        }

        self.last_frame_checksum = None;
        match self.frame_sink.present_metal(frame) {
            Ok(receipt) => {
                self.flush_count = self.flush_count.saturating_add(1);
                self.note_presentation();
                if receipt.frame_number <= 2 {
                    eprintln!(
                        "virtio-gpu presented classic 3D frame {}: resource={resource_id}, texture={}x{}, enqueue_us={}, sink_clock_us={}",
                        receipt.frame_number,
                        texture_width,
                        texture_height,
                        started.elapsed().as_micros(),
                        receipt.enqueued_after.as_micros()
                    );
                }
                RESP_OK_NODATA
            }
            Err(error) => {
                eprintln!(
                    "virtio-gpu classic 3D Metal presentation failed resource={resource_id}: {error:#}"
                );
                RESP_ERR_UNSPEC
            }
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn has_classic_resource(&self, resource_id: u32) -> bool {
        self.graphics
            .as_ref()
            .is_some_and(|graphics| graphics.classic_resources.contains_key(&resource_id))
    }

    /// Arrival gaps at the device, before renderer/presenter work. This is an
    /// opt-in correctness diagnostic; host displayed FPS is a different clock.
    fn trace_flush_gap(&mut self, resource_id: u32) {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static INTERVALS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let intervals =
            *INTERVALS.get_or_init(|| std::env::var_os("LIMEN_GPU_FLUSH_INTERVALS").is_some());
        if !*ENABLED.get_or_init(|| std::env::var_os("LIMEN_GPU_FLUSH_GAPS").is_some())
            && !intervals
        {
            return;
        }
        let active = self
            .scanout
            .is_some_and(|scanout| scanout.resource_id == resource_id);
        #[cfg(all(target_os = "macos", feature = "venus"))]
        let active = active
            || self
                .blob_scanout
                .as_ref()
                .is_some_and(|scanout| scanout.resource_id == resource_id);
        if active {
            let now = Instant::now();
            if let Some(previous) = self.last_traced_flush.replace(now) {
                let gap = now.saturating_duration_since(previous);
                if intervals {
                    let unix_us = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_micros();
                    eprintln!(
                        "LIMEN_GPU_FLUSH_INTERVAL:resource={resource_id},interval_us={},unix_us={unix_us}",
                        gap.as_micros()
                    );
                }
                if gap > Duration::from_millis(100) {
                    eprintln!(
                        "LIMEN_GPU_FLUSH_GAP:resource={resource_id},gap_us={}",
                        gap.as_micros()
                    );
                }
            }
        }
    }

    #[allow(unused_variables)]
    fn flush_resource(
        &mut self,
        memory: &mut impl GuestAddressSpace,
        request: &[u8],
        deferred_renderer_work: &mut Option<DeferredRendererWork>,
    ) -> u32 {
        let (Some(rectangle), Some(resource_id)) =
            (parse_rectangle(request, 24), get_u32(request, 40))
        else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        self.trace_flush_gap(resource_id);
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if graphics_trace_enabled() {
            let active = self
                .scanout
                .is_some_and(|scanout| scanout.resource_id == resource_id);
            eprintln!(
                "virtio-gpu flush: resource={resource_id}, active={active}, {}x{}+{},{}",
                rectangle.width, rectangle.height, rectangle.x, rectangle.y
            );
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.resources.contains_key(&resource_id))
            && frame_detail_logged(self.flush_count)
        {
            eprintln!("virtio-gpu received blob flush: resource={resource_id}");
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self
            .graphics
            .as_ref()
            .is_some_and(|graphics| graphics.resources.contains_key(&resource_id))
        {
            return self.flush_blob(memory, request, resource_id, deferred_renderer_work);
        }
        #[cfg(all(target_os = "macos", feature = "venus"))]
        if self.has_classic_resource(resource_id) {
            return self.flush_classic_resource(rectangle, resource_id, deferred_renderer_work);
        }
        let Some(resource) = self.resources.get(&resource_id) else {
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if !resource.rectangle_is_valid(rectangle) {
            return RESP_ERR_INVALID_PARAMETER;
        }
        self.flush_count = self.flush_count.saturating_add(1);
        self.last_frame_checksum = Some(checksum(&resource.pixels) ^ u64::from(resource.format));
        let mut presented = false;
        if let Some(scanout) = self
            .scanout
            .filter(|scanout| scanout.resource_id == resource_id)
        {
            let Some(stride) = usize::try_from(resource.width)
                .ok()
                .and_then(|width| width.checked_mul(BYTES_PER_PIXEL))
            else {
                return RESP_ERR_INVALID_PARAMETER;
            };
            let started = Instant::now();
            let frame = CpuFrame {
                width: resource.width,
                height: resource.height,
                stride,
                format: resource.format,
                source: scanout.rectangle.into(),
                pixels: &resource.pixels,
                flush_received_at: started,
                path: PresentationPath::TwoDimensional,
            };
            match self.frame_sink.present_cpu(frame) {
                Ok(receipt) => {
                    presented = true;
                    if self.flush_count == 1 {
                        eprintln!(
                            "virtio-gpu presented frame {}: enqueue_us={}, sink_clock_us={}",
                            receipt.frame_number,
                            started.elapsed().as_micros(),
                            receipt.enqueued_after.as_micros(),
                        );
                    }
                }
                Err(error) => {
                    eprintln!("virtio-gpu presentation failed: {error:#}");
                    return RESP_ERR_UNSPEC;
                }
            }
        }
        if self.flush_count == 1 {
            self.log_first_cpu_frame(resource_id, resource);
        }
        if presented {
            self.note_presentation();
        }
        RESP_OK_NODATA
    }

    fn log_first_cpu_frame(&self, resource_id: u32, resource: &Resource) {
        let scanout = self
            .scanout
            .filter(|scanout| scanout.resource_id == resource_id)
            .map_or_else(
                || "detached".to_owned(),
                |scanout| {
                    format!(
                        "{}x{}+{},{}",
                        scanout.rectangle.width,
                        scanout.rectangle.height,
                        scanout.rectangle.x,
                        scanout.rectangle.y
                    )
                },
            );
        eprintln!(
            "virtio-gpu first frame: resource={resource_id}, format={}, {}x{}, scanout={scanout}, checksum={:#018x}",
            resource.format,
            resource.width,
            resource.height,
            self.last_frame_checksum
                .expect("checksum was just recorded")
        );
    }

    fn cursor_command(&mut self, command: u32, request: &[u8]) -> u32 {
        if !matches!(command, CMD_UPDATE_CURSOR | CMD_MOVE_CURSOR) {
            return RESP_ERR_UNSPEC;
        }
        let (Some(scanout_id), Some(x), Some(y)) = (
            get_u32(request, 24),
            get_u32(request, 28),
            get_u32(request, 32),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        if scanout_id != 0 {
            return RESP_ERR_INVALID_SCANOUT_ID;
        }
        if command == CMD_MOVE_CURSOR {
            let position = CursorPosition {
                x,
                y,
                ..self.cursor.position.unwrap_or_default()
            };
            // The guest may send a move on every display commit while the
            // cursor is stationary. Don't wake the presentation host for it.
            if self.cursor.position == Some(position) {
                return RESP_OK_NODATA;
            }
            if let Err(error) = self.frame_sink.move_cursor(position) {
                eprintln!("virtio-gpu could not move cursor: {error:#}");
                return RESP_ERR_UNSPEC;
            }
            self.cursor.position = Some(position);
            return RESP_OK_NODATA;
        }

        let (Some(resource_id), Some(hot_x), Some(hot_y)) = (
            get_u32(request, 40),
            get_u32(request, 44),
            get_u32(request, 48),
        ) else {
            return RESP_ERR_INVALID_PARAMETER;
        };
        let result = if resource_id == 0 {
            self.frame_sink.clear_cursor()
        } else if let Some(resource) = self.resources.get(&resource_id) {
            if resource.width != CURSOR_SIZE || resource.height != CURSOR_SIZE {
                return RESP_ERR_INVALID_PARAMETER;
            }
            self.frame_sink.update_cursor(CursorFrame {
                pixels: &resource.pixels,
                width: CURSOR_SIZE,
                height: CURSOR_SIZE,
                format: resource.format,
                x,
                y,
                hot_x,
                hot_y,
            })
        } else {
            #[cfg(all(target_os = "macos", feature = "venus"))]
            {
                let Some(graphics) = &self.graphics else {
                    return RESP_ERR_INVALID_RESOURCE_ID;
                };
                let Some(blob) = graphics.resources.get(&resource_id) else {
                    return RESP_ERR_INVALID_RESOURCE_ID;
                };
                let stride = CURSOR_SIZE as usize * BYTES_PER_PIXEL;
                let mut pixels = [0; CURSOR_SIZE as usize * CURSOR_SIZE as usize * BYTES_PER_PIXEL];
                if blob.blob_memory != BLOB_MEMORY_HOST_3D || blob.size != pixels.len() as u64 {
                    return RESP_ERR_INVALID_PARAMETER;
                }
                graphics
                    .renderer
                    .read_cursor_blob(resource_id, CURSOR_SIZE, stride, &mut pixels)
                    .and_then(|()| {
                        self.frame_sink.update_cursor(CursorFrame {
                            pixels: &pixels,
                            width: CURSOR_SIZE,
                            height: CURSOR_SIZE,
                            format: 1,
                            x,
                            y,
                            hot_x,
                            hot_y,
                        })
                    })
            }
            #[cfg(not(all(target_os = "macos", feature = "venus")))]
            return RESP_ERR_INVALID_RESOURCE_ID;
        };
        if let Err(error) = result {
            eprintln!("virtio-gpu could not update cursor resource {resource_id}: {error:#}");
            return RESP_ERR_UNSPEC;
        }
        self.cursor = CursorState {
            resource_id,
            position: (resource_id != 0).then_some(CursorPosition { x, y, hot_x, hot_y }),
        };
        RESP_OK_NODATA
    }
}

impl From<Rectangle> for PresentationRectangle {
    fn from(value: Rectangle) -> Self {
        Self {
            x: value.x,
            y: value.y,
            width: value.width,
            height: value.height,
        }
    }
}

enum CommandResponse {
    Header(u32),
    DisplayInfo,
    Edid,
    CapsetInfo {
        capset_id: u32,
        version: u32,
        size: u32,
    },
    Capset(Vec<u8>),
    #[cfg(all(target_os = "macos", feature = "venus"))]
    MapInfo(u32),
}

impl CommandResponse {
    fn is_success(&self) -> bool {
        match self {
            Self::Header(kind) => *kind == RESP_OK_NODATA,
            Self::DisplayInfo | Self::Edid | Self::CapsetInfo { .. } | Self::Capset(_) => true,
            #[cfg(all(target_os = "macos", feature = "venus"))]
            Self::MapInfo(_) => true,
        }
    }
}

fn parse_header(request: &[u8]) -> Result<(u32, ControlHeader)> {
    if request.len() < HEADER_BYTES {
        bail!("virtio-gpu request header is shorter than {HEADER_BYTES} bytes");
    }
    let command = get_u32(request, 0).expect("validated request header");
    let flags = get_u32(request, 4).expect("validated request header");
    if flags & !SUPPORTED_HEADER_FLAGS != 0 {
        bail!("virtio-gpu request contains unsupported flags {flags:#x}");
    }
    #[cfg(all(target_os = "macos", feature = "venus"))]
    if flags & FLAG_INFO_RING_INDEX != 0 && flags & FLAG_FENCE == 0 {
        bail!("virtio-gpu ring-index flag requires a fence");
    }
    Ok((
        command,
        ControlHeader {
            flags,
            fence_id: get_u64(request, 8).expect("validated request header"),
            context_id: get_u32(request, 16).expect("validated request header"),
            ring_index: request[20],
        },
    ))
}

#[cfg(all(target_os = "macos", feature = "venus"))]
fn serialized_response_is_success(response: &[u8]) -> bool {
    get_u32(response, 0).is_some_and(|kind| (0x1100..0x1200).contains(&kind))
}

fn response_header(response_type: u32, request: Option<ControlHeader>) -> Vec<u8> {
    let mut response = vec![0_u8; HEADER_BYTES];
    response[0..4].copy_from_slice(&response_type.to_le_bytes());
    if let Some(request) = request.filter(|request| request.flags & FLAG_FENCE != 0) {
        response[4..8].copy_from_slice(&FLAG_FENCE.to_le_bytes());
        response[8..16].copy_from_slice(&request.fence_id.to_le_bytes());
        response[16..20].copy_from_slice(&request.context_id.to_le_bytes());
        response[20] = request.ring_index;
    }
    response
}

fn display_info_response(header: ControlHeader, width: u32, height: u32) -> Vec<u8> {
    let mut response = response_header(RESP_OK_DISPLAY_INFO, Some(header));
    response.resize(HEADER_BYTES + 16 * 24, 0);
    response[32..36].copy_from_slice(&width.to_le_bytes());
    response[36..40].copy_from_slice(&height.to_le_bytes());
    response[40..44].copy_from_slice(&1_u32.to_le_bytes());
    response
}

fn capset_info_response(header: ControlHeader, capset_id: u32, version: u32, size: u32) -> Vec<u8> {
    let mut response = response_header(RESP_OK_CAPSET_INFO, Some(header));
    response.resize(40, 0);
    response[24..28].copy_from_slice(&capset_id.to_le_bytes());
    response[28..32].copy_from_slice(&version.to_le_bytes());
    response[32..36].copy_from_slice(&size.to_le_bytes());
    response
}

fn capset_response(header: ControlHeader, capset: &[u8]) -> Vec<u8> {
    let mut response = response_header(RESP_OK_CAPSET, Some(header));
    response.extend_from_slice(capset);
    response
}

#[cfg(all(target_os = "macos", feature = "venus"))]
fn map_info_response(header: ControlHeader, map_info: u32) -> Vec<u8> {
    let mut response = response_header(RESP_OK_MAP_INFO, Some(header));
    response.resize(32, 0);
    response[24..28].copy_from_slice(&map_info.to_le_bytes());
    response
}

#[cfg(all(target_os = "macos", feature = "venus"))]
fn context_destroy_id(request: &[u8]) -> Option<u32> {
    parse_header(request).ok().and_then(|(command, header)| {
        (command == CMD_CTX_DESTROY && header.context_id != 0).then_some(header.context_id)
    })
}

#[cfg(all(target_os = "macos", feature = "venus"))]
fn requires_renderer_fence(command: u32) -> bool {
    // Most accelerated commands mutate renderer bookkeeping synchronously and
    // are complete when their API call returns. Only submissions and 3D
    // transfers can leave work queued on a renderer context and therefore
    // need a callback-backed virtqueue completion. Blob RESOURCE_FLUSH uses
    // the presenter's source-read completion instead: a renderer fence added
    // after the flush cannot signal when Metal stopped reading shared backing.
    matches!(
        command,
        CMD_SUBMIT_3D | CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D
    )
}

fn resource_byte_len(width: u32, height: u32) -> Option<usize> {
    let bytes = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(BYTES_PER_PIXEL)?;
    (bytes <= MAX_RESOURCE_BYTES).then_some(bytes)
}

/// The complete producer pitch, including the final row's padding, must fit
/// inside the backing. Metal wraps that layout unchanged; the renderer checks
/// the selected device's linear alignment rather than guessing it here.
#[cfg(any(test, all(target_os = "macos", feature = "venus")))]
fn blob_scanout_byte_len(
    width: u32,
    height: u32,
    stride: u32,
    offset: u32,
    backing_size: u64,
) -> Option<usize> {
    let row_bytes = width.checked_mul(BYTES_PER_PIXEL_U32)?;
    if width == 0 || height == 0 || stride < row_bytes {
        return None;
    }
    let length = u64::from(height).checked_mul(u64::from(stride))?;
    let end = u64::from(offset).checked_add(length)?;
    (end <= backing_size)
        .then(|| usize::try_from(length).ok())
        .flatten()
}

#[cfg(all(target_os = "macos", feature = "venus"))]
fn align_up(value: usize, alignment: usize) -> Option<usize> {
    debug_assert!(alignment.is_power_of_two());
    value
        .checked_add(alignment - 1)
        .map(|rounded| rounded & !(alignment - 1))
}

fn parse_rectangle(bytes: &[u8], offset: usize) -> Option<Rectangle> {
    Some(Rectangle {
        x: get_u32(bytes, offset)?,
        y: get_u32(bytes, offset + 4)?,
        width: get_u32(bytes, offset + 8)?,
        height: get_u32(bytes, offset + 12)?,
    })
}

#[cfg(any(test, all(target_os = "macos", feature = "venus")))]
fn context_capset_is_supported(flags: u32, mut advertised: impl Iterator<Item = u32>) -> bool {
    let requested = flags & 0xff;
    requested == 0 || advertised.any(|id| id == requested)
}

fn get_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn get_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(offset..offset + 8)?.try_into().ok()?,
    ))
}

fn read_backing(
    memory: &impl GuestAddressSpace,
    entries: &[MemoryEntry],
    mut offset: u64,
    output: &mut [u8],
) -> Result<()> {
    let mut written = 0;
    for entry in entries {
        if offset >= u64::from(entry.length) {
            offset -= u64::from(entry.length);
            continue;
        }
        let available = u64::from(entry.length) - offset;
        let count = usize::try_from(available)
            .unwrap_or(usize::MAX)
            .min(output.len() - written);
        let address = entry
            .address
            .checked_add(offset)
            .context("virtio-gpu backing address overflows")?;
        memory.read(address, &mut output[written..written + count])?;
        written += count;
        offset = 0;
        if written == output.len() {
            return Ok(());
        }
    }
    bail!("virtio-gpu backing is too short for transfer")
}

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

fn descriptor_bytes(descriptors: &[Descriptor]) -> Result<usize> {
    descriptors.iter().try_fold(0_usize, |total, descriptor| {
        let length: usize = descriptor.length.try_into()?;
        let total = total
            .checked_add(length)
            .context("descriptor length overflow")?;
        if total > MAX_REQUEST_BYTES {
            bail!("virtio-gpu descriptor chain exceeds {MAX_REQUEST_BYTES} bytes");
        }
        Ok(total)
    })
}

fn read_descriptors(
    memory: &impl GuestAddressSpace,
    descriptors: &[Descriptor],
) -> Result<Vec<u8>> {
    let total = descriptor_bytes(descriptors)?;
    let mut result = Vec::with_capacity(total);
    for descriptor in descriptors {
        let length: usize = descriptor.length.try_into()?;
        let start = result.len();
        result.resize(start + length, 0);
        memory.read(descriptor.address, &mut result[start..])?;
    }
    Ok(result)
}

fn write_descriptors(
    memory: &mut impl GuestAddressSpace,
    descriptors: &[Descriptor],
    bytes: &[u8],
) -> Result<()> {
    let mut consumed = 0;
    for descriptor in descriptors {
        if consumed == bytes.len() {
            break;
        }
        let length: usize = descriptor.length.try_into()?;
        let count = length.min(bytes.len() - consumed);
        memory.write(descriptor.address, &bytes[consumed..consumed + count])?;
        consumed += count;
    }
    if consumed != bytes.len() {
        bail!("virtio-gpu response descriptors are too short");
    }
    Ok(())
}

fn read_config(config: &[u8], offset: u64, size: usize) -> Result<u64> {
    if !matches!(size, 1 | 2 | 4) || !offset.is_multiple_of(size as u64) {
        bail!("invalid virtio-gpu config access: offset={offset:#x}, size={size}");
    }
    let start: usize = offset
        .try_into()
        .context("config offset does not fit usize")?;
    let end = start.checked_add(size).context("config range overflows")?;
    if end > config.len() {
        bail!("virtio-gpu config read exceeds the device configuration");
    }
    let mut value = [0_u8; 8];
    value[..size].copy_from_slice(&config[start..end]);
    Ok(u64::from_le_bytes(value))
}

#[cfg(test)]
mod tests {
    #[test]
    fn context_creation_requires_an_advertised_capset() {
        use super::context_capset_is_supported;
        assert!(context_capset_is_supported(0, [1, 2, 4, 7].into_iter()));
        assert!(!context_capset_is_supported(3, [1, 2, 4, 7].into_iter()));
        assert!(context_capset_is_supported(3, [1, 2, 3, 4, 7].into_iter()));
        assert!(!context_capset_is_supported(
            255,
            [1, 2, 3, 4, 7].into_iter()
        ));
    }
    use super::*;

    #[test]
    fn source_completion_signals_once_and_keeps_the_first_result() {
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wakeup = SourceReadWakeup::default();
        let count = Arc::clone(&wakes);
        *wakeup.0.lock().unwrap() = Some(Box::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        let completion = SourceReadCompletion::new(wakeup);
        assert_eq!(completion.result(), None);
        completion.finish(true);
        completion.finish(false);
        assert_eq!(completion.result(), Some(true));
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn source_completion_reports_gpu_failure() {
        let completion = SourceReadCompletion::new(SourceReadWakeup::default());
        completion.finish(false);
        assert_eq!(completion.result(), Some(false));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn source_lease_release_precedes_visible_completion_and_wakeup() {
        let releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = releases.clone();
        let observed = releases.clone();
        let completion = SourceReadCompletion::with_before_finish(
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                true
            },
            move || assert_eq!(observed.load(Ordering::SeqCst), 1),
        );
        completion.finish(false);
        completion.finish(true);
        assert_eq!(completion.result(), Some(false));
        assert_eq!(releases.load(Ordering::SeqCst), 1);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn source_completion_is_pending_until_release_hook_returns() {
        let entered = Arc::new(std::sync::Barrier::new(2));
        let resume = Arc::new(std::sync::Barrier::new(2));
        let hook_entered = entered.clone();
        let hook_resume = resume.clone();
        let completion = SourceReadCompletion::with_before_finish(
            move || {
                hook_entered.wait();
                hook_resume.wait();
                true
            },
            || {},
        );
        let callback = completion.clone();
        let thread = std::thread::spawn(move || callback.finish(false));
        entered.wait();
        assert_eq!(completion.result(), None);
        completion.finish(true); // A duplicate cannot win while release runs.
        assert_eq!(completion.result(), None);
        resume.wait();
        thread.join().unwrap();
        assert_eq!(completion.result(), Some(false));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn source_lease_release_failure_cannot_publish_success() {
        let completion = SourceReadCompletion::with_before_finish(|| false, || {});
        completion.finish(true);
        assert_eq!(completion.result(), Some(false));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn gfxstream_source_read_parks_opaque_producer_and_duplicate_flush() {
        let mut gpu = GpuDevice::new();
        let completion = pending_presenter(&mut gpu);
        gpu.pending_presenter_completions.get_mut(&11).unwrap()[0]
            .read
            .producer = 9;
        // Even an opaque submission without a resource list must wait.
        let mut submit = request(CMD_SUBMIT_3D, 32);
        put_u32(&mut submit, 16, 9);
        assert!(gpu.control_command_blocked(&submit));
        put_u32(&mut submit, 16, 8);
        assert!(!gpu.control_command_blocked(&submit));
        let mut flush = request(CMD_RESOURCE_FLUSH, 48);
        put_u32(&mut flush, 40, 11);
        assert!(gpu.control_command_blocked(&flush));
        completion.finish(true);
        gpu.service_presenter_completion(&mut TestMemory::new())
            .unwrap();
        assert!(!gpu.control_command_blocked(&flush));
        put_u32(&mut submit, 16, 9);
        assert!(!gpu.control_command_blocked(&submit));
    }

    #[test]
    fn failed_graphics_session_rejects_commands_without_creating_resources() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let mut create = request(CMD_RESOURCE_CREATE_2D, 40);
        put_u32(&mut create, 24, 7);
        put_u32(&mut create, 28, 2);
        put_u32(&mut create, 32, 16);
        put_u32(&mut create, 36, 16);
        assert!(
            gpu.control_command(CMD_RESOURCE_CREATE_2D, &mut memory, &create)
                .is_success()
        );
        gpu.fail_graphics_session().unwrap();
        put_u32(&mut create, 24, 8);
        let result = gpu.control_command(CMD_RESOURCE_CREATE_2D, &mut memory, &create);
        assert!(matches!(result, CommandResponse::Header(RESP_ERR_UNSPEC)));
        assert_eq!(gpu.resources.len(), 1);
        assert!(gpu.resources.contains_key(&7));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn graphics_loss_returns_errors_without_releasing_pending_source_reads() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let source = pending_presenter(&mut gpu);
        let mut renderer = pending(7, 1, 90);
        renderer.head = 4;
        renderer.writable.push(Descriptor {
            address: MEMORY_BASE + 64,
            length: 24,
            writable: true,
        });
        gpu.pending_renderer_completions.push_back(renderer);
        gpu.fail_graphics_session().unwrap();
        gpu.fail_graphics_session().unwrap();
        assert_eq!(gpu.pending_presenter_completions.len(), 1);
        assert_eq!(gpu.pending_renderer_completions.len(), 1);
        assert!(gpu.cancelled_source_reads.is_empty());
        assert_eq!(source.result(), None);
        gpu.service_renderer_completions(&mut memory).unwrap();
        assert!(gpu.pending_renderer_completions.is_empty());
        assert_eq!(get_u32(&memory.0, 64), Some(RESP_ERR_UNSPEC));
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert_eq!(gpu.pending_presenter_completions.len(), 1);
        assert_eq!(get_u32(&memory.0, 0), Some(0));
        source.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(gpu.pending_presenter_completions.is_empty());
        assert_eq!(get_u32(&memory.0, 0), Some(RESP_ERR_UNSPEC));
    }

    #[test]
    fn guest_device_reset_cannot_revive_a_failed_graphics_session() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        gpu.fail_graphics_session().unwrap();
        gpu.reset(&mut memory).unwrap();
        let result = gpu.control_command(
            CMD_GET_DISPLAY_INFO,
            &mut memory,
            &request(CMD_GET_DISPLAY_INFO, 24),
        );
        assert!(matches!(result, CommandResponse::Header(RESP_ERR_UNSPEC)));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn graphics_failure_unblocks_held_mutations_as_errors() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 11);
        assert!(gpu.control_command_blocked(&unref));
        gpu.blocked_control_chains.push_back(BlockedControlChain {
            chain: DescriptorChain {
                head: 6,
                descriptors: Vec::new(),
            },
            request: unref.clone(),
        });
        gpu.fail_graphics_session().unwrap();
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 6);
        assert!(matches!(
            gpu.control_command(CMD_RESOURCE_UNREF, &mut memory, &unref),
            CommandResponse::Header(RESP_ERR_UNSPEC)
        ));
        assert_eq!(completion.result(), None);
        assert_eq!(gpu.pending_presenter_completions.len(), 1);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn pending_presenter(gpu: &mut GpuDevice) -> SourceReadCompletion {
        let queue = gpu.transport.queue_mut(CONTROL_QUEUE).unwrap();
        queue.set_size(8).unwrap();
        queue.set_descriptor_low(0x3000).unwrap();
        queue.set_driver_low(0x4000).unwrap();
        queue.set_device_low(0x5000).unwrap();
        queue.set_ready(1).unwrap();
        let completion = SourceReadCompletion::new(gpu.source_read_wakeup.clone());
        let header = ControlHeader {
            flags: FLAG_FENCE,
            fence_id: 41,
            context_id: 0,
            ring_index: 0,
        };
        gpu.pending_presenter_completions
            .entry(11)
            .or_default()
            .push(PendingPresenterCompletion {
                header,
                read: SourceRead {
                    producer: 0,
                    completion: completion.clone(),
                    resource_id: 11,
                    generation: 8,
                    started: Instant::now(),
                    mapping: None,
                    _handle: None,
                },
                continues_renderer_timeline: false,
                head: 3,
                writable: vec![Descriptor {
                    address: MEMORY_BASE,
                    length: 24,
                    writable: true,
                }],
                response: response_header(RESP_OK_NODATA, Some(header)),
                error_response: response_header(RESP_ERR_UNSPEC, Some(header)),
            });
        completion
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn presenter_response_and_resource_mutation_wait_for_source_read() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(gpu.has_pending_work());
        assert!(memory.0.iter().all(|byte| *byte == 0));
        for command in [
            CMD_SUBMIT_3D,
            CMD_RESOURCE_UNREF,
            CMD_RESOURCE_DETACH_BACKING,
            CMD_SET_SCANOUT_BLOB,
            CMD_RESOURCE_FLUSH,
        ] {
            let mut bytes = request(command, 96);
            put_u32(&mut bytes, 4, FLAG_FENCE);
            let offset = match command {
                CMD_RESOURCE_FLUSH => 40,
                CMD_SET_SCANOUT_BLOB => 44,
                _ => 24,
            };
            put_u32(&mut bytes, offset, 11);
            gpu.context_resources.entry(0).or_default().insert(11);
            assert!(gpu.control_command_blocked(&bytes));
        }
        completion.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert_eq!(get_u32(&memory.0, 0), Some(RESP_OK_NODATA));
        assert_eq!(get_u32(&memory.0, 4), Some(FLAG_FENCE));
        assert_eq!(get_u64(&memory.0, 8), Some(41));
        let mut used = [0; 12];
        memory.read(0x5000, &mut used).unwrap();
        assert_eq!(u16::from_le_bytes([used[2], used[3]]), 1);
        assert_eq!(get_u32(&used, 4), Some(3));
        assert!(!gpu.has_pending_work());
        assert!(!gpu.control_command_blocked(&request(CMD_SUBMIT_3D, 32)));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn presenter_failure_returns_an_error_instead_of_success() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        completion.finish(false);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert_eq!(get_u32(&memory.0, 0), Some(RESP_ERR_UNSPEC));
        assert_eq!(get_u64(&memory.0, 8), Some(41));
        assert!(gpu.pending_presenter_completions.is_empty());
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn pending_source_does_not_block_other_resources_or_contexts() {
        let mut gpu = GpuDevice::new();
        pending_presenter(&mut gpu);
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        gpu.context_resources.insert(8, BTreeSet::from([12]));

        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 12);
        assert!(!gpu.control_command_blocked(&unref));
        put_u32(&mut unref, 24, 11);
        assert!(gpu.control_command_blocked(&unref));

        let mut submit = request(CMD_SUBMIT_3D, 32);
        put_u32(&mut submit, 16, 8);
        assert!(!gpu.control_command_blocked(&submit));
        put_u32(&mut submit, 16, 7);
        assert!(gpu.control_command_blocked(&submit));
        assert!(!gpu.control_command_blocked(&request(CMD_GET_DISPLAY_INFO, 24)));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn submit_dependencies_borrow_large_context_resource_sets() {
        let mut gpu = GpuDevice::new();
        pending_presenter(&mut gpu);
        gpu.context_resources.insert(8, (1..=50_000).collect());
        for command in [CMD_SUBMIT_3D, CMD_CTX_DESTROY] {
            let mut submit = request(command, 32);
            put_u32(&mut submit, 16, 8);
            let deps = gpu.command_dependencies(&submit);
            assert_eq!(deps.all_resources_of, Some(8));
            assert!(deps.resource.is_none());
            // The dependency references the existing set, even with 50k
            // resources. Building it never allocates or walks that set.
            assert!(matches!(
                deps.resources_in(&gpu.context_resources),
                ResourceDependencies::Context(resources)
                    if std::ptr::eq(resources, std::ptr::from_ref(&gpu.context_resources[&8]))
            ));
            assert!(gpu.control_command_blocked(&submit));
            gpu.context_resources.get_mut(&8).unwrap().remove(&11);
            assert!(!gpu.control_command_blocked(&submit));
            gpu.context_resources.get_mut(&8).unwrap().insert(11);
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn pending_presenter_dependencies_include_a_separate_producer_context() {
        let contexts = BTreeMap::new();
        let presentation = CommandDependencies {
            context: Some(4),
            presentation_producer: Some(7),
            resource: Some(11),
            read_only: true,
            ..CommandDependencies::default()
        };
        for (context, conflicts) in [(4, true), (7, true), (9, false)] {
            let command = CommandDependencies {
                context: Some(context),
                ..CommandDependencies::default()
            };
            assert_eq!(command.conflicts(&presentation, &contexts), conflicts);
            assert_eq!(presentation.conflicts(&command, &contexts), conflicts);
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn read_only_scanout_commands_can_share_a_pending_source() {
        let mut gpu = GpuDevice::new();
        pending_presenter(&mut gpu);
        for (command, offset) in [
            (CMD_RESOURCE_FLUSH, 40),
            (CMD_SET_SCANOUT, 44),
            (CMD_SET_SCANOUT_BLOB, 44),
        ] {
            let mut bytes = request(command, 96);
            put_u32(&mut bytes, offset, 11);
            assert!(
                !gpu.control_command_blocked(&bytes),
                "read-only {command:#x}"
            );
        }
        let mut map = request(CMD_RESOURCE_MAP_BLOB, 40);
        put_u32(&mut map, 24, 11);
        assert!(gpu.control_command_blocked(&map));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn read_only_successor_can_bypass_a_read_held_on_another_fence() {
        let mut gpu = GpuDevice::new();
        pending_presenter(&mut gpu);
        let mut held_read = request(CMD_RESOURCE_FLUSH, 48);
        put_u32(&mut held_read, 4, FLAG_FENCE);
        put_u32(&mut held_read, 40, 11);
        let mut read = held_read.clone();
        put_u32(&mut read, 4, 0);
        let mut write = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut write, 24, 11);
        gpu.blocked_control_chains.extend([
            held_request(1, held_read),
            held_request(2, read),
            held_request(3, write),
        ]);
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 2);
        assert!(gpu.take_ready_control_chain().is_none());
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn last_reader_releases_cpu_mapping_and_resource_mutations() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let first = pending_presenter(&mut gpu);
        let second = SourceReadCompletion::new(gpu.source_read_wakeup.clone());
        let address = MEMORY_BASE + 0x8000;
        let mapping = BlobMapping {
            guest_address: address,
            length: 4096,
        };
        memory.1.insert(address, (4096, 1));
        gpu.pending_presenter_completions.get_mut(&11).unwrap()[0]
            .read
            .mapping = Some(mapping);
        let header = ControlHeader {
            flags: FLAG_FENCE | FLAG_INFO_RING_INDEX,
            context_id: 8,
            ring_index: 1,
            fence_id: 42,
        };
        gpu.pending_presenter_completions
            .get_mut(&11)
            .unwrap()
            .push(PendingPresenterCompletion {
                header,
                read: SourceRead {
                    producer: 0,
                    completion: second.clone(),
                    resource_id: 11,
                    generation: 8,
                    started: Instant::now(),
                    mapping: Some(mapping),
                    _handle: None,
                },
                continues_renderer_timeline: false,
                head: 4,
                writable: vec![Descriptor {
                    address: MEMORY_BASE + 0x100,
                    length: 24,
                    writable: true,
                }],
                response: response_header(RESP_OK_NODATA, Some(header)),
                error_response: response_header(RESP_ERR_UNSPEC, Some(header)),
            });
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 11);
        first.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert_eq!(gpu.pending_presenter_completions[&11].len(), 1);
        assert_eq!(get_u32(&memory.0, 0), Some(RESP_OK_NODATA));
        assert!(gpu.control_command_blocked(&unref));
        assert!(gpu.presenter_write_blocked(address));
        assert!(memory.write(address, &[1]).is_err());
        second.finish(false);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert_eq!(get_u32(&memory.0, 0x100), Some(RESP_ERR_UNSPEC));
        assert!(!gpu.control_command_blocked(&unref));
        assert!(!gpu.presenter_write_blocked(address));
        memory.write(address, &[1]).unwrap();
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn pending_source_orders_only_its_fence_timeline() {
        let mut gpu = GpuDevice::new();
        pending_presenter(&mut gpu);
        let mut query = request(CMD_GET_DISPLAY_INFO, 24);
        put_u32(&mut query, 4, FLAG_FENCE | FLAG_INFO_RING_INDEX);
        assert!(gpu.control_command_blocked(&query));
        query[20] = 1;
        assert!(!gpu.control_command_blocked(&query));
        query[20] = 0;
        put_u32(&mut query, 16, 7);
        assert!(!gpu.control_command_blocked(&query));
        put_u32(&mut query, 4, FLAG_FENCE);
        assert!(gpu.control_command_blocked(&query));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn held_request(head: u16, request: Vec<u8>) -> BlockedControlChain {
        BlockedControlChain {
            chain: DescriptorChain {
                head,
                descriptors: vec![],
            },
            request,
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn held_submit_orders_later_mutation_of_another_attached_resource() {
        let mut gpu = GpuDevice::new();
        let completion = pending_presenter(&mut gpu);
        gpu.context_resources.insert(7, BTreeSet::from([11, 12]));
        let mut submit = request(CMD_SUBMIT_3D, 32);
        put_u32(&mut submit, 16, 7);
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 12);
        gpu.blocked_control_chains.extend([
            held_request(1, submit),
            held_request(2, unref),
            held_request(3, request(CMD_GET_DISPLAY_INFO, 24)),
        ]);
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 3);
        assert!(gpu.take_ready_control_chain().is_none());
        completion.finish(true);
        gpu.service_presenter_completion(&mut TestMemory::new())
            .unwrap();
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 1);
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 2);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn retrying_oldest_chain_does_not_wait_for_its_own_successor() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        let mut query = request(CMD_GET_DISPLAY_INFO, 24);
        put_u32(&mut query, 4, FLAG_FENCE);
        let chain = DescriptorChain {
            head: 1,
            descriptors: vec![
                Descriptor {
                    address: MEMORY_BASE + 0x1000,
                    length: 24,
                    writable: false,
                },
                Descriptor {
                    address: MEMORY_BASE + 0x2000,
                    length: 512,
                    writable: true,
                },
            ],
        };
        memory.write(MEMORY_BASE + 0x1000, &query).unwrap();
        gpu.blocked_control_chains.push_back(BlockedControlChain {
            chain,
            request: query.clone(),
        });
        gpu.blocked_control_chains.push_back(held_request(2, query));
        assert!(gpu.take_ready_control_chain().is_none());
        completion.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        let oldest = gpu.take_ready_control_chain().unwrap();
        assert_eq!(oldest.head, 1);
        assert!(matches!(
            gpu.process_chain_ordered(CONTROL_QUEUE, &mut memory, &oldest, false)
                .unwrap(),
            ChainCompletion::Immediate(_)
        ));
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 2);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn existing_cpu_mapping_waits_until_actual_read_completion() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        let address = MEMORY_BASE + 0x8000;
        memory.1.insert(address, (4096, 3));
        memory.protect_external(address, 4096, 1).unwrap();
        gpu.pending_presenter_completions
            .get_mut(&11)
            .unwrap()
            .first_mut()
            .unwrap()
            .read
            .mapping = Some(BlobMapping {
            guest_address: address,
            length: 4096,
        });

        assert!(gpu.presenter_write_blocked(address));
        assert!(gpu.presenter_write_blocked(address + 4095));
        assert!(!gpu.presenter_write_blocked(address + 4096));
        assert!(memory.write(address, &[1]).is_err());
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(memory.write(address, &[1]).is_err());
        completion.finish(false);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(!gpu.presenter_write_blocked(address));
        memory.write(address, &[1]).unwrap();
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn cancellation_does_not_grant_cpu_reuse_before_callback() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        let address = MEMORY_BASE + 0x8000;
        memory.1.insert(address, (4096, 1));
        gpu.pending_presenter_completions
            .get_mut(&11)
            .unwrap()
            .first_mut()
            .unwrap()
            .read
            .mapping = Some(BlobMapping {
            guest_address: address,
            length: 4096,
        });
        gpu.cancel_presenter_response();
        assert!(gpu.presenter_write_blocked(address));
        assert!(memory.write(address, &[1]).is_err());
        completion.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(!gpu.presenter_write_blocked(address));
        memory.write(address, &[1]).unwrap();
        assert_eq!(get_u32(&memory.0, 0), Some(0));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn reset_callback_cannot_unprotect_a_reused_mapping() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        let address = MEMORY_BASE + 0x8000;
        gpu.pending_presenter_completions
            .get_mut(&11)
            .unwrap()
            .first_mut()
            .unwrap()
            .read
            .mapping = Some(BlobMapping {
            guest_address: address,
            length: 4096,
        });
        gpu.reset(&mut memory).unwrap();
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 11);
        assert!(!gpu.control_command_blocked(&unref));
        // Model a new generation mapping at the same address, protected by
        // its own reader. The old callback must leave this permission alone.
        memory.1.insert(address, (4096, 1));
        completion.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(memory.write(address, &[1]).is_err());
        assert_eq!(get_u32(&memory.0, 0), Some(0));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn context_ownership_tracks_creation_detach_unref_and_destroy() {
        let mut gpu = GpuDevice::new();
        let mut bytes = request(CMD_RESOURCE_CREATE_BLOB, 96);
        put_u32(&mut bytes, 24, 11);
        gpu.track_context_resources(CMD_RESOURCE_CREATE_BLOB, 7, &bytes);
        gpu.track_context_resources(CMD_CTX_ATTACH_RESOURCE, 8, &bytes);
        assert!(gpu.context_resources[&7].contains(&11));
        assert!(gpu.context_resources[&8].contains(&11));
        gpu.track_context_resources(CMD_CTX_DETACH_RESOURCE, 7, &bytes);
        assert!(!gpu.context_resources[&7].contains(&11));
        assert!(gpu.context_resources[&8].contains(&11));
        gpu.track_context_resources(CMD_RESOURCE_UNREF, 0, &bytes);
        assert!(!gpu.context_resources[&8].contains(&11));
        gpu.track_context_resources(CMD_CTX_DESTROY, 8, &bytes);
        assert!(!gpu.context_resources.contains_key(&8));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn reset_cancels_guest_response_and_retains_source_until_callback() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        gpu.reset(&mut memory).unwrap();
        assert!(gpu.pending_presenter_completions.is_empty());
        assert_eq!(gpu.cancelled_source_reads.len(), 1);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert_eq!(gpu.cancelled_source_reads.len(), 1);
        completion.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(gpu.cancelled_source_reads.is_empty());
        assert!(memory.0.iter().all(|byte| *byte == 0));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn source_timeout_keeps_backing_and_response_pending() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        gpu.pending_presenter_completions
            .get_mut(&11)
            .unwrap()
            .first_mut()
            .unwrap()
            .read
            .started = Instant::now().checked_sub(Duration::from_secs(3)).unwrap();
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(gpu.check_graphics_health().is_ok()); // Three seconds only warns.
        gpu.pending_presenter_completions.get_mut(&11).unwrap()[0]
            .read
            .started = Instant::now().checked_sub(Duration::from_secs(21)).unwrap();
        assert!(gpu.check_graphics_health().is_err());
        assert!(!gpu.pending_presenter_completions.is_empty());
        assert_eq!(completion.result(), None);
        assert!(memory.0.iter().all(|byte| *byte == 0));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn cancelled_read_timeout_still_fails_health_without_releasing_backing() {
        let mut gpu = GpuDevice::new();
        let completion = pending_presenter(&mut gpu);
        gpu.cancel_presenter_response();
        gpu.cancelled_source_reads[0].started =
            Instant::now().checked_sub(Duration::from_secs(3)).unwrap();
        assert!(gpu.check_graphics_health().is_ok());
        gpu.cancelled_source_reads[0].started =
            Instant::now().checked_sub(Duration::from_secs(21)).unwrap();
        assert!(gpu.check_graphics_health().is_err());
        assert_eq!(gpu.cancelled_source_reads.len(), 1);
        assert_eq!(completion.result(), None);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    fn pending(context_id: u32, ring_index: u8, fence_id: u64) -> PendingRendererCompletion {
        let header = ControlHeader {
            flags: FLAG_FENCE | FLAG_INFO_RING_INDEX,
            fence_id,
            context_id,
            ring_index,
        };
        PendingRendererCompletion {
            fence_ready: false,
            context_lost: false,
            dependencies: CommandDependencies {
                resource: Some(11),
                all_resources_of: None,
                context: Some(context_id),
                presentation_producer: None,
                timeline: fence_timeline(header),
                read_only: false,
            },
            profile_started: None,
            command: CMD_SUBMIT_3D,
            header,
            head: 0,
            writable: vec![],
            response: response_header(RESP_OK_NODATA, Some(header)),
            error_response: response_header(RESP_ERR_UNSPEC, Some(header)),
            retirement: FenceRetirement::new(
                crate::virgl::RendererFence::test_context(
                    context_id,
                    u32::from(ring_index),
                    fence_id,
                ),
                FenceRetirementPolicy::DeferredGuestResponse,
            ),
            presentation: None,
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn pending_responses_retire_in_submission_order_per_context_ring() {
        let mut gpu = GpuDevice::new();
        gpu.pending_renderer_completions.extend([
            pending(7, 1, 90),
            pending(7, 1, 10),
            pending(7, 2, 80),
            pending(8, 1, 20),
        ]);
        assert!(!gpu.response_has_predecessor(0));
        assert!(gpu.response_has_predecessor(1));
        assert!(!gpu.response_has_predecessor(2));
        assert!(!gpu.response_has_predecessor(3));
        gpu.pending_renderer_completions.pop_front();
        assert!(!gpu.response_has_predecessor(0));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn classic_copy_keeps_its_renderer_timeline_until_source_read_completion() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let completion = pending_presenter(&mut gpu);
        let presenter = &mut gpu.pending_presenter_completions.get_mut(&11).unwrap()[0];
        presenter.header = pending(7, 1, 90).header;
        presenter.continues_renderer_timeline = true;
        gpu.pending_renderer_completions.extend([
            pending(7, 1, 91),
            pending(7, 2, 92),
            pending(8, 1, 93),
        ]);
        assert!(gpu.response_has_predecessor(0));
        assert!(!gpu.response_has_predecessor(1));
        assert!(!gpu.response_has_predecessor(2));
        completion.finish(true);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(!gpu.response_has_predecessor(0));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn context_teardown_does_not_wait_for_its_own_unretired_fence() {
        let mut gpu = GpuDevice::new();
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        gpu.pending_renderer_completions
            .push_back(pending(7, 1, 90));
        let mut destroy = request(CMD_CTX_DESTROY, 24);
        put_u32(&mut destroy, 16, 7);

        // The worker can remain alive after device loss and never retire this
        // fence. Only dispatching destroy can terminate it and cancel replies.
        assert!(!gpu.pending_renderer_completions[0].context_lost);
        assert!(!gpu.pending_renderer_completions[0].fence_ready);
        assert!(!gpu.control_command_blocked(&destroy));
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 11);
        gpu.blocked_control_chains.push_back(held_request(1, unref));
        let mut memory = TestMemory::new();
        memory.write(MEMORY_BASE, &destroy).unwrap();
        let chain = DescriptorChain {
            head: 2,
            descriptors: vec![
                Descriptor {
                    address: MEMORY_BASE,
                    length: 24,
                    writable: false,
                },
                Descriptor {
                    address: MEMORY_BASE + 0x100,
                    length: 24,
                    writable: true,
                },
            ],
        };
        // The new descriptor path, like held-queue retry below, must reach
        // dispatch. This fixture has no native renderer, so dispatch returns
        // INVALID_CONTEXT_ID and must not pretend to cancel the live fence.
        assert!(matches!(
            gpu.process_chain(CONTROL_QUEUE, &mut memory, &chain)
                .unwrap(),
            ChainCompletion::Immediate(24)
        ));
        assert_eq!(get_u32(&memory.0, 0x100), Some(RESP_ERR_INVALID_CONTEXT_ID));
        assert!(!gpu.pending_renderer_completions[0].context_lost);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn context_teardown_passes_held_cleanup_but_not_another_context() {
        let mut gpu = GpuDevice::new();
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        gpu.context_resources.insert(8, BTreeSet::from([12]));
        gpu.pending_renderer_completions
            .push_back(pending(7, 1, 90));
        let mut healthy = pending(8, 1, 91);
        healthy.dependencies.resource = Some(12);
        gpu.pending_renderer_completions.push_back(healthy);
        let mut detach = request(CMD_CTX_DETACH_RESOURCE, 32);
        put_u32(&mut detach, 16, 7);
        put_u32(&mut detach, 24, 11);
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 11);
        let mut destroy = request(CMD_CTX_DESTROY, 24);
        put_u32(&mut destroy, 16, 7);
        gpu.blocked_control_chains.extend([
            held_request(1, detach),
            held_request(2, unref),
            held_request(3, destroy),
        ]);
        assert_eq!(
            gpu.take_ready_control_chain().map(|chain| chain.head),
            Some(3)
        );
        // Queue selection cannot claim completion or free backing before the
        // actual native destroy has joined its callback thread.
        assert!(
            gpu.pending_renderer_completions
                .iter()
                .all(|p| !p.context_lost)
        );
        assert!(gpu.take_ready_control_chain().is_none());
        assert_eq!(gpu.context_resources[&8], BTreeSet::from([12]));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn context_teardown_retains_source_reads_and_other_context_fences() {
        let mut gpu = GpuDevice::new();
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        gpu.pending_renderer_completions
            .extend([pending(7, 1, 90), pending(8, 1, 91)]);
        let mut destroy = request(CMD_CTX_DESTROY, 24);
        put_u32(&mut destroy, 16, 7);
        assert!(gpu.control_command_blocked(&destroy)); // Context 8 shares resource 11.
        gpu.pending_renderer_completions[1].dependencies.resource = Some(12);
        assert!(!gpu.control_command_blocked(&destroy));

        let completion = pending_presenter(&mut gpu);
        gpu.pending_presenter_completions.get_mut(&11).unwrap()[0]
            .read
            .producer = 7;
        assert!(gpu.control_command_blocked(&destroy));
        assert_eq!(completion.result(), None);
        completion.finish(true);
        gpu.service_presenter_completion(&mut TestMemory::new())
            .unwrap();
        assert!(!gpu.control_command_blocked(&destroy));
        assert!(
            gpu.pending_renderer_completions
                .iter()
                .all(|p| !p.context_lost)
        );
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn context_teardown_preserves_held_lifetimes_and_shared_context_order() {
        let mut gpu = GpuDevice::new();
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        gpu.context_resources.insert(8, BTreeSet::from([11]));
        let mut destroy = request(CMD_CTX_DESTROY, 24);
        put_u32(&mut destroy, 16, 7);
        for command in [CMD_CTX_CREATE, CMD_CTX_DESTROY] {
            let mut earlier = request(command, 96);
            put_u32(&mut earlier, 16, 7);
            assert!(gpu.control_predecessor_conflicts(&destroy, &earlier));
        }
        let mut submit = request(CMD_SUBMIT_3D, 32);
        put_u32(&mut submit, 16, 8);
        assert!(gpu.control_predecessor_conflicts(&destroy, &submit));
        put_u32(&mut submit, 16, 7);
        assert!(!gpu.control_predecessor_conflicts(&destroy, &submit));
        // Invalid/legacy context zero never gains the terminal exception.
        put_u32(&mut destroy, 16, 0);
        assert_eq!(context_destroy_id(&destroy), None);
        assert_eq!(context_destroy_id(&destroy[..16]), None);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn context_teardown_exited_worker_replies_fail_and_release_only_its_resources() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let queue = gpu.transport.queue_mut(CONTROL_QUEUE).unwrap();
        queue.set_size(8).unwrap();
        queue.set_descriptor_low(0x3000).unwrap();
        queue.set_driver_low(0x4000).unwrap();
        queue.set_device_low(0x5000).unwrap();
        queue.set_ready(1).unwrap();
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        gpu.context_resources.insert(8, BTreeSet::from([12]));
        for (index, mut response) in [pending(7, 1, 90), pending(7, 1, 91), pending(8, 1, 92)]
            .into_iter()
            .enumerate()
        {
            response.head = u16::try_from(index).unwrap();
            response.writable.push(Descriptor {
                address: MEMORY_BASE + (index as u64) * 0x100,
                length: 24,
                writable: true,
            });
            if index == 2 {
                response.dependencies.resource = Some(12);
                response.fence_ready = true;
            }
            gpu.pending_renderer_completions.push_back(response);
        }
        // This is the response transition called after the health probe reports
        // an exited worker (also after native destroy joins). No renderer or GPU
        // is initialized by this CPU control.
        gpu.fail_context_responses(7);
        assert!(!gpu.graphics_failed);
        assert!(!gpu.pending_renderer_completions[2].context_lost);
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 11);
        assert!(gpu.control_command_blocked(&unref));
        assert!(gpu.service_renderer_completion(0, &mut memory).unwrap());
        assert!(gpu.control_command_blocked(&unref));
        assert!(gpu.service_renderer_completion(0, &mut memory).unwrap());
        assert!(!gpu.control_command_blocked(&unref));
        put_u32(&mut unref, 24, 12);
        assert!(gpu.control_command_blocked(&unref));
        gpu.service_renderer_completions(&mut memory).unwrap();
        assert!(!gpu.control_command_blocked(&unref));
        assert_eq!(get_u32(&memory.0, 0), Some(RESP_ERR_UNSPEC));
        assert_eq!(get_u32(&memory.0, 0x100), Some(RESP_ERR_UNSPEC));
        assert_eq!(get_u32(&memory.0, 0x200), Some(RESP_OK_NODATA));
        assert_eq!(get_u64(&memory.0, 8), Some(90));
        assert_eq!(get_u64(&memory.0, 0x108), Some(91));
        assert_eq!(get_u64(&memory.0, 0x208), Some(92));
        assert_eq!(&memory.0[0x4002..0x4004], &3u16.to_le_bytes());
        assert!(gpu.pending_renderer_completions.is_empty());
        assert_eq!(gpu.context_resources[&8], BTreeSet::from([12]));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn context_teardown_cancels_gfxstream_readiness_by_producer() {
        let mut gpu = GpuDevice::new();
        let mut flush = pending(0, 0, 93);
        flush.command = CMD_RESOURCE_FLUSH;
        flush.presentation = Some(PendingPresentation::Gfxstream {
            token: limen_renderer_protocol::image::ImageGeneration {
                version: 1,
                resource: 11,
                producer: 7,
                reserved: 0,
                instance: 1,
                generation: 1,
                fence: 93,
            },
            source: PresentationRectangle {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            layout: (1, 1, 4, 0),
            generation: 1,
            started: Instant::now(),
        });
        gpu.pending_renderer_completions
            .extend([flush, pending(8, 1, 94)]);
        gpu.fail_context_responses(7);
        assert!(gpu.pending_renderer_completions[0].context_lost);
        assert!(!gpu.pending_renderer_completions[1].context_lost);
        // A later context with the same numeric ID must not inherit cancellation.
        gpu.pending_renderer_completions
            .push_back(pending(7, 1, 93));
        assert!(!gpu.pending_renderer_completions[2].context_lost);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn lost_context_responses_stay_failed_when_id_is_reused() {
        let mut gpu = GpuDevice::new();
        gpu.pending_renderer_completions
            .extend([pending(21, 0, 1), pending(22, 0, 1)]);
        gpu.fail_context_responses(21);
        gpu.pending_renderer_completions
            .push_back(pending(21, 0, 1));
        assert!(gpu.pending_renderer_completions[0].context_lost);
        assert!(!gpu.pending_renderer_completions[1].context_lost);
        assert!(!gpu.pending_renderer_completions[2].context_lost);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn shutdown_cancels_pending_responses_and_held_dispatch_without_guest_writes() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let source = pending_presenter(&mut gpu);
        gpu.pending_renderer_completions
            .extend([pending(7, 1, 90), pending(7, 2, 10)]);
        gpu.blocked_control_chains.push_back(BlockedControlChain {
            request: vec![],
            chain: DescriptorChain {
                head: 9,
                descriptors: vec![],
            },
        });
        gpu.queue_service_pending = [true; 2];
        let before = memory.0.clone();
        gpu.shutdown(&mut memory).unwrap();
        assert!(gpu.has_pending_work()); // Cancelled GPU reads still own backing.
        assert!(gpu.pending_renderer_completions.is_empty());
        assert!(gpu.blocked_control_chains.is_empty());
        assert!(gpu.pending_presenter_completions.is_empty());
        assert_eq!(gpu.cancelled_source_reads.len(), 1);
        assert_eq!(source.result(), None);
        source.finish(false);
        gpu.service_presenter_completion(&mut memory).unwrap();
        assert!(gpu.cancelled_source_reads.is_empty());
        assert!(!gpu.has_pending_work());
        assert_eq!(memory.0, before);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn resource_and_scanout_commands_wait_for_pending_renderer_responses() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        gpu.pending_renderer_completions
            .push_back(pending(7, 1, 90));
        for command in [
            CMD_CTX_DETACH_RESOURCE,
            CMD_RESOURCE_UNREF,
            CMD_RESOURCE_DETACH_BACKING,
            CMD_RESOURCE_UNMAP_BLOB,
            CMD_RESOURCE_FLUSH,
            CMD_SET_SCANOUT_BLOB,
        ] {
            let mut bytes = request(command, 96);
            put_u32(&mut bytes, 16, 7);
            let offset = match command {
                CMD_RESOURCE_FLUSH => 40,
                CMD_SET_SCANOUT_BLOB => 44,
                _ => 24,
            };
            put_u32(&mut bytes, offset, 11);
            memory.write(MEMORY_BASE, &bytes).unwrap();
            let chain = DescriptorChain {
                head: 1,
                descriptors: vec![
                    Descriptor {
                        address: MEMORY_BASE,
                        length: 96,
                        writable: false,
                    },
                    Descriptor {
                        address: MEMORY_BASE + 0x100,
                        length: 24,
                        writable: true,
                    },
                ],
            };
            assert!(
                matches!(
                    gpu.process_chain(CONTROL_QUEUE, &mut memory, &chain)
                        .unwrap(),
                    ChainCompletion::Blocked
                ),
                "command {command:#x}"
            );
        }
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn transfers_and_presentations_are_dependencies_even_for_following_submits() {
        let mut gpu = GpuDevice::new();
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        let mut submit = request(CMD_SUBMIT_3D, 32);
        put_u32(&mut submit, 16, 7);
        gpu.pending_renderer_completions
            .push_back(pending(7, 1, 90));
        assert!(!gpu.control_command_blocked(&submit));
        gpu.pending_renderer_completions[0].command = CMD_TRANSFER_TO_HOST_3D;
        assert!(gpu.control_command_blocked(&submit));
        gpu.pending_renderer_completions[0].command = CMD_RESOURCE_FLUSH;
        assert!(gpu.control_command_blocked(&submit));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn unrelated_presentation_does_not_serialize_renderer_submissions() {
        let mut gpu = GpuDevice::new();
        gpu.context_resources.insert(7, BTreeSet::from([11]));
        gpu.context_resources.insert(8, BTreeSet::from([11, 12]));
        let mut submit = request(CMD_SUBMIT_3D, 32);
        put_u32(&mut submit, 16, 8);
        gpu.pending_renderer_completions
            .push_back(pending(7, 1, 90));
        let mut presentation = pending(9, 1, 91);
        presentation.command = CMD_RESOURCE_FLUSH;
        presentation.dependencies.resource = Some(13);
        presentation.dependencies.read_only = true;
        gpu.pending_renderer_completions.push_back(presentation);
        assert!(!gpu.control_command_blocked(&submit));
        assert!(
            gpu.pending_renderer_completions
                .iter()
                .all(|p| !p.fence_ready)
        );

        // The same request must still wait if that presentation really reads
        // one of its resources, including when it is queued behind a submit.
        gpu.pending_renderer_completions[1].dependencies.resource = Some(12);
        assert!(gpu.control_command_blocked(&submit));
        gpu.pending_renderer_completions[1].dependencies.resource = Some(13);
        gpu.pending_renderer_completions[1].command = CMD_TRANSFER_FROM_HOST_3D;
        gpu.pending_renderer_completions[1].dependencies.read_only = false;
        assert!(!gpu.control_command_blocked(&submit));
        gpu.pending_renderer_completions[1].dependencies.resource = Some(11);
        assert!(gpu.control_command_blocked(&submit));
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn pending_response_capacity_allows_independent_control_progress() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let descriptor_address = MEMORY_BASE + 0x3000;
        let driver_address = MEMORY_BASE + 0x4000;
        let device_address = MEMORY_BASE + 0x5000;
        let queue = gpu.transport.queue_mut(CONTROL_QUEUE).unwrap();
        queue.set_size(u32::from(CONTROL_QUEUE_SIZE)).unwrap();
        queue
            .set_descriptor_low(u32::try_from(descriptor_address).unwrap())
            .unwrap();
        queue
            .set_driver_low(u32::try_from(driver_address).unwrap())
            .unwrap();
        queue
            .set_device_low(u32::try_from(device_address).unwrap())
            .unwrap();
        queue.set_ready(1).unwrap();
        for fence in 0..MAX_QUEUE_CHAINS_PER_SERVICE {
            gpu.pending_renderer_completions
                .push_back(pending(7, 1, fence as u64));
        }
        let mut submit = request(CMD_SUBMIT_3D, 32);
        put_u32(&mut submit, 4, FLAG_FENCE | FLAG_INFO_RING_INDEX);
        put_u32(&mut submit, 16, 7);
        submit[20] = 1;
        gpu.blocked_control_chains
            .push_back(held_request(1, submit));
        for (index, command) in [
            CMD_CTX_CREATE,
            CMD_RESOURCE_CREATE_BLOB,
            CMD_RESOURCE_MAP_BLOB,
            CMD_GET_DISPLAY_INFO,
        ]
        .into_iter()
        .enumerate()
        {
            let mut bytes = request(command, 96);
            put_u32(&mut bytes, 16, 8);
            put_u32(&mut bytes, 24, 99);
            let head = u16::try_from(index + 2).unwrap();
            memory.write(MEMORY_BASE, &bytes).unwrap();
            gpu.blocked_control_chains.push_back(BlockedControlChain {
                request: bytes,
                chain: DescriptorChain {
                    head,
                    descriptors: vec![
                        Descriptor {
                            address: MEMORY_BASE,
                            length: 96,
                            writable: false,
                        },
                        Descriptor {
                            address: MEMORY_BASE + 0x1000,
                            length: 512,
                            writable: true,
                        },
                    ],
                },
            });
            // No live renderer is needed: even setup/map errors must receive
            // their response instead of waiting behind unrelated GPU work.
            gpu.service_queue(CONTROL_QUEUE, &mut memory).unwrap();
            let mut used_index = [0; 2];
            memory.read(device_address + 2, &mut used_index).unwrap();
            assert_eq!(
                u16::from_le_bytes(used_index),
                u16::try_from(index + 1).unwrap()
            );
            assert_eq!(gpu.blocked_control_chains.len(), 1);
            if command == CMD_GET_DISPLAY_INFO {
                let mut response = [0; 4];
                memory.read(MEMORY_BASE + 0x1000, &mut response).unwrap();
                assert_eq!(u32::from_le_bytes(response), RESP_OK_DISPLAY_INFO);
            }
        }
        // Also drain a freshly published query, rather than only held work.
        let mut descriptors = [0; 32];
        descriptors[0..8].copy_from_slice(&MEMORY_BASE.to_le_bytes());
        put_u32(&mut descriptors, 8, 96);
        descriptors[12..14].copy_from_slice(&1_u16.to_le_bytes());
        descriptors[14..16].copy_from_slice(&31_u16.to_le_bytes());
        descriptors[16..24].copy_from_slice(&(MEMORY_BASE + 0x1000).to_le_bytes());
        put_u32(&mut descriptors, 24, 512);
        descriptors[28..30].copy_from_slice(&2_u16.to_le_bytes());
        memory
            .write(descriptor_address + 30 * 16, &descriptors)
            .unwrap();
        memory
            .write(driver_address + 4, &30_u16.to_le_bytes())
            .unwrap();
        memory
            .write(driver_address + 2, &1_u16.to_le_bytes())
            .unwrap();
        gpu.service_queue(CONTROL_QUEUE, &mut memory).unwrap();
        let mut used_index = [0; 2];
        memory.read(device_address + 2, &mut used_index).unwrap();
        assert_eq!(u16::from_le_bytes(used_index), 5);
        assert_eq!(
            gpu.pending_renderer_completions.len(),
            MAX_QUEUE_CHAINS_PER_SERVICE
        );
        // Releasing one renderer slot makes the 65th submit eligible again.
        gpu.pending_renderer_completions.pop_front();
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 1);
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn full_held_queue_stops_consuming_without_losing_requests() {
        let mut gpu = GpuDevice::new();
        gpu.pending_renderer_completions
            .push_back(pending(7, 1, 90));
        let mut detach = request(CMD_CTX_DETACH_RESOURCE, 32);
        put_u32(&mut detach, 16, 7);
        put_u32(&mut detach, 24, 11);
        for head in 0..CONTROL_QUEUE_SIZE {
            gpu.blocked_control_chains
                .push_back(held_request(head, detach.clone()));
        }
        gpu.service_queue(CONTROL_QUEUE, &mut TestMemory::new())
            .unwrap();
        assert_eq!(
            gpu.blocked_control_chains.len(),
            usize::from(CONTROL_QUEUE_SIZE)
        );
        assert_eq!(gpu.pending_renderer_completions.len(), 1);
        assert!(gpu.queue_service_pending[usize::from(CONTROL_QUEUE)]);
        // The descriptor limit must not stop already-held eligible work.
        gpu.pending_renderer_completions.clear();
        assert_eq!(gpu.take_ready_control_chain().unwrap().head, 0);
    }

    const MEMORY_BASE: u64 = 0x1000;

    struct TestMemory(Vec<u8>, BTreeMap<u64, (usize, u64)>);

    impl TestMemory {
        fn new() -> Self {
            Self(vec![0; 0x10_000], BTreeMap::new())
        }

        fn range(&self, address: u64, length: usize) -> Result<std::ops::Range<usize>> {
            let start: usize = address
                .checked_sub(MEMORY_BASE)
                .context("below memory")?
                .try_into()?;
            let end = start.checked_add(length).context("range overflow")?;
            if end > self.0.len() {
                bail!("outside memory");
            }
            Ok(start..end)
        }
    }

    impl GuestAddressSpace for TestMemory {
        fn read(&self, address: u64, bytes: &mut [u8]) -> Result<()> {
            bytes.copy_from_slice(&self.0[self.range(address, bytes.len())?]);
            Ok(())
        }

        fn write(&mut self, address: u64, bytes: &[u8]) -> Result<()> {
            if self.1.iter().any(|(&base, &(length, flags))| {
                address >= base && address - base < length as u64 && flags & 2 == 0
            }) {
                bail!("external mapping is read-only");
            }
            let range = self.range(address, bytes.len())?;
            self.0[range].copy_from_slice(bytes);
            Ok(())
        }

        #[cfg(all(target_os = "macos", feature = "venus"))]
        fn unmap_external(&mut self, address: u64, length: usize) -> Result<()> {
            if self.1.get(&address).is_none_or(|entry| entry.0 != length) {
                bail!("external mapping is absent or has changed length");
            }
            self.1.remove(&address);
            Ok(())
        }

        #[cfg(all(target_os = "macos", feature = "venus"))]
        fn protect_external(&mut self, address: u64, length: usize, flags: u64) -> Result<()> {
            let mapping = self
                .1
                .get_mut(&address)
                .context("unmapped external address")?;
            if mapping.0 != length {
                bail!("mapping length changed");
            }
            mapping.1 = flags;
            Ok(())
        }
    }

    fn request(command: u32, bytes: usize) -> Vec<u8> {
        let mut request = vec![0; bytes];
        request[0..4].copy_from_slice(&command.to_le_bytes());
        request
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn budget_create(resource_id: u32, width: u32, height: u32) -> Vec<u8> {
        let mut bytes = request(CMD_RESOURCE_CREATE_2D, 40);
        put_u32(&mut bytes, 24, resource_id);
        put_u32(&mut bytes, 28, SUPPORTED_FORMATS[0]);
        put_u32(&mut bytes, 32, width);
        put_u32(&mut bytes, 36, height);
        bytes
    }

    #[test]
    fn gpu_budget_exhaustion_is_a_guest_error_and_unref_restores_capacity() {
        let mut gpu = GpuDevice::new();
        gpu.budget = budget::Budget::new(budget::Limits {
            bytes: 16,
            ..budget::Limits::default()
        });
        let mut memory = TestMemory::new();
        let first = budget_create(1, 2, 2);
        let second = budget_create(2, 2, 2);
        assert_eq!(gpu.create_resource(&first), RESP_OK_NODATA);
        assert_eq!(
            get_u32(
                &gpu.command(CONTROL_QUEUE, &mut memory, &second).response,
                0
            ),
            Some(RESP_ERR_OUT_OF_MEMORY)
        );
        assert!(!gpu.graphics_failed);
        assert_eq!(gpu.create_resource(&first), RESP_ERR_INVALID_PARAMETER);
        let mut unref = request(CMD_RESOURCE_UNREF, 32);
        put_u32(&mut unref, 24, 99);
        assert_eq!(
            gpu.unref_resource(&mut memory, &unref),
            RESP_ERR_INVALID_RESOURCE_ID
        );
        assert_eq!(gpu.create_resource(&second), RESP_ERR_OUT_OF_MEMORY);
        put_u32(&mut unref, 24, 1);
        assert_eq!(gpu.unref_resource(&mut memory, &unref), RESP_OK_NODATA);
        assert_eq!(gpu.create_resource(&second), RESP_OK_NODATA);
        let info = request(CMD_GET_DISPLAY_INFO, HEADER_BYTES);
        assert_eq!(
            get_u32(&gpu.command(CONTROL_QUEUE, &mut memory, &info).response, 0),
            Some(RESP_OK_DISPLAY_INFO)
        );
    }

    #[test]
    fn gpu_budget_caps_live_resource_ids_even_for_tiny_surfaces() {
        let mut gpu = GpuDevice::new();
        gpu.budget = budget::Budget::new(budget::Limits {
            resources: 1,
            ..budget::Limits::default()
        });
        assert_eq!(gpu.create_resource(&budget_create(1, 1, 1)), RESP_OK_NODATA);
        assert_eq!(
            gpu.create_resource(&budget_create(2, 1, 1)),
            RESP_ERR_OUT_OF_MEMORY
        );
        gpu.reset(&mut TestMemory::new()).unwrap();
        assert!(gpu.budget.is_empty());
        assert_eq!(gpu.create_resource(&budget_create(2, 1, 1)), RESP_OK_NODATA);
    }

    #[test]
    fn gpu_budget_backing_detach_and_reset_restore_aggregate_capacity() {
        let mut gpu = GpuDevice::new();
        gpu.budget = budget::Budget::new(budget::Limits {
            backing_entries: 1,
            ..budget::Limits::default()
        });
        let mut memory = TestMemory::new();
        assert_eq!(gpu.create_resource(&budget_create(1, 1, 1)), RESP_OK_NODATA);
        assert_eq!(gpu.create_resource(&budget_create(2, 1, 1)), RESP_OK_NODATA);
        let mut attach = request(CMD_RESOURCE_ATTACH_BACKING, 48);
        put_u32(&mut attach, 24, 1);
        put_u32(&mut attach, 28, 1);
        attach[32..40].copy_from_slice(&MEMORY_BASE.to_le_bytes());
        put_u32(&mut attach, 40, 4);
        assert_eq!(gpu.attach_backing(&memory, &attach), RESP_OK_NODATA);
        put_u32(&mut attach, 24, 2);
        assert_eq!(gpu.attach_backing(&memory, &attach), RESP_ERR_OUT_OF_MEMORY);
        let mut detach = request(CMD_RESOURCE_DETACH_BACKING, 32);
        put_u32(&mut detach, 24, 1);
        assert_eq!(gpu.detach_backing(&detach), RESP_OK_NODATA);
        assert_eq!(gpu.attach_backing(&memory, &attach), RESP_OK_NODATA);
        gpu.reset(&mut memory).unwrap();
        assert!(gpu.budget.is_empty());
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn gpu_budget_blob_teardown_failures_retain_owner_and_retry_remaining_mapping() {
        let budget = budget::Budget::new(budget::Limits {
            bytes: 16,
            ..budget::Limits::default()
        });
        let mut resource = BlobResource {
            producer: 1,
            size: 16,
            flags: BLOB_FLAG_MAPPABLE,
            blob_memory: BLOB_MEMORY_HOST_3D,
            backing: Vec::new(),
            mapping: Some(BlobMapping {
                guest_address: MEMORY_BASE,
                length: 4096,
            }),
            renderer_mapped: true,
            allocation: budget.resource(16).unwrap(),
            _backing_budget: budget.backing(0).unwrap(),
        };
        let mut memory = TestMemory::new();
        assert!(
            resource
                .unmap(&mut memory, || panic!("guest unmap failed first"))
                .is_err()
        );
        assert!(resource.mapping.is_some());
        assert!(budget.resource(1).is_none());

        memory.1.insert(MEMORY_BASE, (4096, 3));
        assert!(
            resource
                .unmap(&mut memory, || bail!("injected renderer unmap failure"))
                .is_err()
        );
        assert!(resource.mapping.is_none());
        assert!(resource.renderer_mapped);
        assert!(budget.resource(1).is_none());

        resource.unmap(&mut memory, || Ok(())).unwrap();
        assert!(!resource.renderer_mapped);
        assert!(budget.resource(1).is_none());
        drop(resource);
        assert!(budget.is_empty());
        assert!(budget.resource(16).is_some());
    }

    #[test]
    fn host_resize_waits_for_a_fresh_desktop_observation() {
        let mut gpu = GpuDevice::new();
        let initial = (gpu.display_width, gpu.display_height);
        gpu.pending_host_resize = Some((1512, 948));
        for owned in [None, Some(true)] {
            gpu.update_display_ownership(owned).unwrap();
            assert_eq!((gpu.display_width, gpu.display_height), initial);
        }
        // Coalesce resizes while fullscreen. Only the final host size wins
        // once no compositor window owns the display.
        gpu.pending_host_resize = Some((1920, 1080));
        gpu.update_display_ownership(Some(false)).unwrap();
        assert_eq!((gpu.display_width, gpu.display_height), (1920, 1080));
        assert!(gpu.pending_host_resize.is_none());
        assert_ne!(gpu.events_read & EVENT_DISPLAY, 0);
    }

    #[test]
    fn edid_wire_response_rejects_bad_scanouts_and_tracks_resize() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let mut query = request(CMD_GET_EDID, 32);
        query[4..8].copy_from_slice(&FLAG_FENCE.to_le_bytes());
        query[8..16].copy_from_slice(&42u64.to_le_bytes());
        for (w, h) in [(1280, 720), (3024, 1700)] {
            gpu.set_runtime_display_mode(w, h).unwrap();
            gpu.set_display_refresh_hz(120);
            let response = gpu.command(CONTROL_QUEUE, &mut memory, &query).response;
            assert_eq!(get_u32(&response, 0), Some(RESP_OK_EDID));
            assert_eq!(get_u64(&response, 8), Some(42));
            assert_eq!(response.len(), 1056);
            let length = get_u32(&response, 24).unwrap() as usize;
            assert_eq!(&response[32..32 + length], &edid::build(w, h, 120));
            assert!(response[32 + length..].iter().all(|byte| *byte == 0));
        }
        put_u32(&mut query, 24, 1);
        assert_eq!(
            get_u32(&gpu.command(CONTROL_QUEUE, &mut memory, &query).response, 0),
            Some(RESP_ERR_INVALID_SCANOUT_ID)
        );
        assert_eq!(
            get_u32(
                &gpu.command(CONTROL_QUEUE, &mut memory, &query[..28])
                    .response,
                0
            ),
            Some(RESP_ERR_INVALID_PARAMETER)
        );
    }

    #[test]
    fn exposes_one_scanout_and_no_accelerated_capsets() {
        let gpu = GpuDevice::new();
        assert_eq!(gpu.read(0x108, 4).unwrap(), 1);
        assert_eq!(gpu.read(0x10c, 4).unwrap(), 0);
        let (_, header) = parse_header(&request(CMD_GET_DISPLAY_INFO, 24)).unwrap();
        let response = gpu.display_info_response(header);
        assert_eq!(get_u32(&response, 0), Some(RESP_OK_DISPLAY_INFO));
        assert_eq!(get_u32(&response, 32), Some(DISPLAY_WIDTH));
        assert_eq!(get_u32(&response, 36), Some(DISPLAY_HEIGHT));
        assert_eq!(get_u32(&response, 40), Some(1));
    }

    #[test]
    fn preserves_fence_identity_in_responses() {
        let mut request = request(CMD_GET_DISPLAY_INFO, 24);
        request[4..8].copy_from_slice(&FLAG_FENCE.to_le_bytes());
        request[8..16].copy_from_slice(&42_u64.to_le_bytes());
        let (_, header) = parse_header(&request).unwrap();
        let response = GpuDevice::new().display_info_response(header);
        assert_eq!(get_u32(&response, 4), Some(FLAG_FENCE));
        assert_eq!(get_u64(&response, 8), Some(42));
    }

    #[test]
    fn reports_the_requested_initial_guest_display_mode() {
        let mut gpu = GpuDevice::new();
        gpu.set_initial_display_mode(2560, 1440);
        let (_, header) = parse_header(&request(CMD_GET_DISPLAY_INFO, 24)).unwrap();
        let response = gpu.display_info_response(header);
        assert_eq!(get_u32(&response, 32), Some(2560));
        assert_eq!(get_u32(&response, 36), Some(1440));
    }

    #[test]
    fn runtime_rate_only_change_rebuilds_edid_and_notifies_guest() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let query = request(CMD_GET_EDID, 32);
        for hz in [30, 120, 60] {
            gpu.set_runtime_refresh_rate(hz).unwrap();
            assert_eq!(gpu.read(0x100, 4).unwrap(), u64::from(EVENT_DISPLAY));
            assert!(gpu.interrupt_asserted());
            let response = gpu.command(CONTROL_QUEUE, &mut memory, &query).response;
            let expected = edid::build(DISPLAY_WIDTH, DISPLAY_HEIGHT, hz);
            assert_eq!(&response[32..32 + expected.len()], expected.as_slice());
            gpu.write_config(4, 4, u64::from(EVENT_DISPLAY)).unwrap();
            gpu.set_runtime_refresh_rate(hz).unwrap();
            assert_eq!(gpu.read(0x100, 4).unwrap(), 0);
        }
        assert!(gpu.set_runtime_refresh_rate(144).is_err());
        assert_eq!(gpu.display_refresh_hz, 60);
        assert_eq!(gpu.read(0x100, 4).unwrap(), 0);
    }

    #[test]
    fn runtime_display_mode_sets_display_event_and_config_interrupt() {
        let mut gpu = GpuDevice::new();
        gpu.set_runtime_display_mode(1920, 1080).unwrap();
        let (_, header) = parse_header(&request(CMD_GET_DISPLAY_INFO, 24)).unwrap();
        let response = gpu.display_info_response(header);
        assert_eq!(get_u32(&response, 32), Some(1920));
        assert_eq!(get_u32(&response, 36), Some(1080));
        assert_eq!(gpu.read(0x100, 4).unwrap(), u64::from(EVENT_DISPLAY));
        assert!(gpu.interrupt_asserted());
        gpu.write_config(4, 4, u64::from(EVENT_DISPLAY)).unwrap();
        assert_eq!(gpu.read(0x100, 4).unwrap(), 0);
    }

    #[test]
    fn cursor_queue_accepts_request_only_descriptor_chains() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let mut move_cursor = request(CMD_MOVE_CURSOR, 40);
        move_cursor[28..32].copy_from_slice(&11_u32.to_le_bytes());
        move_cursor[32..36].copy_from_slice(&22_u32.to_le_bytes());
        memory.write(MEMORY_BASE, &move_cursor).unwrap();
        let chain = DescriptorChain {
            head: 0,
            descriptors: vec![Descriptor {
                address: MEMORY_BASE,
                length: u32::try_from(move_cursor.len()).unwrap(),
                writable: false,
            }],
        };

        assert!(matches!(
            gpu.process_chain(CURSOR_QUEUE, &mut memory, &chain)
                .unwrap(),
            ChainCompletion::Immediate(0)
        ));
        assert_eq!(
            gpu.cursor.position,
            Some(CursorPosition {
                x: 11,
                y: 22,
                hot_x: 0,
                hot_y: 0,
            })
        );
    }

    #[cfg(all(target_os = "macos", feature = "venus"))]
    #[test]
    fn accepts_context_specific_fence_headers() {
        let mut request = request(CMD_SUBMIT_3D, 24);
        request[4..8].copy_from_slice(&(FLAG_FENCE | FLAG_INFO_RING_INDEX).to_le_bytes());
        request[8..16].copy_from_slice(&42_u64.to_le_bytes());
        request[16..20].copy_from_slice(&7_u32.to_le_bytes());
        request[20] = 3;
        let (_, header) = parse_header(&request).unwrap();
        assert_eq!(header.flags, FLAG_FENCE | FLAG_INFO_RING_INDEX);
        assert_eq!(header.fence_id, 42);
        assert_eq!(header.context_id, 7);
        assert_eq!(header.ring_index, 3);

        request[4..8].copy_from_slice(&FLAG_INFO_RING_INDEX.to_le_bytes());
        assert!(parse_header(&request).is_err());
    }

    #[test]
    fn serializes_venus_capset_metadata_and_bytes() {
        let (_, header) = parse_header(&request(CMD_GET_CAPSET, 32)).unwrap();
        let info = capset_info_response(header, CAPSET_VENUS, 7, 3);
        assert_eq!(info.len(), 40);
        assert_eq!(get_u32(&info, 0), Some(RESP_OK_CAPSET_INFO));
        assert_eq!(get_u32(&info, 24), Some(CAPSET_VENUS));
        assert_eq!(get_u32(&info, 28), Some(7));
        assert_eq!(get_u32(&info, 32), Some(3));

        let capset = capset_response(header, &[0xaa, 0xbb, 0xcc]);
        assert_eq!(get_u32(&capset, 0), Some(RESP_OK_CAPSET));
        assert_eq!(&capset[24..], &[0xaa, 0xbb, 0xcc]);
    }

    #[test]
    fn transfers_backing_into_a_scanned_out_resource() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();

        let mut create = request(CMD_RESOURCE_CREATE_2D, 40);
        create[24..28].copy_from_slice(&1_u32.to_le_bytes());
        create[28..32].copy_from_slice(&1_u32.to_le_bytes());
        create[32..36].copy_from_slice(&2_u32.to_le_bytes());
        create[36..40].copy_from_slice(&2_u32.to_le_bytes());
        assert_eq!(
            gpu.control_command(CMD_RESOURCE_CREATE_2D, &mut memory, &create)
                .header(),
            RESP_OK_NODATA
        );

        memory.write(0x2000, &[1; 16]).unwrap();
        let mut attach = request(CMD_RESOURCE_ATTACH_BACKING, 48);
        attach[24..28].copy_from_slice(&1_u32.to_le_bytes());
        attach[28..32].copy_from_slice(&1_u32.to_le_bytes());
        attach[32..40].copy_from_slice(&0x2000_u64.to_le_bytes());
        attach[40..44].copy_from_slice(&16_u32.to_le_bytes());
        assert_eq!(
            gpu.control_command(CMD_RESOURCE_ATTACH_BACKING, &mut memory, &attach)
                .header(),
            RESP_OK_NODATA
        );

        let mut transfer = request(CMD_TRANSFER_TO_HOST_2D, 56);
        transfer[32..36].copy_from_slice(&2_u32.to_le_bytes());
        transfer[36..40].copy_from_slice(&2_u32.to_le_bytes());
        transfer[48..52].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(
            gpu.control_command(CMD_TRANSFER_TO_HOST_2D, &mut memory, &transfer)
                .header(),
            RESP_OK_NODATA
        );
        assert_eq!(gpu.resources[&1].pixels, vec![1; 16]);
    }

    #[test]
    fn rejects_short_backing_without_reading_guest_memory() {
        let mut gpu = GpuDevice::new();
        let mut memory = TestMemory::new();
        let mut create = request(CMD_RESOURCE_CREATE_2D, 40);
        create[24..28].copy_from_slice(&1_u32.to_le_bytes());
        create[28..32].copy_from_slice(&1_u32.to_le_bytes());
        create[32..36].copy_from_slice(&64_u32.to_le_bytes());
        create[36..40].copy_from_slice(&64_u32.to_le_bytes());
        assert_eq!(
            gpu.control_command(CMD_RESOURCE_CREATE_2D, &mut memory, &create)
                .header(),
            RESP_OK_NODATA
        );
        let mut attach = request(CMD_RESOURCE_ATTACH_BACKING, 48);
        attach[24..28].copy_from_slice(&1_u32.to_le_bytes());
        attach[28..32].copy_from_slice(&1_u32.to_le_bytes());
        attach[32..40].copy_from_slice(&0x2000_u64.to_le_bytes());
        attach[40..44].copy_from_slice(&4_u32.to_le_bytes());
        assert_eq!(
            gpu.control_command(CMD_RESOURCE_ATTACH_BACKING, &mut memory, &attach)
                .header(),
            RESP_ERR_INVALID_PARAMETER
        );
    }

    #[test]
    fn blob_scanout_preserves_odd_width_pitch_and_offset() {
        assert_eq!(blob_scanout_byte_len(101, 19, 416, 16, 7920), Some(7904));
        assert_eq!(
            blob_scanout_byte_len(1280, 720, 5120, 0, 3_686_400),
            Some(3_686_400)
        );
    }

    #[test]
    fn blob_scanout_requires_final_row_padding_inside_backing() {
        // A last-pixel-only check would accept 7908 bytes. The Metal texture
        // covers the complete 7920-byte pitch/offset footprint instead.
        assert_eq!(blob_scanout_byte_len(101, 19, 416, 16, 7908), None);
        assert_eq!(blob_scanout_byte_len(101, 19, 416, 16, 7919), None);
        assert_eq!(blob_scanout_byte_len(101, 19, 416, 16, 7920), Some(7904));
    }

    #[test]
    fn blob_scanout_rejects_empty_and_short_rows() {
        for (width, height, stride) in [(0, 19, 416), (101, 0, 416), (101, 19, 403), (101, 19, 0)] {
            assert_eq!(
                blob_scanout_byte_len(width, height, stride, 0, u64::MAX),
                None
            );
        }
    }

    #[test]
    fn blob_scanout_checks_size_arithmetic_before_wrapping_texture() {
        assert_eq!(
            blob_scanout_byte_len(u32::MAX, 1, u32::MAX, 0, u64::MAX),
            None
        );
        assert_eq!(blob_scanout_byte_len(16, 16, 64, u32::MAX, 1024), None);
    }

    impl CommandResponse {
        fn header(self) -> u32 {
            match self {
                Self::Header(header) => header,
                Self::DisplayInfo | Self::Edid | Self::CapsetInfo { .. } | Self::Capset(_) => {
                    panic!("expected header response")
                }
                #[cfg(all(target_os = "macos", feature = "venus"))]
                Self::MapInfo(_) => panic!("expected header response"),
            }
        }
    }
}
