//! Small private files in JSON.

use sidescreen_json::{FromJson, SchemaError, ToJson};
use std::{
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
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

/// Where the Mac app keeps its files: `~/Library/Application Support/SideScreen`,
/// elsewhere `~/.sidescreen`. `SIDESCREEN_DATA_DIR` replaces it, for tests.
/// (The Android app gets its private directory from the system instead.)
pub fn settings_dir() -> Result<PathBuf, StorageError> {
    if let Some(dir) = std::env::var_os("SIDESCREEN_DATA_DIR") {
        return Ok(dir.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME").ok_or(StorageError::NoHome)?);
    Ok(if cfg!(target_os = "macos") { home.join("Library/Application Support/SideScreen") } else { home.join(".sidescreen") })
}

pub fn load_json<T: FromJson>(path: &Path) -> Result<T, StorageError> {
    let value = sidescreen_json::parse(&fs::read(path)?)?;
    Ok(T::from_json(&value)?)
}

/// Write a file that only the current user can read, in a directory only the
/// current user can open. The file is replaced as a whole: after a crash or a
/// full disk either the old or the new content is there, never a part.
pub fn save_json_private<T: ToJson>(path: &Path, value: &T) -> Result<(), StorageError> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    if let Some(parent) = path.parent() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(parent)?;
    }
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("tmp.{}.{n}", std::process::id()));
    let write = || -> Result<(), StorageError> {
        let bytes = value.to_json().to_json_string()?.into_bytes();
        // Never writes into a file or link that something else put there.
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        // The folder remembers which file has the name. Not every file system
        // can save that at once; the content is safe in any case.
        if let Some(folder) = path.parent().and_then(|p| fs::File::open(p).ok()) {
            let _ = folder.sync_all();
        }
        Ok(())
    };
    write().inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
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

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sidescreen-storage-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn roundtrip_and_overwrite() {
        let d = dir("roundtrip");
        let path = d.join("s.json");
        for x in [42, 7] {
            save_json_private(&path, &S { x }).unwrap();
            assert_eq!(load_json::<S>(&path).unwrap(), S { x });
        }
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "no temporary files are left");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn only_the_user_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("private");
        let path = d.join("inner/s.json");
        save_json_private(&path, &S { x: 1 }).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(&d.join("inner"))), (0o600, 0o700));
        // A file that was readable by others does not stay so.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        save_json_private(&path, &S { x: 2 }).unwrap();
        assert_eq!(mode(&path), 0o600);
        fs::remove_dir_all(d).unwrap();
    }
}
