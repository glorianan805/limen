//! App-private XPC transport for Limen's embedded presentation path.
//!
//! The native bridge owns XPC connection and `IOSurface` capability mechanics.
//! Rust-facing calls remain typed with the bounded presentation protocol, so
//! neither the app nor VMM pass process-local surface IDs or raw Metal objects.

pub use limen_presentation_protocol::{
    FrameDescription, InputEvent, POINTER_BUTTON_COUNT, PixelFormat,
};
mod event_pump;
pub use event_pump::VmmEventPump;

#[cfg(all(test, target_os = "macos"))]
mod mach_relay_tests {
    use super::*;

    unsafe extern "C" {
        fn limen_mach_relay_test_connect(server: *mut c_void) -> *mut c_void;
        fn limen_mach_relay_test_deadlines(client: *mut c_void, timeout: u32, limit: u32);
        fn limen_mach_relay_test_drop_reply(port: u32);
        fn limen_mach_relay_test_fill_queue(server: *mut c_void) -> i32;
    }

    // These tests exercise actual Mach messages against a private fake server.
    // No XPC broker, app, VM, registered-port table or environment changes.
    struct FakeRelay {
        server: *mut c_void,
        client: *mut c_void,
    }

    impl FakeRelay {
        fn new(timeout: u32, limit: u32) -> Self {
            unsafe {
                let server = limen_mach_relay_server_create();
                assert!(!server.is_null());
                let client = limen_mach_relay_test_connect(server);
                assert!(!client.is_null());
                limen_mach_relay_test_deadlines(client, timeout, limit);
                Self { server, client }
            }
        }

        fn call(&self, request: &[u8]) -> (i32, Vec<u8>, *mut c_void) {
            let mut response = vec![0; 1024];
            let mut length = 0;
            let mut surface = std::ptr::null_mut();
            let status = unsafe {
                limen_mach_relay_call(
                    self.client,
                    request.as_ptr(),
                    request.len(),
                    response.as_mut_ptr(),
                    response.len(),
                    &raw mut length,
                    &raw mut surface,
                )
            };
            response.truncate(length);
            (status, response, surface)
        }
    }

    impl Drop for FakeRelay {
        fn drop(&mut self) {
            unsafe {
                limen_mach_relay_client_disconnect(self.client);
                limen_mach_relay_server_destroy(self.server);
            }
        }
    }

    fn receive_fake_request(server: usize) -> (Vec<u8>, u32) {
        let mut bytes = vec![0; 1024];
        let mut length = 0;
        let mut reply = 0;
        assert_eq!(
            unsafe {
                limen_mach_relay_receive(
                    server as *mut c_void,
                    bytes.as_mut_ptr(),
                    bytes.len(),
                    &raw mut length,
                    &raw mut reply,
                )
            },
            0
        );
        bytes.truncate(length);
        (bytes, reply)
    }

    #[test]
    fn native_relay_accepts_reply_later_than_original_five_second_timeout() {
        let relay = FakeRelay::new(5000, 60000);
        let server = relay.server as usize;
        let worker = thread::spawn(move || {
            let (request, reply) = receive_fake_request(server);
            assert_eq!(request, b"late");
            thread::sleep(std::time::Duration::from_millis(5200));
            assert_eq!(
                unsafe { limen_mach_relay_reply(reply, b"late".as_ptr(), 4, std::ptr::null_mut()) },
                0
            );
        });
        let (status, response, surface) = relay.call(b"late");
        assert_eq!(status, 0);
        assert_eq!(response, b"late");
        assert!(surface.is_null());
        worker.join().unwrap();
    }

    #[test]
    fn native_relay_stall_recovers_surface_and_next_rpc_without_replay() {
        let relay = FakeRelay::new(20, 2000);
        let server = relay.server as usize;
        let (ready, initialized) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let surface = PresentationSurface::new_bgra(16, 16).unwrap();
            ready.send(()).unwrap();
            for index in 0..3 {
                let (request, reply) = receive_fake_request(server);
                assert_eq!(request, [index]);
                if index != 1 {
                    thread::sleep(std::time::Duration::from_millis(100));
                }
                assert_eq!(
                    unsafe {
                        limen_mach_relay_reply(
                            reply,
                            request.as_ptr(),
                            request.len(),
                            surface.as_ptr(),
                        )
                    },
                    0
                );
            }
        });
        initialized.recv().unwrap();
        for index in 0..3 {
            let (status, response, surface) = relay.call(&[index]);
            assert_eq!(status, 0);
            assert_eq!(response, [index]);
            assert!(!surface.is_null());
            unsafe { limen_xpc_release_surface(surface) };
        }
        worker.join().unwrap();
    }

    #[test]
    fn native_relay_unresponsive_peer_has_bounded_deadline() {
        let relay = FakeRelay::new(20, 120);
        let server = relay.server as usize;
        let (release, hold) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            let (_, reply) = receive_fake_request(server);
            hold.recv().unwrap();
            unsafe { limen_mach_relay_test_drop_reply(reply) };
        });
        let start = std::time::Instant::now();
        let (status, response, surface) = relay.call(b"no reply");
        let elapsed = start.elapsed();
        release.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(status, 6);
        // The C relay compares floored monotonic milliseconds. Its 120 ms
        // deadline can precede this nanosecond clock by less than one ms.
        assert!(elapsed >= std::time::Duration::from_millis(119));
        assert!(elapsed < std::time::Duration::from_secs(2));
        assert!(response.is_empty());
        assert!(surface.is_null());
    }

    #[test]
    fn native_relay_dead_peer_during_receive_stops_promptly() {
        let mut relay = FakeRelay::new(20, 5000);
        let server = relay.server as usize;
        let worker = thread::spawn(move || {
            let (_, reply) = receive_fake_request(server);
            unsafe { limen_mach_relay_server_destroy(server as *mut c_void) };
            // Keep the send-once right alive: detection must use server death,
            // not just an abandoned reply notification.
            reply
        });
        let start = std::time::Instant::now();
        let (status, _, surface) = relay.call(b"port dies");
        let elapsed = start.elapsed();
        relay.server = std::ptr::null_mut();
        let reply = worker.join().unwrap();
        unsafe { limen_mach_relay_test_drop_reply(reply) };
        assert_eq!(status, 4);
        assert!(surface.is_null());
        assert!(elapsed < std::time::Duration::from_secs(2));
        assert_eq!(relay.call(b"dead destination").0, 4);
    }

    #[test]
    fn native_relay_abandoned_reply_is_peer_loss() {
        let relay = FakeRelay::new(20, 5000);
        let server = relay.server as usize;
        let worker = thread::spawn(move || {
            let (_, reply) = receive_fake_request(server);
            unsafe { limen_mach_relay_test_drop_reply(reply) };
        });
        assert_eq!(relay.call(b"abandoned").0, 4);
        worker.join().unwrap();
    }

    #[test]
    fn native_relay_full_send_queue_recovers_without_duplicate_requests() {
        let relay = FakeRelay::new(20, 2000);
        let count = unsafe { limen_mach_relay_test_fill_queue(relay.server) };
        assert!(count > 0);
        let server = relay.server as usize;
        let worker = thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(100));
            for _ in 0..count {
                let mut bytes = [0; 1024];
                let mut length = 0;
                let mut reply = 0;
                assert_eq!(
                    unsafe {
                        limen_mach_relay_receive(
                            server as *mut c_void,
                            bytes.as_mut_ptr(),
                            bytes.len(),
                            &raw mut length,
                            &raw mut reply,
                        )
                    },
                    4
                );
            }
            for expected in [b"queued".as_slice(), b"next".as_slice()] {
                let (request, reply) = receive_fake_request(server);
                assert_eq!(request, expected);
                assert_eq!(
                    unsafe {
                        limen_mach_relay_reply(
                            reply,
                            request.as_ptr(),
                            request.len(),
                            std::ptr::null_mut(),
                        )
                    },
                    0
                );
            }
        });
        for request in [b"queued".as_slice(), b"next".as_slice()] {
            let (status, response, surface) = relay.call(request);
            assert_eq!(status, 0);
            assert_eq!(response, request);
            assert!(surface.is_null());
        }
        worker.join().unwrap();
    }

    #[test]
    fn native_relay_full_send_queue_has_bounded_deadline() {
        let relay = FakeRelay::new(20, 120);
        assert!(unsafe { limen_mach_relay_test_fill_queue(relay.server) } > 0);
        assert_eq!(relay.call(b"queue stays full").0, 6);
    }

    #[test]
    fn native_relay_reuses_buffers_for_plain_and_surface_replies() {
        // SAFETY: this test owns both ends; no broker, VM or AppKit window.
        let server = unsafe { limen_mach_relay_server_create() };
        assert!(!server.is_null());
        let client = unsafe { limen_mach_relay_test_connect(server) };
        assert!(!client.is_null());
        let server_address = server as usize;
        let worker = thread::spawn(move || {
            let mut bytes = vec![0; RELAY_MAX_PAYLOAD_BYTES];
            let surface = PresentationSurface::new_bgra(16, 16).unwrap();
            for index in 0..4 {
                let mut length = 0;
                let mut reply = 0;
                assert_eq!(
                    unsafe {
                        limen_mach_relay_receive(
                            server_address as *mut c_void,
                            bytes.as_mut_ptr(),
                            bytes.len(),
                            &raw mut length,
                            &raw mut reply,
                        )
                    },
                    0
                );
                let raw_surface = if index == 1 {
                    surface.as_ptr()
                } else {
                    std::ptr::null_mut()
                };
                assert_eq!(
                    unsafe { limen_mach_relay_reply(reply, bytes.as_ptr(), length, raw_surface) },
                    0
                );
            }
        });
        let mut response = vec![0; RELAY_MAX_PAYLOAD_BYTES];
        for (index, length) in [1, 8191, RELAY_MAX_PAYLOAD_BYTES - 1, 17]
            .into_iter()
            .enumerate()
        {
            let request = vec![u8::try_from(index + 1).unwrap(); length];
            let mut received = 0;
            let mut surface = std::ptr::null_mut();
            assert_eq!(
                unsafe {
                    limen_mach_relay_call(
                        client,
                        request.as_ptr(),
                        request.len(),
                        response.as_mut_ptr(),
                        response.len(),
                        &raw mut received,
                        &raw mut surface,
                    )
                },
                0
            );
            assert_eq!(received, length);
            assert_eq!(&response[..received], request);
            assert_eq!(surface.is_null(), index != 1);
            if !surface.is_null() {
                unsafe { limen_xpc_release_surface(surface) };
            }
        }
        worker.join().unwrap();
        unsafe {
            limen_mach_relay_client_disconnect(client);
            limen_mach_relay_server_destroy(server);
        }
    }
}
use limen_presentation_protocol::{Message, MessageBody, validate_message};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "macos")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::{
    cell::RefCell,
    ffi::{CString, c_char, c_void},
    process::Command,
    ptr::NonNull,
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
};

