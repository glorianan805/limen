#![allow(unsafe_code)]

use std::{
    collections::VecDeque,
    ffi::c_void,
    path::PathBuf,
    ptr::NonNull,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use block2::RcBlock;
use limen_core::{DisplayPreferences, ResizePolicy};
use objc2::{
    ClassType, MainThreadMarker, MainThreadOnly,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSCursor, NSEvent,
    NSEventMask, NSEventModifierFlags, NSEventType, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_core_foundation::{CFData, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapInfo, CGColor, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize, NSString};
use objc2_metal::{
    MTLBlitCommandEncoder, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLEvent, MTLOrigin,
    MTLPixelFormat, MTLRegion, MTLSharedEvent, MTLSize, MTLTexture, MTLTextureDescriptor,
};
use objc2_quartz_core::{
    CALayer, CAMetalDrawable, CAMetalLayer, CATextLayer, CATransaction, kCAFilterNearest,
};

use crate::{
    angle_copy::AngleCopy,
    iosurface::ScopedIOSurface,
    png,
    virtio::{
        CpuFrame, CursorFrame, CursorPosition, FrameSink, HostInputEvent, HostPresentationEvent,
        MetalFrame, MetalFramePath, PresentationPath, PresentationReceipt, PresentationRectangle,
        SourceReadCompletion,
    },
};

const MAX_HOST_EVENTS_PER_PUMP: usize = 64;
const HOST_EVENT_PUMP_BUDGET: Duration = Duration::from_millis(2);
const MAX_PRESENTED_TIMINGS_PER_PUMP: usize = 64;

pub(crate) fn diagnostic_release_delay(value: Option<&str>) -> Result<Duration> {
    let milliseconds = value
        .unwrap_or("0")
        .parse::<u64>()
        .context("invalid diagnostic source-release delay")?;
    if milliseconds > 1000 {
        bail!("diagnostic source-release delay exceeds 1000 ms");
    }
    Ok(Duration::from_millis(milliseconds))
}

fn validate_diagnostic_delay_budget(release: Duration, gpu_read: Duration) -> Result<()> {
    if release + gpu_read > Duration::from_millis(1000) {
        bail!("combined presentation diagnostic delays exceed 1000 ms");
    }
    Ok(())
}

// Relative-pointer capture. While the pointer is captured, macOS stops moving
// the on-screen cursor but keeps delivering motion deltas, so guest pointer
// motion is unbounded instead of stopping at the window edge. Capture never
// warps the macOS cursor: a VM must not reposition the player's pointer merely
// because its window gained or lost focus.
//
// `CGAssociateMouseAndMouseCursorPosition` is process-wide state, so every exit
// from capture — the hotkey, losing key-window status, and teardown — has to
// restore it.
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
}

struct VirglPresentationSurface {
    surface: ScopedIOSurface,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
    /// The blit that last read this surface into a drawable. It has to finish
    /// before the renderer may overwrite the surface again.
    reader: Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
}

impl VirglPresentationSurface {
    /// Returns true if the caller had to block on the outstanding blit.
    fn wait_for_reader(&mut self) -> bool {
        let Some(reader) = self.reader.take() else {
            return false;
        };
        let blocked = reader.status() != MTLCommandBufferStatus::Completed;
        let _profile = crate::profiling::span("present.surface_reader_wait", 0);
        reader.waitUntilCompleted();
        blocked
    }
}

/// Writes converted scanout frames to disk so presentation correctness can be
/// inspected and regression-tested instead of only eyeballed in the window.
struct FrameCapture {
    directory: PathBuf,
    depth: usize,
    expected_rgb: Option<[u8; 3]>,
    written: VecDeque<PathBuf>,
    failed: bool,
}

impl FrameCapture {
    fn from_environment() -> Option<Self> {
        let directory = PathBuf::from(std::env::var_os("LIMEN_PRESENTATION_CAPTURE_DIR")?);
        if let Err(error) = std::fs::create_dir_all(&directory) {
            eprintln!("presentation capture disabled: {error}");
            return None;
        }
        let depth = std::env::var("LIMEN_PRESENTATION_CAPTURE_FRAMES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|depth| *depth > 0)
            .unwrap_or(8);
        let expected_rgb = std::env::var("LIMEN_PRESENTATION_EXPECT_RGB")
            .ok()
            .and_then(|value| match parse_rgb(&value) {
                Ok(rgb) => Some(rgb),
                Err(error) => {
                    eprintln!("presentation expected colour ignored: {error}");
                    None
                }
            });
        Some(Self {
            directory,
            depth,
            expected_rgb,
            written: VecDeque::new(),
            failed: false,
        })
    }

    /// Keeps a rolling window of the most recent frames, so an interactive
    /// reproduction always leaves the frames leading up to it on disk.
    fn capture(&mut self, surface: &ScopedIOSurface, frame_number: u64) {
        if self.failed {
            return;
        }
        let Some(pixels) = surface.read_bgra() else {
            eprintln!("presentation capture could not map the scanout IOSurface");
            self.failed = true;
            return;
        };
        let image = match png::encode_bgra_as_rgb(surface.width(), surface.height(), &pixels) {
            Ok(image) => image,
            Err(error) => {
                eprintln!("presentation capture could not encode a frame: {error:#}");
                self.failed = true;
                return;
            }
        };
        let path = self.directory.join(format!("frame-{frame_number:05}.png"));
        if let Err(error) = std::fs::write(&path, image) {
            eprintln!(
                "presentation capture could not write {}: {error}",
                path.display()
            );
            self.failed = true;
            return;
        }
        self.written.push_back(path.clone());
        while self.written.len() > self.depth {
            if let Some(stale) = self.written.pop_front() {
                let _ = std::fs::remove_file(stale);
            }
        }
        eprintln!(
            "presentation captured: frame={frame_number}, {}x{}, path={}, distinct_colors={}",
            surface.width(),
            surface.height(),
            path.display(),
            distinct_colors(&pixels),
        );
        if self.expected_rgb.is_some_and(|rgb| has_rgb(&pixels, rgb)) {
            let [red, green, blue] = self.expected_rgb.expect("checked above");
            eprintln!(
                "presentation expected colour matched: frame={frame_number}, rgb={red},{green},{blue}"
            );
        }
    }
}

fn parse_rgb(value: &str) -> Result<[u8; 3], &'static str> {
    let mut components = value.split(',').map(str::trim);
    let mut parse_component = || {
        components
            .next()
            .ok_or("expected red,green,blue")?
            .parse::<u8>()
            .map_err(|_| "RGB components must be decimal bytes")
    };
    let red = parse_component()?;
    let green = parse_component()?;
    let blue = parse_component()?;
    if components.next().is_some() {
        return Err("expected exactly red,green,blue");
    }
    Ok([red, green, blue])
}

fn has_rgb(pixels: &[u8], rgb: [u8; 3]) -> bool {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| [pixel[2], pixel[1], pixel[0]] == rgb)
}

/// Counts up to 64 distinct pixel values, which is enough to tell a real
/// desktop image apart from a uniform white or black frame.
fn distinct_colors(pixels: &[u8]) -> usize {
    let mut seen: Vec<u32> = Vec::with_capacity(64);
    for pixel in pixels.as_chunks::<4>().0 {
        let value = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]);
        if !seen.contains(&value) {
            seen.push(value);
            if seen.len() == 64 {
                break;
            }
        }
    }
    seen.len()
}

