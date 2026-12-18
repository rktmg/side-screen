//! Atomic JSON persistence. macOS path on macOS, data-local on Android.

use sidescreen_json::{FromJson, SchemaError, ToJson};
use std::{
    fmt, fs,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub enum StorageError {
    NoHome,
    Io(std::io::Error),
    Json(sidescreen_json::Error),
    Schema(SchemaError),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHome => write!(f, "home directory unavailable"),
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Json(e) => write!(f, "JSON error: {e}"),
            Self::Schema(e) => write!(f, "settings file: {e}"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<std::io::Error> for StorageError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<sidescreen_json::Error> for StorageError {
    fn from(e: sidescreen_json::Error) -> Self {
        Self::Json(e)
    }
}

impl From<SchemaError> for StorageError {
    fn from(e: SchemaError) -> Self {
        Self::Schema(e)
    }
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

pub fn load_json<T: FromJson>(path: &Path) -> Result<T, StorageError> {
    let value = sidescreen_json::parse(&fs::read(path)?)?;
    Ok(T::from_json(&value)?)
}

/// Write atomically: write to a temp file, then rename into place.
/// Uses a unique temp name to avoid collisions on concurrent writes.
pub fn save_json_atomic<T: ToJson>(path: &Path, value: &T) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp.{}", std::process::id()));
    let bytes = value.to_json().to_json_string()?.into_bytes();
    fs::write(&temp, &bytes)?;
    fs::rename(&temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sidescreen_json::{required_uint, Value};

    #[derive(Debug, PartialEq, Eq)]
    struct S {
        x: u32,
    }

    impl ToJson for S {
        fn to_json(&self) -> Value {
            Value::object(vec![("x", self.x.into())])
        }
    }

    impl FromJson for S {
        fn from_json(v: &Value) -> Result<Self, SchemaError> {
            Ok(Self { x: required_uint(v, "x")? })
        }
    }

    #[test]
    fn roundtrip() {
        let path = std::env::temp_dir().join(format!("sidescreen_test_roundtrip_{}.json", std::process::id()));
        save_json_atomic(&path, &S { x: 42 }).unwrap();
        let s: S = load_json(&path).unwrap();
        assert_eq!(s, S { x: 42 });
        let _ = fs::remove_file(path);
    }
}