pub const VMM_SERVICE_NAME: &str = "dev.limen.vm.vmm-service";
const VMM_SERVICE_NAME_C: &[u8] = b"dev.limen.vm.vmm-service\0";
const MAX_CONFIGURATION_BYTES: usize = 512;
const MAX_CURSOR_BYTES: usize = 64 * 64 * 4;
const RELAY_SLOT_ENV: &str = "LIMEN_PRESENTATION_RELAY_SLOT";
#[cfg(target_os = "macos")]
const EVENT_WAKE_SLOT_ENV: &str = "LIMEN_PRESENTATION_EVENT_WAKE_SLOT";
const RELAY_MAX_PAYLOAD_BYTES: usize = 256 * 1024;
const RELAY_STATUS_STOPPED: i32 = 4;

#[cfg(all(test, target_os = "macos"))]
mod broker_queue_tests {
    use super::RawVmmEvent;

    unsafe extern "C" {
        fn limen_xpc_test_event_wake() -> i32;
        fn limen_xpc_test_event_queue(
            events: *const RawVmmEvent,
            count: usize,
            accepted: *mut i32,
            drained: *mut RawVmmEvent,
            capacity: usize,
            drained_count: *mut usize,
        ) -> i32;
    }

    #[test]
    fn wake_readiness_tracks_the_entire_queue_and_closes_cleanly() {
        assert_eq!(unsafe { limen_xpc_test_event_wake() }, 0);
    }

    const KEY: u32 = 1;
    const BUTTON: u32 = 3;
    const FOCUS: u32 = 5;
    const CLOSE: u32 = 7;

    fn event(kind: u32, a: i32, b: i32) -> RawVmmEvent {
        RawVmmEvent { kind, a, b, c: 0 }
    }

    /// Run events through the production broker queue on local state.
    fn run(events: &[RawVmmEvent]) -> (Vec<bool>, Vec<(u32, i32, i32)>) {
        let mut accepted = vec![0_i32; events.len()];
        let mut drained: Vec<RawVmmEvent> = (0..1024).map(|_| RawVmmEvent::default()).collect();
        let mut count = 0_usize;
        // SAFETY: Every pointer names a live buffer of the stated length.
        let status = unsafe {
            limen_xpc_test_event_queue(
                events.as_ptr(),
                events.len(),
                accepted.as_mut_ptr(),
                drained.as_mut_ptr(),
                drained.len(),
                &raw mut count,
            )
        };
        assert_eq!(status, 0);
        drained.truncate(count);
        (
            accepted.into_iter().map(|value| value != 0).collect(),
            drained.iter().map(|e| (e.kind, e.a, e.b)).collect(),
        )
    }

    #[test]
    fn releases_focus_and_close_survive_a_full_queue() {
        // Hold A and the left button, then flood presses of other keys
        // while the VMM is not polling.
        let mut events = vec![event(KEY, 30, 1), event(BUTTON, 0, 1)];
        events.extend((0..1_000).map(|index| event(KEY, 2 + index % 20, 2)));
        let flood_end = events.len();
        events.extend([
            event(KEY, 30, 0),
            event(BUTTON, 0, 0),
            event(FOCUS, 0, 0),
            event(CLOSE, 0, 0),
        ]);
        let (accepted, drained) = run(&events);
        assert!(
            accepted[..flood_end].iter().any(|ok| !ok),
            "flood was bounded"
        );
        assert!(accepted[flood_end..].iter().all(|ok| *ok));
        assert_eq!(drained.first(), Some(&(CLOSE, 0, 0)));
        assert_eq!(
            drained[drained.len() - 3..],
            [(KEY, 30, 0), (BUTTON, 0, 0), (FOCUS, 0, 0)]
        );
    }

    #[test]
    fn a_release_whose_press_was_rejected_is_not_queued() {
        let mut events: Vec<_> = (0..1_000).map(|_| event(KEY, 40, 2)).collect();
        events.push(event(KEY, 31, 1));
        events.push(event(KEY, 31, 0));
        let (accepted, drained) = run(&events);
        // The press bounced off the full queue, so its release is redundant:
        // accepted (Home stays consistent) but never queued.
        assert_eq!(accepted[accepted.len() - 2..], [false, true]);
        assert!(!drained.iter().any(|e| e.1 == 31));
    }

