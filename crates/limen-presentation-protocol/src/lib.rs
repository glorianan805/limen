//! Bounded control-plane messages for the embedded macOS guest presenter.
//!
//! `IOSurface` Mach capabilities are transferred by the native bridge, not
//! encoded here. These messages can therefore be recorded and unit-tested
//! without leaking a process-local port name or a raw Metal handle.

use std::io::{Read, Write};

use limen_ipc_framing::{Framing, FramingError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
pub const MAX_SURFACE_SLOTS: u8 = 3;
pub const MAX_DIMENSION: u32 = 16_384;
pub const MAX_SESSION_ID_BYTES: usize = 128;
pub const MAX_CONFIGURATION_ID_BYTES: usize = 512;
/// Resolution-independent range of the guest's virtio absolute pointer axes.
pub const POINTER_AXIS_MAX: u16 = 32_767;
/// `AppKit` button numbers: left, right, middle, back, and forward.
pub const POINTER_BUTTON_COUNT: u8 = 5;

const FRAMING: Framing = Framing::new(*b"ASHP", PROTOCOL_VERSION, MAX_PAYLOAD_BYTES);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub sequence: u64,
    pub body: MessageBody,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "kebab-case")]
pub enum MessageBody {
    /// Confirms the per-launch identity before any slot can be used.
    Hello {
        session_id: String,
        surface_slots: u8,
    },
    /// A completed render is ready in an already-negotiated `IOSurface` slot.
    FrameReady {
        session_id: String,
        configuration_id: String,
        slot: u8,
        generation: u64,
        frame: FrameDescription,
    },
    /// Home consumed or intentionally discarded a completed generation.
    FrameConsumed {
        session_id: String,
        slot: u8,
        generation: u64,
    },
    Resize {
        session_id: String,
        width: u32,
        height: u32,
    },
    RefreshRate {
        session_id: String,
        hz: u16,
    },
    /// Live text-clipboard direction: off, Mac to Linux, Linux to Mac, both.
    ClipboardMode {
        session_id: String,
        mode: u8,
    },
    Input {
        session_id: String,
        event: InputEvent,
    },
    FocusChanged {
        session_id: String,
        focused: bool,
        pointer_captured: bool,
    },
    /// Whether Home can currently display frames. A hidden/minimized Home keeps
    /// the guest running but lets the VMM skip presentation-only copies.
    VisibilityChanged {
        session_id: String,
        visible: bool,
    },
    CloseRequested {
        session_id: String,
    },
    Closed {
        session_id: String,
    },
    Error {
        session_id: String,
        stage: ErrorStage,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameDescription {
    pub width: u32,
    pub height: u32,
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub pixel_format: PixelFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PixelFormat {
    Bgra8Unorm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "name", rename_all = "kebab-case")]
pub enum InputEvent {
    Key {
        code: u16,
        value: i8,
    },
    PointerMotion {
        dx: i32,
        dy: i32,
    },
    /// Desktop position, normalized to the virtio absolute axes, not host pixels.
    PointerAbsolute {
        x: u16,
        y: u16,
    },
    PointerButton {
        button: u8,
        pressed: bool,
    },
    PointerWheel {
        value: i32,
        /// Horizontal notches, positive to the right. Older senders omit this.
        #[serde(default)]
        horizontal: i32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorStage {
    Handshake,
    SurfaceImport,
    Frame,
    Input,
    Teardown,
}

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error(transparent)]
    Framing(#[from] FramingError),
    #[error("invalid presentation message: {0}")]
    Invalid(&'static str),
}

/// Write one validated control-plane message.
///
/// # Errors
///
/// Returns a framing error when the message cannot be serialized/written, or
/// a protocol error when the message violates the presentation contract.
pub fn write_message(writer: &mut impl Write, message: &Message) -> Result<(), ProtocolError> {
    validate_message(message)?;
    FRAMING.write(writer, message)?;
    Ok(())
}

/// Read and validate one message. Clean EOF between frames is `None`.
///
/// # Errors
///
/// Returns a framing error for malformed input or a protocol error when the
/// decoded message violates the presentation contract.
pub fn read_message(reader: &mut impl Read) -> Result<Option<Message>, ProtocolError> {
    let Some(message) = FRAMING.read(reader)? else {
        return Ok(None);
    };
    validate_message(&message)?;
    Ok(Some(message))
}

/// Validate one decoded presentation-protocol message.
///
/// # Errors
///
/// Returns `ProtocolError::Invalid` when a field is outside the protocol's
/// bounded or state-independent validity rules.
pub fn validate_message(message: &Message) -> Result<(), ProtocolError> {
    match &message.body {
        MessageBody::Hello {
            session_id,
            surface_slots,
        } => {
            validate_session(session_id)?;
            if !(2..=MAX_SURFACE_SLOTS).contains(surface_slots) {
                return Err(ProtocolError::Invalid(
                    "surface_slots must be between two and three",
                ));
            }
        }
        MessageBody::FrameReady {
            session_id,
            configuration_id,
            slot,
            generation,
            frame,
        } => {
            validate_session(session_id)?;
            validate_configuration(configuration_id)?;
            validate_slot(*slot)?;
            if *generation == 0 {
                return Err(ProtocolError::Invalid("frame generation must be nonzero"));
            }
            validate_frame(frame)?;
        }
        MessageBody::FrameConsumed {
            session_id,
            slot,
            generation,
        } => {
            validate_session(session_id)?;
            validate_slot(*slot)?;
            if *generation == 0 {
                return Err(ProtocolError::Invalid(
                    "consumed generation must be nonzero",
                ));
            }
        }
        MessageBody::Resize {
            session_id,
            width,
            height,
        } => {
            validate_session(session_id)?;
            validate_dimensions(*width, *height)?;
        }
        MessageBody::RefreshRate { session_id, hz } => {
            validate_session(session_id)?;
            if !matches!(hz, 30 | 60 | 120) {
                return Err(ProtocolError::Invalid("unsupported guest refresh rate"));
            }
        }
        MessageBody::ClipboardMode { session_id, mode } => {
            validate_session(session_id)?;
            if *mode > 3 {
                return Err(ProtocolError::Invalid("unknown clipboard direction"));
            }
        }
        MessageBody::Input { session_id, event } => {
            validate_session(session_id)?;
            if let InputEvent::PointerAbsolute { x, y } = event
                && (*x > POINTER_AXIS_MAX || *y > POINTER_AXIS_MAX)
            {
                return Err(ProtocolError::Invalid(
                    "absolute pointer is outside its axis range",
                ));
            }
            if let InputEvent::PointerButton { button, .. } = event
                && *button >= POINTER_BUTTON_COUNT
            {
                return Err(ProtocolError::Invalid("unsupported pointer button"));
            }
            if let InputEvent::Key { value, .. } = event
                && !matches!(value, 0..=2)
            {
                return Err(ProtocolError::Invalid(
                    "key value must be release, press, or repeat",
                ));
            }
        }
        MessageBody::FocusChanged { session_id, .. }
        | MessageBody::VisibilityChanged { session_id, .. }
        | MessageBody::CloseRequested { session_id }
        | MessageBody::Closed { session_id }
        | MessageBody::Error { session_id, .. } => validate_session(session_id)?,
    }
    Ok(())
}

fn validate_session(session_id: &str) -> Result<(), ProtocolError> {
    if session_id.is_empty() || session_id.len() > MAX_SESSION_ID_BYTES {
        return Err(ProtocolError::Invalid(
            "session identity must be nonempty and bounded",
        ));
    }
    Ok(())
}

fn validate_configuration(configuration_id: &str) -> Result<(), ProtocolError> {
    if configuration_id.is_empty() || configuration_id.len() > MAX_CONFIGURATION_ID_BYTES {
        return Err(ProtocolError::Invalid(
            "configuration identity must be nonempty and bounded",
        ));
    }
    Ok(())
}

fn validate_slot(slot: u8) -> Result<(), ProtocolError> {
    if slot >= MAX_SURFACE_SLOTS {
        return Err(ProtocolError::Invalid(
            "surface slot is outside the bounded pool",
        ));
    }
    Ok(())
}

fn validate_frame(frame: &FrameDescription) -> Result<(), ProtocolError> {
    validate_dimensions(frame.width, frame.height)?;
    if frame.source_width == 0 || frame.source_height == 0 {
        return Err(ProtocolError::Invalid(
            "frame source rectangle must be nonempty",
        ));
    }
    let source_right = frame
        .source_x
        .checked_add(frame.source_width)
        .ok_or(ProtocolError::Invalid("frame source rectangle overflows"))?;
    let source_bottom = frame
        .source_y
        .checked_add(frame.source_height)
        .ok_or(ProtocolError::Invalid("frame source rectangle overflows"))?;
    if source_right > frame.width || source_bottom > frame.height {
        return Err(ProtocolError::Invalid(
            "frame source rectangle is outside the surface",
        ));
    }
    Ok(())
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), ProtocolError> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(ProtocolError::Invalid(
            "frame dimensions are outside the supported range",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn frame_ready() -> Message {
        Message {
            sequence: 4,
            body: MessageBody::FrameReady {
                session_id: "session-123".to_owned(),
                configuration_id: "sha256-config".to_owned(),
                slot: 2,
                generation: 9,
                frame: FrameDescription {
                    width: 1920,
                    height: 1080,
                    source_x: 0,
                    source_y: 0,
                    source_width: 1920,
                    source_height: 1080,
                    pixel_format: PixelFormat::Bgra8Unorm,
                },
            },
        }
    }

    #[test]
    fn round_trips_a_valid_frame_without_a_surface_handle() {
        let message = frame_ready();
        let mut bytes = Vec::new();
        write_message(&mut bytes, &message).unwrap();
        assert_eq!(
            read_message(&mut Cursor::new(bytes)).unwrap(),
            Some(message)
        );
    }

    #[test]
    fn rejects_stale_surface_pool_and_out_of_bounds_rectangles() {
        let mut message = frame_ready();
        if let MessageBody::FrameReady { slot, .. } = &mut message.body {
            *slot = MAX_SURFACE_SLOTS;
        }
        assert!(validate_message(&message).is_err());

        let mut message = frame_ready();
        if let MessageBody::FrameReady { frame, .. } = &mut message.body {
            frame.source_x = 1_900;
            frame.source_width = 100;
        }
        assert!(validate_message(&message).is_err());
    }

    #[test]
    fn rejects_an_invalid_key_value() {
        let message = Message {
            sequence: 1,
            body: MessageBody::Input {
                session_id: "session-123".to_owned(),
                event: InputEvent::Key { code: 30, value: 3 },
            },
        };
        assert!(validate_message(&message).is_err());
    }

    #[test]
    fn live_refresh_accepts_only_guest_presets_and_roundtrips() {
        for hz in [0, 30, 60, 120, 144, u16::MAX] {
            let message = Message {
                sequence: 1,
                body: MessageBody::RefreshRate {
                    session_id: "session-123".into(),
                    hz,
                },
            };
            assert_eq!(
                validate_message(&message).is_ok(),
                matches!(hz, 30 | 60 | 120)
            );
            if validate_message(&message).is_ok() {
                let mut bytes = Vec::new();
                write_message(&mut bytes, &message).unwrap();
                assert_eq!(read_message(&mut &bytes[..]).unwrap(), Some(message));
            }
        }
    }

    #[test]
    fn live_clipboard_direction_accepts_only_four_modes() {
        for mode in 0..=3 {
            let message = Message {
                sequence: 1,
                body: MessageBody::ClipboardMode {
                    session_id: "session-123".to_owned(),
                    mode,
                },
            };
            assert!(validate_message(&message).is_ok());
        }
        let message = Message {
            sequence: 1,
            body: MessageBody::ClipboardMode {
                session_id: "session-123".to_owned(),
                mode: 4,
            },
        };
        assert!(validate_message(&message).is_err());
    }
}
