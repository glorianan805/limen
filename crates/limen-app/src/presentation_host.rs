//! App-owned guest presentation and input.
//!
//! Home owns the visible `AppKit` view, `CAMetalLayer` and `IOSurface` pool.
//! The VMM receives only XPC-transferred `IOSurface` capabilities and never
//! owns an `NSWindow` in the normal product path.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    io::Read,
    ptr::NonNull,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use block2::RcBlock;
use limen_app::desktop_geometry::{
    GuestViewport, RelativeAccumulator, ResizeDebouncer, align_guest_mode,
};
use limen_core::{ClipboardSharing, DisplayPreferences, ResizePolicy, RetinaScale};
use limen_xpc::{
    CursorEvent, InputEvent, POINTER_BUTTON_COUNT, PresentationClient, PresentationRelay,
    PresentationSurface,
};
use objc2::{
    AnyThread, ClassType, DefinedClass, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSColor, NSCursor, NSEvent, NSEventModifierFlags, NSEventType, NSImage, NSView,
    NSWindowOcclusionState,
};
use objc2_core_foundation::{CFData, CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapInfo, CGColor, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGEventSource,
    CGEventSourceStateID, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{MainThreadMarker, NSObjectProtocol, NSPoint, NSRect, NSSize};
use objc2_io_surface::IOSurfaceRef;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLDrawable, MTLOrigin,
    MTLPixelFormat, MTLResourceOptions, MTLSize, MTLTexture, MTLTextureDescriptor,
};
use objc2_quartz_core::{
    CACurrentMediaTime, CALayer, CAMetalDrawable, CAMetalLayer, CATextLayer, CATransaction,
    kCAFilterNearest,
};

const RESIZE_SNAPSHOT_HANDOFF: std::time::Duration = std::time::Duration::from_millis(650);

fn command_escape(mac_code: u16, flags: NSEventModifierFlags) -> bool {
    mac_code == 53 && flags.contains(NSEventModifierFlags::Command)
}

/// Every key and modifier the guest receives passes `send_key`, so one
/// variable traces the decision here and the evdev write in the VMM, which
/// reads the same name. Off by default; the hot path checks it once.
/// Read each trace switch once; these run per frame or per capture event.
fn trace_enabled(name: &'static str) -> bool {
    static PRESENTATION: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static TIMING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let cell = match name {
        "LIMEN_PRESENTATION_TRACE" => &PRESENTATION,
        "LIMEN_PRESENTED_TIMING_TRACE" => &TIMING,
        _ => unreachable!("unknown presentation trace switch"),
    };
    *cell.get_or_init(|| std::env::var_os(name).is_some())
}

fn trace_input_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("LIMEN_INPUT_TRACE").is_some())
}

fn trace_input(message: &str) {
    if trace_input_enabled() {
        eprintln!("input trace: {message}");
    }
}

fn trace_capture_release(source: &str) {
    if trace_enabled("LIMEN_PRESENTATION_TRACE") {
        eprintln!("Home capture release requested: source={source}");
    }
}

// Read only while Home owns capture and the key window. No global event tap,
// input injection, new timer, or monitoring while another app is in use.
fn captured_command_escape(eligible: bool, mut key_state: impl FnMut(u16) -> bool) -> bool {
    eligible && key_state(53) && (key_state(55) || key_state(54))
}

fn take_held_releases(keys: &mut BTreeSet<u16>, buttons: &mut BTreeSet<u8>) -> Vec<InputEvent> {
    std::mem::take(keys)
        .into_iter()
        .map(|code| InputEvent::Key { code, value: 0 })
        .chain(
            std::mem::take(buttons)
                .into_iter()
                .map(|button| InputEvent::PointerButton {
                    button,
                    pressed: false,
                }),
        )
        .collect()
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
}

struct InputSession {
    client: PresentationClient,
    session_id: String,
}

#[derive(Default)]
struct CommandShortcutFilter {
    // A Command chord is sent once as a complete guest key press. Keep its
    // physical key suppressed until keyUp even if Command is released first.
    pressed: BTreeSet<u16>,
}

#[derive(Debug, PartialEq, Eq)]
enum ShortcutAction {
    Forward,
    PressOnce,
    Suppress,
}

impl CommandShortcutFilter {
    fn key_down(
        &mut self,
        mac_code: u16,
        linux_code: u16,
        command: bool,
        repeat: bool,
    ) -> ShortcutAction {
        if self.pressed.contains(&mac_code) {
            // AppKit may omit keyUp across a focus change. A new, nonrepeat
            // physical press is fresh input rather than a stale shortcut.
            if !command && !repeat {
                self.pressed.remove(&mac_code);
                return ShortcutAction::Forward;
            }
            return ShortcutAction::Suppress;
        }
        if command && is_text_shortcut_key(linux_code) {
            self.pressed.insert(mac_code);
            return if repeat {
                ShortcutAction::Suppress
            } else {
                ShortcutAction::PressOnce
            };
        }
        ShortcutAction::Forward
    }

    fn key_up(&mut self, mac_code: u16) -> bool {
        self.pressed.remove(&mac_code)
    }

    fn clear(&mut self) {
        self.pressed.clear();
    }
}

fn is_text_shortcut_key(linux_code: u16) -> bool {
    matches!(linux_code, 2..=11 | 16..=25 | 30..=38 | 44..=50)
}

struct PresentationViewIvars {
    input: RefCell<Option<InputSession>>,
    pointer_captured: Cell<bool>,
    show_host_cursor_after_release: Cell<bool>,
    focused: Cell<bool>,
    viewport: Cell<GuestViewport>,
    native_cursor: RefCell<Option<Retained<NSCursor>>>,
    scanout_cursor: Option<Retained<NSCursor>>,
    held_keys: RefCell<BTreeSet<u16>>,
    command_shortcuts: RefCell<CommandShortcutFilter>,
    held_buttons: RefCell<BTreeSet<u8>>,
    relative_x: RefCell<RelativeAccumulator>,
    relative_y: RefCell<RelativeAccumulator>,
    wheel: RefCell<RelativeAccumulator>,
    horizontal_wheel: RefCell<RelativeAccumulator>,
}

define_class!(
    #[unsafe(super = NSView)]
    #[thread_kind = MainThreadOnly]
    #[ivars = PresentationViewIvars]
    struct PresentationView;
    unsafe impl NSObjectProtocol for PresentationView {}

    impl PresentationView {
        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool { true }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool { true }

        #[unsafe(method(resignFirstResponder))]
        fn resign_first_responder(&self) -> bool {
            self.release_pointer();
            self.ivars().focused.set(false);
            self.send_focus(false, false);
            true
        }

        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            if self.ivars().pointer_captured.get() { return; }
            let v = self.ivars().viewport.get();
            let cursor = self.ivars().native_cursor.borrow();
            let arrow = NSCursor::arrowCursor();
            self.addCursorRect_cursor(
                NSRect::new(NSPoint::new(v.x,v.y), NSSize::new(v.width,v.height)),
                if self.ivars().show_host_cursor_after_release.get() {
                    &arrow
                } else {
                    self.ivars()
                        .scanout_cursor
                        .as_deref()
                        .or(cursor.as_deref())
                        .unwrap_or(&arrow)
                },
            );
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            if command_escape(event.keyCode(), event.modifierFlags()) {
                trace_capture_release("command-escape-key-down");
                self.release_guest_focus();
                return;
            }
            let Some(code) = mac_key_to_linux(event.keyCode()) else { return; };
            let action = self.ivars().command_shortcuts.borrow_mut().key_down(
                event.keyCode(),
                code,
                event.modifierFlags().contains(NSEventModifierFlags::Command),
                event.isARepeat(),
            );
            match action {
                ShortcutAction::Forward => self.forward_key(event),
                ShortcutAction::Suppress => {
                    // Command may be pressed while the letter is already
                    // held. Stop that earlier guest press before swallowing
                    // its remaining repeats and physical keyUp.
                    let was_held = self.ivars().held_keys.borrow().contains(&code);
                    if was_held {
                        self.send_key(code, 0);
                    }
                }
                ShortcutAction::PressOnce => {
                    // AppKit can deliver a chord before flagsChanged reaches
                    // this view. Supply Control for that one key if needed.
                    let has_control = {
                        let keys = self.ivars().held_keys.borrow();
                        keys.contains(&29) || keys.contains(&97)
                    };
                    if !has_control { self.send_key(29, 1); }
                    self.send_key(code, 1);
                    self.send_key(code, 0);
                    if !has_control { self.send_key(29, 0); }
                }
            }
        }
        #[unsafe(method(keyUp:))]
        fn key_up(&self, event: &NSEvent) {
            // A system key equivalent can consume keyDown but leave keyUp.
            if command_escape(event.keyCode(), event.modifierFlags()) {
                trace_capture_release("command-escape-key-up");
                self.release_guest_focus();
                return;
            }
            if !self.ivars().command_shortcuts.borrow_mut().key_up(event.keyCode()) {
                self.forward_key(event);
            }
        }

        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            let flags = event.modifierFlags();
            if self.ivars().pointer_captured.get()
                && flags.contains(NSEventModifierFlags::Control)
                && flags.contains(NSEventModifierFlags::Option)
            {
                self.release_pointer();
                return;
            }
            if let Some((code,mask)) = mac_modifier_to_linux(event.keyCode()) {
                let value = i8::from(flags.contains(mask));
                trace_input(&format!(
                    "flagsChanged keyCode={} flags={:#x} -> code={code} value={value}",
                    event.keyCode(),
                    flags.bits()
                ));
                self.send_key(code, value);
            } else {
                trace_input(&format!(
                    "flagsChanged keyCode={} flags={:#x} -> no linux modifier",
                    event.keyCode(),
                    flags.bits()
                ));
            }
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            if !self.ivars().pointer_captured.get() {
                // Position the guest pointer before switching input devices so
                // the first click lands where the player clicked.
                if !self.forward_absolute(event, false) { return; }
                self.capture_pointer();
            }
            self.forward_button(event,0,true);
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) { self.forward_button(event,0,false); }
        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) { self.forward_button(event,1,true); }
        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) { self.forward_button(event,1,false); }
        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            if let Ok(button)=u8::try_from(event.buttonNumber()) { self.forward_button(event,button,true); }
        }
        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            if let Ok(button)=u8::try_from(event.buttonNumber()) { self.forward_button(event,button,false); }
        }
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self,event:&NSEvent) { self.forward_motion(event); }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self,event:&NSEvent) { self.forward_motion(event); }
        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self,event:&NSEvent) { self.forward_motion(event); }
        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self,event:&NSEvent) { self.forward_motion(event); }
        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self,event:&NSEvent) {
            if !self.ivars().pointer_captured.get() && !self.forward_absolute(event,false) { return; }
            // Trackpads supply point deltas, wheels already supply notches.
            let scale=if event.hasPreciseScrollingDeltas() { 12.0 } else { 1.0 };
            let value=self.ivars().wheel.borrow_mut().push(event.scrollingDeltaY() / scale);
            // AppKit's horizontal direction is opposite Linux REL_HWHEEL.
            let horizontal=self.ivars().horizontal_wheel.borrow_mut().push(-event.scrollingDeltaX() / scale);
            if value != 0 || horizontal != 0 {
                self.send(InputEvent::PointerWheel { value, horizontal });
            }
        }
    }
);