    #[test]
    fn adjacent_focus_changes_keep_only_the_latest_state() {
        let (_, drained) = run(&[event(FOCUS, 1, 1), event(FOCUS, 0, 0), event(FOCUS, 1, 0)]);
        assert_eq!(drained, [(FOCUS, 1, 0)]);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod clear_tests {
    unsafe extern "C" {
        fn limen_xpc_test_clear_retirement(
            pending: i32,
            delivered: i32,
            consumed: *mut u64,
            released: *mut u32,
        ) -> i32;
    }

    fn retire(pending: bool, delivered: bool) -> (i32, u64, u32) {
        let mut consumed = 0;
        let mut released = 0;
        // SAFETY: The native helper uses only local metadata; outputs are valid.
        let pending = unsafe {
            limen_xpc_test_clear_retirement(
                i32::from(pending),
                i32::from(delivered),
                &raw mut consumed,
                &raw mut released,
            )
        };
        (pending, consumed, released)
    }

    #[test]
    fn clear_retires_unpublished_generation_and_releases_it_once() {
        assert_eq!(retire(true, false), (0, 7, 1));
    }

    #[test]
    fn clear_preserves_a_delivered_slot_until_its_gpu_read_completes() {
        assert_eq!(retire(true, true), (1, 3, 0));
    }

    #[test]
    fn clear_does_not_release_or_advance_an_idle_slot() {
        assert_eq!(retire(false, false), (0, 3, 0));
    }
}

#[cfg(target_os = "macos")]
struct RelayScratch {
    request: Vec<u8>,
    response: Vec<u8>,
}

#[cfg(all(test, target_os = "macos"))]
mod clipboard_event_tests {
    use super::limen_xpc_presentation_send_event;
    use std::{ffi::CString, ptr};

    #[test]
    fn native_send_gate_checks_live_refresh_rates_and_unused_fields() {
        let session = CString::new("test-session").unwrap();
        for hz in [0, 30, 60, 120, 144] {
            let status = unsafe {
                limen_xpc_presentation_send_event(ptr::null_mut(), session.as_ptr(), 12, hz, 0, 0)
            };
            assert_eq!(status, if matches!(hz, 30 | 60 | 120) { 2 } else { 4 });
        }
        let status = unsafe {
            limen_xpc_presentation_send_event(ptr::null_mut(), session.as_ptr(), 12, 60, 1, 0)
        };
        assert_eq!(status, 4);
    }

    #[test]
    fn native_send_gate_accepts_live_clipboard_modes() {
        let session = CString::new("test-session").unwrap();
        for mode in 0..=3 {
            // A null client returns NO_REPLY after argument validation. This
            // checks the native gate without contacting a running VM.
            let status = unsafe {
                limen_xpc_presentation_send_event(ptr::null_mut(), session.as_ptr(), 11, mode, 0, 0)
            };
            assert_eq!(status, 2);
        }
        let invalid_mode = unsafe {
            limen_xpc_presentation_send_event(ptr::null_mut(), session.as_ptr(), 11, 4, 0, 0)
        };
        assert_eq!(invalid_mode, 4);
        let invalid_kind = unsafe {
            limen_xpc_presentation_send_event(ptr::null_mut(), session.as_ptr(), 12, 0, 0, 0)
        };
        assert_eq!(invalid_kind, 4);
    }
}

#[cfg(target_os = "macos")]
thread_local! {
    /// Relay RPCs are hot-path presentation/input calls. Reuse one bounded
    /// request/response pair per calling thread instead of allocating and
    /// zero-filling 256 KiB for every frame/event. A thread-local scratch keeps
    /// the existing concurrent-send contract: Metal completion callbacks and
    /// the VMM coordinator never contend on a new process-wide mutex.
    static RELAY_SCRATCH: RefCell<RelayScratch> = RefCell::new(RelayScratch {
        request: Vec::with_capacity(4 * 1024),
        response: vec![0_u8; RELAY_MAX_PAYLOAD_BYTES],
    });
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct RawFrame {
    slot: u32,
    generation: u64,
    width: u32,
    height: u32,
    source_x: u32,
    source_y: u32,
    source_width: u32,
    source_height: u32,
}

#[repr(C)]
#[derive(Default)]
struct RawVmmEvent {
    kind: u32,
    a: i32,
    b: i32,
    c: i32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct RawCursor {
    kind: u32,
    width: u32,
    height: u32,
    hot_x: u32,
    hot_y: u32,
    x: u32,
    y: u32,
    pixel_bytes: u32,
}

/// One app-created or XPC-imported `IOSurface` capability.
///
/// The pointer is retained in this process. The only cross-process transfer is
/// through `IOSurface`'s XPC object representation in the native bridge.
pub struct PresentationSurface {
    raw: NonNull<c_void>,
    width: u32,
    height: u32,
}

impl PresentationSurface {
    /// Allocate an app-owned BGRA `IOSurface`.
    ///
    /// # Errors
    /// Returns an error for invalid dimensions, allocation failure or an unsupported platform.
    pub fn new_bgra(width: u32, height: u32) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            let raw = NonNull::new(unsafe { limen_xpc_create_bgra_surface(width, height) })
                .ok_or_else(|| {
                    format!("could not allocate {width}x{height} presentation IOSurface")
                })?;
            Ok(Self { raw, width, height })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (width, height);
            Err("Limen presentation surfaces require macOS".to_owned())
        }
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Borrow the retained `IOSurface` as an opaque native pointer.
    #[must_use]
    pub const fn as_ptr(&self) -> *mut c_void {
        self.raw.as_ptr()
    }

    #[cfg(target_os = "macos")]
    unsafe fn from_retained_raw(raw: *mut c_void, width: u32, height: u32) -> Result<Self, String> {
        let raw = NonNull::new(raw).ok_or_else(|| "XPC returned a null IOSurface".to_owned())?;
        Ok(Self { raw, width, height })
    }
}

impl Drop for PresentationSurface {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        unsafe {
            limen_xpc_release_surface(self.raw.as_ptr());
        }
    }
}

enum NativeClientKind {
    Xpc(NonNull<c_void>),
    Relay(NonNull<c_void>),
}

struct NativeClient {
    kind: NativeClientKind,
}

// Both libxpc connections and Mach send rights support concurrent sends. Metal
// completion callbacks may therefore publish a frame while the coordinator
// polls input on its normal thread.
unsafe impl Send for NativeClient {}
unsafe impl Sync for NativeClient {}

impl Drop for NativeClient {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        unsafe {
            match &self.kind {
                NativeClientKind::Xpc(raw) => limen_xpc_presentation_disconnect(raw.as_ptr()),
                NativeClientKind::Relay(raw) => {
                    limen_mach_relay_client_disconnect(raw.as_ptr());
                }
            }
        }
    }
}

/// Persistent connection to the app-private presentation broker.
#[derive(Clone)]
pub struct PresentationClient {
    native: Arc<NativeClient>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyFrame {
    pub configuration_id: String,
    pub slot: u8,
    pub generation: u64,
    pub frame: FrameDescription,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmmEvent {
    Input(InputEvent),
    FocusChanged {
        focused: bool,
        pointer_captured: bool,
    },
    VisibilityChanged {
        visible: bool,
    },
    Resize {
        width: u32,
        height: u32,
    },
    RefreshRate {
        hz: u16,
    },
    ClipboardMode {
        mode: u8,
    },
    /// Home finished reading one shared presentation slot. This is broker
    /// ownership state, not guest input, and lets the VMM reuse its local slot
    /// without synchronously querying every slot on every frame.
    SlotReleased {
        slot: u8,
    },
    CloseRequested,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorEvent {
    Update {
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        x: u32,
        y: u32,
        pixels: Vec<u8>,
    },
    Move {
        x: u32,
        y: u32,
        hot_x: u32,
        hot_y: u32,
    },
    Clear,
}

fn decode_ready_frame(
    session_id: &str,
    raw: RawFrame,
    configuration: &[u8],
) -> Result<ReadyFrame, String> {
    let configuration_id = c_buffer_string(configuration)?;
    let slot = u8::try_from(raw.slot).map_err(|_| "broker returned invalid slot")?;
    let frame = FrameDescription {
        width: raw.width,
        height: raw.height,
        source_x: raw.source_x,
        source_y: raw.source_y,
        source_width: raw.source_width,
        source_height: raw.source_height,
        pixel_format: PixelFormat::Bgra8Unorm,
    };
    validate_message(&Message {
        sequence: raw.generation,
        body: MessageBody::FrameReady {
            session_id: session_id.to_owned(),
            configuration_id: configuration_id.clone(),
            slot,
            generation: raw.generation,
            frame: frame.clone(),
        },
    })
    .map_err(|error| error.to_string())?;
    Ok(ReadyFrame {
        configuration_id,
        slot,
        generation: raw.generation,
        frame,
    })
}

fn decode_cursor_event(raw: RawCursor, mut pixels: Vec<u8>) -> Result<CursorEvent, String> {
    match raw.kind {
        1 => {
            let length = usize::try_from(raw.pixel_bytes)
                .map_err(|_| "broker returned invalid cursor byte count")?;
            if length > pixels.len() {
                return Err("broker cursor exceeds bounded buffer".to_owned());
            }
            pixels.truncate(length);
            Ok(CursorEvent::Update {
                width: raw.width,
                height: raw.height,
                hot_x: raw.hot_x,
                hot_y: raw.hot_y,
                x: raw.x,
                y: raw.y,
                pixels,
            })
        }
        2 => Ok(CursorEvent::Move {
            x: raw.x,
            y: raw.y,
            hot_x: raw.hot_x,
            hot_y: raw.hot_y,
        }),
        3 => Ok(CursorEvent::Clear),
        _ => Err("presentation broker returned an unknown cursor event".to_owned()),
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "kebab-case")]
enum RelayRequest {
    PeerPid,
    AcquireSurface {
        session_id: String,
        slot: u8,
    },
    SlotAvailable {
        session_id: String,
        slot: u8,
    },
    FrameReady {
        session_id: String,
        configuration_id: String,
        slot: u8,
        generation: u64,
        frame: FrameDescription,
    },
    PollVmmEvent {
        session_id: String,
    },
    CursorUpdate {
        session_id: String,
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        x: u32,
        y: u32,
        pixels: Vec<u8>,
    },
    CursorMove {
        session_id: String,
        x: u32,
        y: u32,
        hot_x: u32,
        hot_y: u32,
    },
    CursorClear {
        session_id: String,
    },
    Clear {
        session_id: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", content = "value", rename_all = "kebab-case")]
enum RelayResponse {
    Ready,
    PeerPid(i64),
    Surface { width: u32, height: u32 },
    Available(bool),
    VmmEvent(Option<VmmEvent>),
    Error(String),
}

struct RelayInner {
    raw: NonNull<c_void>,
    worker: Mutex<Option<JoinHandle<()>>>,
    #[cfg(target_os = "macos")]
    event_wake: Option<OwnedFd>,
}

unsafe impl Send for RelayInner {}
unsafe impl Sync for RelayInner {}

impl Drop for RelayInner {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        unsafe {
            let _ = limen_mach_relay_server_wake(self.raw.as_ptr());
        }
        if let Ok(worker) = self.worker.get_mut()
            && let Some(worker) = worker.take()
        {
            let _ = worker.join();
        }
        #[cfg(target_os = "macos")]
        unsafe {
            limen_mach_relay_server_destroy(self.raw.as_ptr());
        }
    }
}

/// One private per-launch Mach rendezvous owned by Home.
///
/// The relay forwards VMM presentation calls through Home's already-open XPC
/// connection, so both processes address the same broker instance. `IOSurface`s
/// are returned to the child as Mach capabilities, never by global numeric ID.
#[derive(Clone)]
pub struct PresentationRelay {
    inner: Arc<RelayInner>,
}

/// Temporary registered-port inheritance installed only around one VMM spawn.
pub struct PresentationSpawnGuard {
    raw: Option<NonNull<c_void>>,
}

impl PresentationSpawnGuard {
    /// Restore the parent's registered-port table immediately after spawning.
    ///
    /// # Errors
    /// Reports a native failure to restore the parent's registered-port table.
    pub fn restore(mut self) -> Result<(), String> {
        self.restore_inner()
    }

    fn restore_inner(&mut self) -> Result<(), String> {
        let Some(raw) = self.raw.take() else {
            return Ok(());
        };
        #[cfg(target_os = "macos")]
        let status = unsafe { limen_mach_relay_restore_after_spawn(raw.as_ptr()) };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        relay_status_result(status, "restore presentation child inheritance")
    }
}

impl Drop for PresentationSpawnGuard {
    fn drop(&mut self) {
        if let Err(error) = self.restore_inner() {
            eprintln!("could not restore presentation child inheritance: {error}");
        }
    }
}

impl PresentationRelay {
    /// Start Home's private relay around an existing Home-side XPC connection.
    ///
    /// # Errors
    /// Reports an unsupported client, native port allocation or worker startup failure.
    pub fn new(client: PresentationClient, session_id: &str) -> Result<Self, String> {
        if !client.is_xpc() {
            return Err("a presentation relay must be backed by Home's XPC connection".to_owned());
        }
        #[cfg(target_os = "macos")]
        {
            let event_wake = if std::env::var_os("LIMEN_DIAG_EVENT_WAKE").is_some_and(|v| v == "0")
            {
                None
            } else {
                let session = c_string(session_id, "session id")?;
                let mut fd = -1;
                let status = unsafe {
                    limen_xpc_presentation_open_event_wake(
                        client.raw(),
                        session.as_ptr(),
                        &raw mut fd,
                    )
                };
                match status_result(status, "open presentation event notification") {
                    Ok(()) => {
                        // The broker client returns a new CLOEXEC read descriptor.
                        Some(unsafe { OwnedFd::from_raw_fd(fd) })
                    }
                    Err(error) => {
                        eprintln!("LIMEN_EVENT_WAKE {error}; child will poll the broker");
                        None
                    }
                }
            };
            let raw =
                NonNull::new(unsafe { limen_mach_relay_server_create() }).ok_or_else(|| {
                    "could not create Home's private Mach presentation relay".to_owned()
                })?;
            let worker_raw = raw.as_ptr() as usize;
            let worker = match thread::Builder::new()
                .name("limen-presentation-relay".to_owned())
                .spawn(move || relay_worker(worker_raw, client))
            {
                Ok(worker) => worker,
                Err(error) => {
                    unsafe { limen_mach_relay_server_destroy(raw.as_ptr()) };
                    return Err(format!(
                        "could not start presentation relay thread: {error}"
                    ));
                }
            };
            Ok(Self {
                inner: Arc::new(RelayInner {
                    raw,
                    worker: Mutex::new(Some(worker)),
                    event_wake,
                }),
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (client, session_id);
            Err("Limen's presentation relay requires macOS".to_owned())
        }
    }

    /// Install the relay and optional read-only event notification in unused
    /// registered-port slots for the duration of one child spawn.
    ///
    /// # Errors
    /// Reports an unavailable port slot or a native inheritance setup failure.
    pub fn prepare_child(&self, command: &mut Command) -> Result<PresentationSpawnGuard, String> {
        #[cfg(target_os = "macos")]
        {
            let mut slot = 0_u32;
            let mut event_slot = u32::MAX;
            let event_reader = self
                .inner
                .event_wake
                .as_ref()
                .map_or(-1, AsRawFd::as_raw_fd);
            let mut inheritance = std::ptr::null_mut();
            let status = unsafe {
                limen_mach_relay_install_for_spawn(
                    self.inner.raw.as_ptr(),
                    event_reader,
                    &raw mut slot,
                    &raw mut event_slot,
                    &raw mut inheritance,
                )
            };
            relay_status_result(status, "install presentation child inheritance")?;
            let raw = NonNull::new(inheritance).ok_or_else(|| {
                "presentation inheritance returned a null restore token".to_owned()
            })?;
            command.env(RELAY_SLOT_ENV, slot.to_string());
            if event_slot == u32::MAX {
                command.env_remove(EVENT_WAKE_SLOT_ENV);
                if event_reader >= 0 {
                    eprintln!(
                        "LIMEN_EVENT_WAKE could not pass notification pipe; child will poll the broker"
                    );
                }
            } else {
                command.env(EVENT_WAKE_SLOT_ENV, event_slot.to_string());
            }
            Ok(PresentationSpawnGuard { raw: Some(raw) })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = command;
            Err("Limen's presentation relay requires macOS".to_owned())
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(clippy::needless_pass_by_value)] // The worker owns its connection for its complete lifetime.
fn relay_worker(raw: usize, client: PresentationClient) {
    let raw = raw as *mut c_void;
    let mut request = vec![0_u8; RELAY_MAX_PAYLOAD_BYTES];
    loop {
        let mut length = 0_usize;
        let mut reply_port = 0_u32;
        let status = unsafe {
            limen_mach_relay_receive(
                raw,
                request.as_mut_ptr(),
                request.len(),
                &raw mut length,
                &raw mut reply_port,
            )
        };
        if status == RELAY_STATUS_STOPPED {
            break;
        }
        if status != 0 {
            eprintln!("presentation relay receive failed with status {status}");
            break;
        }
        let decoded = serde_json::from_slice::<RelayRequest>(&request[..length]);
        let (response, surface) = match decoded {
            Ok(request) => dispatch_relay_request(&client, request),
            Err(error) => (
                RelayResponse::Error(format!("invalid relay request: {error}")),
                None,
            ),
        };
        let bytes = match serde_json::to_vec(&response) {
            Ok(bytes) if bytes.len() <= RELAY_MAX_PAYLOAD_BYTES => bytes,
            Ok(_) => serde_json::to_vec(&RelayResponse::Error(
                "presentation relay response exceeded its bounded payload".to_owned(),
            ))
            .unwrap_or_default(),
            Err(error) => serde_json::to_vec(&RelayResponse::Error(format!(
                "could not encode relay response: {error}"
            )))
            .unwrap_or_default(),
        };
        let surface_ptr = surface
            .as_ref()
            .map_or(std::ptr::null_mut(), PresentationSurface::as_ptr);
        let reply_status =
            unsafe { limen_mach_relay_reply(reply_port, bytes.as_ptr(), bytes.len(), surface_ptr) };
        if reply_status != 0 {
            eprintln!("presentation relay reply failed with status {reply_status}");
        }
    }
}

#[cfg(target_os = "macos")]
fn dispatch_relay_request(
    client: &PresentationClient,
    request: RelayRequest,
) -> (RelayResponse, Option<PresentationSurface>) {
    let result: Result<(RelayResponse, Option<PresentationSurface>), String> = match request {
        RelayRequest::PeerPid => Ok((RelayResponse::PeerPid(client.peer_pid()), None)),
        RelayRequest::AcquireSurface { session_id, slot } => {
            client.acquire_surface(&session_id, slot).map(|surface| {
                (
                    RelayResponse::Surface {
                        width: surface.width(),
                        height: surface.height(),
                    },
                    Some(surface),
                )
            })
        }
        RelayRequest::SlotAvailable { session_id, slot } => client
            .slot_available(&session_id, slot)
            .map(|available| (RelayResponse::Available(available), None)),
        RelayRequest::FrameReady {
            session_id,
            configuration_id,
            slot,
            generation,
            frame,
        } => client
            .frame_ready(&session_id, &configuration_id, slot, generation, &frame)
            .map(|()| (RelayResponse::Ready, None)),
        RelayRequest::PollVmmEvent { session_id } => client
            .poll_vmm_event(&session_id)
            .map(|event| (RelayResponse::VmmEvent(event), None)),
        RelayRequest::CursorUpdate {
            session_id,
            width,
            height,
            hot_x,
            hot_y,
            x,
            y,
            pixels,
        } => client
            .cursor_update(&session_id, width, height, hot_x, hot_y, x, y, &pixels)
            .map(|()| (RelayResponse::Ready, None)),
        RelayRequest::CursorMove {
            session_id,
            x,
            y,
            hot_x,
            hot_y,
        } => client
            .cursor_move(&session_id, x, y, hot_x, hot_y)
            .map(|()| (RelayResponse::Ready, None)),
        RelayRequest::CursorClear { session_id } => client
            .cursor_clear(&session_id)
            .map(|()| (RelayResponse::Ready, None)),
        RelayRequest::Clear { session_id } => client
            .clear_presentation(&session_id)
            .map(|()| (RelayResponse::Ready, None)),
    };
    result.unwrap_or_else(|error| (RelayResponse::Error(error), None))
}

impl PresentationClient {
    /// Connect to Home's inherited per-launch relay when present; otherwise
    /// connect to this process's app-private XPC service (the Home-side path).
    ///
    /// # Errors
    /// Reports invalid inherited metadata, unavailable service or native connection failure.
    pub fn connect() -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            if let Some(slot) = std::env::var_os(RELAY_SLOT_ENV) {
                let slot = slot
                    .to_str()
                    .ok_or_else(|| "presentation relay slot is not UTF-8".to_owned())?
                    .parse::<u32>()
                    .map_err(|error| format!("invalid presentation relay slot: {error}"))?;
                let raw = NonNull::new(unsafe { limen_mach_relay_client_connect(slot) })
                    .ok_or_else(|| {
                        format!("could not acquire inherited presentation relay slot {slot}")
                    })?;
                return Ok(Self {
                    native: Arc::new(NativeClient {
                        kind: NativeClientKind::Relay(raw),
                    }),
                });
            }
            let raw = NonNull::new(unsafe {
                limen_xpc_presentation_connect(VMM_SERVICE_NAME_C.as_ptr().cast())
            })
            .ok_or_else(|| "could not connect to Limen's presentation service".to_owned())?;
            Ok(Self {
                native: Arc::new(NativeClient {
                    kind: NativeClientKind::Xpc(raw),
                }),
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("Limen's presentation service requires macOS".to_owned())
        }
    }

    fn is_xpc(&self) -> bool {
        matches!(&self.native.kind, NativeClientKind::Xpc(_))
    }

    fn raw(&self) -> *mut c_void {
        match &self.native.kind {
            NativeClientKind::Xpc(raw) => raw.as_ptr(),
            NativeClientKind::Relay(_) => std::ptr::null_mut(),
        }
    }

    fn relay_raw(&self) -> Option<*mut c_void> {
        match &self.native.kind {
            NativeClientKind::Xpc(_) => None,
            NativeClientKind::Relay(raw) => Some(raw.as_ptr()),
        }
    }

    #[cfg(target_os = "macos")]
    fn relay_request(
        &self,
        request: &RelayRequest,
    ) -> Result<(RelayResponse, *mut c_void), String> {
        let raw = self.relay_raw().ok_or_else(|| {
            "presentation client is not connected through Home's relay".to_owned()
        })?;
        RELAY_SCRATCH.with(|scratch| {
            let mut scratch = scratch.borrow_mut();
            scratch.request.clear();
            serde_json::to_writer(&mut scratch.request, request)
                .map_err(|error| format!("could not encode presentation relay request: {error}"))?;
            if scratch.request.len() > RELAY_MAX_PAYLOAD_BYTES {
                return Err("presentation relay request exceeded its bounded payload".to_owned());
            }
            let mut response_length = 0_usize;
            let mut surface = std::ptr::null_mut();
            let status = unsafe {
                limen_mach_relay_call(
                    raw,
                    scratch.request.as_ptr(),
                    scratch.request.len(),
                    scratch.response.as_mut_ptr(),
                    scratch.response.len(),
                    &raw mut response_length,
                    &raw mut surface,
                )
            };
            relay_status_result(status, "presentation relay RPC")?;
            if response_length > scratch.response.len() {
                if !surface.is_null() {
                    unsafe { limen_xpc_release_surface(surface) };
                }
                return Err("presentation relay returned an oversized response".to_owned());
            }
            let decoded =
                serde_json::from_slice::<RelayResponse>(&scratch.response[..response_length])
                    .map_err(|error| {
                        if !surface.is_null() {
                            unsafe { limen_xpc_release_surface(surface) };
                        }
                        format!("could not decode presentation relay response: {error}")
                    })?;
            if let RelayResponse::Error(error) = decoded {
                if !surface.is_null() {
                    unsafe { limen_xpc_release_surface(surface) };
                }
                return Err(error);
            }
            Ok((decoded, surface))
        })
    }

    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn peer_pid(&self) -> i64 {
        if self.is_xpc() {
            return unsafe { limen_xpc_presentation_peer_pid(self.raw()) };
        }
        match self.relay_request(&RelayRequest::PeerPid) {
            Ok((RelayResponse::PeerPid(pid), surface)) => {
                debug_assert!(surface.is_null());
                pid
            }
            _ => -1,
        }
    }

    /// Register the app-owned bounded surface pool with the broker.
    ///
    /// # Errors
    /// Reports invalid session/pool data or a native broker rejection.
    pub fn register_session(
        &self,
        session_id: &str,
        surfaces: &[PresentationSurface],
    ) -> Result<(), String> {
        let slot_count = u8::try_from(surfaces.len()).map_err(|_| "too many presentation slots")?;
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::Hello {
                session_id: session_id.to_owned(),
                surface_slots: slot_count,
            },
        })
        .map_err(|error| error.to_string())?;
        let first = surfaces
            .first()
            .ok_or_else(|| "presentation session has no IOSurface slots".to_owned())?;
        if surfaces
            .iter()
            .any(|surface| surface.width != first.width || surface.height != first.height)
        {
            return Err("presentation IOSurface slots must have identical dimensions".to_owned());
        }
        let session = c_string(session_id, "session id")?;
        let pointers: Vec<*mut c_void> = surfaces.iter().map(PresentationSurface::as_ptr).collect();
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_register(
                self.raw(),
                session.as_ptr(),
                first.width,
                first.height,
                pointers.as_ptr(),
                pointers.len(),
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = {
            let _ = (session, pointers, first);
            -1
        };
        status_result(status, "register presentation session")
    }

    /// Import one surface capability belonging to this session.
    ///
    /// # Errors
    /// Reports an unknown session/slot, failed import or transport error.
    pub fn acquire_surface(
        &self,
        session_id: &str,
        slot: u8,
    ) -> Result<PresentationSurface, String> {
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, raw) = self.relay_request(&RelayRequest::AcquireSurface {
                session_id: session_id.to_owned(),
                slot,
            })?;
            return match response {
                RelayResponse::Surface { width, height } if !raw.is_null() => unsafe {
                    PresentationSurface::from_retained_raw(raw, width, height)
                },
                other => {
                    if !raw.is_null() {
                        unsafe { limen_xpc_release_surface(raw) };
                    }
                    Err(format!(
                        "presentation relay returned {other:?} without a usable IOSurface"
                    ))
                }
            };
        }
        let session = c_string(session_id, "session id")?;
        let mut raw: *mut c_void = std::ptr::null_mut();
        let mut width = 0_u32;
        let mut height = 0_u32;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_acquire_surface(
                self.raw(),
                session.as_ptr(),
                u32::from(slot),
                &raw mut raw,
                &raw mut width,
                &raw mut height,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "acquire presentation IOSurface")?;
        #[cfg(target_os = "macos")]
        unsafe {
            PresentationSurface::from_retained_raw(raw, width, height)
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err("Limen presentation surfaces require macOS".to_owned())
        }
    }

    /// Check whether the consumer has released a shared slot.
    ///
    /// # Errors
    /// Reports invalid identifiers or a broker/transport error.
    pub fn slot_available(&self, session_id: &str, slot: u8) -> Result<bool, String> {
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, surface) = self.relay_request(&RelayRequest::SlotAvailable {
                session_id: session_id.to_owned(),
                slot,
            })?;
            debug_assert!(surface.is_null());
            return match response {
                RelayResponse::Available(available) => Ok(available),
                other => Err(format!("unexpected presentation relay response: {other:?}")),
            };
        }
        let session = c_string(session_id, "session id")?;
        let mut available = 0_i32;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_slot_available(
                self.raw(),
                session.as_ptr(),
                u32::from(slot),
                &raw mut available,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "query presentation slot")?;
        Ok(available != 0)
    }

    /// Publish a completed frame without transferring pixel data.
    ///
    /// # Errors
    /// Reports invalid frame metadata, stale ownership or a transport error.
    pub fn frame_ready(
        &self,
        session_id: &str,
        configuration_id: &str,
        slot: u8,
        generation: u64,
        frame: &FrameDescription,
    ) -> Result<(), String> {
        validate_message(&Message {
            sequence: generation,
            body: MessageBody::FrameReady {
                session_id: session_id.to_owned(),
                configuration_id: configuration_id.to_owned(),
                slot,
                generation,
                frame: frame.clone(),
            },
        })
        .map_err(|error| error.to_string())?;
        if frame.pixel_format != PixelFormat::Bgra8Unorm {
            return Err("embedded presentation currently requires BGRA8".to_owned());
        }
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, surface) = self.relay_request(&RelayRequest::FrameReady {
                session_id: session_id.to_owned(),
                configuration_id: configuration_id.to_owned(),
                slot,
                generation,
                frame: frame.clone(),
            })?;
            debug_assert!(surface.is_null());
            return match response {
                RelayResponse::Ready => Ok(()),
                other => Err(format!("unexpected presentation relay response: {other:?}")),
            };
        }
        let session = c_string(session_id, "session id")?;
        let configuration = c_string(configuration_id, "configuration id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_frame_ready(
                self.raw(),
                session.as_ptr(),
                configuration.as_ptr(),
                u32::from(slot),
                generation,
                frame.width,
                frame.height,
                frame.source_x,
                frame.source_y,
                frame.source_width,
                frame.source_height,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "publish presentation frame")
    }

    /// Receive the next completed frame, or `None` when no frame is pending.
    ///
    /// # Errors
    /// Reports an invalid broker reply or a transport/session error.
    pub fn poll_frame(&self, session_id: &str) -> Result<Option<ReadyFrame>, String> {
        let session = c_string(session_id, "session id")?;
        let mut raw = RawFrame::default();
        let mut configuration = [0_u8; MAX_CONFIGURATION_BYTES + 1];
        let mut has_frame = 0_i32;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_poll_frame(
                self.raw(),
                session.as_ptr(),
                &raw mut raw,
                configuration.as_mut_ptr().cast(),
                configuration.len(),
                &raw mut has_frame,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "poll presentation frame")?;
        if has_frame == 0 {
            return Ok(None);
        }
        decode_ready_frame(session_id, raw, &configuration).map(Some)
    }

    /// Poll Home's frame and cursor state in one broker round trip.
    ///
    /// This is deliberately app-side only: the VMM uses the inherited relay,
    /// while Home owns the direct XPC client and is the sole consumer of both
    /// completed frame metadata and guest cursor state.
    ///
    /// # Errors
    /// Reports invalid broker data or a transport/session error.
    pub fn poll_home_updates(
        &self,
        session_id: &str,
    ) -> Result<(Option<ReadyFrame>, Option<CursorEvent>, bool), String> {
        if self.relay_raw().is_some() {
            return Err("Home update polling is unavailable on the VMM relay".to_owned());
        }
        let session = c_string(session_id, "session id")?;
        let mut raw_frame = RawFrame::default();
        let mut configuration = [0_u8; MAX_CONFIGURATION_BYTES + 1];
        let mut has_frame = 0_i32;
        let mut raw_cursor = RawCursor::default();
        let mut pixels = vec![0_u8; MAX_CURSOR_BYTES];
        let mut has_cursor = 0_i32;
        let mut cleared = 0_i32;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_poll_home(
                self.raw(),
                session.as_ptr(),
                &raw mut raw_frame,
                configuration.as_mut_ptr().cast(),
                configuration.len(),
                &raw mut has_frame,
                &raw mut raw_cursor,
                pixels.as_mut_ptr(),
                pixels.len(),
                &raw mut has_cursor,
                &raw mut cleared,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "poll Home presentation updates")?;
        let frame = if has_frame == 0 {
            None
        } else {
            Some(decode_ready_frame(session_id, raw_frame, &configuration)?)
        };
        let cursor = if has_cursor == 0 {
            None
        } else {
            Some(decode_cursor_event(raw_cursor, pixels)?)
        };
        Ok((frame, cursor, cleared != 0))
    }

    /// Invalidate unpublished frames and notify Home to hide the old image.
    /// Delivered slots remain owned by Home until their GPU reads finish.
    ///
    /// # Errors
    /// Reports an invalid session or broker/relay failure.
    pub fn clear_presentation(&self, session_id: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, surface) = self.relay_request(&RelayRequest::Clear {
                session_id: session_id.to_owned(),
            })?;
            debug_assert!(surface.is_null());
            return match response {
                RelayResponse::Ready => Ok(()),
                other => Err(format!("unexpected presentation clear response: {other:?}")),
            };
        }
        let session = c_string(session_id, "session id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe { limen_xpc_presentation_clear(self.raw(), session.as_ptr()) };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "clear presentation")
    }

