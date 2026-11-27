//! Local prompt policy. Displaying a prompt never changes consent or starts I/O.
use crate::telemetry::{ConsentChoice, SessionRecord};
use std::collections::BTreeMap;

#[must_use]
pub fn eligible(
    record: &SessionRecord,
    consent: ConsentChoice,
    game_running: bool,
    now: u64,
    since: u64,
    shown: &BTreeMap<u32, u64>,
) -> bool {
    let Some(game) = record
        .identity
        .steam_app_id
        .filter(|id| *id > 0 && *id != 480)
    else {
        return false;
    };
    let ended = record
        .started_unix_seconds
        .saturating_add(record.duration_ms / 1000);
    consent == ConsentChoice::Granted
        && !game_running
        && record.finalized
        && record.duration_ms >= 120_000
        && ended >= since
        && ended <= now
        && now.saturating_sub(ended) <= 60
        && shown.get(&game).is_none_or(|day| *day != now / 86400)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompt_needs_sharing_two_minutes_and_no_running_game_and_is_daily() {
        let mut r:SessionRecord=serde_json::from_value(serde_json::json!({"schema_version":1,"finalized":true,"session_id":"a".repeat(32),"started_unix_seconds":100,"duration_ms":120_000,"identity":{"steam_app_id":570,"executable_name":null,"executable_sha256":null,"process_role":"game"},"route":{"requested":{},"actual":{},"spoofs":{}},"versions":{},"outcomes":[],"windows_exception":null,"performance":{},"wsi":null,"unavailable":[]})).unwrap();
        let shown = BTreeMap::new();
        assert!(eligible(&r, ConsentChoice::Granted, false, 220, 90, &shown));
        assert!(!eligible(
            &r,
            ConsentChoice::Declined,
            false,
            220,
            90,
            &shown
        ));
        assert!(!eligible(&r, ConsentChoice::Granted, true, 220, 90, &shown));
        assert!(!eligible(
            &r,
            ConsentChoice::Granted,
            false,
            220,
            90,
            &BTreeMap::from([(570, 0)])
        ));
        r.duration_ms = 119_999;
        assert!(!eligible(
            &r,
            ConsentChoice::Granted,
            false,
            220,
            90,
            &shown
        ));
    }
}
