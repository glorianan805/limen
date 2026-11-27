/// Incremental serial detection of boot setup failures and kernel panics.
/// Once the desktop is ready, workload/service markers cannot end Linux.
/// Serial text has no trustworthy PID provenance; keep the boot allowlist
/// restricted to setup, rather than accepting every application's FAILED tag.
#[derive(Default)]
pub(crate) struct GuestFailureMonitor {
    line: Vec<u8>,
    pub(crate) failure: Option<String>,
    pub(crate) panicked: bool,
    desktop_ready: bool,
}

impl GuestFailureMonitor {
    pub(crate) fn push(&mut self, byte: u8) {
        if byte != b'\n' {
            if self.line.len() < 4096 {
                self.line.push(byte);
            }
            return;
        }
        let line = String::from_utf8_lossy(&self.line);
        let line = line.trim().trim_start_matches("\u{1b}[0m");
        self.desktop_ready |= line == "LIMEN_LINUX_SHELL_READY";
        let kernel_message = line
            .strip_prefix('[')
            .and_then(|rest| rest.split_once(']'))
            .filter(|(timestamp, _)| timestamp.trim().parse::<f64>().is_ok())
            .map_or(line, |(_, message)| message.trim_start());
        self.panicked |= kernel_message.starts_with("Kernel panic - not syncing:");
        let fatal = self.panicked
            || (!self.desktop_ready
                && [
                    "LIMEN_RUNTIME_INIT_FAILED",
                    "LIMEN_RUNTIME_SHUTDOWN_FAILED",
                    "LIMEN_RUNTIME_POWEROFF_RETURNED",
                    "LIMEN_LINUX_SHELL_FAILED",
                    "LIMEN_GRAPHICS_CACHE_FAILED",
                    "LIMEN_FEX_CACHE_FAILED",
                    "LIMEN_FEX_ORDERING_FAILED",
                    "LIMEN_MEMORY_FAILED",
                ]
                .iter()
                .any(|prefix| {
                    line == *prefix
                        || line
                            .strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with(':'))
                }));
        if fatal && self.failure.is_none() {
            self.failure = Some(line.to_owned());
        }
        self.line.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_rejection_is_terminal_and_chatter_cannot_replace_it() {
        let mut monitor = GuestFailureMonitor::default();
        let reason = "LIMEN_LINUX_SHELL_FAILED:graphics-profile-rejected";
        for byte in format!("{reason}\r\nmore output\nLIMEN_RUNTIME_INIT_FAILED:exit=2\n").bytes() {
            monitor.push(byte);
        }
        assert_eq!(monitor.failure.as_deref(), Some(reason));
        assert!(!monitor.panicked);
    }

    #[test]
    fn panic_after_a_rejection_is_still_detected() {
        let mut monitor = GuestFailureMonitor::default();
        for byte in b"LIMEN_RUNTIME_INIT_FAILED:exit=2\n[ 1.2] Kernel panic - not syncing: Attempted to kill init!\n" {
            monitor.push(*byte);
        }
        assert!(monitor.panicked);
        assert_eq!(
            monitor.failure.as_deref(),
            Some("LIMEN_RUNTIME_INIT_FAILED:exit=2")
        );
    }

    #[test]
    fn optional_services_and_clean_poweroff_are_not_failures() {
        let mut monitor = GuestFailureMonitor::default();
        for byte in b"LIMEN_SHARE_FAILED:missing\nLIMEN_DBUS_SYSTEM_FAILED\nLIMEN_RUNTIME_POWEROFF_REQUESTED\n" {
            monitor.push(*byte);
        }
        assert!(monitor.failure.is_none());
    }

    #[test]
    fn running_desktop_survives_every_workload_and_service_marker() {
        let mut monitor = GuestFailureMonitor::default();
        for line in [
            "LIMEN_LINUX_SHELL_READY",
            "LIMEN_GRAPHICS_PROFILE_REJECTED:game-route",
            "LIMEN_PROTON_GAME_FAILED:42",
            "LIMEN_LINUX_SHELL_FAILED:client",
            "LIMEN_DESKTOP_FAILED:labwc",
            "LIMEN_MEMORY_GUARD_FAILED:disk-full",
        ] {
            for byte in format!("{line}\n").bytes() {
                monitor.push(byte);
            }
        }
        assert!(monitor.failure.is_none());
        for byte in b"[ 8.0] Kernel panic - not syncing: Attempted to kill init!\n" {
            monitor.push(*byte);
        }
        assert!(monitor.panicked);
        assert!(monitor.failure.is_some());
    }

    #[test]
    fn optional_desktop_services_are_nonfatal_even_during_boot() {
        let mut monitor = GuestFailureMonitor::default();
        for byte in b"LIMEN_GRAPHICS_PROFILE_REJECTED:game-route\nLIMEN_DESKTOP_FAILED:labwc\nLIMEN_MEMORY_GUARD_FAILED:disk-full\ngame log: Kernel panic - not syncing: quoted text\n" {
            monitor.push(*byte);
        }
        assert!(monitor.failure.is_none());
    }

    #[test]
    fn memory_setup_failure_is_terminal_but_recovery_notice_is_not() {
        let mut monitor = GuestFailureMonitor::default();
        for byte in b"LIMEN_MEMORY_NOTICE:{\"program\":\"game.exe\"}\n" {
            monitor.push(*byte);
        }
        assert!(monitor.failure.is_none());
        for byte in b"LIMEN_MEMORY_FAILED:psi-unavailable\n" {
            monitor.push(*byte);
        }
        assert_eq!(
            monitor.failure.as_deref(),
            Some("LIMEN_MEMORY_FAILED:psi-unavailable")
        );
    }
}