    /// Acknowledge consumption of exactly one slot generation.
    ///
    /// # Errors
    /// Reports an invalid generation/session or a transport error.
    pub fn frame_consumed(
        &self,
        session_id: &str,
        slot: u8,
        generation: u64,
    ) -> Result<(), String> {
        validate_message(&Message {
            sequence: generation,
            body: MessageBody::FrameConsumed {
                session_id: session_id.to_owned(),
                slot,
                generation,
            },
        })
        .map_err(|error| error.to_string())?;
        let session = c_string(session_id, "session id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_frame_consumed(
                self.raw(),
                session.as_ptr(),
                u32::from(slot),
                generation,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "acknowledge presentation frame")
    }

    /// Send one bounded input event through the presentation control channel.
    ///
    /// # Errors
    /// Reports invalid input, session rejection or a transport error.
    pub fn send_input(&self, session_id: &str, event: &InputEvent) -> Result<(), String> {
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::Input {
                session_id: session_id.to_owned(),
                event: event.clone(),
            },
        })
        .map_err(|error| error.to_string())?;
        let (kind, a, b, c) = match event {
            InputEvent::Key { code, value } => (1, i32::from(*code), i32::from(*value), 0),
            InputEvent::PointerMotion { dx, dy } => (2, *dx, *dy, 0),
            InputEvent::PointerAbsolute { x, y } => (8, i32::from(*x), i32::from(*y), 0),
            InputEvent::PointerButton { button, pressed } => {
                (3, i32::from(*button), i32::from(*pressed), 0)
            }
            // Preserve kind 4 and its vertical a field; b carries horizontal
            // notches. The broker already transports/coalesces both fields.
            InputEvent::PointerWheel { value, horizontal } => (4, *value, *horizontal, 0),
        };
        self.send_event(session_id, kind, a, b, c)
    }

    /// Update window focus and explicit relative-pointer capture state.
    ///
    /// # Errors
    /// Reports invalid session metadata or a transport error.
    pub fn send_focus(
        &self,
        session_id: &str,
        focused: bool,
        pointer_captured: bool,
    ) -> Result<(), String> {
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::FocusChanged {
                session_id: session_id.to_owned(),
                focused,
                pointer_captured,
            },
        })
        .map_err(|error| error.to_string())?;
        self.send_event(
            session_id,
            5,
            i32::from(focused),
            i32::from(pointer_captured),
            0,
        )
    }

    /// Tell the VMM whether Home can currently display frames.
    ///
    /// # Errors
    /// Reports invalid session metadata or a transport error.
    pub fn send_visibility(&self, session_id: &str, visible: bool) -> Result<(), String> {
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::VisibilityChanged {
                session_id: session_id.to_owned(),
                visible,
            },
        })
        .map_err(|error| error.to_string())?;
        self.send_event(session_id, 9, i32::from(visible), 0, 0)
    }

    /// Publish a host viewport resize event to the worker.
    ///
    /// # Errors
    /// Reports invalid dimensions/session metadata or a transport error.
    pub fn send_resize(&self, session_id: &str, width: u32, height: u32) -> Result<(), String> {
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::Resize {
                session_id: session_id.to_owned(),
                width,
                height,
            },
        })
        .map_err(|error| error.to_string())?;
        let width = i32::try_from(width).map_err(|_| "presentation width exceeds i32")?;
        let height = i32::try_from(height).map_err(|_| "presentation height exceeds i32")?;
        self.send_event(session_id, 6, width, height, 0)
    }

    /// Request a new virtual monitor rate in the running guest session.
    ///
    /// # Errors
    /// Reports an unsupported rate, invalid session or transport error.
    pub fn send_refresh_rate(&self, session_id: &str, hz: u16) -> Result<(), String> {
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::RefreshRate {
                session_id: session_id.to_owned(),
                hz,
            },
        })
        .map_err(|error| error.to_string())?;
        self.send_event(session_id, 12, i32::from(hz), 0, 0)
    }

    /// Change text-clipboard direction in the running guest session.
    ///
    /// # Errors
    /// Reports an invalid direction/session or a transport error.
    pub fn send_clipboard_mode(&self, session_id: &str, mode: u8) -> Result<(), String> {
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::ClipboardMode {
                session_id: session_id.to_owned(),
                mode,
            },
        })
        .map_err(|error| error.to_string())?;
        self.send_event(session_id, 11, i32::from(mode), 0, 0)
    }

    /// Request orderly closure of the presentation session.
    ///
    /// # Errors
    /// Reports invalid session metadata or a transport error.
    pub fn send_close(&self, session_id: &str) -> Result<(), String> {
        validate_message(&Message {
            sequence: 0,
            body: MessageBody::CloseRequested {
                session_id: session_id.to_owned(),
            },
        })
        .map_err(|error| error.to_string())?;
        self.send_event(session_id, 7, 0, 0, 0)
    }

    fn send_event(
        &self,
        session_id: &str,
        kind: u32,
        a: i32,
        b: i32,
        c: i32,
    ) -> Result<(), String> {
        let session = c_string(session_id, "session id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            if matches!(kind, 2 | 4 | 8) {
                // Pointer motion/wheel traffic is order-preserving on one XPC
                // connection and is intentionally coalesced by the broker.
                // Do not stall AppKit on a round trip for every mouse sample;
                // the next synchronous key/button/focus message naturally
                // fences all preceding one-way events on this connection.
                limen_xpc_presentation_send_event_async(self.raw(), session.as_ptr(), kind, a, b, c)
            } else {
                limen_xpc_presentation_send_event(self.raw(), session.as_ptr(), kind, a, b, c)
            }
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "send presentation input event")
    }

    /// Receive a host input/lifecycle event, or `None` when the queue is empty.
    ///
    /// # Errors
    /// Reports invalid event metadata or a transport/session error.
    pub fn poll_vmm_event(&self, session_id: &str) -> Result<Option<VmmEvent>, String> {
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, surface) = self.relay_request(&RelayRequest::PollVmmEvent {
                session_id: session_id.to_owned(),
            })?;
            debug_assert!(surface.is_null());
            return match response {
                RelayResponse::VmmEvent(event) => Ok(event),
                other => Err(format!("unexpected presentation relay response: {other:?}")),
            };
        }
        let session = c_string(session_id, "session id")?;
        let mut raw = RawVmmEvent::default();
        let mut has_event = 0_i32;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_poll_vmm_event(
                self.raw(),
                session.as_ptr(),
                &raw mut raw,
                &raw mut has_event,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "poll presentation input")?;
        if has_event == 0 {
            return Ok(None);
        }
        let event = match raw.kind {
            1 => VmmEvent::Input(InputEvent::Key {
                code: u16::try_from(raw.a).map_err(|_| "broker returned invalid key code")?,
                value: i8::try_from(raw.b).map_err(|_| "broker returned invalid key value")?,
            }),
            2 => VmmEvent::Input(InputEvent::PointerMotion {
                dx: raw.a,
                dy: raw.b,
            }),
            3 => VmmEvent::Input(InputEvent::PointerButton {
                button: u8::try_from(raw.a)
                    .map_err(|_| "broker returned invalid pointer button")?,
                pressed: raw.b != 0,
            }),
            4 => VmmEvent::Input(InputEvent::PointerWheel {
                value: raw.a,
                horizontal: raw.b,
            }),
            5 => VmmEvent::FocusChanged {
                focused: raw.a != 0,
                pointer_captured: raw.b != 0,
            },
            6 => VmmEvent::Resize {
                width: u32::try_from(raw.a).map_err(|_| "broker returned invalid width")?,
                height: u32::try_from(raw.b).map_err(|_| "broker returned invalid height")?,
            },
            11 if (0..=3).contains(&raw.a) => VmmEvent::ClipboardMode {
                mode: u8::try_from(raw.a).map_err(|_| "invalid clipboard direction")?,
            },
            12 if matches!(raw.a, 30 | 60 | 120) && raw.b == 0 && raw.c == 0 => {
                VmmEvent::RefreshRate {
                    hz: u16::try_from(raw.a).map_err(|_| "invalid refresh rate")?,
                }
            }
            7 => VmmEvent::CloseRequested,
            8 if (0..=32_767).contains(&raw.a) && (0..=32_767).contains(&raw.b) => {
                VmmEvent::Input(InputEvent::PointerAbsolute {
                    x: u16::try_from(raw.a).map_err(|_| "invalid absolute pointer x")?,
                    y: u16::try_from(raw.b).map_err(|_| "invalid absolute pointer y")?,
                })
            }
            9 => VmmEvent::VisibilityChanged {
                visible: raw.a != 0,
            },
            10 => VmmEvent::SlotReleased {
                slot: u8::try_from(raw.a).map_err(|_| "broker returned invalid released slot")?,
            },
            _ => return Err("presentation broker returned an unknown VMM event".to_owned()),
        };
        Ok(Some(event))
    }

    /// Publish a bounded cursor shape and its position/hotspot.
    ///
    /// # Errors
    /// Reports invalid cursor data, session rejection or a transport error.
    #[allow(clippy::too_many_arguments)] // Matches the native cursor wire record.
    pub fn cursor_update(
        &self,
        session_id: &str,
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        x: u32,
        y: u32,
        pixels: &[u8],
    ) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, surface) = self.relay_request(&RelayRequest::CursorUpdate {
                session_id: session_id.to_owned(),
                width,
                height,
                hot_x,
                hot_y,
                x,
                y,
                pixels: pixels.to_vec(),
            })?;
            debug_assert!(surface.is_null());
            return match response {
                RelayResponse::Ready => Ok(()),
                other => Err(format!("unexpected presentation relay response: {other:?}")),
            };
        }
        let session = c_string(session_id, "session id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_cursor_update(
                self.raw(),
                session.as_ptr(),
                width,
                height,
                hot_x,
                hot_y,
                x,
                y,
                pixels.as_ptr(),
                pixels.len(),
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "publish guest cursor")
    }

    /// Update cursor position without retransmitting the shape.
    ///
    /// # Errors
    /// Reports invalid session metadata or a transport error.
    pub fn cursor_move(
        &self,
        session_id: &str,
        x: u32,
        y: u32,
        hot_x: u32,
        hot_y: u32,
    ) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, surface) = self.relay_request(&RelayRequest::CursorMove {
                session_id: session_id.to_owned(),
                x,
                y,
                hot_x,
                hot_y,
            })?;
            debug_assert!(surface.is_null());
            return match response {
                RelayResponse::Ready => Ok(()),
                other => Err(format!("unexpected presentation relay response: {other:?}")),
            };
        }
        let session = c_string(session_id, "session id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_cursor_move(self.raw(), session.as_ptr(), x, y, hot_x, hot_y)
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "move guest cursor")
    }

    /// Remove the session's guest cursor image.
    ///
    /// # Errors
    /// Reports invalid session metadata or a transport error.
    pub fn cursor_clear(&self, session_id: &str) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        if self.relay_raw().is_some() {
            let (response, surface) = self.relay_request(&RelayRequest::CursorClear {
                session_id: session_id.to_owned(),
            })?;
            debug_assert!(surface.is_null());
            return match response {
                RelayResponse::Ready => Ok(()),
                other => Err(format!("unexpected presentation relay response: {other:?}")),
            };
        }
        let session = c_string(session_id, "session id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe { limen_xpc_presentation_cursor_clear(self.raw(), session.as_ptr()) };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "clear guest cursor")
    }

    /// Receive the latest cursor update, or `None` when unchanged.
    ///
    /// # Errors
    /// Reports invalid cursor reply data or a transport/session error.
    pub fn poll_cursor(&self, session_id: &str) -> Result<Option<CursorEvent>, String> {
        let session = c_string(session_id, "session id")?;
        let mut raw = RawCursor::default();
        let mut pixels = vec![0_u8; MAX_CURSOR_BYTES];
        let mut has_event = 0_i32;
        #[cfg(target_os = "macos")]
        let status = unsafe {
            limen_xpc_presentation_poll_cursor(
                self.raw(),
                session.as_ptr(),
                &raw mut raw,
                pixels.as_mut_ptr(),
                pixels.len(),
                &raw mut has_event,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "poll guest cursor")?;
        if has_event == 0 {
            return Ok(None);
        }
        decode_cursor_event(raw, pixels).map(Some)
    }

    /// Release the broker's ownership of this session and its surface pool.
    ///
    /// # Errors
    /// Reports invalid session metadata or a native broker error.
    pub fn unregister_session(&self, session_id: &str) -> Result<(), String> {
        let session = c_string(session_id, "session id")?;
        #[cfg(target_os = "macos")]
        let status = unsafe { limen_xpc_presentation_unregister(self.raw(), session.as_ptr()) };
        #[cfg(not(target_os = "macos"))]
        let status = -1;
        status_result(status, "unregister presentation session")
    }
}