impl PresentationView {
    fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        scanout_cursor: Option<Retained<NSCursor>>,
    ) -> Retained<Self> {
        let allocated = Self::alloc(mtm).set_ivars(PresentationViewIvars {
            input: RefCell::new(None),
            pointer_captured: Cell::new(false),
            show_host_cursor_after_release: Cell::new(false),
            focused: Cell::new(false),
            viewport: Cell::new(GuestViewport::default()),
            native_cursor: RefCell::new(None),
            scanout_cursor,
            held_keys: RefCell::new(BTreeSet::new()),
            command_shortcuts: RefCell::new(CommandShortcutFilter::default()),
            held_buttons: RefCell::new(BTreeSet::new()),
            relative_x: RefCell::new(RelativeAccumulator::default()),
            relative_y: RefCell::new(RelativeAccumulator::default()),
            wheel: RefCell::new(RelativeAccumulator::default()),
            horizontal_wheel: RefCell::new(RelativeAccumulator::default()),
        });
        unsafe { msg_send![super(allocated),initWithFrame:frame] }
    }
    fn attach_session(&self, client: PresentationClient, session_id: String) {
        self.release_pointer();
        *self.ivars().input.borrow_mut() = Some(InputSession { client, session_id });
        if let Some(window) = self.window() {
            window.setAcceptsMouseMovedEvents(true);
        }
        self.send_focus(false, false);
    }
    fn detach_session(&self) {
        self.release_pointer();
        self.ivars().input.borrow_mut().take();
        self.ivars().native_cursor.borrow_mut().take();
    }
    fn release_if_unfocused(&self) {
        let app_active = NSApplication::sharedApplication(self.mtm()).isActive();
        if self.ivars().focused.get()
            && (!app_active || self.window().is_none_or(|w| !w.isKeyWindow()))
        {
            trace_capture_release("focus-loss");
            self.release_pointer();
            self.ivars().focused.set(false);
            self.send_focus(false, false);
        } else if captured_command_escape(
            self.ivars().pointer_captured.get()
                && self.ivars().focused.get()
                && app_active
                && self.window().is_some_and(|w| w.isKeyWindow()),
            |code| CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, code),
        ) {
            // AppKit need not send keyDown for a system-owned Command chord.
            // Use the same ordered cleanup as Control–Option, never merely
            // change the capture flag and leave keys/buttons held in evdev.
            trace_capture_release("command-escape-session-state");
            self.release_guest_focus();
        }
    }
    fn focus(&self) {
        if let Some(window) = self.window() {
            let _ = window.makeFirstResponder(Some(self.as_super()));
        }
        if !self.ivars().focused.replace(true) {
            self.send_focus(true, self.ivars().pointer_captured.get());
        }
    }
    fn capture_pointer(&self) {
        if self.ivars().pointer_captured.get() || self.ivars().input.borrow().is_none() {
            return;
        }
        self.focus();
        self.release_held_input();
        if unsafe { CGAssociateMouseAndMouseCursorPosition(0) } != 0 {
            eprintln!("macOS refused relative pointer capture");
            return;
        }
        NSCursor::hide();
        self.ivars().show_host_cursor_after_release.set(false);
        self.ivars().pointer_captured.set(true);
        if trace_enabled("LIMEN_PRESENTATION_TRACE") {
            eprintln!("Home pointer capture changed: captured=true");
        }
        self.send_focus(true, true);
    }
    fn release_guest_focus(&self) {
        self.release_pointer();
        self.ivars().focused.set(false);
        self.send_focus(false, false);
        if let Some(window) = self.window() {
            let _ = window.makeFirstResponder(None);
        }
    }
    fn release_pointer(&self) {
        // Release in the old mode before routing subsequent input to another
        // virtio device. This also clears modifiers used by the release shortcut.
        self.release_held_input();
        self.ivars().show_host_cursor_after_release.set(true);
        if self.ivars().pointer_captured.replace(false) {
            if trace_enabled("LIMEN_PRESENTATION_TRACE") {
                eprintln!("Home pointer capture changed: captured=false");
            }
            NSCursor::unhide();
            unsafe {
                CGAssociateMouseAndMouseCursorPosition(1);
            }
            NSCursor::arrowCursor().set();
            if let Some(window) = self.window() {
                window.invalidateCursorRectsForView(self.as_super());
            }
            self.send_focus(self.ivars().focused.get(), false);
        }
        self.ivars().relative_x.borrow_mut().reset();
        self.ivars().relative_y.borrow_mut().reset();
        self.ivars().wheel.borrow_mut().reset();
        self.ivars().horizontal_wheel.borrow_mut().reset();
    }
    fn release_held_input(&self) {
        self.ivars().command_shortcuts.borrow_mut().clear();
        let releases = take_held_releases(
            &mut self.ivars().held_keys.borrow_mut(),
            &mut self.ivars().held_buttons.borrow_mut(),
        );
        for event in releases {
            self.send(event);
        }
    }
    fn send_focus(&self, focused: bool, captured: bool) {
        if let Some(input) = self.ivars().input.borrow().as_ref()
            && let Err(error) = input
                .client
                .send_focus(&input.session_id, focused, captured)
        {
            eprintln!("embedded input focus update failed: {error}");
        }
    }
    #[allow(clippy::needless_pass_by_value)] // Input events are tiny owned control messages.
    fn send(&self, event: InputEvent) {
        if let Some(input) = self.ivars().input.borrow().as_ref()
            && let Err(error) = input.client.send_input(&input.session_id, &event)
        {
            eprintln!("embedded input event failed: {error}");
        }
    }
    fn send_key(&self, code: u16, value: i8) {
        if value == 0 {
            self.ivars().held_keys.borrow_mut().remove(&code);
        } else {
            self.ivars().held_keys.borrow_mut().insert(code);
        }
        if trace_input_enabled() {
            // The held set is what decides a later reconciliation, so trace it
            // rather than only the event: a modifier still listed here after a
            // chord is a modifier the guest still believes is down.
            trace_input(&format!(
                "send code={code} value={value} held={:?}",
                self.ivars().held_keys.borrow()
            ));
        }
        self.send(InputEvent::Key { code, value });
    }
    fn forward_key(&self, event: &NSEvent) {
        if let Some(code) = mac_key_to_linux(event.keyCode()) {
            // Synthetic chords and focus transitions can omit flagsChanged.
            // Reconcile before the letter, retaining physical left/right keys
            // when AppKit did deliver them.
            let changes = modifier_changes(event.modifierFlags(), &self.ivars().held_keys.borrow());
            if trace_input_enabled() {
                trace_input(&format!(
                    "key {:?} keyCode={} flags={:#x} reconcile={changes:?}",
                    event.r#type(),
                    event.keyCode(),
                    event.modifierFlags().bits()
                ));
            }
            for (modifier, value) in changes {
                self.send_key(modifier, value);
            }
            let value = if event.r#type() == NSEventType::KeyUp {
                0
            } else if event.isARepeat() {
                2
            } else {
                1
            };
            self.send_key(code, value);
        }
    }
    fn forward_absolute(&self, event: &NSEvent, dragging: bool) -> bool {
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let Some((x, y)) = self
            .ivars()
            .viewport
            .get()
            .absolute(point.x, point.y, dragging)
        else {
            return false;
        };
        self.send(InputEvent::PointerAbsolute { x, y });
        true
    }
    fn forward_motion(&self, event: &NSEvent) {
        if self.ivars().pointer_captured.get() {
            let dx = self.ivars().relative_x.borrow_mut().push(event.deltaX());
            let dy = self.ivars().relative_y.borrow_mut().push(event.deltaY());
            if dx != 0 || dy != 0 {
                self.send(InputEvent::PointerMotion { dx, dy });
            }
        } else {
            if self.ivars().show_host_cursor_after_release.replace(false) {
                if let Some(window) = self.window() {
                    window.invalidateCursorRectsForView(self.as_super());
                }
                if let Some(cursor) = self.ivars().scanout_cursor.as_ref() {
                    cursor.set();
                }
            }
            let dragging = !self.ivars().held_buttons.borrow().is_empty();
            self.forward_absolute(event, dragging);
        }
    }
    fn forward_button(&self, event: &NSEvent, button: u8, pressed: bool) {
        if button >= POINTER_BUTTON_COUNT {
            return;
        }
        let was_held = self.ivars().held_buttons.borrow().contains(&button);
        if !self.ivars().pointer_captured.get() && !self.forward_absolute(event, was_held) {
            return;
        }
        if pressed {
            self.focus();
            self.ivars().held_buttons.borrow_mut().insert(button);
        } else {
            self.ivars().held_buttons.borrow_mut().remove(&button);
        }
        self.send(InputEvent::PointerButton { button, pressed });
    }
    fn set_viewport(&self, viewport: GuestViewport) {
        self.ivars().viewport.set(viewport);
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self.as_super());
        }
    }
    fn set_native_cursor(&self, cursor: Option<Retained<NSCursor>>) {
        *self.ivars().native_cursor.borrow_mut() = cursor;
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self.as_super());
        }
    }
}

struct HomeSlot {
    surface: PresentationSurface,
    texture: Retained<ProtocolObject<dyn MTLTexture>>,
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceGetID(surface: *mut std::ffi::c_void) -> u32;
}

struct HomeSession {
    client: PresentationClient,
    _relay: PresentationRelay,
    session_id: String,
    configuration_id: String,
    slots: Vec<HomeSlot>,
    surface_capacity: (u32, u32),
    last_requested_size: (u32, u32),
    awaiting_mode_since: Option<std::time::Instant>,
    async_error: Arc<Mutex<Option<String>>>,
    /// Consecutive presentation command buffers that ended in error.
    failed_frames: Arc<AtomicU64>,
    /// When broker calls started failing, if they are failing now.
    broker_failing_since: Option<std::time::Instant>,
    visibility: DisplayEpoch,
}

/// A broker call can miss its deadline once under load; only a broker that
/// keeps failing this long ends the display (2026-11-16 audit).
const BROKER_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

fn broker_hiccup(failing_since: &mut Option<std::time::Instant>, error: &str) -> Result<()> {
    let first = failing_since.is_none();
    let since = *failing_since.get_or_insert_with(std::time::Instant::now);
    if since.elapsed() >= BROKER_GRACE {
        bail!(
            "{error} (presentation broker failing for {} s)",
            since.elapsed().as_secs()
        );
    }
    if first {
        eprintln!("Home presentation broker call failed, retrying: {error}");
    }
    Ok(())
}

/// A game's GPU timeout also fails other processes' in-flight Metal work,
/// including this presentation copy, but the queue keeps working. Drop such
/// frames; end the display only if presentation keeps failing (about half a
/// second at 60 Hz). On 2026-11-16 one failed frame shut down an Air's whole
/// session when Muck's renderer hit `MTL_COMMAND_QUEUE_ERROR_TIMEOUT`.
const MAX_CONSECUTIVE_FAILED_FRAMES: u64 = 30;

struct DisplayEpoch {
    current: u64,
    completed: Arc<AtomicU64>,
}

