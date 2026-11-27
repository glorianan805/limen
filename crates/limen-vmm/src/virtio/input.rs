use std::sync::OnceLock;

use anyhow::{Context, Result, bail};

use super::{DescriptorChain, GuestAddressSpace, MmioAction, MmioTransport};
use crate::input_state::{
    EV_ABS, EV_KEY, EV_REL, EV_SYN, InputEvent, InputQueue, Overflow, SYN_REPORT,
};

const DEVICE_ID: u32 = 18;
const EVENT_QUEUE: u16 = 0;
const STATUS_QUEUE: u16 = 1;
const QUEUE_SIZE: u16 = 64;
const CONFIG_SIZE: usize = 136;

const CFG_ID_NAME: u8 = 0x01;
const CFG_ID_SERIAL: u8 = 0x02;
const CFG_ID_DEVIDS: u8 = 0x03;
const CFG_PROP_BITS: u8 = 0x10;
const CFG_EV_BITS: u8 = 0x11;
const CFG_ABS_INFO: u8 = 0x12;

const KEY_A: u16 = 30;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_SIDE: u16 = 0x113;
const BTN_EXTRA: u16 = 0x114;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
/// The keyboard advertises Linux key codes 1..=126 (through `KEY_RIGHTMETA`);
/// evdev drops any other code, so the host never queues or holds one.
const KEYBOARD_MAX_CODE: u16 = 126;

static TRACE_INPUT: OnceLock<bool> = OnceLock::new();

