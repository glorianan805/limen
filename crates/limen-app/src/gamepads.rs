//! Main-thread `GameController` boundary. Slot identities survive enumeration
//! reordering; a released controller frees only its own slot.
use limen_protocol::{GamepadSnapshot, GamepadState, stick_axis, trigger_axis};
use objc2::{
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject},
};
use objc2_foundation::NSArray;

#[link(name = "GameController", kind = "framework")]
unsafe extern "C" {}

#[derive(Default)]
pub(crate) struct Gamepads {
    controllers: [Option<Retained<AnyObject>>; 4],
}

// SAFETY: Every selector below is from GameController.framework's public
// GCController/GCExtendedGamepad API. Called only by Home's main-thread poll.
impl Gamepads {
    pub(crate) fn sample(&mut self, active: bool) -> GamepadSnapshot {
        unsafe {
            let class = AnyClass::get(c"GCController").expect("GameController framework linked");
            let connected: Retained<NSArray<AnyObject>> = msg_send![class, controllers];
            self.sample_connected(&connected, active)
        }
    }

    fn sample_connected(
        &mut self,
        connected: &NSArray<AnyObject>,
        active: bool,
    ) -> GamepadSnapshot {
        unsafe {
            for slot in &mut self.controllers {
                if slot.as_ref().is_some_and(|old| {
                    !connected
                        .iter()
                        .any(|now| std::ptr::eq(&raw const **old, &raw const *now))
                }) {
                    *slot = None;
                }
            }
            for controller in connected {
                let profile: Option<Retained<AnyObject>> = msg_send![&*controller, extendedGamepad];
                if profile.is_some()
                    && !self
                        .controllers
                        .iter()
                        .flatten()
                        .any(|old| std::ptr::eq(&raw const **old, &raw const *controller))
                    && let Some(slot) = self.controllers.iter_mut().find(|slot| slot.is_none())
                {
                    *slot = Some(controller);
                }
            }
            std::array::from_fn(|index| {
                self.controllers[index].as_ref().map(|controller| {
                    if !active {
                        return GamepadState::default();
                    }
                    let profile: Retained<AnyObject> = msg_send![&**controller, extendedGamepad];
                    let mut state = GamepadState::default();
                    for (bit, selector) in [
                        objc2::sel!(buttonA),
                        objc2::sel!(buttonB),
                        objc2::sel!(buttonX),
                        objc2::sel!(buttonY),
                        objc2::sel!(leftShoulder),
                        objc2::sel!(rightShoulder),
                        objc2::sel!(buttonOptions),
                        objc2::sel!(buttonMenu),
                        objc2::sel!(buttonHome),
                        objc2::sel!(leftThumbstickButton),
                        objc2::sel!(rightThumbstickButton),
                    ]
                    .iter()
                    .enumerate()
                    {
                        // Optional buttons are nil on older MFi profiles.
                        let element: Option<Retained<AnyObject>> =
                            msg_send![&*profile, performSelector: *selector];
                        if let Some(element) = element {
                            let pressed: bool = msg_send![&*element, isPressed];
                            state.buttons |= u16::from(pressed) << bit;
                        }
                    }
                    for (index, selector) in
                        [objc2::sel!(leftThumbstick), objc2::sel!(rightThumbstick)]
                            .iter()
                            .enumerate()
                    {
                        let stick: Retained<AnyObject> =
                            msg_send![&*profile, performSelector: *selector];
                        let x: Retained<AnyObject> = msg_send![&*stick, xAxis];
                        let y: Retained<AnyObject> = msg_send![&*stick, yAxis];
                        let x: f32 = msg_send![&*x, value];
                        let y: f32 = msg_send![&*y, value];
                        state.sticks[index * 2] = stick_axis(x);
                        state.sticks[index * 2 + 1] = stick_axis(-y);
                    }
                    for (index, selector) in [objc2::sel!(leftTrigger), objc2::sel!(rightTrigger)]
                        .iter()
                        .enumerate()
                    {
                        let trigger: Retained<AnyObject> =
                            msg_send![&*profile, performSelector: *selector];
                        let value: f32 = msg_send![&*trigger, value];
                        state.triggers[index] = trigger_axis(value);
                    }
                    let dpad: Retained<AnyObject> = msg_send![&*profile, dpad];
                    let x: Retained<AnyObject> = msg_send![&*dpad, xAxis];
                    let y: Retained<AnyObject> = msg_send![&*dpad, yAxis];
                    let x: f32 = msg_send![&*x, value];
                    let y: f32 = msg_send![&*y, value];
                    state.hat = [hat(x), hat(-y)];
                    state
                })
            })
        }
    }
}

/// Exercise Apple's real extended profile with a local synthetic controller.
/// This never registers a physical device or forwards an input message.
#[cfg(feature = "developer-tools")]
pub(crate) fn check_mapping() -> anyhow::Result<()> {
    unsafe {
        let class = AnyClass::get(c"GCController").expect("framework linked");
        let first: Retained<AnyObject> = msg_send![class, controllerWithExtendedGamepad];
        let second: Retained<AnyObject> = msg_send![class, controllerWithExtendedGamepad];
        let profile: Retained<AnyObject> = msg_send![&*first, extendedGamepad];
        let button: Retained<AnyObject> = msg_send![&*profile, buttonA];
        let _: () = msg_send![&*button, setValue: 1.0_f32];
        let stick: Retained<AnyObject> = msg_send![&*profile, leftThumbstick];
        let x: Retained<AnyObject> = msg_send![&*stick, xAxis];
        let y: Retained<AnyObject> = msg_send![&*stick, yAxis];
        let _: () = msg_send![&*x, setValue: 0.5_f32];
        let _: () = msg_send![&*y, setValue: -1.0_f32];
        let trigger: Retained<AnyObject> = msg_send![&*profile, rightTrigger];
        let _: () = msg_send![&*trigger, setValue: 1.0_f32];
        let mut pads = Gamepads::default();
        let initial = NSArray::from_retained_slice(&[first.clone(), second.clone()]);
        let state = pads.sample_connected(&initial, true);
        let first_state = state[0].expect("first synthetic pad");
        anyhow::ensure!(
            first_state.buttons == 1
                && first_state.sticks == [16384, 32767, 0, 0]
                && first_state.triggers == [0, 65535],
            "native controller mapping changed: {first_state:?}"
        );
        anyhow::ensure!(
            pads.sample_connected(&initial, false)
                == [
                    Some(GamepadState::default()),
                    Some(GamepadState::default()),
                    None,
                    None
                ],
            "focus release failed"
        );
        let reordered = NSArray::from_retained_slice(&[second.clone(), first]);
        anyhow::ensure!(
            pads.sample_connected(&reordered, true) == state,
            "controller slots changed on reorder"
        );
        let remaining = NSArray::from_retained_slice(&[second]);
        anyhow::ensure!(
            pads.sample_connected(&remaining, true)[0].is_none(),
            "unplug retained a pad"
        );
        anyhow::ensure!(
            pads.sample_connected(&remaining, true)[1].is_some(),
            "unplug moved another pad"
        );
    }
    Ok(())
}

fn hat(value: f32) -> i8 {
    if value > 0.5 {
        1
    } else if value < -0.5 {
        -1
    } else {
        0
    }
}
