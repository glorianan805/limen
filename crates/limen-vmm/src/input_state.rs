//! Bounded, reconcilable host-input queue for one virtio-input device.
//!
//! Host input is queued until the guest posts event buffers. A stalled guest
//! must not grow this backlog without limit, and dropping events must never
//! leave a key or button logically held (VM-07). The queue therefore keeps
//! two device states:
//!
//! - `delivered`: what the guest has consumed, updated only as each event is
//!   written into a guest buffer and returned on the used ring;
//! - `desired`: the host's authoritative state, including queued events.
//!
//! When the backlog exceeds [`MAX_PENDING_EVENTS`], replaceable motion is
//! coalesced first; every key/button transition and the position preceding
//! it is kept. If that is not enough, the backlog is replaced by one
//! reconciliation frame that moves the guest from `delivered` to `desired`
//! (releases, presses, latest absolute position, summed relative motion).
//! Its size is bounded by the number of distinct codes, not by how long the
//! guest stalled. This module has no virtio or macOS dependency so it can be
//! tested on any host.

use std::collections::VecDeque;

pub(crate) const EV_SYN: u16 = 0;
pub(crate) const EV_KEY: u16 = 1;
pub(crate) const EV_REL: u16 = 2;
pub(crate) const EV_ABS: u16 = 3;
pub(crate) const SYN_REPORT: u16 = 0;

/// Linux `KEY_CNT`: key and button codes at or above this are not evdev
/// keys, so they are never tracked as held.
const KEY_CODE_LIMIT: usize = 0x300;
/// Linux `ABS_CNT`.
const ABS_CODE_LIMIT: usize = 0x40;
/// Linux `REL_CNT`.
const REL_CODE_LIMIT: usize = 0x10;

/// Per-device backlog limit. A reconciliation frame holds at most
/// `KEY_CODE_LIMIT + ABS_CODE_LIMIT + REL_CODE_LIMIT + 1` events, which fits.
pub(crate) const MAX_PENDING_EVENTS: usize = 1024;
/// After coalescing, reconcile unless the backlog dropped to this level, so a
/// saturated queue does not rescan itself on every new event.
const COMPACTED_TARGET: usize = MAX_PENDING_EVENTS / 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InputEvent {
    pub(crate) event_type: u16,
    pub(crate) code: u16,
    pub(crate) value: i32,
}

impl InputEvent {
    pub(crate) const fn new(event_type: u16, code: u16, value: i32) -> Self {
        Self {
            event_type,
            code,
            value,
        }
    }

    pub(crate) fn bytes(self) -> [u8; 8] {
        let mut bytes = [0_u8; 8];
        bytes[0..2].copy_from_slice(&self.event_type.to_le_bytes());
        bytes[2..4].copy_from_slice(&self.code.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.value.to_le_bytes());
        bytes
    }

    fn is_motion(self) -> bool {
        matches!(self.event_type, EV_REL | EV_ABS | EV_SYN)
    }
}

/// What the queue did to stay within its bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Overflow {
    /// Adjacent motion-only frames were merged; no transition was lost.
    Coalesced,
    /// The backlog was replaced by a state reconciliation frame.
    Reconciled,
}

#[derive(Clone, PartialEq, Eq)]
struct DeviceState {
    keys: [u64; KEY_CODE_LIMIT / 64],
    abs: [Option<i32>; ABS_CODE_LIMIT],
}

impl Default for DeviceState {
    fn default() -> Self {
        Self {
            keys: [0; KEY_CODE_LIMIT / 64],
            abs: [None; ABS_CODE_LIMIT],
        }
    }
}

impl std::fmt::Debug for DeviceState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeviceState")
            .field("keys", &self.held().collect::<Vec<_>>())
            .field(
                "abs",
                &self
                    .abs
                    .iter()
                    .enumerate()
                    .filter_map(|(code, value)| value.map(|value| (code, value)))
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl DeviceState {
    fn is_held(&self, code: u16) -> bool {
        let code = usize::from(code);
        code < KEY_CODE_LIMIT && self.keys[code / 64] & (1 << (code % 64)) != 0
    }

    fn held(&self) -> impl Iterator<Item = u16> + '_ {
        (0..KEY_CODE_LIMIT).filter_map(|code| {
            let code = u16::try_from(code).expect("key code limit fits u16");
            self.is_held(code).then_some(code)
        })
    }

    fn apply(&mut self, event: InputEvent) {
        let code = usize::from(event.code);
        match event.event_type {
            // 0 is release, 1 is press; 2 (autorepeat) does not change state.
            EV_KEY if code < KEY_CODE_LIMIT => match event.value {
                0 => self.keys[code / 64] &= !(1 << (code % 64)),
                1 => self.keys[code / 64] |= 1 << (code % 64),
                _ => {}
            },
            EV_ABS if code < ABS_CODE_LIMIT => self.abs[code] = Some(event.value),
            _ => {}
        }
    }
}

