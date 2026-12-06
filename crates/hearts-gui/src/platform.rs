//! The few platform services the app needs: persistent storage and a fresh game seed.
//! Native builds store JSON files under the OS app-data directory; the web build uses
//! `localStorage`.

use hearts_game::Storage;
#[cfg(not(target_arch = "wasm32"))]
pub use native::*;
#[cfg(target_arch = "wasm32")]
pub use web::*;

/// Opens the platform storage, falling back to memory if it is unavailable.
pub fn open_storage() -> Box<dyn Storage> {
    match PlatformStorage::open() {
        Some(s) => Box::new(s),
        None => {
            log::warn!("persistent storage unavailable; progress will not be saved");
            Box::new(hearts_game::MemoryStorage::new())
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use hearts_game::{Storage, StorageError};
    use std::path::PathBuf;

    /// JSON files in the per-user data directory (e.g. `~/.local/share/mdhearts`,
    /// `%APPDATA%\mdhearts\data`, `~/Library/Application Support/io.github.0x4D44.mdhearts`).
    #[derive(Debug)]
    pub struct PlatformStorage {
        dir: PathBuf,
    }

    impl PlatformStorage {
        pub fn open() -> Option<PlatformStorage> {
            let dirs = directories::ProjectDirs::from("io.github", "0x4D44", "mdhearts")?;
            let dir = dirs.data_dir().to_path_buf();
            std::fs::create_dir_all(&dir).ok()?;
            Some(PlatformStorage { dir })
        }

        fn path(&self, key: &str) -> PathBuf {
            let safe: String = key
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            self.dir.join(format!("{safe}.json"))
        }
    }

    impl Storage for PlatformStorage {
        fn read(&self, key: &str) -> Option<String> {
            std::fs::read_to_string(self.path(key)).ok()
        }

        fn write(&mut self, key: &str, value: &str) -> Result<(), StorageError> {
            let path = self.path(key);
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, value)
                .and_then(|_| std::fs::rename(&tmp, &path))
                .map_err(|e| StorageError(e.to_string()))
        }

        fn remove(&mut self, key: &str) -> Result<(), StorageError> {
            match std::fs::remove_file(self.path(key)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(StorageError(e.to_string()))
                }
                _ => Ok(()),
            }
        }
    }

    pub fn fresh_seed() -> u64 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        hearts_core::rng::mix_seed(nanos, std::process::id() as u64)
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use hearts_game::{Storage, StorageError};

    const PREFIX: &str = "mdhearts.";

    /// The browser's `localStorage`.
    #[derive(Debug)]
    pub struct PlatformStorage {
        store: web_sys::Storage,
    }

    impl PlatformStorage {
        pub fn open() -> Option<PlatformStorage> {
            let store = web_sys::window()?.local_storage().ok()??;
            Some(PlatformStorage { store })
        }
    }

    impl Storage for PlatformStorage {
        fn read(&self, key: &str) -> Option<String> {
            self.store.get_item(&format!("{PREFIX}{key}")).ok()?
        }

        fn write(&mut self, key: &str, value: &str) -> Result<(), StorageError> {
            self.store
                .set_item(&format!("{PREFIX}{key}"), value)
                .map_err(|e| StorageError(format!("{e:?}")))
        }

        fn remove(&mut self, key: &str) -> Result<(), StorageError> {
            self.store
                .remove_item(&format!("{PREFIX}{key}"))
                .map_err(|e| StorageError(format!("{e:?}")))
        }
    }

    pub fn fresh_seed() -> u64 {
        let now = js_sys::Date::now() as u64;
        let rnd = (js_sys::Math::random() * u32::MAX as f64) as u64;
        hearts_core::rng::mix_seed(now, rnd)
    }
}