fn make_cursor_image(frame: &CursorFrame<'_>) -> Result<CFRetained<CGImage>> {
    // Cursor resources are raw 32-bit ARGB pixels in the virtio cursor
    // protocol. Linux normally declares them as B8G8R8A8 (1), but older
    // modesetting stacks allocate the dumb buffer as B8G8R8X8 (2) and still
    // put the cursor alpha in the high byte. QEMU likewise copies all four
    // bytes verbatim for both formats, so match that established behaviour.
    if !matches!(frame.format, 1 | 2) {
        bail!(
            "virtio-gpu cursor format {} is not a supported BGRA8 layout",
            frame.format
        );
    }
    let stride = usize::try_from(frame.width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .context("cursor stride overflows")?;
    let byte_len = stride
        .checked_mul(frame.height as usize)
        .context("cursor byte length overflows")?;
    if frame.pixels.len() < byte_len {
        bail!("virtio-gpu cursor pixel buffer is too short");
    }

    let data = CFData::from_bytes(&frame.pixels[..byte_len]);
    let provider = CGDataProvider::with_cf_data(Some(&data))
        .context("CoreGraphics could not create a cursor data provider")?;
    let color_space = CGColorSpace::new_device_rgb()
        .context("CoreGraphics could not create a cursor color space")?;
    let bitmap_info = CGBitmapInfo(
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
    );
    // SAFETY: The retained data provider covers every row described here;
    // decode is null as required for the default component mapping.
    unsafe {
        CGImage::new(
            frame.width as usize,
            frame.height as usize,
            8,
            32,
            stride,
            Some(&color_space),
            bitmap_info,
            Some(&provider),
            std::ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .context("CoreGraphics could not create the cursor image")
}

pub(crate) struct MetalWindowSink {
    application: Retained<NSApplication>,
    window: Retained<NSWindow>,
    layer: Retained<CAMetalLayer>,
    cursor_layer: Retained<CALayer>,
    cursor_image: Option<CFRetained<CGImage>>,
    cursor_announced: bool,
    cursor_position: CursorPosition,
    cursor_width: u32,
    cursor_height: u32,
    scanout_width: u32,
    scanout_height: u32,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    /// Created only when a classic `VirGL` scanout needs the ANGLE/IOSurface
    /// bridge.  CPU and native-Metal presentation must remain usable without
    /// loading an accelerated renderer at all.
    angle_copy: Option<AngleCopy>,
    virgl_surfaces: Vec<VirglPresentationSurface>,
    virgl_next_surface: usize,
    virgl_surface_waits: u64,
    reported_surface_waits: u64,
    presentation_depth: usize,
    capture: Option<FrameCapture>,
    pointer_captured: bool,
    diagnostic_release_delay: Duration,
    diagnostic_gpu_read_delay: Duration,
    epoch: Instant,
    frame_count: u64,
    presented: Arc<Mutex<VecDeque<PresentedTiming>>>,
    stats_layer: Retained<CATextLayer>,
    stats: StatsOverlay,
    guest_telemetry: limen_core::DisplayTelemetry,
    requested_refresh_hz: u16,
    rate_warning: Option<String>,
}

/// On-screen presentation metrics, toggled with Command+Shift+P.
///
/// The numbers come from the same `PresentedTiming` records the trace log
/// prints, so the overlay cannot drift from the measurements: it is a live view
/// of them, not a second source. It reports what the presentation path did, and
/// says nothing about work inside the guest.
#[derive(Default)]
struct StatsOverlay {
    visible: bool,
    window_started: Option<Instant>,
    frames_in_window: u32,
    latency_us_total: u128,
    latency_us_max: u32,
    path: &'static str,
    last_refresh: Option<Instant>,
    fps: f64,
    latency_avg_us: u32,
    latency_peak_us: u32,
}

impl StatsOverlay {
    fn record(&mut self, timing: &PresentedTiming) {
        self.window_started.get_or_insert_with(Instant::now);
        self.frames_in_window = self.frames_in_window.saturating_add(1);
        self.latency_us_total = self
            .latency_us_total
            .saturating_add(timing.flush_to_present_callback_us);
        let latency = u32::try_from(timing.flush_to_present_callback_us).unwrap_or(u32::MAX);
        self.latency_us_max = self.latency_us_max.max(latency);
        self.path = timing.path;
    }

    /// Fold the current sampling window into the reported figures.
    ///
    /// Returns false until a window has actually elapsed, so the overlay shows
    /// a measured rate rather than a rate extrapolated from a few frames.
    fn refresh(&mut self, now: Instant) -> bool {
        let Some(started) = self.window_started else {
            return false;
        };
        let elapsed = now.duration_since(started).as_secs_f64();
        if elapsed < 0.5 {
            return false;
        }
        self.fps = f64::from(self.frames_in_window) / elapsed;
        self.latency_avg_us = if self.frames_in_window == 0 {
            0
        } else {
            u32::try_from(self.latency_us_total / u128::from(self.frames_in_window))
                .unwrap_or(u32::MAX)
        };
        self.latency_peak_us = self.latency_us_max;
        self.window_started = Some(now);
        self.frames_in_window = 0;
        self.latency_us_total = 0;
        self.latency_us_max = 0;
        true
    }

    fn text(
        &self,
        width: u32,
        height: u32,
        depth: usize,
        total_frames: u64,
        surface_waits: u64,
    ) -> String {
        let frame_ms = if self.fps > 0.0 {
            1000.0 / self.fps
        } else {
            0.0
        };
        format!(
            "Limen  {width}x{height}\n\
             Desktop: {:.1} fps   {frame_ms:.1} ms/frame\n\
             present  avg {:.2} ms   peak {:.2} ms\n\
             path {}   drawables {depth}\n\
             frames {total_frames}   blit waits {surface_waits}",
            self.fps,
            f64::from(self.latency_avg_us) / 1000.0,
            f64::from(self.latency_peak_us) / 1000.0,
            if self.path.is_empty() { "-" } else { self.path },
        )
    }
}

static TRACE_PRESENTATION: OnceLock<bool> = OnceLock::new();
static TRACE_INPUT: OnceLock<bool> = OnceLock::new();

#[derive(Debug, Clone, Copy)]
struct PresentedTiming {
    frame_number: u64,
    flush_to_present_callback_us: u128,
    drawable_presented_time_seconds: f64,
    drawable_id: usize,
    path: &'static str,
    stages: Option<PresentedStages>,
}

#[derive(Debug, Clone, Copy)]
struct PresentedStages {
    flush_from_start: Duration,
    acquire_start_from_flush: Duration,
    acquire_end_from_flush: Duration,
    encode_end_from_flush: Duration,
}

fn background_activation_policy(background: bool) -> NSApplicationActivationPolicy {
    if background {
        NSApplicationActivationPolicy::Accessory
    } else {
        NSApplicationActivationPolicy::Regular
    }
}

impl MetalWindowSink {
    #[allow(clippy::too_many_lines)]
    pub(crate) fn create(configuration: &DisplayPreferences) -> Result<Box<dyn FrameSink>> {
        configuration.validate()?;
        let release_delay = diagnostic_release_delay(
            std::env::var("LIMEN_PRESENTATION_DIAGNOSTIC_RELEASE_DELAY_MS")
                .ok()
                .as_deref(),
        )?;
        let gpu_read_delay = diagnostic_release_delay(
            std::env::var("LIMEN_PRESENTATION_DIAGNOSTIC_GPU_READ_DELAY_MS")
                .ok()
                .as_deref(),
        )?;
        validate_diagnostic_delay_budget(release_delay, gpu_read_delay)?;
        if !release_delay.is_zero() {
            eprintln!(
                "presentation source-release diagnostic enabled: delay_ms={}",
                release_delay.as_millis()
            );
        }
        let main_thread =
            MainThreadMarker::new().context("display must be created on the main thread")?;
        let application = NSApplication::sharedApplication(main_thread);
        application.setActivationPolicy(background_activation_policy(
            std::env::var_os("LIMEN_BACKGROUND_WINDOW").is_some(),
        ));
        // Completing AppKit launch can activate even an accessory application.
        // Background correctness runs only need the event pump and an ordered
        // window, not the launch-time activation notification.
        if std::env::var_os("LIMEN_BACKGROUND_WINDOW").is_none() {
            application.finishLaunching();
        }

        let content_size = configuration.initial_content_size_points();
        let rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(content_size.width, content_size.height),
        );
        let mut style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;
        if configuration.resize_policy == ResizePolicy::FollowWindow {
            style |= NSWindowStyleMask::Resizable;
        }
        // SAFETY: The window is initialized on AppKit's main thread with a
        // finite content rectangle and standard style/backing values.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main_thread),
                rect,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str("Limen"));
        window.setAcceptsMouseMovedEvents(true);
        window.center();

        let view = NSView::initWithFrame(NSView::alloc(main_thread), rect);
        view.setWantsLayer(true);
        let layer = CAMetalLayer::new();
        let device = MTLCreateSystemDefaultDevice().context("Metal has no default device")?;
        let queue = device
            .newCommandQueue()
            .context("Metal could not create a command queue")?;
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        // Scanout reaches the drawable through a blit, which Metal forbids
        // for framebuffer-only textures (even when ordinary runs accept it).
        layer.setFramebufferOnly(false);
        let maximum_drawable_count = std::env::var("LIMEN_MAX_DRAWABLES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|count| matches!(count, 2 | 3))
            .unwrap_or(3);
        layer.setMaximumDrawableCount(maximum_drawable_count);
        if std::env::var_os("LIMEN_PRESENTATION_DIAGNOSTIC_UNSYNC")
            .is_some_and(|value| value == "1")
        {
            layer.setDisplaySyncEnabled(false);
            eprintln!("presentation diagnostic: display synchronization explicitly disabled");
        }
        eprintln!("Metal presentation drawable count: {maximum_drawable_count}");
        if crate::profiling::enabled() {
            eprintln!(
                "presentation policy: display_sync_enabled={}, maximum_drawable_count={maximum_drawable_count}",
                layer.displaySyncEnabled()
            );
        }
        layer.setContentsScale(match configuration.retina_scale {
            limen_core::RetinaScale::Standard => 1.0,
            limen_core::RetinaScale::Retina => 2.0,
        });
        layer.setDrawableSize(CGSize::new(
            f64::from(configuration.width),
            f64::from(configuration.height),
        ));
        layer.setFrame(rect);
        let cursor_layer = CALayer::new();
        cursor_layer.setHidden(true);
        cursor_layer.setAnchorPoint(CGPoint::new(0.0, 1.0));
        cursor_layer.setZPosition(1.0);
        // SAFETY: QuartzCore exposes this process-lifetime filter name as an
        // immutable extern static.
        unsafe {
            cursor_layer.setMinificationFilter(kCAFilterNearest);
            cursor_layer.setMagnificationFilter(kCAFilterNearest);
        }
        layer.addSublayer(&cursor_layer);
        // Unattended runs (benchmark capture, regression frames) need the
        // overlay without a keypress, so allow starting with it shown.
        let stats_visible = std::env::var_os("LIMEN_STATS_OVERLAY").is_some();
        let stats_layer = CATextLayer::new();
        stats_layer.setHidden(!stats_visible);
        stats_layer.setAnchorPoint(CGPoint::new(0.0, 1.0));
        // Above the guest cursor, so the overlay stays readable while the
        // pointer moves across it.
        stats_layer.setZPosition(2.0);
        stats_layer.setFontSize(12.0);
        stats_layer.setWrapped(false);
        stats_layer.setForegroundColor(Some(&CGColor::new_srgb(0.84, 0.86, 0.90, 1.0)));
        stats_layer.setBackgroundColor(Some(&CGColor::new_srgb(0.05, 0.06, 0.08, 0.82)));
        stats_layer.setContentsScale(layer.contentsScale());
        layer.addSublayer(&stats_layer);
        view.setLayer(Some(layer.as_super()));
        window.setContentView(Some(&view));
        let background = std::env::var_os("LIMEN_BACKGROUND_WINDOW").is_some();
        if background {
            window.orderBack(None);
        } else {
            window.makeKeyAndOrderFront(None);
            application.activate();
        }
        if configuration.fullscreen && !background {
            window.toggleFullScreen(None);
        }

        eprintln!(
            "Metal presentation: guest={}x{} points={:.1}x{:.1} retina={:?} refresh={}Hz resize={:?}",
            configuration.width,
            configuration.height,
            content_size.width,
            content_size.height,
            configuration.retina_scale,
            configuration.refresh_hz,
            configuration.resize_policy,
        );

        eprintln!(
            "pointer: click in the window to confine the cursor to the guest, \
             Control+Option (or Cmd+Escape) to release"
        );
        eprintln!("overlay: Cmd+Shift+P toggles presentation metrics on screen");
        if background || std::env::var_os("LIMEN_INPUT_TRACE").is_some() {
            eprintln!("LIMEN_INPUT_WINDOW:number={}", window.windowNumber());
        }

        Ok(Box::new(Self {
            application,
            window,
            layer,
            cursor_layer,
            cursor_image: None,
            cursor_announced: false,
            cursor_position: CursorPosition {
                x: 0,
                y: 0,
                hot_x: 0,
                hot_y: 0,
            },
            cursor_width: 0,
            cursor_height: 0,
            scanout_width: u32::from(configuration.width),
            scanout_height: u32::from(configuration.height),
            device,
            queue,
            angle_copy: None,
            virgl_surfaces: Vec::new(),
            virgl_next_surface: 0,
            virgl_surface_waits: 0,
            reported_surface_waits: 0,
            presentation_depth: maximum_drawable_count,
            capture: FrameCapture::from_environment(),
            pointer_captured: false,
            diagnostic_release_delay: release_delay,
            diagnostic_gpu_read_delay: gpu_read_delay,
            epoch: Instant::now(),
            frame_count: 0,
            presented: Arc::new(Mutex::new(VecDeque::new())),
            stats_layer,
            guest_telemetry: limen_core::DisplayTelemetry::default(),
            requested_refresh_hz: configuration.refresh_hz,
            rate_warning: None,
            stats: StatsOverlay {
                visible: stats_visible,
                ..StatsOverlay::default()
            },
        }))
    }

    fn draw_texture(
        &mut self,
        texture: &ProtocolObject<dyn MTLTexture>,
        source: PresentationRectangle,
        flush_received_at: Instant,
        path: &'static str,
        source_read: Option<SourceReadCompletion>,
    ) -> Result<(
        PresentationReceipt,
        Retained<ProtocolObject<dyn MTLCommandBuffer>>,
    )> {
        if source.width == 0 || source.height == 0 {
            bail!("cannot present an empty Metal region");
        }
        let acquire_profile = crate::profiling::span("present.drawable_acquire", 0);
        let trace = *TRACE_PRESENTATION
            .get_or_init(|| std::env::var_os("LIMEN_PRESENTATION_TRACE").is_some());
        let acquire_start = trace.then(Instant::now);
        let drawable = self
            .layer
            .nextDrawable()
            .context("CAMetalLayer has no drawable available")?;
        let acquire_end = trace.then(Instant::now);
        drop(acquire_profile);
        self.layer.as_super().setHidden(false);
        let destination = drawable.texture();
        let command_buffer = self
            .queue
            .commandBuffer()
            .context("Metal could not create a command buffer")?;
        if source_read.is_some() && !command_buffer.retainedReferences() {
            bail!("scanout source read requires Metal to retain its backing resources");
        }
        let frame_number = self.frame_count.saturating_add(1);
        let delayed_read_event =
            self.diagnostic_read_wait(&command_buffer, source_read.is_some())?;
        let encoder = command_buffer
            .blitCommandEncoder()
            .context("Metal could not create a blit encoder")?;
        // SAFETY: The source rectangle is validated by virtio-gpu, both
        // textures stay retained through command-buffer submission, and the
        // destination layer is sized to the scanout.
        unsafe {
            encoder.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                texture,
                0,
                0,
                MTLOrigin {
                    x: source.x as usize,
                    y: source.y as usize,
                    z: 0,
                },
                MTLSize {
                    width: source.width as usize,
                    height: source.height as usize,
                    depth: 1,
                },
                &destination,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
            );
        }
        encoder.endEncoding();
        // Keep each stage tied to the drawable that reaches the display log.
        // Between-frame gaps use the presenter epoch for flushes and Metal's
        // own clock for display. The two clocks do not share a logged origin.
        let stages = acquire_start
            .zip(acquire_end)
            .map(|(start, end)| PresentedStages {
                flush_from_start: flush_received_at.duration_since(self.epoch),
                acquire_start_from_flush: start.duration_since(flush_received_at),
                acquire_end_from_flush: end.duration_since(flush_received_at),
                encode_end_from_flush: flush_received_at.elapsed(),
            });
        let metal_drawable: &ProtocolObject<dyn MTLDrawable> = ProtocolObject::from_ref(&*drawable);
        self.track_presented_drawable(
            metal_drawable,
            frame_number,
            flush_received_at,
            path,
            stages,
        );
        command_buffer.presentDrawable(metal_drawable);
        if let Some(completion) = source_read {
            let release_delay = self.diagnostic_release_delay;
            let block = RcBlock::new(
                move |buffer: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                    // SAFETY: Metal retains the command buffer and its referenced
                    // texture/MTLBuffer until this completion handler finishes.
                    let buffer = unsafe { buffer.as_ref() };
                    let success = buffer.status() == MTLCommandBufferStatus::Completed;
                    if !release_delay.is_zero() {
                        // A diagnostic holds the *notification*, never reports
                        // a read complete early. Metal and the VMM retain the
                        // source backing throughout the delay. Default is zero.
                        eprintln!(
                            "presentation source-release diagnostic: frame={frame_number}, gpu_complete={success}, delay_ms={}",
                            release_delay.as_millis()
                        );
                        std::thread::sleep(release_delay);
                    }
                    completion.finish(success);
                },
            );
            // SAFETY: Metal copies the handler and supplies its command buffer.
            unsafe { command_buffer.addCompletedHandler(RcBlock::as_ptr(&block)) };
        }
        self.commit_presenter_buffer(&command_buffer, delayed_read_event, frame_number)?;
        self.frame_count = frame_number;
        Ok((
            PresentationReceipt {
                frame_number: self.frame_count,
                enqueued_after: self.epoch.elapsed(),
            },
            command_buffer,
        ))
    }

    fn track_presented_drawable(
        &self,
        drawable: &ProtocolObject<dyn MTLDrawable>,
        frame_number: u64,
        flush_received_at: Instant,
        path: &'static str,
        stages: Option<PresentedStages>,
    ) {
        let presented = Arc::clone(&self.presented);
        let block = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            let callback_latency = flush_received_at.elapsed();
            crate::profiling::observe("present.flush_to_callback", callback_latency, 0);
            // SAFETY: Metal supplies the callback argument and retains the
            // drawable for the duration of the callback.
            let drawable = unsafe { drawable.as_ref() };
            let presented_time = drawable.presentedTime();
            if let Ok(mut timings) = presented.lock() {
                timings.push_back(PresentedTiming {
                    frame_number,
                    flush_to_present_callback_us: callback_latency.as_micros(),
                    drawable_presented_time_seconds: presented_time,
                    drawable_id: drawable.drawableID(),
                    path,
                    stages,
                });
            }
        });
        // SAFETY: `block` has the exact handler signature required by Metal;
        // Metal copies it and calls it after the drawable is presented.
        unsafe { drawable.addPresentedHandler(RcBlock::as_ptr(&block)) };
    }

    fn diagnostic_read_wait(
        &self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        has_source_read: bool,
    ) -> Result<Option<Retained<ProtocolObject<dyn MTLSharedEvent>>>> {
        if !has_source_read || self.diagnostic_gpu_read_delay.is_zero() {
            return Ok(None);
        }
        let event = self
            .device
            .newSharedEvent()
            .context("Metal could not create diagnostic GPU event")?;
        let metal_event: &ProtocolObject<dyn MTLEvent> = ProtocolObject::from_ref(&*event);
        command_buffer.encodeWaitForEvent_value(metal_event, 1);
        Ok(Some(event))
    }

    fn commit_presenter_buffer(
        &self,
        command_buffer: &ProtocolObject<dyn MTLCommandBuffer>,
        delayed_read_event: Option<Retained<ProtocolObject<dyn MTLSharedEvent>>>,
        frame_number: u64,
    ) -> Result<()> {
        if let Some(event) = delayed_read_event {
            let delay = self.diagnostic_gpu_read_delay;
            // The event and queued command buffer own their references. This
            // bounded diagnostic stalls the GPU before the source read; it
            // never signals source completion or blocks the host event loop.
            // Spawn before commit so a failed spawn cannot strand a GPU wait.
            std::thread::Builder::new()
                .name("presentation-gpu-read-probe".into())
                .spawn(move || {
                    std::thread::sleep(delay);
                    eprintln!("presentation GPU-read diagnostic signal: frame={frame_number}");
                    event.setSignaledValue(1);
                })
                .context("cannot start diagnostic GPU-read signal thread")?;
            command_buffer.commit();
            eprintln!(
                "presentation GPU-read diagnostic pending: frame={frame_number}, delay_ms={}, command_status={:?}",
                delay.as_millis(),
                command_buffer.status()
            );
        } else {
            command_buffer.commit();
        }
        Ok(())
    }

    fn capture_pointer(&mut self) {
        if self.pointer_captured {
            return;
        }
        // Disconnect and hide the host cursor without moving it. The guest
        // receives relative motion while the player retains their macOS cursor
        // position for an unsurprising release/focus change.
        // SAFETY: Both calls are process-wide pointer settings with no memory
        // preconditions, and `release_pointer` restores them.
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(0);
        }
        NSCursor::hide();
        self.pointer_captured = true;
        eprintln!(
            "pointer captured: the cursor is confined to the guest; press Control+Option to release"
        );
    }

    fn release_pointer(&mut self) {
        if !self.pointer_captured {
            return;
        }
        self.pointer_captured = false;
        NSCursor::unhide();
        // SAFETY: Balances the association disabled by `capture_pointer`.
        unsafe {
            CGAssociateMouseAndMouseCursorPosition(1);
        }
        eprintln!("pointer released: click in the window to capture it again");
    }

    fn update_cursor_geometry(&self) {
        if self.cursor_image.is_none() || self.scanout_width == 0 || self.scanout_height == 0 {
            self.cursor_layer.setHidden(true);
            return;
        }
        let parent = self.layer.bounds();
        let scale_x = parent.size.width / f64::from(self.scanout_width);
        let scale_y = parent.size.height / f64::from(self.scanout_height);
        // virtio-gpu cursor positions are the image's top-left (the DRM cursor
        // plane's CRTC_X/Y); the hotspot only says where the pointer is in it.
        let left = f64::from(self.cursor_position.x);
        let top = f64::from(self.cursor_position.y);

        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.cursor_layer.setBounds(CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(
                f64::from(self.cursor_width) * scale_x,
                f64::from(self.cursor_height) * scale_y,
            ),
        ));
        self.cursor_layer.setPosition(CGPoint::new(
            left * scale_x,
            parent.size.height - top * scale_y,
        ));
        self.cursor_layer.setHidden(false);
        CATransaction::commit();
    }

    fn configure_drawable(&mut self, width: u32, height: u32, pixel_format: MTLPixelFormat) {
        let size = CGSize::new(f64::from(width), f64::from(height));
        if self.layer.pixelFormat() != pixel_format {
            self.layer.setPixelFormat(pixel_format);
        }
        if self.layer.drawableSize() != size {
            self.layer.setDrawableSize(size);
        }
        if self.scanout_width != width || self.scanout_height != height {
            self.scanout_width = width;
            self.scanout_height = height;
            self.layout_viewport();
            self.update_cursor_geometry();
        }
    }

    fn layout_viewport(&self) {
        if let Some(view) = self.window.contentView() {
            let bounds = view.bounds();
            let width = f64::from(self.scanout_width.max(1));
            let height = f64::from(self.scanout_height.max(1));
            let scale = (bounds.size.width / width).min(bounds.size.height / height);
            let size = NSSize::new(width * scale, height * scale);
            let frame = NSRect::new(
                NSPoint::new(
                    (bounds.size.width - size.width) / 2.0,
                    (bounds.size.height - size.height) / 2.0,
                ),
                size,
            );
            if self.layer.frame() != frame {
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                self.layer.setFrame(frame);
                self.update_cursor_geometry();
                CATransaction::commit();
            }
        }
    }

    /// Presenting from a single `IOSurface` is a use-after-write race: the blit
    /// that reads it into a drawable is still queued when the renderer starts
    /// converting the next frame into the same memory, which tears the two
    /// frames together in GPU-tile-sized blocks. The surface is therefore
    /// rotated across as many buffers as the layer has drawables.
    fn ensure_virgl_surfaces(&mut self, width: u32, height: u32) -> Result<()> {
        if self.virgl_surfaces.first().is_some_and(|backing| {
            backing.surface.width() == width && backing.surface.height() == height
        }) {
            return Ok(());
        }

        for backing in &mut self.virgl_surfaces {
            backing.wait_for_reader();
        }
        self.virgl_surfaces.clear();
        self.virgl_next_surface = 0;

        for _ in 0..self.presentation_depth {
            let surface = ScopedIOSurface::new_bgra(width, height)
                .context("could not allocate VirGL IOSurface")?;
            // SAFETY: The descriptor dimensions match the retained IOSurface.
            let descriptor = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    MTLPixelFormat::BGRA8Unorm,
                    width as usize,
                    height as usize,
                    false,
                )
            };
            let texture = self
                .device
                .newTextureWithDescriptor_iosurface_plane(&descriptor, surface.as_objc_ref(), 0)
                .context("Metal could not wrap the VirGL IOSurface")?;
            self.virgl_surfaces.push(VirglPresentationSurface {
                surface,
                texture,
                reader: None,
            });
        }
        Ok(())
    }

    fn present_classic_virgl(&mut self, frame: MetalFrame) -> Result<PresentationReceipt> {
        self.ensure_virgl_surfaces(frame.source.width, frame.source.height)?;
        let index = self.virgl_next_surface;
        self.virgl_next_surface = (index + 1) % self.virgl_surfaces.len();

        let backing = self
            .virgl_surfaces
            .get_mut(index)
            .context("VirGL IOSurface disappeared after allocation")?;
        if backing.wait_for_reader() {
            self.virgl_surface_waits = self.virgl_surface_waits.saturating_add(1);
        }
        let backing = &self.virgl_surfaces[index];
        let surface_ptr = backing.surface.as_ptr();
        let texture = backing.texture.clone();

        // get_or_insert evaluates its argument even when the cached session
        // exists. Context creation is expensive and must happen only once.
        if self.angle_copy.is_none() {
            self.angle_copy = Some(
                AngleCopy::new()
                    .context("ANGLE could not create the VirGL scanout copy session")?,
            );
        }
        let angle_copy = self
            .angle_copy
            .as_mut()
            .context("ANGLE scanout copy session was not initialized")?;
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
            None,
        ) {
            bail!("ANGLE could not synchronize/copy the VirGL Metal scanout into IOSurface");
        }

        if let Some(capture) = self.capture.as_mut() {
            let backing = &self.virgl_surfaces[index];
            capture.capture(&backing.surface, self.frame_count.saturating_add(1));
        }

        self.configure_drawable(
            frame.source.width,
            frame.source.height,
            MTLPixelFormat::BGRA8Unorm,
        );
        let (receipt, reader) = self.draw_texture(
            &texture,
            PresentationRectangle {
                x: 0,
                y: 0,
                width: frame.source.width,
                height: frame.source.height,
            },
            frame.flush_received_at,
            "virgl-angle-iosurface",
            None,
        )?;
        self.virgl_surfaces[index].reader = Some(reader);
        Ok(receipt)
    }
}