fn c_string(value: &str, name: &str) -> Result<CString, String> {
    CString::new(value).map_err(|_| format!("{name} contains an embedded NUL"))
}

fn c_buffer_string(buffer: &[u8]) -> Result<String, String> {
    let end = buffer
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| "broker returned an unterminated configuration id".to_owned())?;
    String::from_utf8(buffer[..end].to_vec())
        .map_err(|_| "broker returned a non-UTF-8 configuration id".to_owned())
}

fn status_result(status: i32, operation: &str) -> Result<(), String> {
    match status {
        0 => Ok(()),
        3 => Err(format!(
            "{operation} failed: the presentation broker did not answer in time"
        )),
        5 => Err(format!(
            "{operation} failed: no presentation session is registered"
        )),
        6 => Err(format!(
            "{operation} failed: presentation slot is out of range"
        )),
        7 => Err(format!("{operation} failed: IOSurface export failed")),
        8 => Err(format!(
            "{operation} failed: presentation session id mismatch"
        )),
        _ => Err(format!("{operation} failed with XPC status {status}")),
    }
}

fn relay_status_result(status: i32, operation: &str) -> Result<(), String> {
    match status {
        0 => Ok(()),
        1 => Err(format!("{operation} failed: invalid relay argument")),
        2 => Err(format!("{operation} failed: Mach transport error")),
        3 => Err(format!(
            "{operation} failed: relay payload exceeded its bound"
        )),
        4 => Err(format!("{operation} failed: presentation relay stopped")),
        5 => Err(format!(
            "{operation} failed: no task registered-port slot is available"
        )),
        6 => Err(format!(
            "{operation} failed: presentation relay unresponsive for 60 seconds"
        )),
        _ => Err(format!("{operation} failed with relay status {status}")),
    }
}