fn trace_input_enabled() -> bool {
    *TRACE_INPUT.get_or_init(|| std::env::var_os("LIMEN_INPUT_TRACE").is_some())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InputKind {
    Keyboard,
    RelativePointer,
    AbsolutePointer,
    Gamepad,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostInputEvent {
    Key {
        code: u16,
        value: i32,
    },
    PointerMotion {
        dx: i32,
        dy: i32,
    },
    PointerAbsolute {
        x: u16,
        y: u16,
    },
    PointerMode {
        captured: bool,
    },
    PointerButton {
        button: u8,
        pressed: bool,
    },
    PointerWheel {
        value: i32,
        horizontal: i32,
    },
    /// Release every key and button this device holds: focus moved away,
    /// the window was hidden or the VM paused. Safe to repeat.
    ReleaseAll,
}

impl InputKind {
    fn name(self) -> &'static str {
        match self {
            Self::Keyboard => "Limen Keyboard",
            Self::RelativePointer => "Limen Relative Pointer",
            Self::AbsolutePointer => "Limen Absolute Pointer",
            Self::Gamepad => "Limen Gamepad",
        }
    }

    fn product(self) -> u16 {
        match self {
            Self::Keyboard => 1,
            Self::RelativePointer => 2,
            Self::AbsolutePointer => 4,
            Self::Gamepad => 3,
        }
    }
}

pub(crate) struct InputDevice {
    kind: InputKind,
    transport: MmioTransport,
    config_select: u8,
    config_subsel: u8,
    /// Bounded backlog plus the held state the guest has acknowledged.
    pending: InputQueue,
    /// Set while the guest is not draining and the backlog had to be
    /// coalesced or reconciled; logged once per stall.
    stalled: Option<Overflow>,
    scripted: bool,
    pointer_captured: bool,
}

impl InputDevice {
    /// Keep the established MMIO/IRQ slots; the fixture-only gamepad slot is empty
    /// in ordinary sessions because no physical controller source exists yet.
    pub(crate) fn for_guest(scripted_smoke: bool) -> [Option<Self>; 4] {
        [
            Some(Self::new(InputKind::Keyboard)),
            Some(Self::new(InputKind::RelativePointer)),
            scripted_smoke.then(|| Self::new(InputKind::Gamepad)),
            Some(Self::new(InputKind::AbsolutePointer)),
        ]
    }

    pub(crate) fn new(kind: InputKind) -> Self {
        Self {
            kind,
            transport: MmioTransport::new(DEVICE_ID, 0, &[QUEUE_SIZE, QUEUE_SIZE]),
            config_select: 0,
            config_subsel: 0,
            pending: InputQueue::default(),
            stalled: None,
            scripted: false,
            // The standalone diagnostics window uses relative input. Home
            // explicitly selects desktop mode as soon as its session attaches.
            pointer_captured: true,
        }
    }

    pub(crate) fn read(&self, offset: u64, size: usize) -> Result<u64> {
        if offset < 0x100 {
            return Ok(u64::from(self.transport.read(offset, size)?));
        }
        read_config(&self.config(), offset - 0x100, size)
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
            .map_err(|_| anyhow::anyhow!("virtio-input MMIO write does not fit u32"))?;
        match self.transport.write(offset, size, value)? {
            MmioAction::None => {}
            MmioAction::Reset => {
                // The guest driver forgot every key it saw; nothing queued
                // or held survives a reset, so no key stays down after it.
                self.pending.reset();
                self.stalled = None;
                self.scripted = false;
            }
            MmioAction::Notify(EVENT_QUEUE) => self.flush_events(memory)?,
            MmioAction::Notify(STATUS_QUEUE) => self.consume_status(memory)?,
            MmioAction::Notify(queue) => bail!("unknown virtio-input queue {queue}"),
        }
        Ok(())
    }

    pub(crate) fn interrupt_line(&self) -> std::sync::Arc<super::InterruptLine> {
        std::sync::Arc::clone(self.transport.interrupt_line())
    }

    pub(crate) fn queue_event(&mut self, event: InputEvent) {
        let overflow = self.pending.push(event);
        self.note_overflow(overflow);
    }

    fn note_overflow(&mut self, overflow: Option<Overflow>) {
        let Some(overflow) = overflow else {
            return;
        };
        // Log the first overflow of a stall and its escalation to
        // reconciliation, never once per event.
        if self.stalled != Some(overflow) && self.stalled != Some(Overflow::Reconciled) {
            eprintln!(
                "virtio-input: {} is not draining its event queue; host input was {}",
                self.kind.name(),
                match overflow {
                    Overflow::Coalesced => "coalesced",
                    Overflow::Reconciled => "reconciled to the current key state",
                }
            );
            self.stalled = Some(overflow);
        }
    }

    /// Release everything this device holds and deliver it if possible.
    pub(crate) fn release_all(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        let (queued, overflow) = self.pending.release_all();
        self.note_overflow(overflow);
        if queued {
            self.flush_events(memory)?;
        }
        Ok(())
    }

    pub(crate) fn inject_scripted_events(
        &mut self,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        if self.scripted {
            return Ok(());
        }
        self.scripted = true;
        for event in scripted_events(self.kind) {
            self.queue_event(event);
        }
        self.flush_events(memory)
    }

    pub(crate) fn inject_host_event(
        &mut self,
        event: HostInputEvent,
        memory: &mut impl GuestAddressSpace,
    ) -> Result<()> {
        let mut queued = false;
        match (self.kind, event) {
            (_, HostInputEvent::ReleaseAll) => return self.release_all(memory),
            (_, HostInputEvent::PointerMode { captured }) => {
                if self.pointer_captured != captured
                    && matches!(
                        self.kind,
                        InputKind::RelativePointer | InputKind::AbsolutePointer
                    )
                {
                    // Buttons are routed by capture mode. Release them on the
                    // pointer that is losing the route, so a release sent
                    // after the switch can never strand a press here.
                    self.release_all(memory)?;
                }
                self.pointer_captured = captured;
            }
            (InputKind::AbsolutePointer, HostInputEvent::PointerAbsolute { x, y })
                if x <= 32_767 && y <= 32_767 =>
            {
                self.queue_event(InputEvent::new(EV_ABS, ABS_X, i32::from(x)));
                self.queue_event(InputEvent::new(EV_ABS, ABS_Y, i32::from(y)));
                queued = true;
            }
            (InputKind::Keyboard, HostInputEvent::Key { code, value })
                if (1..=KEYBOARD_MAX_CODE).contains(&code) =>
            {
                self.queue_event(InputEvent::new(EV_KEY, code, value));
                queued = true;
            }
            (InputKind::RelativePointer, HostInputEvent::PointerMotion { dx, dy }) => {
                if dx != 0 {
                    self.queue_event(InputEvent::new(EV_REL, REL_X, dx));
                    queued = true;
                }
                if dy != 0 {
                    self.queue_event(InputEvent::new(EV_REL, REL_Y, dy));
                    queued = true;
                }
            }
            (kind, HostInputEvent::PointerButton { button, pressed })
                if (kind == InputKind::RelativePointer && self.pointer_captured)
                    || (kind == InputKind::AbsolutePointer && !self.pointer_captured) =>
            {
                let code = match button {
                    0 => BTN_LEFT,
                    1 => BTN_RIGHT,
                    2 => BTN_MIDDLE,
                    3 => BTN_SIDE,
                    4 => BTN_EXTRA,
                    _ => return Ok(()),
                };
                self.queue_event(InputEvent::new(EV_KEY, code, i32::from(pressed)));
                queued = true;
            }
            (kind, HostInputEvent::PointerWheel { value, horizontal })
                if (kind == InputKind::RelativePointer && self.pointer_captured)
                    || (kind == InputKind::AbsolutePointer && !self.pointer_captured) =>
            {
                if value != 0 {
                    self.queue_event(InputEvent::new(EV_REL, REL_WHEEL, value));
                    queued = true;
                }
                if horizontal != 0 {
                    self.queue_event(InputEvent::new(EV_REL, REL_HWHEEL, horizontal));
                    queued = true;
                }
            }
            _ => {}
        }
        if queued {
            self.queue_event(InputEvent::new(EV_SYN, SYN_REPORT, 0));
            if trace_input_enabled() {
                eprintln!(
                    "LIMEN_INPUT_STAGE:virtio-input-queued:device={}:event={event:?}",
                    self.kind.name(),
                );
            }
            self.flush_events(memory)?;
        }
        Ok(())
    }

    fn config(&self) -> [u8; CONFIG_SIZE] {
        let mut config = [0_u8; CONFIG_SIZE];
        config[0] = self.config_select;
        config[1] = self.config_subsel;
        let payload = &mut config[8..];
        let size = match self.config_select {
            CFG_ID_NAME => copy_config(payload, self.kind.name().as_bytes()),
            CFG_ID_SERIAL => copy_config(payload, b"limen-virtio-input"),
            CFG_ID_DEVIDS => {
                payload[0..2].copy_from_slice(&0x06_u16.to_le_bytes());
                payload[2..4].copy_from_slice(&0x1af4_u16.to_le_bytes());
                payload[4..6].copy_from_slice(&self.kind.product().to_le_bytes());
                payload[6..8].copy_from_slice(&1_u16.to_le_bytes());
                8
            }
            CFG_EV_BITS => event_bitmap(self.kind, self.config_subsel, payload),
            CFG_PROP_BITS if self.kind == InputKind::AbsolutePointer => {
                payload[0] = 1; // INPUT_PROP_POINTER, not a touchscreen.
                1
            }
            CFG_ABS_INFO => abs_info(self.kind, self.config_subsel, payload),
            _ => 0,
        };
        config[2] = u8::try_from(size).expect("virtio-input config payload fits u8");
        config
    }

    fn write_config(&mut self, offset: u64, size: usize, value: u64) -> Result<()> {
        if size != 1 || !matches!(offset, 0 | 1) {
            bail!("virtio-input only permits byte writes to select and subsel");
        }
        let value = u8::try_from(value).context("virtio-input config byte does not fit u8")?;
        if offset == 0 {
            self.config_select = value;
        } else {
            self.config_subsel = value;
        }
        Ok(())
    }

    fn flush_events(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        // AppKit can deliver mouse/key events as soon as the host window is
        // created, before Linux has configured virtio-input. Buffer those
        // events until the guest marks the event queue ready; a later guest
        // queue notification will drain them normally.
        if !self.transport.queue_ready(EVENT_QUEUE)? {
            return Ok(());
        }
        while let Some(event) = self.pending.front() {
            let chain = self
                .transport
                .queue_mut(EVENT_QUEUE)?
                .pop_available(memory)?;
            let Some(chain) = chain else {
                break;
            };
            write_event(memory, &chain, event)?;
            self.pending.pop_delivered();
            let notify = self
                .transport
                .queue_mut(EVENT_QUEUE)?
                .add_used(memory, chain.head, 8)?;
            if trace_input_enabled() {
                eprintln!(
                    "LIMEN_INPUT_STAGE:virtio-input-delivered:device={}:type={}:code={}:value={}",
                    self.kind.name(),
                    event.event_type,
                    event.code,
                    event.value,
                );
            }
            if notify {
                self.transport.raise_used_interrupt();
            }
        }
        if self.pending.is_empty() {
            self.stalled = None;
        }
        Ok(())
    }

    fn consume_status(&mut self, memory: &mut impl GuestAddressSpace) -> Result<()> {
        loop {
            let chain = self
                .transport
                .queue_mut(STATUS_QUEUE)?
                .pop_available(memory)?;
            let Some(chain) = chain else {
                break;
            };
            let notify = self
                .transport
                .queue_mut(STATUS_QUEUE)?
                .add_used(memory, chain.head, 0)?;
            if notify {
                self.transport.raise_used_interrupt();
            }
        }
        Ok(())
    }
}

fn copy_config(target: &mut [u8], bytes: &[u8]) -> usize {
    let count = target.len().min(bytes.len());
    target[..count].copy_from_slice(&bytes[..count]);
    count
}

fn event_bitmap(kind: InputKind, event_type: u8, target: &mut [u8]) -> usize {
    if kind == InputKind::Keyboard && u16::from(event_type) == EV_KEY {
        // macOS key codes are translated to the standard Linux keyboard range
        // below. Advertising the whole conventional range keeps evdev/XKB from
        // discarding a translated key simply because it was not used by the
        // deterministic input smoke.
        for code in 1_u16..=KEYBOARD_MAX_CODE {
            let byte = usize::from(code / 8);
            if let Some(value) = target.get_mut(byte) {
                *value |= 1 << (code % 8);
            }
        }
        return usize::from(KEYBOARD_MAX_CODE / 8) + 1;
    }

    let codes: &[u16] = match (kind, u16::from(event_type)) {
        (_, EV_SYN) => &[SYN_REPORT],
        (InputKind::RelativePointer | InputKind::AbsolutePointer, EV_KEY) => {
            &[BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA]
        }
        (InputKind::RelativePointer, EV_REL) => &[REL_X, REL_Y, REL_WHEEL, REL_HWHEEL],
        (InputKind::AbsolutePointer, EV_REL) => &[REL_WHEEL, REL_HWHEEL],
        (InputKind::AbsolutePointer | InputKind::Gamepad, EV_ABS) => &[ABS_X, ABS_Y],
        (InputKind::Gamepad, EV_KEY) => &[BTN_SOUTH, BTN_EAST],
        _ => &[],
    };
    for code in codes {
        let byte = usize::from(*code / 8);
        if let Some(value) = target.get_mut(byte) {
            *value |= 1 << (*code % 8);
        }
    }
    codes
        .iter()
        .map(|code| usize::from(*code / 8) + 1)
        .max()
        .unwrap_or(0)
}

fn abs_info(kind: InputKind, axis: u8, target: &mut [u8]) -> usize {
    if kind == InputKind::AbsolutePointer && matches!(u16::from(axis), ABS_X | ABS_Y) {
        target[..20].fill(0);
        target[4..8].copy_from_slice(&32_767_i32.to_le_bytes());
        return 20;
    }
    if kind != InputKind::Gamepad || !matches!(u16::from(axis), ABS_X | ABS_Y) {
        return 0;
    }
    target[0..4].copy_from_slice(&(-32_768_i32).to_le_bytes());
    target[4..8].copy_from_slice(&32_767_i32.to_le_bytes());
    target[8..12].copy_from_slice(&0_i32.to_le_bytes());
    target[12..16].copy_from_slice(&128_i32.to_le_bytes());
    target[16..20].copy_from_slice(&1_i32.to_le_bytes());
    20
}

fn read_config(config: &[u8], offset: u64, size: usize) -> Result<u64> {
    if !matches!(size, 1 | 2 | 4) || !offset.is_multiple_of(size as u64) {
        bail!("invalid virtio-input config read: offset={offset:#x}, size={size}");
    }
    let start: usize = offset.try_into().context("input config offset overflow")?;
    let end = start
        .checked_add(size)
        .context("input config range overflow")?;
    let bytes = config
        .get(start..end)
        .context("virtio-input config read exceeds structure")?;
    let mut value = [0_u8; 8];
    value[..size].copy_from_slice(bytes);
    Ok(u64::from_le_bytes(value))
}

fn write_event(
    memory: &mut impl GuestAddressSpace,
    chain: &DescriptorChain,
    event: InputEvent,
) -> Result<()> {
    let descriptor = chain
        .descriptors
        .iter()
        .find(|descriptor| descriptor.writable && descriptor.length >= 8)
        .context("virtio-input event chain has no eight-byte writable descriptor")?;
    memory.write(descriptor.address, &event.bytes())
}

fn scripted_events(kind: InputKind) -> Vec<InputEvent> {
    let mut events = match kind {
        InputKind::Keyboard => vec![
            InputEvent::new(EV_KEY, KEY_A, 1),
            InputEvent::new(EV_SYN, SYN_REPORT, 0),
            InputEvent::new(EV_KEY, KEY_A, 0),
        ],
        InputKind::RelativePointer => vec![
            InputEvent::new(EV_REL, REL_X, 17),
            InputEvent::new(EV_REL, REL_Y, -9),
            InputEvent::new(EV_KEY, BTN_LEFT, 1),
            InputEvent::new(EV_SYN, SYN_REPORT, 0),
            InputEvent::new(EV_KEY, BTN_LEFT, 0),
        ],
        InputKind::Gamepad => vec![
            InputEvent::new(EV_ABS, ABS_X, 1234),
            InputEvent::new(EV_ABS, ABS_Y, -2345),
            InputEvent::new(EV_KEY, BTN_SOUTH, 1),
            InputEvent::new(EV_SYN, SYN_REPORT, 0),
            InputEvent::new(EV_KEY, BTN_SOUTH, 0),
        ],
        InputKind::AbsolutePointer => vec![
            InputEvent::new(EV_ABS, ABS_X, 16_384),
            InputEvent::new(EV_ABS, ABS_Y, 16_384),
        ],
    };
    events.push(InputEvent::new(EV_SYN, SYN_REPORT, 0));
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoAccessMemory;

    impl GuestAddressSpace for NoAccessMemory {
        fn read(&self, _address: u64, _bytes: &mut [u8]) -> Result<()> {
            panic!("early input buffering must not read guest memory")
        }

        fn write(&mut self, _address: u64, _bytes: &[u8]) -> Result<()> {
            panic!("early input buffering must not write guest memory")
        }
    }

    #[test]
    fn buffers_host_input_until_event_queue_is_ready() {
        let mut device = InputDevice::new(InputKind::Keyboard);
        let mut memory = NoAccessMemory;
        device
            .inject_host_event(
                HostInputEvent::Key {
                    code: KEY_A,
                    value: 1,
                },
                &mut memory,
            )
            .unwrap();

        assert_eq!(device.pending.len(), 2);
    }

    #[test]
    fn advertises_relative_pointer_capabilities() {
        let mut device = InputDevice::new(InputKind::RelativePointer);
        device.config_select = CFG_EV_BITS;
        device.config_subsel = u8::try_from(EV_REL).unwrap();
        let config = device.config();
        assert_eq!(config[2], 2);
        assert_eq!(config[8] & 0b11, 0b11);
        assert_eq!(config[9] & 1, 1);
    }

    #[test]
    fn gamepad_is_created_only_for_explicit_device_smoke() {
        for scripted in [false, true] {
            let devices = InputDevice::for_guest(scripted);
            assert_eq!(devices[2].is_some(), scripted);
            assert_eq!(
                devices[3].as_ref().unwrap().kind,
                InputKind::AbsolutePointer
            );
            assert_eq!(
                devices.iter().flatten().count(),
                if scripted { 4 } else { 3 }
            );
        }
    }

    #[test]
    fn both_pointers_advertise_side_buttons_and_horizontal_wheel() {
        for kind in [InputKind::RelativePointer, InputKind::AbsolutePointer] {
            let mut keys = [0; 128];
            event_bitmap(kind, u8::try_from(EV_KEY).unwrap(), &mut keys);
            for code in [BTN_SIDE, BTN_EXTRA] {
                assert_ne!(keys[usize::from(code / 8)] & (1 << (code % 8)), 0);
            }
            let mut axes = [0; 128];
            event_bitmap(kind, u8::try_from(EV_REL).unwrap(), &mut axes);
            assert_ne!(
                axes[usize::from(REL_HWHEEL / 8)] & (1 << (REL_HWHEEL % 8)),
                0
            );
        }
    }

    #[test]
    fn side_button_edges_and_both_wheel_axes_reach_only_the_active_pointer() {
        for captured in [false, true] {
            for kind in [InputKind::RelativePointer, InputKind::AbsolutePointer] {
                let mut device = InputDevice::new(kind);
                let mut memory = NoAccessMemory;
                device
                    .inject_host_event(HostInputEvent::PointerMode { captured }, &mut memory)
                    .unwrap();
                for button in [3, 4] {
                    for pressed in [true, false] {
                        device
                            .inject_host_event(
                                HostInputEvent::PointerButton { button, pressed },
                                &mut memory,
                            )
                            .unwrap();
                    }
                }
                device
                    .inject_host_event(
                        HostInputEvent::PointerWheel {
                            value: -2,
                            horizontal: 3,
                        },
                        &mut memory,
                    )
                    .unwrap();
                let events: Vec<_> = device
                    .pending
                    .iter()
                    .map(|e| (e.event_type, e.code, e.value))
                    .collect();
                if captured == (kind == InputKind::RelativePointer) {
                    assert_eq!(
                        events,
                        [
                            (EV_KEY, BTN_SIDE, 1),
                            (EV_SYN, SYN_REPORT, 0),
                            (EV_KEY, BTN_SIDE, 0),
                            (EV_SYN, SYN_REPORT, 0),
                            (EV_KEY, BTN_EXTRA, 1),
                            (EV_SYN, SYN_REPORT, 0),
                            (EV_KEY, BTN_EXTRA, 0),
                            (EV_SYN, SYN_REPORT, 0),
                            (EV_REL, REL_WHEEL, -2),
                            (EV_REL, REL_HWHEEL, 3),
                            (EV_SYN, SYN_REPORT, 0),
                        ]
                    );
                } else {
                    assert!(events.is_empty());
                }
            }
        }
    }

    #[test]
    fn gamepad_axes_have_signed_ranges() {
        let mut device = InputDevice::new(InputKind::Gamepad);
        device.config_select = CFG_ABS_INFO;
        device.config_subsel = u8::try_from(ABS_X).unwrap();
        let config = device.config();
        assert_eq!(config[2], 20);
        assert_eq!(
            i32::from_le_bytes(config[8..12].try_into().unwrap()),
            -32_768
        );
        assert_eq!(
            i32::from_le_bytes(config[12..16].try_into().unwrap()),
            32_767
        );
    }

    #[test]
    fn desktop_pointer_advertises_pointer_property_and_normalized_axes() {
        let mut device = InputDevice::new(InputKind::AbsolutePointer);
        device.config_select = CFG_PROP_BITS;
        assert_eq!(device.config()[8] & 1, 1);
        device.config_select = CFG_ABS_INFO;
        for axis in [ABS_X, ABS_Y] {
            device.config_subsel = u8::try_from(axis).unwrap();
            let config = device.config();
            assert_eq!(config[2], 20);
            assert_eq!(i32::from_le_bytes(config[8..12].try_into().unwrap()), 0);
            assert_eq!(
                i32::from_le_bytes(config[12..16].try_into().unwrap()),
                32767
            );
        }
    }

    #[test]
    fn desktop_positions_reach_both_screen_edges_without_relative_motion() {
        let mut device = InputDevice::new(InputKind::AbsolutePointer);
        let mut memory = NoAccessMemory;
        device
            .inject_host_event(HostInputEvent::PointerMode { captured: false }, &mut memory)
            .unwrap();
        for (x, y) in [(0, 0), (32767, 32767)] {
            device
                .inject_host_event(HostInputEvent::PointerAbsolute { x, y }, &mut memory)
                .unwrap();
        }
        let events: Vec<_> = device
            .pending
            .iter()
            .map(|e| (e.event_type, e.code, e.value))
            .collect();
        assert_eq!(
            events,
            vec![
                (EV_ABS, ABS_X, 0),
                (EV_ABS, ABS_Y, 0),
                (EV_SYN, SYN_REPORT, 0),
                (EV_ABS, ABS_X, 32767),
                (EV_ABS, ABS_Y, 32767),
                (EV_SYN, SYN_REPORT, 0),
            ]
        );
    }

    #[test]
    fn capture_routes_clicks_to_exactly_one_pointer_device() {
        for captured in [false, true] {
            for kind in [InputKind::RelativePointer, InputKind::AbsolutePointer] {
                let mut device = InputDevice::new(kind);
                let mut memory = NoAccessMemory;
                device
                    .inject_host_event(HostInputEvent::PointerMode { captured }, &mut memory)
                    .unwrap();
                for pressed in [true, false] {
                    device
                        .inject_host_event(
                            HostInputEvent::PointerButton { button: 0, pressed },
                            &mut memory,
                        )
                        .unwrap();
                }
                let active = captured == (kind == InputKind::RelativePointer);
                assert_eq!(device.pending.len(), if active { 4 } else { 0 });
            }
        }
    }

    fn pending_events(device: &InputDevice) -> Vec<(u16, u16, i32)> {
        device
            .pending
            .iter()
            .map(|e| (e.event_type, e.code, e.value))
            .collect()
    }

    #[test]
    fn capture_switch_releases_a_button_held_on_the_old_pointer() {
        let mut device = InputDevice::new(InputKind::RelativePointer);
        let mut memory = NoAccessMemory;
        device
            .inject_host_event(
                HostInputEvent::PointerButton {
                    button: 0,
                    pressed: true,
                },
                &mut memory,
            )
            .unwrap();
        // Capture ends; the matching release would now route to the
        // absolute pointer, so this device must release on its own.
        device
            .inject_host_event(HostInputEvent::PointerMode { captured: false }, &mut memory)
            .unwrap();
        assert_eq!(
            pending_events(&device),
            [
                (EV_KEY, BTN_LEFT, 1),
                (EV_SYN, SYN_REPORT, 0),
                (EV_KEY, BTN_LEFT, 0),
                (EV_SYN, SYN_REPORT, 0),
            ]
        );
    }

    #[test]
    fn release_all_releases_held_keys_once() {
        let mut device = InputDevice::new(InputKind::Keyboard);
        let mut memory = NoAccessMemory;
        for event in [
            HostInputEvent::Key {
                code: KEY_A,
                value: 1,
            },
            HostInputEvent::ReleaseAll,
            HostInputEvent::ReleaseAll,
        ] {
            device.inject_host_event(event, &mut memory).unwrap();
        }
        assert_eq!(
            pending_events(&device),
            [
                (EV_KEY, KEY_A, 1),
                (EV_SYN, SYN_REPORT, 0),
                (EV_KEY, KEY_A, 0),
                (EV_SYN, SYN_REPORT, 0),
            ]
        );
    }

    #[test]
    fn keyboard_ignores_codes_it_does_not_advertise() {
        let mut device = InputDevice::new(InputKind::Keyboard);
        let mut memory = NoAccessMemory;
        for code in [0, KEYBOARD_MAX_CODE + 1, u16::MAX] {
            device
                .inject_host_event(HostInputEvent::Key { code, value: 1 }, &mut memory)
                .unwrap();
        }
        assert!(pending_events(&device).is_empty());
    }

    #[test]
    fn stalled_guest_cannot_grow_the_backlog_without_limit() {
        let mut device = InputDevice::new(InputKind::RelativePointer);
        let mut memory = NoAccessMemory;
        for _ in 0..50_000 {
            device
                .inject_host_event(HostInputEvent::PointerMotion { dx: 1, dy: -1 }, &mut memory)
                .unwrap();
        }
        assert!(device.pending.len() <= crate::input_state::MAX_PENDING_EVENTS);
        assert!(device.stalled.is_some());
    }
}
