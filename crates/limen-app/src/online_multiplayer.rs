//! Small reviewed compatibility list; never a launch restriction.
use serde::Deserialize;

pub const NOTE: &str =
    "Online multiplayer isn’t available for this game. Single-player and offline modes work.";

#[must_use]
/// # Panics
/// Panics if the reviewed, compiled-in TOML list is invalid.
pub fn unavailable(title_id: &str) -> bool {
    #[derive(Deserialize)]
    struct List {
        steam_app_ids: Vec<u32>,
    }
    static LIST: std::sync::OnceLock<List> = std::sync::OnceLock::new();
    let list = LIST.get_or_init(|| {
        toml::from_str(include_str!("../../../config/online-multiplayer.toml"))
            .expect("bundled multiplayer list must be valid")
    });
    title_id
        .strip_prefix("steam-")
        .and_then(|id| id.parse::<u32>().ok())
        .is_some_and(|id| title_id == format!("steam-{id}") && list.steam_app_ids.contains(&id))
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_reviewed_steam_titles() {
        assert!(super::unavailable("steam-440"));
        for id in ["steam-0440", "440", "steam-570", "exe-440", "steam-230410"] {
            assert!(!super::unavailable(id));
        }
    }
}