impl FrameSink for MetalWindowSink {
    fn update_guest_display(&mut self, report: &limen_core::GuestDisplayReport) {
        let now = Instant::now();
        self.guest_telemetry.update(report.clone(), now);
    }
    fn present_cpu(&mut self, frame: CpuFrame<'_>) -> Result<PresentationReceipt> {
        let _profile = crate::profiling::span("present.cpu_upload", 0);
        let pixel_format = metal_pixel_format(frame.format)?;
        self.configure_drawable(frame.source.width, frame.source.height, pixel_format);
        // SAFETY: Dimensions and format were validated by virtio-gpu and the
        // returned descriptor is used with those same values.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                pixel_format,
                frame.width as usize,
                frame.height as usize,
                false,
            )
        };
        let texture = self
            .device
            .newTextureWithDescriptor(&descriptor)
            .context("Metal could not allocate the CPU scanout texture")?;
        let bytes = NonNull::new(frame.pixels.as_ptr().cast_mut().cast::<c_void>())
            .context("CPU frame has a null pixel pointer")?;
        // SAFETY: `pixels` covers width * height * four bytes and remains live
        // until replaceRegion has copied it into the texture.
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
        let path = match frame.path {
            PresentationPath::TwoDimensional => "2d",
            PresentationPath::GuestBlob => "guest-blob",
        };
        self.draw_texture(&texture, frame.source, frame.flush_received_at, path, None)
            .map(|(receipt, _)| receipt)
    }

    fn present_metal(&mut self, frame: MetalFrame) -> Result<PresentationReceipt> {
        let _profile = crate::profiling::span("present.metal_encode", 0);
        if frame.texture.is_null() {
            bail!("renderer returned a null Metal scanout texture");
        }
        if frame.path == MetalFramePath::ClassicVirgl && !cfg!(feature = "virgl-cgl") {
            return self.present_classic_virgl(frame);
        }

        // SAFETY: virglrenderer guarantees a live retained id<MTLTexture> for
        // the lifetime of the enclosing scanout handle.
        let texture = unsafe { &*frame.texture.cast::<ProtocolObject<dyn MTLTexture>>() };
        let pixel_format = texture.pixelFormat();
        self.configure_drawable(frame.source.width, frame.source.height, pixel_format);
        let (receipt, reader) = self.draw_texture(
            texture,
            frame.source,
            frame.flush_received_at,
            if cfg!(feature = "virgl-cgl") && frame.path == MetalFramePath::ClassicVirgl {
                "virgl-cgl-iosurface"
            } else {
                "native-metal"
            },
            None,
        )?;
        if cfg!(feature = "virgl-cgl") && frame.path == MetalFramePath::ClassicVirgl {
            // CGL and Metal share this IOSurface. The classic retirement fence
            // orders GL writes before this read; block the device dispatcher
            // until Metal finishes reading before accepting new GL writes.
            // This CPU wait is explicit bring-up synchronization, not a claim
            // of asynchronous cross-API fencing or zero synchronization cost.
            reader.waitUntilCompleted();
            if reader.status() != MTLCommandBufferStatus::Completed {
                bail!("CGL IOSurface Metal presentation failed");
            }
        }
        Ok(receipt)
    }

    fn present_metal_with_release(
        &mut self,
        frame: MetalFrame,
        completion: SourceReadCompletion,
    ) -> Result<PresentationReceipt> {
        if frame.texture.is_null() || frame.path != MetalFramePath::Direct {
            bail!("source-release presentation requires a native Metal blob texture");
        }
        // SAFETY: The VMM retains the scanout handle through source completion,
        // and a default Metal command buffer retains all encoded resources.
        let texture = unsafe { &*frame.texture.cast::<ProtocolObject<dyn MTLTexture>>() };
        self.configure_drawable(
            frame.source.width,
            frame.source.height,
            texture.pixelFormat(),
        );
        self.draw_texture(
            texture,
            frame.source,
            frame.flush_received_at,
            "native-metal",
            Some(completion),
        )
        .map(|(receipt, _)| receipt)
    }

    fn update_cursor(&mut self, frame: CursorFrame<'_>) -> Result<()> {
        let image = make_cursor_image(&frame)?;
        let image_ref: &CGImage = &image;
        // SAFETY: CGImageRef is toll-free bridged for CALayer's `contents`
        // property, and `cursor_image` retains it for as long as it is set.
        let contents = unsafe { &*std::ptr::from_ref(image_ref).cast::<AnyObject>() };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        unsafe { self.cursor_layer.setContents(Some(contents)) };
        CATransaction::commit();

        self.cursor_image = Some(image);
        if !self.cursor_announced {
            eprintln!(
                "virtio-gpu cursor overlay enabled: {}x{}, format={}, hotspot={},{}",
                frame.width, frame.height, frame.format, frame.hot_x, frame.hot_y
            );
            self.cursor_announced = true;
        }
        self.cursor_width = frame.width;
        self.cursor_height = frame.height;
        self.cursor_position = CursorPosition {
            x: frame.x,
            y: frame.y,
            hot_x: frame.hot_x,
            hot_y: frame.hot_y,
        };
        if *TRACE_INPUT.get_or_init(|| std::env::var_os("LIMEN_INPUT_TRACE").is_some()) {
            eprintln!(
                "LIMEN_INPUT_CURSOR:x={}:y={}:hot_x={}:hot_y={}",
                frame.x, frame.y, frame.hot_x, frame.hot_y
            );
        }
        self.update_cursor_geometry();
        Ok(())
    }

    fn move_cursor(&mut self, position: CursorPosition) -> Result<()> {
        self.cursor_position = position;
        if *TRACE_INPUT.get_or_init(|| std::env::var_os("LIMEN_INPUT_TRACE").is_some()) {
            eprintln!(
                "LIMEN_INPUT_CURSOR:x={}:y={}:hot_x={}:hot_y={}",
                position.x, position.y, position.hot_x, position.hot_y
            );
        }
        self.update_cursor_geometry();
        Ok(())
    }

    fn clear_cursor(&mut self) -> Result<()> {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.cursor_layer.setHidden(true);
        // SAFETY: nil is always valid for CALayer contents.
        unsafe { self.cursor_layer.setContents(None) };
        CATransaction::commit();
        self.cursor_image = None;
        Ok(())
    }

    fn clear(&mut self) -> Result<()> {
        self.layer.as_super().setHidden(true);
        Ok(())
    }

    fn pump_events(
        &mut self,
        input: &mut VecDeque<HostInputEvent>,
    ) -> Result<HostPresentationEvent> {
        let expiration = NSDate::dateWithTimeIntervalSinceNow(0.0);
        // SAFETY: Foundation exposes this immutable process-lifetime run-loop
        // mode as an extern static reference.
        let run_loop_mode = unsafe { NSDefaultRunLoopMode };
        let started = Instant::now();
        let mut processed = 0_usize;
        while processed < MAX_HOST_EVENTS_PER_PUMP && started.elapsed() < HOST_EVENT_PUMP_BUDGET {
            let Some(event) = self
                .application
                .nextEventMatchingMask_untilDate_inMode_dequeue(
                    NSEventMask::Any,
                    Some(&expiration),
                    run_loop_mode,
                    true,
                )
            else {
                break;
            };
            processed += 1;
            let trace_input =
                *TRACE_INPUT.get_or_init(|| std::env::var_os("LIMEN_INPUT_TRACE").is_some());
            trace_received_input(&event, &self.window, trace_input);
            if event.windowNumber() == self.window.windowNumber() {
                if is_stats_toggle(&event) {
                    self.toggle_stats_overlay();
                    continue;
                }
                match self.classify_pointer_event(&event) {
                    PointerCaptureAction::Release {
                        clear_host_modifiers,
                    } => {
                        self.release_pointer();
                        if clear_host_modifiers {
                            for code in HOST_CHORD_LINUX_MODIFIERS {
                                input.push_back(HostInputEvent::Key { code, value: 0 });
                            }
                        }
                        continue;
                    }
                    PointerCaptureAction::Capture => self.capture_pointer(),
                    PointerCaptureAction::None => {}
                }
                // Relative-pointer motion has no meaningful uncaptured mode:
                // forwarding it while the macOS cursor is still free lets
                // incidental hover movement control the guest.  More
                // importantly, it leaves a feedback path between AppKit's
                // cursor tracking and the guest cursor overlay.  A primary
                // click captures first, so that click and every subsequent
                // pointer event still reach the guest.
                forward_input_event(&event, self.pointer_captured, trace_input, input);
                // Keyboard events delivered to the guest must not also be
                // dispatched to AppKit. With no native text responder,
                // AppKit turns each forwarded key-down into the system
                // "unhandled key" beep while the guest still receives it.
                if is_keyboard_event(&event) {
                    continue;
                }
            }
            self.application.sendEvent(&event);
        }
        self.application.updateWindows();
        // Never leave the pointer captured by a window the player has left, or
        // they have no way to reach the rest of the desktop.
        if self.pointer_captured && !self.window.isKeyWindow() {
            self.release_pointer();
        }
        self.layout_viewport();
        let trace_presentation = *TRACE_PRESENTATION
            .get_or_init(|| std::env::var_os("LIMEN_PRESENTATION_TRACE").is_some());
        if trace_presentation && self.virgl_surface_waits != self.reported_surface_waits {
            self.reported_surface_waits = self.virgl_surface_waits;
            eprintln!(
                "presentation surface pool: depth={}, frames blocked on an in-flight blit={}",
                self.presentation_depth, self.virgl_surface_waits,
            );
        }
        if let Ok(mut timings) = self.presented.lock() {
            for _ in 0..MAX_PRESENTED_TIMINGS_PER_PUMP {
                let Some(timing) = timings.pop_front() else {
                    break;
                };
                self.stats.record(&timing);
                if trace_presentation || timing.frame_number == 1 {
                    let stage_suffix = timing.stages.map_or_else(String::new, |stages| {
                        format!(
                            ", flush_since_presenter_start_us={}, flush_to_acquire_start_us={}, flush_to_acquire_end_us={}, flush_to_encode_end_us={}",
                            stages.flush_from_start.as_micros(),
                            stages.acquire_start_from_flush.as_micros(),
                            stages.acquire_end_from_flush.as_micros(),
                            stages.encode_end_from_flush.as_micros(),
                        )
                    });
                    eprintln!(
                        "presentation completed: path={}, frame={}, drawable={}, flush_to_present_callback_us={}, drawable_presented_time_seconds={:.9}{stage_suffix}",
                        timing.path,
                        timing.frame_number,
                        timing.drawable_id,
                        timing.flush_to_present_callback_us,
                        timing.drawable_presented_time_seconds,
                    );
                }
            }
        }
        self.update_rate_warning();
        self.update_stats_overlay();
        Ok(if self.window.isVisible() {
            HostPresentationEvent::Continue
        } else {
            HostPresentationEvent::CloseRequested
        })
    }
}

