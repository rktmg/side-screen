//! Atomic JSON persistence. macOS path on macOS, data-local on Android.
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("home directory unavailable")]
    NoHome,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Returns the platform-specific settings directory.
/// macOS: ~/Library/Application Support/SideScreen
/// Android: /data/data/com.sidescreen.client/files/SideScreen  (via env DATA_DIR)
/// Other: $HOME/.sidescreen
pub fn settings_dir() -> Result<PathBuf, StorageError> {
    // Android: use DATA_DIR env var set by NativeActivity
    if let Ok(data) = std::env::var("DATA_DIR") {
        return Ok(PathBuf::from(data).join("SideScreen"));
    }
    let home = std::env::var_os("HOME").ok_or(StorageError::NoHome)?;
    #[cfg(target_os = "macos")]
    return Ok(PathBuf::from(home).join("Library").join("Application Support").join("SideScreen"));
    #[cfg(not(target_os = "macos"))]
    return Ok(PathBuf::from(home).join(".sidescreen"));
}

pub fn load_json<T: DeserializeOwned>(path: &Path) -> Result<T, StorageError> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// Write atomically: write to a temp file, then rename into place.
/// Uses a unique temp name to avoid collisions on concurrent writes.
pub fn save_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp.{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(value)?;
    fs::write(&temp, &bytes)?;
    fs::rename(&temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
    struct S { x: u32 }

    #[test]
    fn roundtrip() {
        let dir  = std::env::temp_dir();
        let path = dir.join("sidescreen_test_roundtrip.json");
        save_json_atomic(&path, &S { x: 42 }).unwrap();
        let s: S = load_json(&path).unwrap();
        assert_eq!(s, S { x: 42 });
        let _ = fs::remove_file(path);
    }
}