/// Coalesced motion of one or more motion-only frames.
#[derive(Default)]
struct Motion {
    rel: Vec<(u16, i32)>,
    abs: Vec<(u16, i32)>,
}

impl Motion {
    fn absorb(&mut self, event: InputEvent) {
        let (list, add) = match event.event_type {
            EV_REL => (&mut self.rel, true),
            EV_ABS => (&mut self.abs, false),
            _ => return,
        };
        if let Some((_, value)) = list.iter_mut().find(|(code, _)| *code == event.code) {
            *value = if add {
                value.saturating_add(event.value)
            } else {
                event.value
            };
        } else {
            list.push((event.code, event.value));
        }
    }

    fn is_empty(&self) -> bool {
        self.rel.iter().all(|(_, value)| *value == 0) && self.abs.is_empty()
    }

    /// Emit position before relative motion; the caller adds `SYN_REPORT`.
    fn drain_into(&mut self, output: &mut VecDeque<InputEvent>) {
        for (code, value) in self.abs.drain(..) {
            output.push_back(InputEvent::new(EV_ABS, code, value));
        }
        for (code, value) in self.rel.drain(..) {
            if value != 0 {
                output.push_back(InputEvent::new(EV_REL, code, value));
            }
        }
    }

    fn flush_frame(&mut self, output: &mut VecDeque<InputEvent>) {
        if self.is_empty() {
            self.rel.clear();
            return;
        }
        self.drain_into(output);
        output.push_back(InputEvent::new(EV_SYN, SYN_REPORT, 0));
    }
}

#[derive(Default)]
pub(crate) struct InputQueue {
    pending: VecDeque<InputEvent>,
    delivered: DeviceState,
    desired: DeviceState,
}

impl InputQueue {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(crate) fn front(&self) -> Option<InputEvent> {
        self.pending.front().copied()
    }

    #[cfg(test)]
    pub(crate) fn iter(&self) -> impl Iterator<Item = &InputEvent> {
        self.pending.iter()
    }

    /// The guest consumed the front event (it was written to a guest buffer
    /// and returned on the used ring).
    pub(crate) fn pop_delivered(&mut self) -> Option<InputEvent> {
        let event = self.pending.pop_front()?;
        self.delivered.apply(event);
        Some(event)
    }

    /// Queue one host event, keeping the backlog bounded.
    pub(crate) fn push(&mut self, event: InputEvent) -> Option<Overflow> {
        self.desired.apply(event);
        self.pending.push_back(event);
        if self.pending.len() <= MAX_PENDING_EVENTS {
            return None;
        }
        self.coalesce();
        if self.pending.len() <= COMPACTED_TARGET {
            return Some(Overflow::Coalesced);
        }
        self.reconcile();
        Some(Overflow::Reconciled)
    }

    /// Release every key/button the host currently holds (focus loss, pause,
    /// pointer-route change). Returns whether anything was queued.
    pub(crate) fn release_all(&mut self) -> (bool, Option<Overflow>) {
        let held: Vec<u16> = self.desired.held().collect();
        let mut overflow = None;
        for code in &held {
            overflow = self.push(InputEvent::new(EV_KEY, *code, 0)).or(overflow);
        }
        if !held.is_empty() {
            overflow = self
                .push(InputEvent::new(EV_SYN, SYN_REPORT, 0))
                .or(overflow);
        }
        (!held.is_empty(), overflow)
    }

    /// The guest driver reset the device: it forgot every event and state,
    /// so neither the backlog nor any held code survives.
    pub(crate) fn reset(&mut self) {
        self.pending.clear();
        self.delivered = DeviceState::default();
        self.desired = DeviceState::default();
    }

    /// Merge adjacent motion-only frames. Frames carrying a key or button
    /// transition (or any non-motion event) are kept verbatim, preceded by
    /// the latest motion before them, so a click still lands where it did.
    fn coalesce(&mut self) {
        let mut output = VecDeque::with_capacity(self.pending.len());
        let mut motion = Motion::default();
        let mut frame = Vec::new();
        let mut frame_has_transition = false;
        for event in self.pending.drain(..) {
            frame_has_transition |= !event.is_motion();
            frame.push(event);
            if event.event_type != EV_SYN || event.code != SYN_REPORT {
                continue;
            }
            if frame_has_transition {
                motion.flush_frame(&mut output);
                output.extend(frame.drain(..));
            } else {
                for event in frame.drain(..) {
                    motion.absorb(event);
                }
            }
            frame_has_transition = false;
        }
        motion.flush_frame(&mut output);
        // A trailing frame without SYN_REPORT is still being assembled.
        output.extend(frame);
        self.pending = output;
    }