enum PointerCaptureAction {
    None,
    Capture,
    /// `clear_host_modifiers` is set when the chord itself is modifier-only.
    /// The guest already saw those modifiers go down, so they have to be
    /// released explicitly or they stay stuck inside the guest.
    Release {
        clear_host_modifiers: bool,
    },
}

impl MetalWindowSink {
    fn classify_pointer_event(&self, event: &NSEvent) -> PointerCaptureAction {
        let event_type = event.r#type();
        let flags = event.modifierFlags();
        // UTM and Parallels both release on Control+Option, so use the chord
        // people already have in their fingers. Being modifier-only, it does
        // not collide with a shortcut the guest wants to handle itself.
        if event_type == NSEventType::FlagsChanged
            && flags.contains(NSEventModifierFlags::Control)
            && flags.contains(NSEventModifierFlags::Option)
        {
            return PointerCaptureAction::Release {
                clear_host_modifiers: true,
            };
        }
        if event_type == NSEventType::KeyDown
            && event.keyCode() == ESCAPE_KEY_CODE
            && flags.contains(NSEventModifierFlags::Command)
        {
            return PointerCaptureAction::Release {
                clear_host_modifiers: false,
            };
        }
        if !self.pointer_captured && event_type == NSEventType::LeftMouseDown {
            return PointerCaptureAction::Capture;
        }
        PointerCaptureAction::None
    }

