//! Timer precision of VMM threads on the Mac.
//!
//! macOS delivers a thread's timed waits late by a share of the interval
//! that depends on the thread's latency tier: measured on an M5 Max, a 1 ms
//! wait overshoots by 250 to 500 µs and a 16 ms wait by 3 to 6 ms at the
//! default tier, and by about half that at tier 0. A halted vCPU waits for
//! its next guest timer inside Hypervisor.framework on its own thread, so
//! the guest sees the same lateness on every timer that wakes an idle CPU.
//! Only realtime threads are exempt, and a vCPU cannot be one.

use std::time::{Duration, Instant};

// <mach/thread_policy.h>, <mach/task_policy.h>
const THREAD_LATENCY_QOS_POLICY: u32 = 7;
const LATENCY_QOS_TIER_0: i32 = (0xFF << 16) | 1;

#[allow(unsafe_code)]
unsafe extern "C" {
    fn mach_thread_self() -> u32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    static mach_task_self_: u32;
    fn thread_policy_set(thread: u32, flavor: u32, policy: *mut i32, count: u32) -> i32;
}

/// Ask for the least timer coalescing macOS gives a non-realtime thread.
/// Priority is unchanged. Returns the Mach error on failure.
#[allow(unsafe_code)]
pub(crate) fn request_precise_thread_timers() -> Result<(), i32> {
    let mut tier = LATENCY_QOS_TIER_0;
    // SAFETY: The policy is one word that outlives the call, and the thread
    // port reference taken here is released before returning.
    let result = unsafe {
        let thread = mach_thread_self();
        let result = thread_policy_set(thread, THREAD_LATENCY_QOS_POLICY, &raw mut tier, 1);
        let _ = mach_port_deallocate(mach_task_self_, thread);
        result
    };
    if result == 0 { Ok(()) } else { Err(result) }
}

/// Average overshoot of timed sleeps of 100 µs, 1 ms and 4 ms on the calling
/// thread. Takes about 50 ms; for diagnostics only.
pub(crate) fn sleep_overshoot() -> [Duration; 3] {
    [(100, 16), (1_000, 12), (4_000, 6)].map(|(micros, count)| {
        let requested = Duration::from_micros(micros);
        let started = Instant::now();
        for _ in 0..count {
            std::thread::sleep(requested);
        }
        (started.elapsed() / count).saturating_sub(requested)
    })
}
