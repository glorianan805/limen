//! Four stable controller slots. Each message replaces the entire state, so
//! disconnects and lost-focus releases cannot leave a held button behind.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GamepadState {
    /// South, east, west, north, L1, R1, select, start, guide, L3, R3.
    pub buttons: u16,
    /// Left X/Y and right X/Y; Linux Y increases downwards.
    pub sticks: [i16; 4],
    pub triggers: [u16; 2],
    pub hat: [i8; 2],
}

pub type GamepadSnapshot = [Option<GamepadState>; 4];

#[must_use]
pub fn valid_gamepads(pads: &GamepadSnapshot) -> bool {
    pads.iter()
        .flatten()
        .all(|pad| pad.buttons & !0x7ff == 0 && pad.hat.iter().all(|axis| (-1..=1).contains(axis)))
}

#[must_use]
#[allow(clippy::cast_possible_truncation)] // Clamped finite normalized hardware value.
pub fn stick_axis(value: f32) -> i16 {
    if !value.is_finite() {
        return 0;
    }
    (value.clamp(-1.0, 1.0) * if value < 0.0 { 32768.0 } else { 32767.0 }).round() as i16
}

#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn trigger_axis(value: f32) -> u16 {
    if !value.is_finite() {
        return 0;
    }
    (value.clamp(0.0, 1.0) * 65535.0).round() as u16
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn axes_clamp_and_neutralize_invalid_hardware_values() {
        assert_eq!(
            [stick_axis(-2.0), stick_axis(0.0), stick_axis(2.0)],
            [-32768, 0, 32767]
        );
        assert_eq!(
            [trigger_axis(-1.0), trigger_axis(0.5), trigger_axis(2.0)],
            [0, 32768, 65535]
        );
        assert_eq!(stick_axis(f32::NAN), 0);
        assert_eq!(trigger_axis(f32::INFINITY), 0);
    }
    #[test]
    fn snapshots_round_trip_and_reject_unknown_controls() {
        let mut pads = [Some(GamepadState::default()); 4];
        assert!(valid_gamepads(&pads));
        let encoded = serde_json::to_vec(&pads).unwrap();
        assert_eq!(
            pads,
            serde_json::from_slice::<GamepadSnapshot>(&encoded).unwrap()
        );
        pads[2].as_mut().unwrap().buttons = 0x8000;
        assert!(!valid_gamepads(&pads));
        pads[2] = Some(GamepadState {
            hat: [2, 0],
            ..GamepadState::default()
        });
        assert!(!valid_gamepads(&pads));
    }

    #[test]
    fn controller_command_survives_split_transport_frames() {
        use crate::{FrameDecoder, Message, Request, RequestCommand, encode_message};
        let message = Message::Request(Request {
            id: u64::MAX - 2,
            command: RequestCommand::SetGamepads {
                pads: [Some(GamepadState::default()); 4],
            },
        });
        let bytes = encode_message(&message).unwrap();
        for split in 0..bytes.len() {
            let mut decoder = FrameDecoder::new();
            decoder.push(&bytes[..split]).unwrap();
            assert!(decoder.next_message().unwrap().is_none());
            decoder.push(&bytes[split..]).unwrap();
            assert_eq!(decoder.next_message().unwrap(), Some(message.clone()));
        }
    }
}