    fn update_rate_warning(&mut self) {
        if self.epoch.elapsed().as_secs() < 5 {
            return;
        }
        let warning = self
            .guest_telemetry
            .rate_warning(self.requested_refresh_hz, Instant::now());
        if warning == self.rate_warning {
            return;
        }
        if let Some(warning) = &warning {
            eprintln!("LIMEN_DISPLAY_RATE_WARNING:{warning}");
            self.stats.visible = true;
            self.stats_layer.setHidden(false);
        } else {
            eprintln!(
                "LIMEN_DISPLAY_RATE_CONFIRMED:{} Hz guest and presenter target",
                self.requested_refresh_hz
            );
        }
        self.rate_warning = warning;
    }

    fn update_stats_overlay(&mut self) {
        if !self.stats.visible {
            return;
        }
        let now = Instant::now();
        if !self.stats.refresh(now) {
            return;
        }
        self.stats.last_refresh = Some(now);
        let text = self.stats.text(
            self.scanout_width,
            self.scanout_height,
            self.presentation_depth,
            self.frame_count,
            self.virgl_surface_waits,
        );
        let text = format!(
            "{text}\n{}",
            self.guest_telemetry
                .overlay_text(self.requested_refresh_hz, now)
        );
        if *TRACE_PRESENTATION
            .get_or_init(|| std::env::var_os("LIMEN_PRESENTATION_TRACE").is_some())
        {
            // The overlay draws into the host window, which never appears in
            // captured scanout frames. Logging the same figures keeps the
            // feature checkable from an unattended run.
            eprintln!("presentation overlay: {}", text.replace('\n', " | "));
        }
        let string = NSString::from_str(&text);
        // Layer geometry must not animate, or the overlay slides on every
        // refresh instead of updating in place.
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // SAFETY: `setString:` accepts an NSString, which is what is passed.
        unsafe { self.stats_layer.setString(Some(&string)) };
        self.stats_layer
            .setContentsScale(self.layer.contentsScale());
        let line_count = u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
        let height = f64::from(line_count) * 15.0 + 10.0;
        self.stats_layer.setBounds(CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(520.0_f64.min(self.layer.bounds().size.width - 24.0), height),
        ));
        // A sublayer's position is expressed in the parent's bounds, not its
        // frame. With the anchor at the top-left, the y axis still runs upward,
        // so the top edge sits a fixed inset below the parent's height.
        let parent = self.layer.bounds();
        self.stats_layer
            .setPosition(CGPoint::new(12.0, parent.size.height - 12.0));
        CATransaction::commit();
    }

    fn toggle_stats_overlay(&mut self) {
        self.stats.visible = !self.stats.visible;
        self.stats_layer.setHidden(!self.stats.visible);
        if self.stats.visible {
            // Start a fresh sampling window so the first reading describes the
            // period the overlay was actually on screen.
            self.stats.window_started = Some(Instant::now());
            self.stats.frames_in_window = 0;
            self.stats.latency_us_total = 0;
            self.stats.latency_us_max = 0;
            self.stats.last_refresh = None;
        }
    }
}

