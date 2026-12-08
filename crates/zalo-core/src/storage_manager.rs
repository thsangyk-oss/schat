//! Zalo-style 3-tier local data storage manager:
//! 1. Media (`<storage_root>/media/<uin>/{photos,videos,files,voices}`)
//! 2. Cache (`<storage_root>/cache/<uin>` + shared cache)
//! 3. System (`accounts/*_history.db`, session & settings JSONs)

use std::path::PathBuf;
use std::sync::RwLock;

static CUSTOM_STORAGE_ROOT: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Active storage root where `media/` and `cache/` live.
pub fn storage_root() -> PathBuf {
    if let Ok(guard) = CUSTOM_STORAGE_ROOT.read() {
        if let Some(ref custom) = *guard {
            return custom.clone();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Root folder holding temporary caches (`<storage_root>/cache`).
pub fn cache_root() -> PathBuf {
    storage_root().join("cache")
}

/// Per-account cache directory (`<storage_root>/cache/<uin>` or `<storage_root>/cache/shared`).
pub fn cache_dir_for(uin: &str) -> PathBuf {
    let bucket = if crate::account_manager::is_safe_uin(uin) {
        uin
    } else {
        "shared"
    };
    cache_root().join(bucket)
}

