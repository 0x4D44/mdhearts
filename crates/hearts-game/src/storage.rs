//! Persistence through a tiny key/value [`Storage`] trait.
//!
//! The session layer never touches files or browser APIs itself: the UI supplies a
//! `Storage` (files under the app-data directory natively, `localStorage` on the web) and
//! these helpers read and write JSON documents under fixed keys. Corrupt or missing data
//! falls back to defaults instead of failing.

use crate::session::{SavedGame, Session};
use crate::settings::Settings;
use crate::stats::LifetimeStats;
use std::collections::HashMap;

/// Key of the settings document.
pub const KEY_SETTINGS: &str = "settings";
/// Key of the game in progress.
pub const KEY_GAME: &str = "game";
/// Key of the lifetime statistics.
pub const KEY_STATS: &str = "stats";

/// Why a storage operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("storage error: {0}")]
pub struct StorageError(pub String);

/// A minimal string key/value store.
pub trait Storage {
    /// Returns the stored value, or `None` if absent or unreadable.
    fn read(&self, key: &str) -> Option<String>;
    fn write(&mut self, key: &str, value: &str) -> Result<(), StorageError>;
    /// Removes a key. Removing a missing key succeeds.
    fn remove(&mut self, key: &str) -> Result<(), StorageError>;
}

/// In-memory storage for tests and for platforms without persistence.
#[derive(Debug, Clone, Default)]
pub struct MemoryStorage {
    map: HashMap<String, String>,
}

impl MemoryStorage {
    pub fn new() -> MemoryStorage {
        MemoryStorage::default()
    }
}

impl Storage for MemoryStorage {
    fn read(&self, key: &str) -> Option<String> {
        self.map.get(key).cloned()
    }

    fn write(&mut self, key: &str, value: &str) -> Result<(), StorageError> {
        self.map.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn remove(&mut self, key: &str) -> Result<(), StorageError> {
        self.map.remove(key);
        Ok(())
    }
}

pub fn load_settings(storage: &dyn Storage) -> Settings {
    storage
        .read(KEY_SETTINGS)
        .and_then(|s| Settings::from_json(&s))
        .unwrap_or_default()
}

pub fn save_settings(storage: &mut dyn Storage, settings: &Settings) -> Result<(), StorageError> {
    storage.write(KEY_SETTINGS, &settings.to_json())
}

pub fn load_stats(storage: &dyn Storage) -> LifetimeStats {
    storage
        .read(KEY_STATS)
        .and_then(|s| LifetimeStats::from_json(&s))
        .unwrap_or_default()
}

pub fn save_stats(storage: &mut dyn Storage, stats: &LifetimeStats) -> Result<(), StorageError> {
    storage.write(KEY_STATS, &stats.to_json())
}

/// Restores the saved game in progress, if there is a valid one.
pub fn load_session(storage: &dyn Storage) -> Option<Session> {
    let text = storage.read(KEY_GAME)?;
    let saved = SavedGame::from_json(&text).ok()?;
    Session::restore(&saved).ok()
}

pub fn save_session(storage: &mut dyn Storage, session: &Session) -> Result<(), StorageError> {
    storage.write(KEY_GAME, &session.to_saved().to_json())
}

pub fn clear_session(storage: &mut dyn Storage) -> Result<(), StorageError> {
    storage.remove(KEY_GAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionConfig;
    use hearts_ai::Difficulty;

    #[test]
    fn defaults_when_empty_or_corrupt() {
        let mut st = MemoryStorage::new();
        assert_eq!(load_settings(&st), Settings::default());
        assert_eq!(load_stats(&st), LifetimeStats::default());
        assert!(load_session(&st).is_none());
        st.write(KEY_SETTINGS, "{{{").unwrap();
        st.write(KEY_STATS, "[]").unwrap();
        st.write(KEY_GAME, "nope").unwrap();
        assert_eq!(load_settings(&st), Settings::default());
        assert_eq!(load_stats(&st), LifetimeStats::default());
        assert!(load_session(&st).is_none());
    }

    #[test]
    fn settings_stats_and_game_round_trip() {
        let mut st = MemoryStorage::new();
        let settings = Settings {
            difficulty: Difficulty::Expert,
            ..Settings::default()
        };
        save_settings(&mut st, &settings).unwrap();
        assert_eq!(load_settings(&st), settings);

        let stats = LifetimeStats {
            games_played: 3,
            ..LifetimeStats::default()
        };
        save_stats(&mut st, &stats).unwrap();
        assert_eq!(load_stats(&st), stats);

        let mut session = Session::new(SessionConfig {
            seed: 77,
            difficulty: Difficulty::Hard,
            ..SessionConfig::default()
        });
        session.run_bots_until_human();
        save_session(&mut st, &session).unwrap();
        let back = load_session(&st).unwrap();
        assert_eq!(back.game().record(), session.game().record());
        assert_eq!(back.difficulty(), Difficulty::Hard);
        clear_session(&mut st).unwrap();
        assert!(load_session(&st).is_none());
    }
}