const ESCAPE_KEY_CODE: u16 = 53;
const P_KEY_CODE: u16 = 35;

/// Linux key codes for both Control and Option pairs, released together when
/// the host claims the modifier-only capture chord.
const HOST_CHORD_LINUX_MODIFIERS: [u16; 4] = [29, 97, 56, 100];

fn is_stats_toggle(event: &NSEvent) -> bool {
    let flags = event.modifierFlags();
    event.r#type() == NSEventType::KeyDown
        && event.keyCode() == P_KEY_CODE
        && flags.contains(NSEventModifierFlags::Command)
        && flags.contains(NSEventModifierFlags::Shift)
}

fn is_keyboard_event(event: &NSEvent) -> bool {
    matches!(
        event.r#type(),
        NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged
    )
}

fn is_pointer_event_type(event_type: NSEventType) -> bool {
    matches!(
        event_type,
        NSEventType::MouseMoved
            | NSEventType::LeftMouseDragged
            | NSEventType::RightMouseDragged
            | NSEventType::OtherMouseDragged
            | NSEventType::LeftMouseDown
            | NSEventType::LeftMouseUp
            | NSEventType::RightMouseDown
            | NSEventType::RightMouseUp
            | NSEventType::OtherMouseDown
            | NSEventType::OtherMouseUp
            | NSEventType::ScrollWheel
    )
}