/// Confirm that the declared app-private VMM XPC service is reachable.
///
/// # Errors
/// Reports an unsupported platform or unavailable/invalid service connection.
pub fn ping_vmm_service() -> Result<i32, String> {
    #[cfg(target_os = "macos")]
    {
        let mut pid = 0_i32;
        let status =
            unsafe { limen_xpc_ping_vmm_service(VMM_SERVICE_NAME_C.as_ptr().cast(), &raw mut pid) };
        status_result(status, "XPC service handshake")?;
        Ok(pid)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Limen's bundled XPC service is available only on macOS".to_owned())
    }
}

/// Existing no-VM capability smoke retained for bundle qualification.
///
/// # Errors
/// Reports allocation, capability-transfer or returned-surface validation failure.
pub fn round_trip_test_surface() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let status =
            unsafe { limen_xpc_round_trip_surface(VMM_SERVICE_NAME_C.as_ptr().cast(), 64, 32) };
        status_result(status, "XPC IOSurface capability round trip")
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Limen's bundled XPC service is available only on macOS".to_owned())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod surface_tests {
    use super::PresentationSurface;

    #[link(name = "IOSurface", kind = "framework")]
    unsafe extern "C" {
        fn IOSurfaceGetBytesPerRow(surface: *mut std::ffi::c_void) -> usize;
    }

    #[test]
    fn presentation_rows_are_aligned_for_metal() {
        // 1470 px at standard scale gave 5880-byte rows, which Metal rejects
        // on an M2 when Home wraps the surface as a texture.
        for width in [1470, 1710, 1366] {
            let surface = PresentationSurface::new_bgra(width, 8).unwrap();
            // SAFETY: the surface is retained by `surface` for the call.
            let row = unsafe { IOSurfaceGetBytesPerRow(surface.as_ptr()) };
            assert!(row >= width as usize * 4, "{width}: {row}");
            assert_eq!(row % 16, 0, "{width}: {row}");
        }
    }
}

