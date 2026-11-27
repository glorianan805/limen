//! Display ownership comes from the launcher, never from the currently scanned
//! buffer: direct scan-out can display a game-owned buffer on a healthy desktop.
use std::collections::BTreeSet;

/// The virtio context-create packet contains a debug name, not a guest PID.
/// Keep the driver selector separate from the process used for desktop policy.
pub(super) struct ContextIdentity<'a> {
    pub(super) process: Option<&'a str>,
    pub(super) lane: Option<&'a str>,
    pub(super) unknown_reason: Option<&'static str>,
}

impl<'a> ContextIdentity<'a> {
    fn new(name: &'a [u8]) -> Self {
        let name = name.strip_suffix(&[0]).unwrap_or(name);
        let mut identity = Self {
            process: None,
            lane: None,
            unknown_reason: None,
        };
        let Ok(name) = std::str::from_utf8(name) else {
            identity.unknown_reason = Some("invalid-utf8-process-name");
            return identity;
        };
        if name.chars().any(char::is_control) {
            identity.unknown_reason = Some("control-character-in-process-name");
            return identity;
        }
        let process = if let Some(tag) = name.strip_prefix("limen-lane=") {
            let Some((lane, process)) = tag.split_once(':') else {
                identity.lane = Some(tag);
                identity.unknown_reason = Some("guest-lane-tag-has-no-process-name");
                return identity;
            };
            identity.lane = Some(lane);
            process
        } else {
            name
        };
        if process.trim().is_empty() {
            identity.unknown_reason = Some("empty-process-name");
        } else {
            identity.process = Some(process);
        }
        identity
    }
}

#[derive(Default)]
pub(super) struct ContextPolicy {
    desktop_names: BTreeSet<Vec<u8>>,
    desktop_contexts: BTreeSet<u32>,
}

impl ContextPolicy {
    pub(super) fn new(names: &str) -> Self {
        Self {
            desktop_names: names
                .split(',')
                .filter(|name| !name.is_empty())
                .map(|name| name.as_bytes().to_vec())
                .collect(),
            ..Self::default()
        }
    }

    pub(super) fn created<'a>(&mut self, id: u32, name: &'a [u8]) -> ContextIdentity<'a> {
        self.destroyed(id);
        let identity = ContextIdentity::new(name);
        if identity
            .process
            .is_some_and(|name| self.desktop_names.contains(name.as_bytes()))
        {
            self.desktop_contexts.insert(id);
        }
        identity
    }

    pub(super) fn destroyed(&mut self, id: u32) {
        self.desktop_contexts.remove(&id);
    }

    pub(super) fn lost_desktop(&self, id: u32) -> bool {
        self.desktop_contexts.contains(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fullscreen_game_buffer_does_not_make_its_context_the_desktop() {
        let mut policy = ContextPolicy::new("labwc");
        policy.created(4, b"labwc");
        policy.created(24, b"GTAIV.exe");
        policy.created(25, b"Xwayland");
        assert!(policy.lost_desktop(4));
        assert!(!policy.lost_desktop(24));
        assert!(!policy.lost_desktop(25));
        policy.created(5, b"limen-lane=kosmickrisp:labwc");
        policy.created(26, b"limen-lane=kosmickrisp:GTAIV.exe");
        assert!(policy.lost_desktop(5));
        assert!(!policy.lost_desktop(26));
        policy.created(27, b"limen-lane=labwc");
        assert!(!policy.lost_desktop(27));
    }

    #[test]
    fn xorg_and_reused_context_ids_follow_the_launchers_role() {
        let mut policy = ContextPolicy::new("Xorg");
        policy.created(1, b"Xorg\0");
        assert!(policy.lost_desktop(1));
        policy.destroyed(1);
        policy.created(1, b"OpenGL game");
        assert!(!policy.lost_desktop(1));
        policy.created(1, b"Xorg");
        assert!(policy.lost_desktop(1));
    }

    #[test]
    fn owner_is_independent_of_lane_and_keeps_the_full_process_name() {
        for name in [
            &b"DetroitBecomeHuman.exe"[..],
            b"limen-lane=kosmickrisp:DetroitBecomeHuman.exe",
            b"limen-lane=moltenvk:DetroitBecomeHuman.exe\0",
        ] {
            let identity = ContextIdentity::new(name);
            assert_eq!(identity.process, Some("DetroitBecomeHuman.exe"));
            assert!(identity.unknown_reason.is_none());
        }
        let identity = ContextIdentity::new(b"limen-lane=moltenvk:game:worker");
        assert_eq!(identity.lane, Some("moltenvk"));
        assert_eq!(identity.process, Some("game:worker"));
    }

    #[test]
    fn missing_and_malformed_names_stay_unknown_and_cannot_be_the_desktop() {
        let mut policy = ContextPolicy::new("labwc");
        for name in [
            &b""[..],
            b"\0",
            b"   ",
            b"limen-lane=labwc",
            b"limen-lane=moltenvk:",
            b"limen-lane=moltenvk: \0",
            b"labwc\0forged",
            b"labwc\n",
            b"\xff",
        ] {
            policy.created(1, b"labwc");
            let identity = policy.created(1, name);
            assert!(identity.process.is_none());
            assert!(identity.unknown_reason.is_some());
            assert!(!policy.lost_desktop(1));
        }
    }
}