fn should_forward_input(event: &NSEvent, pointer_captured: bool) -> bool {
    should_forward_event_type(event.r#type(), pointer_captured)
}

fn should_forward_event_type(event_type: NSEventType, pointer_captured: bool) -> bool {
    !is_pointer_event_type(event_type) || pointer_captured
}

fn trace_received_input(event: &NSEvent, window: &NSWindow, enabled: bool) {
    if enabled && (is_keyboard_event(event) || is_pointer_event_type(event.r#type())) {
        eprintln!(
            "LIMEN_INPUT_STAGE:appkit-received:event={:?}:event_window={}:target_window={}:target_key={}",
            event.r#type(),
            event.windowNumber(),
            window.windowNumber(),
            window.isKeyWindow(),
        );
    }
}

fn forward_input_event(
    event: &NSEvent,
    pointer_captured: bool,
    trace_input: bool,
    output: &mut VecDeque<HostInputEvent>,
) {
    if !should_forward_input(event, pointer_captured) {
        return;
    }
    if trace_input && (is_keyboard_event(event) || is_pointer_event_type(event.r#type())) {
        if is_keyboard_event(event) {
            eprintln!(
                "LIMEN_INPUT_STAGE:appkit-accepted:event={:?}:key_code={}",
                event.r#type(),
                event.keyCode(),
            );
        } else {
            eprintln!(
                "LIMEN_INPUT_STAGE:appkit-accepted:event={:?}",
                event.r#type(),
            );
        }
    }
    let before = output.len();
    translate_input_event(event, output);
    if trace_input && output.len() > before {
        eprintln!(
            "LIMEN_INPUT_STAGE:limen-translated:events={}",
            output.len() - before,
        );
    }
}

fn translate_input_event(event: &NSEvent, output: &mut VecDeque<HostInputEvent>) {
    let event_type = event.r#type();
    if event_type == NSEventType::KeyDown || event_type == NSEventType::KeyUp {
        if let Some(code) = mac_key_to_linux(event.keyCode()) {
            let value = if event_type == NSEventType::KeyUp {
                0
            } else if event.isARepeat() {
                2
            } else {
                1
            };
            output.push_back(HostInputEvent::Key { code, value });
        }
        return;
    }

    if event_type == NSEventType::FlagsChanged {
        if let Some((code, mask)) = mac_modifier_to_linux(event.keyCode()) {
            output.push_back(HostInputEvent::Key {
                code,
                value: i32::from(event.modifierFlags().contains(mask)),
            });
        }
        return;
    }

    if matches!(
        event_type,
        NSEventType::MouseMoved
            | NSEventType::LeftMouseDragged
            | NSEventType::RightMouseDragged
            | NSEventType::OtherMouseDragged
    ) {
        let dx = quantize_relative(event.deltaX());
        // `deltaY` on a mouse-moved event is the driver's motion delta, which
        // already grows downward like Linux REL_Y. Only NSEvent *locations*
        // use AppKit's y-up window coordinates, so this must not be negated.
        let dy = quantize_relative(event.deltaY());
        if dx != 0 || dy != 0 {
            output.push_back(HostInputEvent::PointerMotion { dx, dy });
        }
        return;
    }

    let button = match event_type {
        NSEventType::LeftMouseDown | NSEventType::LeftMouseUp => Some(0),
        NSEventType::RightMouseDown | NSEventType::RightMouseUp => Some(1),
        NSEventType::OtherMouseDown | NSEventType::OtherMouseUp => {
            u8::try_from(event.buttonNumber()).ok()
        }
        _ => None,
    };
    if let Some(button) = button {
        let pressed = matches!(
            event_type,
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
        );
        output.push_back(HostInputEvent::PointerButton { button, pressed });
        return;
    }

    if event_type == NSEventType::ScrollWheel {
        let value = quantize_relative(event.scrollingDeltaY());
        let horizontal = quantize_relative(-event.scrollingDeltaX());
        if value != 0 || horizontal != 0 {
            output.push_back(HostInputEvent::PointerWheel { value, horizontal });
        }
    }
}

impl Drop for MetalWindowSink {
    fn drop(&mut self) {
        self.release_pointer();
    }
}

fn mac_modifier_to_linux(key_code: u16) -> Option<(u16, NSEventModifierFlags)> {
    match key_code {
        // Match the embedded app's Mac-style copy/paste shortcuts.
        54 => Some((97, NSEventModifierFlags::Command)),
        55 => Some((29, NSEventModifierFlags::Command)),
        56 => Some((42, NSEventModifierFlags::Shift)),
        57 => Some((58, NSEventModifierFlags::CapsLock)),
        58 => Some((56, NSEventModifierFlags::Option)),
        59 => Some((29, NSEventModifierFlags::Control)),
        60 => Some((54, NSEventModifierFlags::Shift)),
        61 => Some((100, NSEventModifierFlags::Option)),
        62 => Some((97, NSEventModifierFlags::Control)),
        _ => None,
    }
}

fn mac_key_to_linux(key_code: u16) -> Option<u16> {
    Some(match key_code {
        0 => 30,    // A
        1 => 31,    // S
        2 => 32,    // D
        3 => 33,    // F
        4 => 35,    // H
        5 => 34,    // G
        6 => 44,    // Z
        7 => 45,    // X
        8 => 46,    // C
        9 => 47,    // V
        11 => 48,   // B
        12 => 16,   // Q
        13 => 17,   // W
        14 => 18,   // E
        15 => 19,   // R
        16 => 21,   // Y
        17 => 20,   // T
        18 => 2,    // 1
        19 => 3,    // 2
        20 => 4,    // 3
        21 => 5,    // 4
        22 => 7,    // 6
        23 => 6,    // 5
        24 => 13,   // =
        25 => 10,   // 9
        26 => 8,    // 7
        27 => 12,   // -
        28 => 9,    // 8
        29 => 11,   // 0
        30 => 27,   // ]
        31 => 24,   // O
        32 => 22,   // U
        33 => 26,   // [
        34 => 23,   // I
        35 => 25,   // P
        36 => 28,   // Return
        37 => 38,   // L
        38 => 36,   // J
        39 => 40,   // '
        40 => 37,   // K
        41 => 39,   // ;
        42 => 43,   // backslash
        43 => 51,   // ,
        44 => 53,   // /
        45 => 49,   // N
        46 => 50,   // M
        47 => 52,   // .
        48 => 15,   // Tab
        49 => 57,   // Space
        50 => 41,   // grave
        51 => 14,   // Backspace
        53 => 1,    // Escape
        65 => 83,   // keypad .
        67 => 55,   // keypad *
        69 => 78,   // keypad +
        75 => 98,   // keypad /
        76 => 96,   // keypad Enter
        78 => 74,   // keypad -
        81 => 117,  // keypad =
        82 => 82,   // keypad 0
        83 => 79,   // keypad 1
        84 => 80,   // keypad 2
        85 => 81,   // keypad 3
        86 => 75,   // keypad 4
        87 => 76,   // keypad 5
        88 => 77,   // keypad 6
        89 => 71,   // keypad 7
        91 => 72,   // keypad 8
        92 => 73,   // keypad 9
        96 => 63,   // F5
        97 => 64,   // F6
        98 => 65,   // F7
        99 => 61,   // F3
        100 => 66,  // F8
        101 => 67,  // F9
        103 => 87,  // F11
        109 => 68,  // F10
        111 => 88,  // F12
        114 => 110, // Insert/Help
        115 => 102, // Home
        116 => 104, // Page Up
        117 => 111, // Forward Delete
        118 => 62,  // F4
        119 => 107, // End
        120 => 60,  // F2
        121 => 109, // Page Down
        122 => 59,  // F1
        123 => 105, // Left
        124 => 106, // Right
        125 => 108, // Down
        126 => 103, // Up
        _ => return None,
    })
}

#[allow(clippy::cast_possible_truncation)]
fn quantize_relative(value: f64) -> i32 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    let rounded = value.round();
    let nonzero = if rounded == 0.0 {
        value.signum()
    } else {
        rounded
    };
    nonzero.clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i32
}

fn metal_pixel_format(format: u32) -> Result<MTLPixelFormat> {
    match format {
        1..=4 => Ok(MTLPixelFormat::BGRA8Unorm),
        67 | 68 | 121 | 134 => Ok(MTLPixelFormat::RGBA8Unorm),
        _ => bail!("virtio-gpu format {format} has no Metal presentation mapping"),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn background_window_uses_accessory_activation_policy() {
        assert_eq!(
            super::background_activation_policy(true),
            super::NSApplicationActivationPolicy::Accessory
        );
        assert_eq!(
            super::background_activation_policy(false),
            super::NSApplicationActivationPolicy::Regular
        );
    }
    use super::{
        PresentedTiming, StatsOverlay, diagnostic_release_delay, has_rgb, parse_rgb,
        should_forward_event_type, validate_diagnostic_delay_budget,
    };
    use objc2_app_kit::NSEventType;
    use std::time::{Duration, Instant};

    #[test]
    fn source_release_delay_is_off_by_default() {
        assert_eq!(diagnostic_release_delay(None).unwrap(), Duration::ZERO);
    }

    #[test]
    fn source_release_delay_stays_below_the_health_deadline() {
        assert_eq!(
            diagnostic_release_delay(Some("1000")).unwrap(),
            Duration::from_secs(1)
        );
        assert!(diagnostic_release_delay(Some("1001")).is_err());
    }

    #[test]
    fn invalid_source_release_delay_is_rejected() {
        for value in ["-1", "invalid", ""] {
            assert!(diagnostic_release_delay(Some(value)).is_err());
        }
    }

    #[test]
    fn two_diagnostics_share_one_bounded_delay_budget() {
        assert!(
            validate_diagnostic_delay_budget(
                Duration::from_millis(500),
                Duration::from_millis(500)
            )
            .is_ok()
        );
        assert!(
            validate_diagnostic_delay_budget(
                Duration::from_millis(500),
                Duration::from_millis(501)
            )
            .is_err()
        );
    }

    fn earlier(delta: Duration) -> Instant {
        Instant::now()
            .checked_sub(delta)
            .expect("test clock predates the process start")
    }

    fn timing(frame_number: u64, latency_us: u128) -> PresentedTiming {
        PresentedTiming {
            frame_number,
            flush_to_present_callback_us: latency_us,
            drawable_presented_time_seconds: 0.0,
            drawable_id: 0,
            path: "2d",
            stages: None,
        }
    }

    #[test]
    fn reports_no_rate_before_a_sampling_window_elapses() {
        let mut stats = StatsOverlay::default();
        stats.record(&timing(1, 1_000));
        // Refusing to refresh keeps the overlay from extrapolating a frame rate
        // from a couple of frames, which would read wildly wrong at startup.
        assert!(!stats.refresh(Instant::now()));
        assert!(stats.fps < f64::EPSILON);
    }

    #[test]
    fn averages_and_peaks_come_from_the_recorded_window() {
        let mut stats = StatsOverlay::default();
        let start = earlier(Duration::from_secs(1));
        stats.window_started = Some(start);
        for (frame, latency) in [(1, 1_000), (2, 3_000), (3, 2_000)] {
            stats.record(&timing(frame, latency));
        }
        assert!(stats.refresh(start + Duration::from_secs(1)));
        assert!((stats.fps - 3.0).abs() < 0.001, "fps was {}", stats.fps);
        assert_eq!(stats.latency_avg_us, 2_000);
        assert_eq!(stats.latency_peak_us, 3_000);
    }

    #[test]
    fn a_new_window_does_not_inherit_the_previous_one() {
        let mut stats = StatsOverlay::default();
        let start = earlier(Duration::from_secs(2));
        stats.window_started = Some(start);
        stats.record(&timing(1, 9_000));
        assert!(stats.refresh(start + Duration::from_secs(1)));
        assert_eq!(stats.latency_peak_us, 9_000);

        // A later quiet window must not keep reporting the old peak.
        stats.record(&timing(2, 500));
        assert!(stats.refresh(start + Duration::from_secs(2)));
        assert_eq!(stats.latency_peak_us, 500);
    }

    #[test]
    fn text_reports_the_presentation_path_and_geometry() {
        let mut stats = StatsOverlay::default();
        let start = earlier(Duration::from_secs(1));
        stats.window_started = Some(start);
        stats.record(&timing(1, 2_000));
        assert!(stats.refresh(start + Duration::from_secs(1)));
        let text = stats.text(1280, 720, 3, 42, 7);
        assert!(text.contains("1280x720"), "{text}");
        assert!(text.contains("path 2d"), "{text}");
        assert!(text.contains("drawables 3"), "{text}");
        assert!(text.contains("frames 42"), "{text}");
        assert!(text.contains("blit waits 7"), "{text}");
    }

    #[test]
    fn expected_capture_colour_uses_bgra_channel_order() {
        let pixels = [29, 23, 20, 0, 0, 0, 0, 0];
        assert_eq!(parse_rgb("20,23,29"), Ok([20, 23, 29]));
        assert!(has_rgb(&pixels, [20, 23, 29]));
        assert!(!has_rgb(&pixels, [29, 23, 20]));
        assert!(parse_rgb("20,23").is_err());
        assert!(parse_rgb("20,23,29,1").is_err());
    }

    #[test]
    fn pointer_events_require_explicit_capture() {
        assert!(!should_forward_event_type(NSEventType::MouseMoved, false));
        assert!(!should_forward_event_type(NSEventType::ScrollWheel, false));
        assert!(should_forward_event_type(NSEventType::LeftMouseDown, true));
        assert!(should_forward_event_type(NSEventType::MouseMoved, true));
        assert!(should_forward_event_type(NSEventType::KeyDown, false));
    }
}