#[cfg(test)]
mod status_tests {
    use super::status_result;

    #[test]
    fn broker_deadline_is_reported_as_a_timeout_not_a_generic_status() {
        let error = status_result(3, "poll presentation input").unwrap_err();
        assert!(error.contains("did not answer in time"), "{error}");
    }
}

#[cfg(test)]
mod pointer_input_tests {
    use super::*;

    #[test]
    fn horizontal_wheel_keeps_legacy_vertical_messages_compatible() {
        let old: InputEvent =
            serde_json::from_str(r#"{"name":"pointer-wheel","value":-2}"#).unwrap();
        assert_eq!(
            old,
            InputEvent::PointerWheel {
                value: -2,
                horizontal: 0
            }
        );
        let new = InputEvent::PointerWheel {
            value: -2,
            horizontal: 3,
        };
        let bytes = serde_json::to_vec(&new).unwrap();
        assert_eq!(serde_json::from_slice::<InputEvent>(&bytes).unwrap(), new);
    }

    #[test]
    fn pointer_button_validation_accepts_side_buttons_and_rejects_unknown_buttons() {
        for button in 0..=POINTER_BUTTON_COUNT {
            let message = Message {
                sequence: 0,
                body: MessageBody::Input {
                    session_id: "input-test".to_owned(),
                    event: InputEvent::PointerButton {
                        button,
                        pressed: true,
                    },
                },
            };
            assert_eq!(
                validate_message(&message).is_ok(),
                button < POINTER_BUTTON_COUNT
            );
        }
    }
}

/// Run the launchd-managed service event loop.
///
/// # Errors
/// Reports an unsupported platform or a failure to start the native service.
pub fn run_vmm_service() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let status = unsafe { limen_xpc_service_main() };
        status_result(status, "VMM XPC service")
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("Limen's VMM XPC service requires macOS".to_owned())
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn limen_xpc_ping_vmm_service(service_name: *const c_char, pid: *mut i32) -> i32;
    fn limen_xpc_round_trip_surface(service_name: *const c_char, width: u32, height: u32) -> i32;
    fn limen_xpc_service_main() -> i32;
    fn limen_xpc_create_bgra_surface(width: u32, height: u32) -> *mut c_void;
    fn limen_xpc_release_surface(surface: *mut c_void);
    fn limen_xpc_presentation_connect(service_name: *const c_char) -> *mut c_void;
    fn limen_xpc_presentation_disconnect(client: *mut c_void);
    fn limen_xpc_presentation_open_event_wake(
        client: *mut c_void,
        session: *const c_char,
        reader: *mut i32,
    ) -> i32;
    fn limen_xpc_event_wake_claim(fd: i32) -> i32;
    fn limen_xpc_event_wake_wait(fd: i32) -> i32;
    fn limen_xpc_presentation_register(
        client: *mut c_void,
        session: *const c_char,
        width: u32,
        height: u32,
        surfaces: *const *mut c_void,
        count: usize,
    ) -> i32;
    fn limen_xpc_presentation_acquire_surface(
        client: *mut c_void,
        session: *const c_char,
        slot: u32,
        surface: *mut *mut c_void,
        width: *mut u32,
        height: *mut u32,
    ) -> i32;
    fn limen_xpc_presentation_slot_available(
        client: *mut c_void,
        session: *const c_char,
        slot: u32,
        available: *mut i32,
    ) -> i32;
    fn limen_xpc_presentation_frame_ready(
        client: *mut c_void,
        session: *const c_char,
        configuration: *const c_char,
        slot: u32,
        generation: u64,
        width: u32,
        height: u32,
        source_x: u32,
        source_y: u32,
        source_width: u32,
        source_height: u32,
    ) -> i32;
    fn limen_xpc_presentation_poll_frame(
        client: *mut c_void,
        session: *const c_char,
        frame: *mut RawFrame,
        configuration: *mut c_char,
        configuration_capacity: usize,
        has_frame: *mut i32,
    ) -> i32;
    fn limen_xpc_presentation_poll_home(
        client: *mut c_void,
        session: *const c_char,
        frame: *mut RawFrame,
        configuration: *mut c_char,
        configuration_capacity: usize,
        has_frame: *mut i32,
        cursor: *mut RawCursor,
        pixels: *mut u8,
        pixel_capacity: usize,
        has_cursor: *mut i32,
        cleared: *mut i32,
    ) -> i32;
    fn limen_xpc_presentation_clear(client: *mut c_void, session: *const c_char) -> i32;
    fn limen_xpc_presentation_frame_consumed(
        client: *mut c_void,
        session: *const c_char,
        slot: u32,
        generation: u64,
    ) -> i32;
    fn limen_xpc_presentation_send_event(
        client: *mut c_void,
        session: *const c_char,
        kind: u32,
        a: i32,
        b: i32,
        c: i32,
    ) -> i32;
    fn limen_xpc_presentation_send_event_async(
        client: *mut c_void,
        session: *const c_char,
        kind: u32,
        a: i32,
        b: i32,
        c: i32,
    ) -> i32;
    fn limen_xpc_presentation_poll_vmm_event(
        client: *mut c_void,
        session: *const c_char,
        event: *mut RawVmmEvent,
        has_event: *mut i32,
    ) -> i32;
    fn limen_xpc_presentation_cursor_update(
        client: *mut c_void,
        session: *const c_char,
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        x: u32,
        y: u32,
        pixels: *const u8,
        pixel_bytes: usize,
    ) -> i32;
    fn limen_xpc_presentation_cursor_move(
        client: *mut c_void,
        session: *const c_char,
        x: u32,
        y: u32,
        hot_x: u32,
        hot_y: u32,
    ) -> i32;
    fn limen_xpc_presentation_cursor_clear(client: *mut c_void, session: *const c_char) -> i32;
    fn limen_xpc_presentation_poll_cursor(
        client: *mut c_void,
        session: *const c_char,
        cursor: *mut RawCursor,
        pixels: *mut u8,
        pixel_capacity: usize,
        has_event: *mut i32,
    ) -> i32;
    fn limen_xpc_presentation_peer_pid(client: *mut c_void) -> i64;
    fn limen_xpc_presentation_unregister(client: *mut c_void, session: *const c_char) -> i32;
    fn limen_mach_relay_server_create() -> *mut c_void;
    fn limen_mach_relay_server_destroy(server: *mut c_void);
    fn limen_mach_relay_install_for_spawn(
        server: *mut c_void,
        event_reader: i32,
        slot: *mut u32,
        event_slot: *mut u32,
        inheritance: *mut *mut c_void,
    ) -> i32;
    fn limen_mach_relay_event_wake_connect(slot: u32) -> i32;
    fn limen_mach_relay_restore_after_spawn(inheritance: *mut c_void) -> i32;
    fn limen_mach_relay_client_connect(slot: u32) -> *mut c_void;
    fn limen_mach_relay_client_disconnect(client: *mut c_void);
    fn limen_mach_relay_server_wake(server: *mut c_void) -> i32;
    fn limen_mach_relay_receive(
        server: *mut c_void,
        payload: *mut u8,
        capacity: usize,
        length: *mut usize,
        reply_port: *mut u32,
    ) -> i32;
    fn limen_mach_relay_reply(
        reply_port: u32,
        payload: *const u8,
        length: usize,
        surface: *mut c_void,
    ) -> i32;
    fn limen_mach_relay_call(
        client: *mut c_void,
        request: *const u8,
        request_length: usize,
        response: *mut u8,
        response_capacity: usize,
        response_length: *mut usize,
        surface: *mut *mut c_void,
    ) -> i32;
}