    /// Replace the backlog with one frame that brings the guest from what it
    /// consumed to the host's current state.
    fn reconcile(&mut self) {
        let mut motion = Motion::default();
        for event in self.pending.drain(..) {
            if event.event_type == EV_REL && usize::from(event.code) < REL_CODE_LIMIT {
                motion.absorb(event);
            }
        }
        for (code, value) in self.desired.abs.iter().enumerate() {
            if let Some(value) = *value
                && self.delivered.abs[code] != Some(value)
            {
                let code = u16::try_from(code).expect("abs code limit fits u16");
                motion.absorb(InputEvent::new(EV_ABS, code, value));
            }
        }
        let mut output = VecDeque::new();
        motion.drain_into(&mut output);
        for code in self.delivered.held() {
            if !self.desired.is_held(code) {
                output.push_back(InputEvent::new(EV_KEY, code, 0));
            }
        }
        for code in self.desired.held() {
            if !self.delivered.is_held(code) {
                output.push_back(InputEvent::new(EV_KEY, code, 1));
            }
        }
        if !output.is_empty() {
            output.push_back(InputEvent::new(EV_SYN, SYN_REPORT, 0));
        }
        self.pending = output;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_A: u16 = 30;
    const KEY_B: u16 = 48;
    const BTN_LEFT: u16 = 0x110;
    const REL_X: u16 = 0;
    const REL_Y: u16 = 1;
    const ABS_X: u16 = 0;

    fn key(code: u16, value: i32) -> [InputEvent; 2] {
        [
            InputEvent::new(EV_KEY, code, value),
            InputEvent::new(EV_SYN, SYN_REPORT, 0),
        ]
    }

    fn motion(dx: i32) -> [InputEvent; 2] {
        [
            InputEvent::new(EV_REL, REL_X, dx),
            InputEvent::new(EV_SYN, SYN_REPORT, 0),
        ]
    }

    /// Push events and report the most severe overflow they caused.
    fn push_all(
        queue: &mut InputQueue,
        events: impl IntoIterator<Item = InputEvent>,
    ) -> Option<Overflow> {
        let mut worst = None;
        for event in events {
            match queue.push(event) {
                Some(Overflow::Reconciled) => worst = Some(Overflow::Reconciled),
                Some(Overflow::Coalesced) if worst.is_none() => worst = Some(Overflow::Coalesced),
                _ => {}
            }
            assert!(queue.len() <= MAX_PENDING_EVENTS);
        }
        worst
    }

    /// Deliver everything and check the guest ends where the host is.
    fn drain_and_check(queue: &mut InputQueue) -> Vec<InputEvent> {
        let mut delivered = Vec::new();
        while let Some(event) = queue.pop_delivered() {
            delivered.push(event);
        }
        assert_eq!(queue.delivered, queue.desired);
        delivered
    }

    fn transitions(events: &[InputEvent]) -> Vec<(u16, i32)> {
        events
            .iter()
            .filter(|event| event.event_type == EV_KEY)
            .map(|event| (event.code, event.value))
            .collect()
    }

    fn rel_sum(events: &[InputEvent], code: u16) -> i64 {
        events
            .iter()
            .filter(|event| event.event_type == EV_REL && event.code == code)
            .map(|event| i64::from(event.value))
            .sum()
    }

    #[test]
    fn release_all_releases_only_held_codes_then_syncs() {
        let mut queue = InputQueue::default();
        assert_eq!(queue.release_all(), (false, None));
        push_all(&mut queue, key(KEY_A, 1));
        push_all(&mut queue, key(KEY_B, 1));
        push_all(&mut queue, key(KEY_B, 0));
        push_all(&mut queue, key(BTN_LEFT, 1));
        drain_and_check(&mut queue);
        assert_eq!(queue.release_all(), (true, None));
        let released = drain_and_check(&mut queue);
        assert_eq!(
            released,
            [
                InputEvent::new(EV_KEY, KEY_A, 0),
                InputEvent::new(EV_KEY, BTN_LEFT, 0),
                InputEvent::new(EV_SYN, SYN_REPORT, 0),
            ]
        );
        assert_eq!(queue.release_all(), (false, None));
    }

    #[test]
    fn autorepeat_does_not_change_held_state() {
        let mut queue = InputQueue::default();
        push_all(&mut queue, key(KEY_A, 2));
        drain_and_check(&mut queue);
        assert_eq!(queue.release_all(), (false, None));
    }

    #[test]
    fn motion_flood_stays_bounded_and_keeps_total_motion() {
        let mut queue = InputQueue::default();
        let mut overflowed = false;
        for _ in 0..100_000 {
            overflowed |= push_all(&mut queue, motion(3)).is_some();
        }
        assert!(overflowed);
        let delivered = drain_and_check(&mut queue);
        assert_eq!(rel_sum(&delivered, REL_X), 300_000);
    }

    #[test]
    fn coalescing_keeps_every_transition_and_the_position_before_it() {
        let mut queue = InputQueue::default();
        let mut expected = Vec::new();
        let mut overflows = Vec::new();
        for round in 0..40 {
            for step in 0..30 {
                overflows.extend(push_all(
                    &mut queue,
                    [
                        InputEvent::new(EV_ABS, ABS_X, round * 100 + step),
                        InputEvent::new(EV_REL, REL_Y, 1),
                        InputEvent::new(EV_SYN, SYN_REPORT, 0),
                    ],
                ));
            }
            overflows.extend(push_all(
                &mut queue,
                key(BTN_LEFT, 1).into_iter().chain(key(BTN_LEFT, 0)),
            ));
            expected.push((BTN_LEFT, 1));
            expected.push((BTN_LEFT, 0));
        }
        assert!(!overflows.is_empty());
        assert!(
            overflows
                .iter()
                .all(|overflow| *overflow == Overflow::Coalesced)
        );
        let delivered = drain_and_check(&mut queue);
        assert_eq!(transitions(&delivered), expected);
        assert_eq!(rel_sum(&delivered, REL_Y), 40 * 30);
        // Each click is still preceded by its round's last absolute sample.
        for (round, index) in delivered
            .iter()
            .enumerate()
            .filter(|(_, event)| event.event_type == EV_KEY && event.value == 1)
            .map(|(index, _)| index)
            .enumerate()
        {
            let position = delivered[..index]
                .iter()
                .rev()
                .find(|event| event.event_type == EV_ABS)
                .unwrap();
            assert_eq!(position.value, i32::try_from(round).unwrap() * 100 + 29);
        }
    }

    #[test]
    fn transition_flood_reconciles_to_the_host_state() {
        let mut queue = InputQueue::default();
        // The guest consumed a press of A and B; the host later released A.
        push_all(&mut queue, key(KEY_A, 1));
        push_all(&mut queue, key(KEY_B, 1));
        drain_and_check(&mut queue);
        push_all(&mut queue, key(KEY_A, 0));
        let mut reconciled = false;
        for round in 0..2_000 {
            let code = 2 + u16::try_from(round % 20).unwrap();
            reconciled |= push_all(&mut queue, key(code, 1).into_iter().chain(key(code, 0)))
                == Some(Overflow::Reconciled);
        }
        // A key still held at the end must reach the guest as held.
        push_all(&mut queue, key(BTN_LEFT, 1));
        assert!(reconciled);
        let delivered = drain_and_check(&mut queue);
        assert!(transitions(&delivered).contains(&(KEY_A, 0)));
        assert!(queue.delivered.is_held(KEY_B));
        assert!(queue.delivered.is_held(BTN_LEFT));
        assert!(!queue.delivered.is_held(KEY_A));
        assert_eq!(queue.delivered.held().count(), 2);
    }

    #[test]
    fn release_all_during_a_stall_cannot_leave_a_key_held() {
        let mut queue = InputQueue::default();
        push_all(&mut queue, key(KEY_A, 1));
        drain_and_check(&mut queue);
        // The guest stops draining; a flood arrives, then focus is lost.
        for _ in 0..5_000 {
            push_all(&mut queue, key(KEY_B, 1));
            push_all(&mut queue, motion(1));
        }
        queue.release_all();
        drain_and_check(&mut queue);
        assert_eq!(queue.delivered.held().count(), 0);
    }

    #[test]
    fn reset_forgets_backlog_and_held_state() {
        let mut queue = InputQueue::default();
        push_all(&mut queue, key(KEY_A, 1));
        drain_and_check(&mut queue);
        push_all(&mut queue, key(KEY_B, 1));
        queue.reset();
        assert_eq!(queue.len(), 0);
        assert_eq!(queue.release_all(), (false, None));
    }

    #[test]
    fn out_of_range_codes_are_never_tracked() {
        let mut queue = InputQueue::default();
        push_all(&mut queue, key(u16::MAX, 1));
        push_all(
            &mut queue,
            [
                InputEvent::new(EV_ABS, u16::MAX, 5),
                InputEvent::new(EV_SYN, 0, 0),
            ],
        );
        drain_and_check(&mut queue);
        assert_eq!(queue.release_all(), (false, None));
    }
}