impl DisplayEpoch {
    fn new() -> Self {
        Self {
            current: 1,
            completed: Arc::new(AtomicU64::new(0)),
        }
    }

    fn invalidate(&mut self) -> Result<()> {
        self.current = self
            .current
            .checked_add(1)
            .context("Home display epoch exhausted")?;
        Ok(())
    }

    fn ready(&self) -> bool {
        self.completed.load(Ordering::Acquire) >= self.current
    }
}

#[derive(Default)]
struct CursorVisual {
    image: Option<CFRetained<CGImage>>,
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    hot_x: u32,
    hot_y: u32,
}

/// Launch metadata and the private per-launch capability relay used only by
/// the app-owned VMM child.
#[derive(Clone)]
pub(crate) struct PresentationLaunch {
    pub(crate) session_id: String,
    pub(crate) configuration_id: String,
    pub(crate) relay: PresentationRelay,
}

/// The visible guest surface embedded in Home.
pub(crate) struct HomePresentationHost {
    view: Retained<PresentationView>,
    layer: Retained<CAMetalLayer>,
    resize_snapshot_layer: Retained<CALayer>,
    cursor_layer: Retained<CALayer>,
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    session: RefCell<Option<HomeSession>>,
    cursor: RefCell<CursorVisual>,
    source_size: Cell<(u32, u32)>,
    last_drawable: RefCell<Option<Retained<ProtocolObject<dyn CAMetalDrawable>>>>,
    resize_snapshot: RefCell<Option<CFRetained<CGImage>>>,
    last_view_resize_at: Cell<Option<std::time::Instant>>,
    snapshot_ready_since: Cell<Option<std::time::Instant>>,
    mode_warning: RefCell<Option<String>>,
    resize_policy: Cell<ResizePolicy>,
    display_mode_owned: Cell<Option<bool>>,
    resize_debouncer: RefCell<ResizeDebouncer>,
    pixels_per_point: Cell<f64>,
    host_visible: Cell<bool>,
    host_suspended: Cell<bool>,
    stats_layer: Retained<CATextLayer>,
    stats: RefCell<FrameStats>,
    guest_telemetry: RefCell<limen_core::DisplayTelemetry>,
    requested_refresh_hz: Cell<u16>,
    telemetry_started: Cell<Option<std::time::Instant>>,
    rate_warning: RefCell<Option<String>>,
    displayed: Arc<AtomicU64>,
}

/// Frames Home actually presented, sampled for the Command-Shift-P overlay.
/// It describes the Mac presentation path only, not guest rendering.
#[derive(Default)]
struct FrameStats {
    visible: bool,
    window_started: Option<std::time::Instant>,
    last_frame: Option<std::time::Instant>,
    frames_in_window: u32,
    worst_interval: std::time::Duration,
    skipped_in_window: u32,
    total_frames: u64,
    total_skipped: u64,
}

impl FrameStats {
    fn reset_window(&mut self, now: std::time::Instant) {
        self.window_started = Some(now);
        self.frames_in_window = 0;
        self.worst_interval = std::time::Duration::ZERO;
        self.skipped_in_window = 0;
    }

    fn presented(&mut self, now: std::time::Instant) {
        if let Some(last) = self.last_frame {
            self.worst_interval = self.worst_interval.max(now.duration_since(last));
        }
        self.last_frame = Some(now);
        self.frames_in_window = self.frames_in_window.saturating_add(1);
        self.total_frames = self.total_frames.saturating_add(1);
    }

    fn skipped(&mut self) {
        self.skipped_in_window = self.skipped_in_window.saturating_add(1);
        self.total_skipped = self.total_skipped.saturating_add(1);
    }

    /// Returns the overlay text once half a second has elapsed, so the rate is
    /// measured rather than extrapolated from a few frames.
    fn refresh(&mut self, now: std::time::Instant, guest: (u32, u32)) -> Option<String> {
        let started = *self.window_started.get_or_insert(now);
        let elapsed = now.duration_since(started).as_secs_f64();
        if elapsed < 0.5 {
            return None;
        }
        let fps = f64::from(self.frames_in_window) / elapsed;
        let frame_ms = if fps > 0.0 { 1000.0 / fps } else { 0.0 };
        let text = format!(
            "Limen  {}x{}\n\
             Desktop: {fps:.1} fps   {frame_ms:.1} ms/frame\n\
             worst gap {:.1} ms   skipped {}\n\
             frames {}   skipped total {}",
            guest.0,
            guest.1,
            self.worst_interval.as_secs_f64() * 1000.0,
            self.skipped_in_window,
            self.total_frames,
            self.total_skipped,
        );
        self.reset_window(now);
        Some(text)
    }
}

