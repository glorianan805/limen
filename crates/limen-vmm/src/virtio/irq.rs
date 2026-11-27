//! One virtio-mmio interrupt line.
//!
//! `InterruptStatus` and the level of the device's interrupt change together
//! under one lock, so the vCPU that takes the interrupt can read and
//! acknowledge it on its own thread while the device raises it from another.
//! Publishing the level only on a change also keeps the device loop from
//! re-sending an unchanged level to the interrupt controller.

use std::{
    fmt,
    sync::{Mutex, MutexGuard, PoisonError},
};

/// Receives the new level whenever the line changes.
pub(crate) type LevelSink = Box<dyn Fn(bool) + Send + Sync>;

#[derive(Default)]
pub(crate) struct InterruptLine {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    status: u32,
    level: bool,
    sink: Option<LevelSink>,
}

impl InterruptLine {
    /// Connect the line to its interrupt and publish the current level.
    pub(crate) fn bind(&self, sink: LevelSink) {
        let mut state = self.lock();
        sink(state.level);
        state.sink = Some(sink);
    }

    pub(crate) fn status(&self) -> u32 {
        self.lock().status
    }

    pub(crate) fn raise(&self, bits: u32) {
        let mut state = self.lock();
        state.status |= bits;
        state.publish();
    }

    pub(crate) fn acknowledge(&self, bits: u32) {
        let mut state = self.lock();
        state.status &= !bits;
        state.publish();
    }

    pub(crate) fn clear(&self) {
        self.acknowledge(u32::MAX);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state is two plain words; a panicking sink cannot tear it.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn publish(&mut self) {
        let level = self.status != 0;
        if level != self.level {
            self.level = level;
            if let Some(sink) = &self.sink {
                sink(level);
            }
        }
    }
}

impl fmt::Debug for InterruptLine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.lock();
        formatter
            .debug_struct("InterruptLine")
            .field("status", &state.status)
            .field("level", &state.level)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    fn recorded() -> (InterruptLine, Arc<Mutex<Vec<bool>>>) {
        let line = InterruptLine::default();
        let levels = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&levels);
        line.bind(Box::new(move |level| sink.lock().unwrap().push(level)));
        (line, levels)
    }

    #[test]
    fn publishes_only_level_changes() {
        let (line, levels) = recorded();
        line.raise(1);
        line.raise(1);
        line.raise(2);
        line.acknowledge(1);
        assert_eq!(line.status(), 2);
        line.acknowledge(2);
        line.acknowledge(2);
        assert_eq!(*levels.lock().unwrap(), [false, true, false]);
    }

    #[test]
    fn binding_publishes_an_interrupt_raised_earlier() {
        let line = InterruptLine::default();
        line.raise(1);
        let levels = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&levels);
        line.bind(Box::new(move |level| sink.lock().unwrap().push(level)));
        line.clear();
        assert_eq!(*levels.lock().unwrap(), [true, false]);
    }

    #[test]
    fn concurrent_raise_and_acknowledge_leave_level_matching_status() {
        let line = Arc::new(InterruptLine::default());
        let level = Arc::new(AtomicUsize::new(0));
        let sink = Arc::clone(&level);
        line.bind(Box::new(move |asserted| {
            sink.store(usize::from(asserted), Ordering::SeqCst);
        }));
        let raiser = {
            let line = Arc::clone(&line);
            std::thread::spawn(move || {
                for _ in 0..20_000 {
                    line.raise(1);
                }
            })
        };
        for _ in 0..20_000 {
            line.acknowledge(1);
        }
        raiser.join().unwrap();
        assert_eq!(
            level.load(Ordering::SeqCst),
            usize::from(line.status() != 0)
        );
    }
}