impl HomePresentationHost {
    pub(crate) fn displayed_count(&self) -> u64 {
        self.displayed.load(Ordering::Acquire)
    }
    pub(crate) fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        display: &DisplayPreferences,
    ) -> Result<Self> {
        display.validate()?;
        // labwc currently draws its software cursor into the guest frame.
        // Hide only the Mac pointer over that frame so users see one cursor;
        // the toolbar and window borders retain the normal Mac pointer.
        let scanout_cursor = if limen_app::vm_service::test_bundle_desktop_backend()?.as_deref()
            == Some("labwc")
        {
            // Use a cursor-sized transparent bitmap, avoiding a 1x1 special
            // case while the guest paints the visible pointer in scanout.
            let image = make_cursor_image(16, 16, &[0; 16 * 16 * 4])?;
            let image =
                NSImage::initWithCGImage_size(NSImage::alloc(), &image, NSSize::new(16.0, 16.0));
            Some(NSCursor::initWithImage_hotSpot(
                NSCursor::alloc(),
                &image,
                NSPoint::new(0.0, 0.0),
            ))
        } else {
            None
        };
        let view = PresentationView::new(mtm, frame, scanout_cursor);
        view.setWantsLayer(true);
        let layer = CAMetalLayer::new();
        let device = MTLCreateSystemDefaultDevice().context("Metal has no default device")?;
        let queue = device
            .newCommandQueue()
            .context("Metal could not create Home's presentation queue")?;
        layer.setDevice(Some(&device));
        layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        layer.setFramebufferOnly(false);
        layer.setMaximumDrawableCount(3);
        layer.as_super().setHidden(true);
        // The backing view owns an empty background. The one guest Metal
        // layer is aspect-fitted inside it; no second image compositor/copy.
        let background = CALayer::new();
        background.setBackgroundColor(Some(&NSColor::blackColor().CGColor()));
        view.setLayer(Some(&background));
        background.addSublayer(layer.as_super());
        let resize_snapshot_layer = CALayer::new();
        resize_snapshot_layer.setHidden(true);
        background.addSublayer(&resize_snapshot_layer);

        let cursor_layer = CALayer::new();
        cursor_layer.setHidden(true);
        cursor_layer.setAnchorPoint(CGPoint::new(0.0, 1.0));
        cursor_layer.setZPosition(1.0);
        unsafe {
            cursor_layer.setMinificationFilter(kCAFilterNearest);
            cursor_layer.setMagnificationFilter(kCAFilterNearest);
        }
        layer.addSublayer(&cursor_layer);

        let stats_layer = CATextLayer::new();
        stats_layer.setHidden(true);
        stats_layer.setAnchorPoint(CGPoint::new(0.0, 1.0));
        stats_layer.setZPosition(2.0);
        stats_layer.setFontSize(12.0);
        stats_layer.setWrapped(false);
        stats_layer.setForegroundColor(Some(&CGColor::new_srgb(0.84, 0.86, 0.90, 1.0)));
        stats_layer.setBackgroundColor(Some(&CGColor::new_srgb(0.05, 0.06, 0.08, 0.82)));
        background.addSublayer(&stats_layer);

        let host = Self {
            view,
            layer,
            resize_snapshot_layer,
            cursor_layer,
            device,
            queue,
            session: RefCell::new(None),
            cursor: RefCell::new(CursorVisual::default()),
            source_size: Cell::new((u32::from(display.width), u32::from(display.height))),
            last_drawable: RefCell::new(None),
            resize_snapshot: RefCell::new(None),
            last_view_resize_at: Cell::new(None),
            snapshot_ready_since: Cell::new(None),
            mode_warning: RefCell::new(None),
            guest_telemetry: RefCell::new(limen_core::DisplayTelemetry::default()),
            requested_refresh_hz: Cell::new(display.refresh_hz),
            telemetry_started: Cell::new(None),
            rate_warning: RefCell::new(None),
            displayed: Arc::default(),
            resize_policy: Cell::new(display.resize_policy),
            display_mode_owned: Cell::new(None),
            resize_debouncer: RefCell::new(ResizeDebouncer::default()),
            pixels_per_point: Cell::new(match display.retina_scale {
                RetinaScale::Standard => 1.0,
                RetinaScale::Retina => 2.0,
            }),
            host_visible: Cell::new(true),
            host_suspended: Cell::new(false),
            stats_layer,
            stats: RefCell::new(FrameStats::default()),
        };
        host.update_display(display);
        Ok(host)
    }

    #[must_use]
    pub(crate) fn view(&self) -> &NSView {
        self.view.as_super()
    }

    pub(crate) fn update_display(&self, display: &DisplayPreferences) {
        // Settings edit the NEXT boot. Mutating the drawable while the current
        // guest and IOSurface pool still have the old mode crops the desktop.
        if self.session.borrow().is_none() {
            self.resize_policy.set(display.resize_policy);
            self.pixels_per_point.set(match display.retina_scale {
                RetinaScale::Standard => 1.0,
                RetinaScale::Retina => 2.0,
            });
            self.set_scanout_size(u32::from(display.width), u32::from(display.height));
        }
    }

    fn set_scanout_size(&self, width: u32, height: u32) {
        self.source_size.set((width, height));
        self.layer
            .setDrawableSize(CGSize::new(f64::from(width), f64::from(height)));
        self.layout_viewport();
    }

    /// Fit the COMPLETE guest image in the view. Resize and fullscreen share
    /// this same rectangle with input and the cursor, including letterboxing.
    pub(crate) fn set_frame(&self, frame: NSRect) {
        let old = self.view.frame().size;
        if ((old.width - frame.size.width).abs() > f64::EPSILON
            || (old.height - frame.size.height).abs() > f64::EPSILON)
            && let Err(error) = self.prepare_for_resize()
        {
            // The snapshot only hides a flash while resizing.
            eprintln!("could not keep guest image during resize: {error:#}");
        }
        self.view.setFrame(frame);
        self.layout_viewport();
    }

    /// Freeze the visible guest before `AppKit` starts changing the window.
    /// Its first resize notification can arrive after the old drawable has
    /// already been discarded, especially when entering or leaving Space
    /// fullscreen.
    pub(crate) fn prepare_for_resize(&self) -> Result<()> {
        if self.resize_snapshot.borrow().is_none() {
            self.capture_resize_snapshot()?;
        }
        self.last_view_resize_at
            .set(Some(std::time::Instant::now()));
        self.snapshot_ready_since.set(None);
        Ok(())
    }

    /// `AppKit` can discard the visible Metal drawable during a native window
    /// resize. Keep a static copy above it until a settled guest frame has
    /// actually completed on the GPU. The readback happens once per drag,
    /// never on each presented game frame.
    fn capture_resize_snapshot(&self) -> Result<()> {
        let drawable = self.last_drawable.borrow().as_ref().cloned();
        let Some(drawable) = drawable else {
            return Ok(());
        };
        let texture = drawable.texture();
        let width = texture.width();
        let height = texture.height();
        let row_bytes = width
            .checked_mul(4)
            .context("resize snapshot row overflow")?;
        let stride = row_bytes
            .checked_add(255)
            .context("resize snapshot stride overflow")?
            / 256
            * 256;
        let length = stride
            .checked_mul(height)
            .context("resize snapshot size overflow")?;
        let buffer = self
            .device
            .newBufferWithLength_options(length, MTLResourceOptions::StorageModeShared)
            .context("Metal could not allocate resize snapshot storage")?;
        let command_buffer = self
            .queue
            .commandBuffer()
            .context("Metal could not create resize snapshot command buffer")?;
        let encoder = command_buffer
            .blitCommandEncoder()
            .context("Metal could not create resize snapshot encoder")?;
        unsafe {
            encoder.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toBuffer_destinationOffset_destinationBytesPerRow_destinationBytesPerImage(
                &texture,
                0,
                0,
                MTLOrigin { x: 0, y: 0, z: 0 },
                MTLSize { width, height, depth: 1 },
                &buffer,
                0,
                stride,
                length,
            );
        }
        encoder.endEncoding();
        command_buffer.commit();
        command_buffer.waitUntilCompleted();
        if command_buffer.status() != MTLCommandBufferStatus::Completed {
            bail!(
                "Metal resize snapshot ended with {:?}",
                command_buffer.status()
            );
        }
        let pixels =
            unsafe { std::slice::from_raw_parts(buffer.contents().as_ptr().cast::<u8>(), length) };
        let data = CFData::from_bytes(pixels);
        let provider = CGDataProvider::with_cf_data(Some(&data))
            .context("CoreGraphics could not create resize snapshot provider")?;
        let color_space = CGColorSpace::new_device_rgb()
            .context("CoreGraphics could not create resize snapshot color space")?;
        let bitmap_info = CGBitmapInfo(
            CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
        );
        let image = unsafe {
            CGImage::new(
                width,
                height,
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
        .context("CoreGraphics could not create resize snapshot image")?;
        let contents = unsafe { &*std::ptr::from_ref(&*image).cast::<AnyObject>() };
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        unsafe { self.resize_snapshot_layer.setContents(Some(contents)) };
        self.resize_snapshot_layer.setHidden(false);
        CATransaction::commit();
        *self.resize_snapshot.borrow_mut() = Some(image);
        Ok(())
    }

    fn hide_resize_snapshot(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.resize_snapshot_layer.setHidden(true);
        unsafe { self.resize_snapshot_layer.setContents(None) };
        CATransaction::commit();
        self.resize_snapshot.borrow_mut().take();
        self.snapshot_ready_since.set(None);
    }

    fn surface_capacity(&self, display: &DisplayPreferences) -> (u32, u32) {
        let mut width = u32::from(display.width);
        let mut height = u32::from(display.height);
        if let Some(window) = self.view.window()
            && let Some(screen) = window.screen()
        {
            let size = screen.frame().size;
            let scale = self.pixels_per_point.get();
            width = width.max(Self::bounded_dimension(size.width * scale));
            height = height.max(Self::bounded_dimension(size.height * scale));
        }
        (width, height)
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn bounded_dimension(value: f64) -> u32 {
        value.round().clamp(1.0, 16_384.0) as u32
    }

    fn desired_guest_size(&self, capacity: (u32, u32)) -> (u32, u32) {
        let bounds = self.view.bounds().size;
        let scale = self.pixels_per_point.get();
        let requested_width = Self::bounded_dimension(bounds.width * scale);
        let requested_height = Self::bounded_dimension(bounds.height * scale);
        let fit = (f64::from(capacity.0) / f64::from(requested_width))
            .min(f64::from(capacity.1) / f64::from(requested_height))
            .min(1.0);
        align_guest_mode(
            Self::bounded_dimension(f64::from(requested_width) * fit),
            Self::bounded_dimension(f64::from(requested_height) * fit),
        )
    }

    // Infallible since broker hiccups retry (2026-11-16); callers keep `?`.
    #[allow(clippy::unnecessary_wraps)]
    fn sync_guest_resize(&self) -> Result<()> {
        if self.resize_policy.get() != ResizePolicy::FollowWindow
            || self.display_mode_owned.get() != Some(false)
        {
            self.resize_debouncer.borrow_mut().reset();
            return Ok(());
        }
        let mut session_ref = self.session.borrow_mut();
        let Some(session) = session_ref.as_mut() else {
            return Ok(());
        };
        let desired = self.desired_guest_size(session.surface_capacity);
        let live_resize = self.view.inLiveResize()
            || self
                .view
                .window()
                .is_some_and(|window| window.inLiveResize());
        if !self.resize_debouncer.borrow_mut().ready(
            desired,
            session.last_requested_size,
            live_resize,
            std::time::Instant::now(),
        ) {
            return Ok(());
        }
        // Keep presenting the last scanout during a native drag. Sending every
        // intermediate size makes Xorg repeatedly recreate scanout resources
        // and can race the RandR preferred-mode query in the desktop session.
        if let Err(error) = session
            .client
            .send_resize(&session.session_id, desired.0, desired.1)
        {
            // A full event queue during a stall; the next layout retries.
            eprintln!(
                "could not request guest size {}x{}: {error}",
                desired.0, desired.1
            );
            return Ok(());
        }
        session.last_requested_size = desired;
        session.awaiting_mode_since = Some(std::time::Instant::now());
        self.mode_warning.borrow_mut().take();
        Ok(())
    }

    fn layout_viewport(&self) {
        let bounds = self.view.bounds();
        let (width, height) = self.source_size.get();
        let policy = if self.display_mode_owned.get() == Some(true) {
            ResizePolicy::FollowWindow
        } else {
            self.resize_policy.get()
        };
        let v = match policy {
            ResizePolicy::FollowWindow => {
                GuestViewport::fit(bounds.size.width, bounds.size.height, width, height)
            }
            ResizePolicy::Fixed => GuestViewport::native_or_fit(
                bounds.size.width,
                bounds.size.height,
                width,
                height,
                self.pixels_per_point.get(),
            ),
        };
        let scale = self.view.window().map_or(1.0, |w| w.backingScaleFactor());
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.layer.setContentsScale(scale);
        self.layer.setFrame(CGRect::new(
            CGPoint::new(v.x, v.y),
            CGSize::new(v.width, v.height),
        ));
        self.resize_snapshot_layer.setFrame(CGRect::new(
            CGPoint::new(v.x, v.y),
            CGSize::new(v.width, v.height),
        ));
        CATransaction::commit();
        self.view.set_viewport(v);
        self.update_native_cursor();
        self.update_cursor_geometry();
    }

    /// Press and release a guest key chord for the window-bar desktop buttons.
    /// Keys are Linux input codes, released in reverse order.
    pub(crate) fn send_guest_chord(&self, keys: &[u16]) {
        for key in keys {
            self.view.send_key(*key, 1);
        }
        for key in keys.iter().rev() {
            self.view.send_key(*key, 0);
        }
    }

    pub(crate) fn toggle_stats_overlay(&self) {
        let mut stats = self.stats.borrow_mut();
        stats.visible = !stats.visible;
        // Start a fresh window so the first reading covers time on screen.
        stats.reset_window(std::time::Instant::now());
        stats.last_frame = None;
        let visible = stats.visible;
        drop(stats);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.stats_layer.setHidden(!visible);
        CATransaction::commit();
    }

    pub(crate) fn stats_overlay_visible(&self) -> bool {
        self.stats.borrow().visible
    }

    fn update_stats_overlay(&self) {
        let text = {
            let mut stats = self.stats.borrow_mut();
            if !stats.visible {
                return;
            }
            let Some(text) = stats.refresh(std::time::Instant::now(), self.source_size.get())
            else {
                return;
            };
            text
        };
        let text = format!(
            "{text}\n{}",
            self.guest_telemetry
                .borrow()
                .overlay_text(self.requested_refresh_hz.get(), std::time::Instant::now())
        );
        let string = objc2_foundation::NSString::from_str(&text);
        let parent = self.view.bounds();
        let scale = self.view.window().map_or(1.0, |w| w.backingScaleFactor());
        let line_count = u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        // SAFETY: `setString:` accepts an NSString, which is what is passed.
        unsafe { self.stats_layer.setString(Some(&string)) };
        self.stats_layer.setContentsScale(scale);
        self.stats_layer.setBounds(CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(
                520.0_f64.min(parent.size.width - 24.0),
                f64::from(line_count) * 15.0 + 10.0,
            ),
        ));
        self.stats_layer
            .setPosition(CGPoint::new(12.0, parent.size.height - 12.0));
        CATransaction::commit();
    }

    pub(crate) fn toggle_pointer_capture(&self) {
        if self.view.ivars().pointer_captured.get() {
            self.view.release_guest_focus();
        } else {
            self.view.capture_pointer();
        }
        self.update_cursor_geometry();
    }

    pub(crate) fn release_guest_input(&self) {
        self.view.release_guest_focus();
        self.update_cursor_geometry();
    }

    /// Publish only visibility transitions. The guest continues running while
    /// minimized/hidden; the VMM merely skips presentation-only copies.
    // Infallible since a failed send retries (2026-11-16); callers keep `?`.
    #[allow(clippy::unnecessary_wraps)]
    pub(crate) fn sync_host_visibility(&self) -> Result<bool> {
        let visible = !self.host_suspended.get()
            && self.view.window().is_some_and(|window| {
                window.isVisible()
                    && !window.isMiniaturized()
                    && window
                        .occlusionState()
                        .contains(NSWindowOcclusionState::Visible)
            });
        if self.host_visible.replace(visible) != visible
            && let Some(session) = self.session.borrow().as_ref()
        {
            if trace_enabled("LIMEN_PRESENTATION_TRACE") {
                eprintln!("Home visibility changed: visible={visible}");
            }
            if let Err(error) = session.client.send_visibility(&session.session_id, visible) {
                // Forget the change so the next check sends it again.
                self.host_visible.set(!visible);
                eprintln!("could not report window visibility: {error}");
            }
        }
        Ok(visible)
    }

    /// Apply clipboard direction to an active guest without restarting it.
    pub(crate) fn set_clipboard_mode(&self, mode: ClipboardSharing) -> Result<bool> {
        let borrowed = self.session.borrow();
        let Some(session) = borrowed.as_ref() else {
            return Ok(false);
        };
        let wire_mode = match mode {
            ClipboardSharing::Off => 0,
            ClipboardSharing::MacToLinux => 1,
            ClipboardSharing::LinuxToMac => 2,
            ClipboardSharing::Bidirectional => 3,
        };
        session
            .client
            .send_clipboard_mode(&session.session_id, wire_mode)
            .map_err(anyhow::Error::msg)?;
        Ok(true)
    }

    /// Pause only host presentation work before macOS sleeps. The guest stays
    /// alive, but relative pointer capture is released and the VMM is told not
    /// to spend GPU/IPC work on frames that cannot be shown while the Mac is
    /// asleep.
    pub(crate) fn prepare_for_host_sleep(&self) -> Result<()> {
        self.view.release_pointer();
        self.host_suspended.set(true);
        self.sync_host_visibility().map(|_| ())
    }

    /// Re-establish the display contract after macOS wakes. Geometry and guest
    /// resize reconciliation happen on the next normal presentation poll.
    pub(crate) fn resume_from_host_sleep(&self) -> Result<()> {
        self.host_suspended.set(false);
        self.layout_viewport();
        self.sync_host_visibility().map(|_| ())
    }

    pub(crate) fn begin_session(
        &self,
        display: &DisplayPreferences,
        configuration_id: String,
    ) -> Result<PresentationLaunch> {
        self.end_session();
        display.validate()?;
        self.update_display(display);
        self.requested_refresh_hz.set(display.refresh_hz);
        *self.guest_telemetry.borrow_mut() = limen_core::DisplayTelemetry::default();
        self.telemetry_started.set(Some(std::time::Instant::now()));
        self.rate_warning.borrow_mut().take();
        let session_id = random_session_id()?;
        let client = PresentationClient::connect()
            .map_err(anyhow::Error::msg)
            .context("could not connect Home to the presentation broker")?;
        let surface_capacity = self.surface_capacity(display);
        let mut surfaces = Vec::with_capacity(3);
        for _ in 0..3 {
            surfaces.push(
                PresentationSurface::new_bgra(surface_capacity.0, surface_capacity.1)
                    .map_err(anyhow::Error::msg)?,
            );
        }
        client
            .register_session(&session_id, &surfaces)
            .map_err(anyhow::Error::msg)
            .context("could not register Home's IOSurface pool")?;
        let relay = PresentationRelay::new(client.clone(), &session_id)
            .map_err(anyhow::Error::msg)
            .context("could not create Home's private presentation relay")?;
        let mut slots = Vec::with_capacity(surfaces.len());
        for surface in surfaces {
            let texture = wrap_surface_texture(&self.device, &surface)?;
            slots.push(HomeSlot { surface, texture });
        }
        self.view.attach_session(client.clone(), session_id.clone());
        *self.session.borrow_mut() = Some(HomeSession {
            client,
            _relay: relay.clone(),
            session_id: session_id.clone(),
            configuration_id: configuration_id.clone(),
            slots,
            surface_capacity,
            last_requested_size: (u32::from(display.width), u32::from(display.height)),
            awaiting_mode_since: None,
            async_error: Arc::new(Mutex::new(None)),
            failed_frames: Arc::new(AtomicU64::new(0)),
            broker_failing_since: None,
            visibility: DisplayEpoch::new(),
        });
        self.host_visible.set(true);
        // Don't expose a drawable from a prior session before the first copy.
        self.layer.as_super().setHidden(true);
        Ok(PresentationLaunch {
            session_id,
            configuration_id,
            relay,
        })
    }

    pub(crate) fn end_session(&self) {
        self.display_mode_owned.set(None);
        self.resize_debouncer.borrow_mut().reset();
        self.last_drawable.borrow_mut().take();
        self.resize_snapshot.borrow_mut().take();
        self.resize_snapshot_layer.setHidden(true);
        unsafe { self.resize_snapshot_layer.setContents(None) };
        self.last_view_resize_at.set(None);
        self.snapshot_ready_since.set(None);
        self.mode_warning.borrow_mut().take();
        self.view.detach_session();
        if let Some(session) = self.session.borrow_mut().take()
            && let Err(error) = session.client.unregister_session(&session.session_id)
        {
            eprintln!("could not unregister embedded presentation session: {error}");
        }
        self.clear_cursor();
        self.layer.as_super().setHidden(true);
    }

    pub(crate) fn request_close(&self) {
        if let Some(session) = self.session.borrow().as_ref()
            && let Err(error) = session.client.send_close(&session.session_id)
        {
            eprintln!("could not request embedded guest close: {error}");
        }
    }

    pub(crate) fn take_mode_warning(&self) -> Option<String> {
        self.mode_warning.borrow_mut().take()
    }

    pub(crate) fn refresh_hz(&self) -> u16 {
        self.requested_refresh_hz.get()
    }

    pub(crate) fn request_refresh_rate(&self, hz: u16) -> Result<bool> {
        if self.requested_refresh_hz.get() == hz {
            return Ok(false);
        }
        let session = self.session.borrow();
        let Some(session) = session.as_ref() else {
            return Ok(false);
        };
        session
            .client
            .send_refresh_rate(&session.session_id, hz)
            .map_err(anyhow::Error::msg)
            .context("could not request live guest refresh")?;
        self.requested_refresh_hz.set(hz);
        self.guest_telemetry.borrow_mut().invalidate();
        self.telemetry_started.set(Some(std::time::Instant::now()));
        *self.rate_warning.borrow_mut() = Some(format!("Switching to {hz} Hz…"));
        eprintln!("LIMEN_DISPLAY_RATE_PENDING:{hz} Hz");
        Ok(true)
    }

    pub(crate) fn update_guest_display(&self, report: Option<&limen_core::GuestDisplayReport>) {
        let now = std::time::Instant::now();
        if let Some(report) = report {
            self.guest_telemetry
                .borrow_mut()
                .update(report.clone(), now);
        }
        if self
            .telemetry_started
            .get()
            .is_none_or(|started| now.duration_since(started).as_secs() < 5)
        {
            return;
        }
        let telemetry = self.guest_telemetry.borrow();
        let warning = telemetry.rate_warning(self.requested_refresh_hz.get(), now);
        let notice = telemetry.rate_notice(self.requested_refresh_hz.get(), now);
        drop(telemetry);
        if *self.rate_warning.borrow() != warning {
            if let Some(warning) = &warning {
                eprintln!("LIMEN_DISPLAY_RATE_WARNING:{warning}");
                *self.mode_warning.borrow_mut() = notice;
            } else {
                eprintln!(
                    "LIMEN_DISPLAY_RATE_CONFIRMED:{} Hz guest and presenter target",
                    self.requested_refresh_hz.get()
                );
                *self.mode_warning.borrow_mut() = Some(format!(
                    "Refresh rate set to {} Hz.",
                    self.requested_refresh_hz.get()
                ));
            }
            *self.rate_warning.borrow_mut() = warning;
        }
    }

    pub(crate) fn update_display_ownership(&self, report: Option<&limen_protocol::WindowReport>) {
        let owned = report.and_then(limen_protocol::WindowReport::display_ownership);
        let previous = self.display_mode_owned.replace(owned);
        if previous != owned {
            self.layout_viewport();
            self.resize_debouncer.borrow_mut().reset();
        }
        if previous != Some(false)
            && owned == Some(false)
            && let Some(session) = self.session.borrow_mut().as_mut()
        {
            // A game may have changed the scanout without a host request.
            // Reapply the player's current window size after ownership ends.
            session.last_requested_size = (0, 0);
        }
        if owned != Some(false)
            && let Some(session) = self.session.borrow_mut().as_mut()
        {
            session.awaiting_mode_since = None;
        }
    }

    #[allow(clippy::too_many_lines)] // Frame validation, submission and acknowledgement are one transaction.
    pub(crate) fn poll(&self) -> Result<()> {
        self.view.release_if_unfocused();
        let host_visible = self.sync_host_visibility()?;
        if !host_visible {
            // Visibility is sent once on transition. The VMM then skips
            // presentation-only copies, so continuously polling the broker
            // while Home is hidden only creates wakeups with no visible work.
            return Ok(());
        }
        self.sync_guest_resize()?;
        if let Some(window) = self.view.window()
            && (window.backingScaleFactor() - self.layer.contentsScale()).abs() > f64::EPSILON
        {
            self.layout_viewport();
        }
        let mut session_ref = self.session.borrow_mut();
        let Some(session) = session_ref.as_mut() else {
            return Ok(());
        };
        if let Ok(mut error) = session.async_error.lock()
            && let Some(error) = error.take()
        {
            bail!("{error}");
        }
        if session
            .awaiting_mode_since
            .is_some_and(|since| since.elapsed() >= std::time::Duration::from_secs(5))
        {
            let warning = format!(
                "Limen couldn’t switch to {} × {}. The desktop keeps its previous size, scaled to fit the window.",
                session.last_requested_size.0, session.last_requested_size.1,
            );
            eprintln!("{warning}");
            *self.mode_warning.borrow_mut() = Some(warning);
            session.awaiting_mode_since = None;
        }

        let (mut next_frame, cursor, cleared) =
            match session.client.poll_home_updates(&session.session_id) {
                Ok(updates) => {
                    session.broker_failing_since = None;
                    updates
                }
                Err(error) => {
                    broker_hiccup(&mut session.broker_failing_since, &error)?;
                    return Ok(());
                }
            };
        if cleared {
            session.visibility.invalidate()?;
            self.layer.as_super().setHidden(true);
            self.hide_resize_snapshot();
            self.last_drawable.borrow_mut().take();
            self.clear_cursor();
        }
        self.layer.as_super().setHidden(!session.visibility.ready());
        for index in 0..3 {
            let frame = if index == 0 {
                next_frame.take()
            } else {
                match session.client.poll_frame(&session.session_id) {
                    Ok(frame) => frame,
                    Err(error) => {
                        broker_hiccup(&mut session.broker_failing_since, &error)?;
                        break;
                    }
                }
            };
            let Some(frame) = frame else {
                break;
            };
            if frame.configuration_id != session.configuration_id {
                // A frame from before a resize or mode change can still be
                // in flight; release it and keep going (2026-11-16 audit:
                // this used to end the display and the whole session).
                let _ = session.client.frame_consumed(
                    &session.session_id,
                    frame.slot,
                    frame.generation,
                );
                eprintln!(
                    "discarded stale frame for configuration {} (current {})",
                    frame.configuration_id, session.configuration_id
                );
                continue;
            }
            let Some(slot) = session.slots.get(usize::from(frame.slot)) else {
                bail!("presentation broker returned unknown slot {}", frame.slot);
            };
            let size = (frame.frame.source_width, frame.frame.source_height);
            let trace = trace_enabled("LIMEN_PRESENTATION_TRACE");
            let trace_time = || trace.then(|| CACurrentMediaTime());
            let received_at = trace_time();
            if trace {
                // The slot owns this retained surface for the entire frame lifetime.
                let surface_id = unsafe { IOSurfaceGetID(slot.surface.as_ptr()) };
                eprintln!(
                    "Home frame received: configuration={}, slot={}, generation={}, IOSurface={}, metadata={:?}",
                    frame.configuration_id, frame.slot, frame.generation, surface_id, frame.frame
                );
            }
            // A mode request is advisory. A game may choose another mode
            // before acknowledgement; keep displaying it instead of dropping
            // every frame while waiting for the desktop's requested size.
            if size == session.last_requested_size {
                session.awaiting_mode_since = None;
            }
            if self.source_size.get() != size {
                self.set_scanout_size(size.0, size.1);
            }
            if !host_visible {
                // A hidden window has no useful drawable. Release completed
                // slots without blocking the guest on nextDrawable's timeout.
                if let Err(error) =
                    session
                        .client
                        .frame_consumed(&session.session_id, frame.slot, frame.generation)
                {
                    broker_hiccup(&mut session.broker_failing_since, &error)?;
                }
                continue;
            }
            let requested_drawable_at = trace_time();
            let Some(drawable) = self.layer.nextDrawable() else {
                self.stats.borrow_mut().skipped();
                if let Err(error) =
                    session
                        .client
                        .frame_consumed(&session.session_id, frame.slot, frame.generation)
                {
                    broker_hiccup(&mut session.broker_failing_since, &error)?;
                }
                continue;
            };
            let drawable_ready_at = trace_time();
            let destination = drawable.texture();
            if destination.width() != frame.frame.source_width as usize
                || destination.height() != frame.frame.source_height as usize
            {
                self.stats.borrow_mut().skipped();
                if let Err(error) =
                    session
                        .client
                        .frame_consumed(&session.session_id, frame.slot, frame.generation)
                {
                    broker_hiccup(&mut session.broker_failing_since, &error)?;
                }
                continue;
            }
            let command_buffer = self
                .queue
                .commandBuffer()
                .context("Metal could not create Home's presentation command buffer")?;
            let encoder = command_buffer
                .blitCommandEncoder()
                .context("Metal could not create Home's presentation blit encoder")?;
            unsafe {
                encoder.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                    &slot.texture,
                    0,
                    0,
                    MTLOrigin {
                        x: frame.frame.source_x as usize,
                        y: frame.frame.source_y as usize,
                        z: 0,
                    },
                    MTLSize {
                        width: frame.frame.source_width as usize,
                        height: frame.frame.source_height as usize,
                        depth: 1,
                    },
                    &destination,
                    0,
                    0,
                    MTLOrigin { x: 0, y: 0, z: 0 },
                );
            }
            encoder.endEncoding();

            let client = session.client.clone();
            let session_id = session.session_id.clone();
            let slot_id = frame.slot;
            let generation = frame.generation;
            let async_error = Arc::clone(&session.async_error);
            let failed_frames = Arc::clone(&session.failed_frames);
            let completed_epoch = Arc::clone(&session.visibility.completed);
            let display_epoch = session.visibility.current;
            let block = RcBlock::new(
                move |buffer: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                    let buffer = unsafe { buffer.as_ref() };
                    let status = buffer.status();
                    let result = if status == MTLCommandBufferStatus::Completed {
                        failed_frames.store(0, Ordering::Release);
                        completed_epoch.fetch_max(display_epoch, Ordering::Release);
                        if let Err(error) = client.frame_consumed(&session_id, slot_id, generation)
                        {
                            // The broker reclaims the slot with the next frame.
                            eprintln!("Home frame release failed: {error}");
                        }
                        Ok(())
                    } else if status == MTLCommandBufferStatus::Error
                        && failed_frames.fetch_add(1, Ordering::AcqRel) + 1
                            < MAX_CONSECUTIVE_FAILED_FRAMES
                    {
                        // Drop this frame but return its slot so the guest
                        // keeps drawing; the next copy normally succeeds.
                        let reason = buffer.error().map_or_else(String::new, |error| {
                            error.localizedDescription().to_string()
                        });
                        eprintln!("Home frame dropped after a Metal error: {reason}");
                        client.frame_consumed(&session_id, slot_id, generation)
                    } else {
                        Err(format!(
                            "Home Metal presentation ended with {status:?} after {} failed frames",
                            failed_frames.load(Ordering::Acquire)
                        ))
                    };
                    if trace {
                        eprintln!(
                            "Home frame completed: slot={slot_id}, generation={generation}, status={:?}, consumed={}",
                            buffer.status(),
                            result.is_ok()
                        );
                    }
                    if let Err(error) = result
                        && let Ok(mut slot) = async_error.lock()
                    {
                        *slot = Some(error);
                    }
                },
            );
            unsafe { command_buffer.addCompletedHandler(RcBlock::as_ptr(&block)) };
            let metal_drawable: &ProtocolObject<dyn MTLDrawable> =
                ProtocolObject::from_ref(&*drawable);
            {
                let displayed = Arc::clone(&self.displayed);
                let trace_identity =
                    trace.then(|| (session.session_id.clone(), frame.configuration_id.clone()));
                let presented = RcBlock::new(
                    move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
                        let drawable = unsafe { drawable.as_ref() };
                        let presented_at = drawable.presentedTime();
                        if presented_at > 0.0 {
                            displayed.fetch_add(1, Ordering::Release);
                        }
                        if let Some((session, configuration)) = &trace_identity {
                            let callback_at = CACurrentMediaTime();
                            eprintln!(
                                "Home drawable presented: slot={slot_id}, generation={generation}, time={presented_at:.9}, session={session}, configuration={configuration}, callback={callback_at:.9}"
                            );
                        } else if trace_enabled("LIMEN_PRESENTED_TIMING_TRACE") {
                            eprintln!(
                                "Home drawable presented: slot={slot_id}, generation={generation}, time={presented_at:.9}"
                            );
                        }
                    },
                );
                unsafe { metal_drawable.addPresentedHandler(RcBlock::as_ptr(&presented)) };
            }
            *self.last_drawable.borrow_mut() = Some(drawable.clone());
            command_buffer.presentDrawable(metal_drawable);
            let commit_at = trace_time();
            command_buffer.commit();
            if let (Some(received), Some(acquire), Some(acquired), Some(commit)) = (
                received_at,
                requested_drawable_at,
                drawable_ready_at,
                commit_at,
            ) {
                eprintln!(
                    "Home frame submitted: session={}, configuration={}, slot={slot_id}, generation={generation}, received={received:.9}, acquire_start={acquire:.9}, acquire_end={acquired:.9}, commit={commit:.9}",
                    session.session_id, frame.configuration_id,
                );
            }
            self.stats.borrow_mut().presented(std::time::Instant::now());
            let settled = self
                .last_view_resize_at
                .get()
                .is_some_and(|at| at.elapsed() >= ResizeDebouncer::SETTLE_TIME);
            let live_resize = self.view.inLiveResize()
                || self
                    .view
                    .window()
                    .is_some_and(|window| window.inLiveResize());
            if self.resize_snapshot.borrow().is_some()
                && settled
                && !live_resize
                && session.awaiting_mode_since.is_none()
            {
                // GPU completion precedes the next screen presentation. A
                // new-size frame can still arrive before the guest's display
                // transition has finished, so keep the old desktop visible
                // through that handoff.
                if self.snapshot_ready_since.get().is_none() {
                    command_buffer.waitUntilCompleted();
                    if command_buffer.status() == MTLCommandBufferStatus::Completed {
                        self.snapshot_ready_since
                            .set(Some(std::time::Instant::now()));
                    } else {
                        // Keep the snapshot; the next frame tries again.
                        eprintln!(
                            "Metal resize presentation ended with {:?}; retrying",
                            command_buffer.status()
                        );
                    }
                }
            }
        }

        if self
            .snapshot_ready_since
            .get()
            .is_some_and(|first| first.elapsed() >= RESIZE_SNAPSHOT_HANDOFF)
        {
            self.hide_resize_snapshot();
        }
        self.update_stats_overlay();

        if let Some(cursor) = cursor {
            self.apply_cursor(cursor)?;
        }
        self.update_cursor_geometry();
        Ok(())
    }

    fn apply_cursor(&self, event: CursorEvent) -> Result<()> {
        match event {
            CursorEvent::Update {
                width,
                height,
                hot_x,
                hot_y,
                x,
                y,
                pixels,
            } => {
                let image = make_cursor_image(width, height, &pixels)?;
                let image_ref: &CGImage = &image;
                let contents = unsafe { &*std::ptr::from_ref(image_ref).cast::<AnyObject>() };
                CATransaction::begin();
                CATransaction::setDisableActions(true);
                unsafe { self.cursor_layer.setContents(Some(contents)) };
                CATransaction::commit();
                let mut cursor = self.cursor.borrow_mut();
                cursor.image = Some(image);
                cursor.width = width;
                cursor.height = height;
                cursor.x = x;
                cursor.y = y;
                cursor.hot_x = hot_x;
                cursor.hot_y = hot_y;
                drop(cursor);
                self.update_native_cursor();
                self.update_cursor_geometry();
            }
            CursorEvent::Move { x, y, hot_x, hot_y } => {
                let mut cursor = self.cursor.borrow_mut();
                let hotspot_changed = cursor.hot_x != hot_x || cursor.hot_y != hot_y;
                cursor.x = x;
                cursor.y = y;
                cursor.hot_x = hot_x;
                cursor.hot_y = hot_y;
                drop(cursor);
                if hotspot_changed {
                    self.update_native_cursor();
                }
                self.update_cursor_geometry();
            }
            CursorEvent::Clear => self.clear_cursor(),
        }
        Ok(())
    }

    fn clear_cursor(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.cursor_layer.setHidden(true);
        unsafe { self.cursor_layer.setContents(None) };
        CATransaction::commit();
        *self.cursor.borrow_mut() = CursorVisual::default();
        self.view.set_native_cursor(None);
    }

    fn update_native_cursor(&self) {
        let cursor = self.cursor.borrow();
        let Some(image) = cursor.image.as_ref() else {
            return;
        };
        let (width, height) = self.source_size.get();
        if width == 0 || height == 0 {
            return;
        }
        let viewport = self.view.ivars().viewport.get();
        let sx = viewport.width / f64::from(width);
        let sy = viewport.height / f64::from(height);
        let native_image = NSImage::initWithCGImage_size(
            NSImage::alloc(),
            image,
            NSSize::new(f64::from(cursor.width) * sx, f64::from(cursor.height) * sy),
        );
        let native_cursor = NSCursor::initWithImage_hotSpot(
            NSCursor::alloc(),
            &native_image,
            NSPoint::new(f64::from(cursor.hot_x) * sx, f64::from(cursor.hot_y) * sy),
        );
        self.view.set_native_cursor(Some(native_cursor));
    }

    fn update_cursor_geometry(&self) {
        let cursor = self.cursor.borrow();
        if !self.view.ivars().pointer_captured.get()
            || cursor.image.is_none()
            || cursor.width == 0
            || cursor.height == 0
        {
            self.cursor_layer.setHidden(true);
            return;
        }
        let drawable = self.layer.drawableSize();
        if drawable.width <= 0.0 || drawable.height <= 0.0 {
            self.cursor_layer.setHidden(true);
            return;
        }
        let parent = self.layer.bounds();
        let scale_x = parent.size.width / drawable.width;
        let scale_y = parent.size.height / drawable.height;
        // virtio-gpu cursor positions are the image's top-left (the DRM cursor
        // plane's CRTC_X/Y); the hotspot only says where the pointer is in it.
        let left = f64::from(cursor.x);
        let top = f64::from(cursor.y);
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.cursor_layer.setBounds(CGRect::new(
            CGPoint::new(0.0, 0.0),
            CGSize::new(
                f64::from(cursor.width) * scale_x,
                f64::from(cursor.height) * scale_y,
            ),
        ));
        self.cursor_layer.setPosition(CGPoint::new(
            left * scale_x,
            parent.size.height - top * scale_y,
        ));
        self.cursor_layer.setHidden(false);
        CATransaction::commit();
    }
}

impl Drop for HomePresentationHost {
    fn drop(&mut self) {
        self.view.detach_session();
        if let Some(session) = self.session.get_mut().take() {
            let _ = session.client.unregister_session(&session.session_id);
        }
    }
}

fn random_session_id() -> Result<String> {
    let mut bytes = [0_u8; 16];
    std::fs::File::open("/dev/urandom")
        .context("could not open the system random source")?
        .read_exact(&mut bytes)
        .context("could not read a random presentation session id")?;
    let mut id = String::with_capacity(34);
    id.push_str("p-");
    for byte in bytes {
        use std::fmt::Write as _;
        write!(&mut id, "{byte:02x}").expect("writing to String cannot fail");
    }
    Ok(id)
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
        .context("Metal could not wrap Home's presentation IOSurface")
}

fn make_cursor_image(width: u32, height: u32, pixels: &[u8]) -> Result<CFRetained<CGImage>> {
    let stride = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .context("cursor stride overflows")?;
    let byte_len = stride
        .checked_mul(height as usize)
        .context("cursor byte length overflows")?;
    if pixels.len() != byte_len {
        bail!("cursor payload has the wrong byte length");
    }
    let data = CFData::from_bytes(pixels);
    let provider = CGDataProvider::with_cf_data(Some(&data))
        .context("CoreGraphics could not create a cursor data provider")?;
    let color_space = CGColorSpace::new_device_rgb()
        .context("CoreGraphics could not create a cursor color space")?;
    let bitmap_info = CGBitmapInfo(
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
    );
    unsafe {
        CGImage::new(
            width as usize,
            height as usize,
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

fn modifier_changes(flags: NSEventModifierFlags, held: &BTreeSet<u16>) -> Vec<(u16, i8)> {
    let groups = [
        (NSEventModifierFlags::Shift, 42, 54),
        // Both macOS Command and Control map to Linux Control.
        (
            NSEventModifierFlags::Control | NSEventModifierFlags::Command,
            29,
            97,
        ),
        (NSEventModifierFlags::Option, 56, 100),
    ];
    let mut changes = Vec::new();
    for (mask, left, right) in groups {
        if flags.intersects(mask) {
            if !held.contains(&left) && !held.contains(&right) {
                changes.push((left, 1));
            }
        } else {
            for code in [left, right] {
                if held.contains(&code) {
                    changes.push((code, 0));
                }
            }
        }
    }
    changes
}

fn mac_modifier_to_linux(key_code: u16) -> Option<(u16, NSEventModifierFlags)> {
    match key_code {
        // Desktop apps use Control for copy/paste. Let Mac users use their
        // familiar Command shortcuts as well as the physical Control keys.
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
        0 => 30,
        1 => 31,
        2 => 32,
        3 => 33,
        4 => 35,
        5 => 34,
        6 => 44,
        7 => 45,
        8 => 46,
        9 => 47,
        11 => 48,
        12 => 16,
        13 => 17,
        14 => 18,
        15 => 19,
        16 => 21,
        17 => 20,
        18 => 2,
        19 => 3,
        20 => 4,
        21 => 5,
        22 => 7,
        23 => 6,
        24 => 13,
        25 => 10,
        26 => 8,
        27 => 12,
        28 => 9,
        29 => 11,
        30 => 27,
        31 => 24,
        32 => 22,
        33 => 26,
        34 => 23,
        35 => 25,
        36 => 28,
        37 => 38,
        38 => 36,
        39 => 40,
        40 => 37,
        41 => 39,
        42 => 43,
        43 => 51,
        44 => 53,
        45 => 49,
        46 => 50,
        47 => 52,
        48 => 15,
        49 => 57,
        50 => 41,
        51 => 14,
        53 => 1,
        65 => 83,
        67 => 55,
        69 => 78,
        75 => 98,
        76 => 96,
        78 => 74,
        81 => 117,
        82 => 82,
        83 => 79,
        84 => 80,
        85 => 81,
        86 => 75,
        87 => 76,
        88 => 77,
        89 => 71,
        91 => 72,
        92 => 73,
        96 => 63,
        97 => 64,
        98 => 65,
        99 => 61,
        100 => 66,
        101 => 67,
        103 => 87,
        109 => 68,
        111 => 88,
        114 => 110,
        115 => 102,
        116 => 104,
        117 => 111,
        118 => 62,
        119 => 107,
        120 => 60,
        121 => 109,
        122 => 59,
        123 => 105,
        124 => 106,
        125 => 108,
        126 => 103,
        _ => return None,
    })
}

#[cfg(test)]
mod display_epoch_tests {
    #[test]
    fn frame_stats_report_measured_rate_and_worst_gap() {
        let start = std::time::Instant::now();
        let mut stats = super::FrameStats::default();
        stats.reset_window(start);
        for frame in 0..30 {
            stats.presented(start + std::time::Duration::from_millis(frame * 16));
        }
        stats.presented(start + std::time::Duration::from_millis(29 * 16 + 100));
        stats.skipped();
        assert!(
            stats
                .refresh(start + std::time::Duration::from_millis(100), (8, 8))
                .is_none()
        );
        let text = stats
            .refresh(start + std::time::Duration::from_secs(1), (2560, 1440))
            .unwrap();
        assert!(text.contains("2560x1440"));
        assert!(text.contains("31.0 fps"));
        assert!(text.contains("worst gap 100.0 ms   skipped 1"));
        assert_eq!(stats.frames_in_window, 0);
    }

    use super::{DisplayEpoch, Ordering};

    #[test]
    fn new_session_hides_the_previous_drawable_until_a_copy_completes() {
        let epoch = DisplayEpoch::new();
        assert!(!epoch.ready());
        epoch.completed.fetch_max(epoch.current, Ordering::Release);
        assert!(epoch.ready());
    }

    #[test]
    fn old_copy_completing_after_clear_cannot_reveal_the_stale_frame() {
        let mut epoch = DisplayEpoch::new();
        let old = epoch.current;
        epoch.invalidate().unwrap();
        epoch.completed.fetch_max(old, Ordering::Release);
        assert!(!epoch.ready());
    }

    #[test]
    fn late_old_completion_cannot_hide_a_new_frame() {
        let mut epoch = DisplayEpoch::new();
        let old = epoch.current;
        epoch.invalidate().unwrap();
        epoch.completed.fetch_max(epoch.current, Ordering::Release);
        epoch.completed.fetch_max(old, Ordering::Release);
        assert!(epoch.ready());
    }
}

/// Background correctness probe of the real Home request/report path. No
/// window is ordered and no input is sent. The Python harness owns the clone,
/// offline fsck and evidence; this process owns its one VMM through shutdown.
#[allow(clippy::too_many_lines)]
#[cfg(feature = "developer-tools")]
pub(crate) fn check_background_refresh(command_file: &std::path::Path) -> Result<()> {
    use std::{
        io::BufRead,
        process::{Command, Stdio},
        sync::mpsc,
        time::{Duration, Instant},
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../build/results/background-refresh")
        .canonicalize()?;
    let command_file = command_file.canonicalize()?;
    anyhow::ensure!(
        command_file.starts_with(&root),
        "probe command must belong to background-refresh"
    );
    let run = command_file
        .parent()
        .context("probe command has no parent")?;
    let command: Vec<String> = serde_json::from_slice(&std::fs::read(&command_file)?)?;
    anyhow::ensure!(
        command.len() > 2 && command[1] == "hvf-boot",
        "expected the disposable HVF command"
    );
    let disk_index = command
        .iter()
        .position(|arg| arg == "--disk")
        .context("missing disposable disk")?;
    let disk = std::path::Path::new(
        command
            .get(disk_index + 1)
            .context("missing disk argument")?,
    )
    .canonicalize()?;
    anyhow::ensure!(
        disk.parent() == Some(run)
            && disk.file_name() == Some(std::ffi::OsStr::new("runtime-root.ext4")),
        "probe disk must be its own runtime-root.ext4 clone"
    );
    // Creating Home's relay starts limen-vmm-service before the second check.
    // Match the VM boot command so that the presentation broker is allowed.
    let live_vm = || {
        limen_host_tools::env::command("pgrep")
            .args(["-fl", r"(^|/)limen-vmm(-cgl)? hvf-boot( |$)"])
            .output()
    };
    anyhow::ensure!(
        live_vm()?.stdout.is_empty(),
        "another VM is running; leave it alone"
    );
    let storage = limen_host_tools::env::command("df")
        .args(["-Pk", "/System/Volumes/Data"])
        .output()?;
    let storage = String::from_utf8(storage.stdout)?;
    let available: u64 = storage
        .lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().nth(3))
        .context("missing free-space check")?
        .parse()?;
    anyhow::ensure!(available >= 100 * 1024 * 1024, "less than 100 GiB free");
    eprintln!("LIMEN_BACKGROUND_REFRESH_STORAGE:{storage}");
    let mtm = MainThreadMarker::new().context("background probe requires main thread")?;
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Prohibited);
    let display = DisplayPreferences::default();
    let host = HomePresentationHost::new(
        mtm,
        NSRect::new(NSPoint::ZERO, NSSize::new(1280.0, 720.0)),
        &display,
    )?;
    let launch = host.begin_session(&display, "background-refresh-check".into())?;
    // Developer-tools probe: tools/check_guest_display.py hands this process
    // the exact driver and library environment its disposable VMM needs, so
    // the child inherits it on purpose. Product launches use VmLaunchPlan.
    let mut child_command = Command::new(&command[0]);
    child_command
        .args(&command[1..])
        .env("LIMEN_PRESENTATION_SESSION", &launch.session_id)
        .env("LIMEN_PRESENTATION_CONFIGURATION", &launch.configuration_id)
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    anyhow::ensure!(
        live_vm()?.stdout.is_empty(),
        "another VM started during probe setup; leave it alone"
    );
    let inheritance = launch
        .relay
        .prepare_child(&mut child_command)
        .map_err(anyhow::Error::msg)?;
    let child = child_command.spawn();
    let restored = inheritance.restore();
    let mut child = child?;
    let (send, reports) = mpsc::channel();
    let stderr = child.stderr.take().context("missing VMM stderr")?;
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if let Some(value) = line.strip_prefix("LIMEN_DISPLAY_REPORT:")
                && let Ok(Some(report)) =
                    serde_json::from_str::<Option<limen_core::GuestDisplayReport>>(value)
            {
                let _ = send.send(report);
            }
            if !line.starts_with("LIMEN_STEAM_LIBRARY_REPORT:") {
                eprintln!("{line}");
            }
        }
    });
    let result = (|| -> Result<()> {
        restored.map_err(anyhow::Error::msg)?;
        // Every request below must change a running guest, including the
        // first one. A request delivered during boot only proves startup.
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            anyhow::ensure!(child.try_wait()?.is_none(), "VMM exited during startup");
            anyhow::ensure!(Instant::now() < deadline, "guest didn't start at 60 Hz");
            let mut ready = false;
            for report in reports.try_iter() {
                ready |= report.width == 1280
                    && report.height == 720
                    && report.refresh_millihz.abs_diff(60_000) <= 100;
                host.update_guest_display(Some(&report));
                if ready {
                    std::fs::write(
                        run.join("initial-display-report.json"),
                        serde_json::to_vec_pretty(&report)?,
                    )?;
                }
            }
            host.poll()?;
            if ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        for (index, hz) in [30, 120, 60, 120, 30, 60].into_iter().enumerate() {
            anyhow::ensure!(host.request_refresh_rate(hz)?, "rate request wasn't sent");
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                anyhow::ensure!(
                    child.try_wait()?.is_none(),
                    "VMM exited before mode confirmation"
                );
                anyhow::ensure!(Instant::now() < deadline, "guest didn't confirm {hz} Hz");
                for report in reports.try_iter() {
                    host.update_guest_display(Some(&report));
                }
                host.update_guest_display(None);
                host.poll()?;
                if let Some(message) = host.take_mode_warning() {
                    eprintln!("LIMEN_BACKGROUND_REFRESH_STATUS:{message}");
                    if message.starts_with(&format!("Refresh rate set to {hz} Hz")) {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let temporary = run.join("rate-confirmed.tmp");
            std::fs::write(&temporary, format!("{index} {hz}\n"))?;
            std::fs::rename(temporary, run.join("rate-confirmed"))?;
            let deadline = Instant::now() + Duration::from_secs(15);
            while !run.join(format!("rate-{index}-snapshot")).exists() {
                anyhow::ensure!(
                    Instant::now() < deadline,
                    "guest didn't snapshot confirmed mode"
                );
                anyhow::ensure!(
                    child.try_wait()?.is_none(),
                    "VMM exited before mode snapshot"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        std::fs::write(
            run.join("probe-complete"),
            b"30,120,60,120,30,60 confirmed\n",
        )?;
        let deadline = Instant::now() + Duration::from_secs(30);
        while !run.join("complete").exists() {
            anyhow::ensure!(
                Instant::now() < deadline,
                "guest didn't finish its metadata capture"
            );
            anyhow::ensure!(
                child.try_wait()?.is_none(),
                "VMM exited before metadata capture"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    })();
    host.request_close();
    // Never orphan or kill a VM after a failed check. Keep owning it until
    // normal shutdown, and leave the disk retained if shutdown gets stuck.
    let mut warning_at = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= warning_at {
            eprintln!(
                "LIMEN_BACKGROUND_REFRESH_SHUTDOWN_PENDING:VMM still owned; disk must not be checked or deleted"
            );
            warning_at = Instant::now() + Duration::from_secs(60);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = reader.join();
    host.end_session();
    result?;
    anyhow::ensure!(status.success(), "VMM shutdown failed: {status}");
    Ok(())
}

/// Exercise native `NSEvent` dispatch on an unattached, offscreen Home view.
/// Does not post input, create a window, hide a cursor, or start a VM.
#[cfg(feature = "developer-tools")]
pub(crate) fn check_offscreen_capture_release() -> Result<()> {
    let mtm = MainThreadMarker::new().context("input check requires the main thread")?;
    let view = PresentationView::new(mtm, NSRect::ZERO, None);
    for flags in [
        NSEventModifierFlags::Command,
        NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
    ] {
        for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
            view.ivars().held_keys.borrow_mut().insert(17);
            view.ivars().held_buttons.borrow_mut().insert(0);
            view.ivars().show_host_cursor_after_release.set(false);
            view.ivars().relative_x.borrow_mut().push(0.75);
            view.ivars()
                .command_shortcuts
                .borrow_mut()
                .key_down(13, 17, true, false);
            let escape = objc2_foundation::NSString::from_str("\u{1b}");
            let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
                kind, NSPoint::ZERO, flags, 0.0, 0, None, &escape, &escape, false, 53,
            ).context("create offscreen Escape event")?;
            if kind == NSEventType::KeyDown {
                let _: () = unsafe { msg_send![&*view, keyDown: &*event] };
            } else {
                let _: () = unsafe { msg_send![&*view, keyUp: &*event] };
            }
            anyhow::ensure!(view.ivars().held_keys.borrow().is_empty(), "W stayed held");
            anyhow::ensure!(
                view.ivars().held_buttons.borrow().is_empty(),
                "left button stayed held"
            );
            anyhow::ensure!(view.ivars().command_shortcuts.borrow().pressed.is_empty());
            anyhow::ensure!(view.ivars().show_host_cursor_after_release.get());
            anyhow::ensure!(view.ivars().relative_x.borrow_mut().push(0.75) == 0);
            view.ivars().relative_x.borrow_mut().reset();
        }
    }
    // Simulate missing AppKit callbacks without consulting the player's keys.
    view.ivars().held_keys.borrow_mut().insert(17);
    view.ivars().held_buttons.borrow_mut().insert(0);
    if captured_command_escape(true, |code| matches!(code, 53 | 54)) {
        view.release_pointer();
    }
    anyhow::ensure!(view.ivars().held_keys.borrow().is_empty());
    anyhow::ensure!(view.ivars().held_buttons.borrow().is_empty());
    println!(
        "Offscreen Home release: Command/Command-Shift down/up and missing-callback fallback clear W/button"
    );
    Ok(())
}

#[cfg(test)]
mod keyboard_tests {
    use super::{
        BTreeSet, CommandShortcutFilter, NSEventModifierFlags, ShortcutAction, mac_key_to_linux,
        mac_modifier_to_linux, modifier_changes,
    };

    #[test]
    fn missed_callback_release_is_scoped_to_capture_and_accepts_both_command_keys() {
        use super::captured_command_escape;
        assert!(!captured_command_escape(false, |_| panic!(
            "read keys outside capture"
        )));
        for command in [54, 55] {
            assert!(captured_command_escape(true, |code| code == 53 || code == command));
        }
        assert!(!captured_command_escape(true, |code| code == 53));
        assert!(!captured_command_escape(true, |code| code == 55));
    }

    #[test]
    fn release_drains_w_modifiers_and_all_buttons_once_before_changing_mode() {
        use super::{InputEvent, take_held_releases};
        let mut keys = BTreeSet::from([17, 29, 54]);
        let mut buttons = BTreeSet::from([0, 3, 4]);
        assert_eq!(
            take_held_releases(&mut keys, &mut buttons),
            [
                InputEvent::Key { code: 17, value: 0 },
                InputEvent::Key { code: 29, value: 0 },
                InputEvent::Key { code: 54, value: 0 },
                InputEvent::PointerButton {
                    button: 0,
                    pressed: false
                },
                InputEvent::PointerButton {
                    button: 3,
                    pressed: false
                },
                InputEvent::PointerButton {
                    button: 4,
                    pressed: false
                },
            ]
        );
        assert!(take_held_releases(&mut keys, &mut buttons).is_empty());
    }

    #[test]
    fn shifted_letter_without_flags_changed_presses_shift_before_the_letter() {
        let mut events = modifier_changes(NSEventModifierFlags::Shift, &BTreeSet::new());
        events.push((mac_key_to_linux(0).unwrap(), 1)); // A
        assert_eq!(events, [(42, 1), (30, 1)]);
    }

    #[test]
    fn observed_right_shift_is_preserved_without_a_duplicate_left_press() {
        let held = BTreeSet::from([54]);
        assert!(modifier_changes(NSEventModifierFlags::Shift, &held).is_empty());
    }

    #[test]
    fn unmodified_letter_releases_stale_modifiers() {
        let held = BTreeSet::from([42, 54, 100]);
        assert_eq!(
            modifier_changes(NSEventModifierFlags::empty(), &held),
            [(42, 0), (54, 0), (100, 0)]
        );
    }

    #[test]
    fn a_chord_without_flags_changed_holds_its_modifier_until_the_next_key() {
        // What a synthetic Option-Tab delivers: keyDown and keyUp both carry
        // the Option flag and AppKit sends no flagsChanged, because no
        // physical modifier moved. Track the modifier until a later key event
        // updates its flags.
        let mut held = BTreeSet::new();
        // keyDown(Tab, flags=Option): press the modifier, then the key.
        let press = modifier_changes(NSEventModifierFlags::Option, &held);
        assert_eq!(press, [(56, 1)]);
        for (code, _) in &press {
            held.insert(*code);
        }
        held.insert(mac_key_to_linux(48).unwrap()); // Tab
        // keyUp(Tab, flags=Option): the flag is still set, so nothing is
        // reconciled and only Tab goes up.
        assert!(modifier_changes(NSEventModifierFlags::Option, &held).is_empty());
        held.remove(&mac_key_to_linux(48).unwrap());
        assert!(
            held.contains(&56),
            "the chord leaves Option held in the guest"
        );
        // Any later unmodified key releases it, which is exactly the
        // "unmodified Space settles it" observation from that replay.
        assert_eq!(
            modifier_changes(NSEventModifierFlags::empty(), &held),
            [(56, 0)]
        );
        // A physical chord is different: flagsChanged delivers the release
        // directly, through mac_modifier_to_linux rather than reconciliation.
        assert_eq!(mac_modifier_to_linux(58).map(|(code, _)| code), Some(56));
    }

    #[test]
    fn command_flags_keep_the_existing_guest_control_key() {
        let held = BTreeSet::from([29]);
        assert!(modifier_changes(NSEventModifierFlags::Command, &held).is_empty());
    }

    #[test]
    fn mac_copy_paste_keys_reach_linux_as_control_shortcuts() {
        assert_eq!(mac_modifier_to_linux(55).map(|(code, _)| code), Some(29));
        assert_eq!(mac_modifier_to_linux(54).map(|(code, _)| code), Some(97));
        assert_eq!(mac_modifier_to_linux(59).map(|(code, _)| code), Some(29));
        assert_eq!(mac_key_to_linux(8), Some(46)); // C
        assert_eq!(mac_key_to_linux(9), Some(47)); // V
    }

    #[test]
    fn command_shortcuts_do_not_repeat_or_leak_letters_after_command_release() {
        let mut shortcuts = CommandShortcutFilter::default();
        assert_eq!(
            shortcuts.key_down(9, 47, true, false),
            ShortcutAction::PressOnce
        );
        assert_eq!(
            shortcuts.key_down(9, 47, true, true),
            ShortcutAction::Suppress
        );
        assert_eq!(
            shortcuts.key_down(9, 47, false, true),
            ShortcutAction::Suppress
        );
        assert!(shortcuts.key_up(9));
        assert_eq!(
            shortcuts.key_down(9, 47, false, false),
            ShortcutAction::Forward
        );
        assert!(!shortcuts.key_up(9));
        assert_eq!(
            shortcuts.key_down(8, 46, true, false),
            ShortcutAction::PressOnce
        );
        shortcuts.clear();
        assert_eq!(
            shortcuts.key_down(8, 46, false, false),
            ShortcutAction::Forward
        );
        assert_eq!(
            shortcuts.key_down(9, 47, true, false),
            ShortcutAction::PressOnce
        );
        assert_eq!(
            shortcuts.key_down(9, 47, false, false),
            ShortcutAction::Forward
        );
    }
}
