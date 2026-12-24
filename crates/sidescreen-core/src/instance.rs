//! Only one copy of the app may work with the same files. Two would each have
//! their own idea of who is trusted, and only one could serve the phone.
//!
//! The first one holds a lock on a file as long as it runs. The system releases
//! it, however the app ends. A second one asks the first to show its window.

use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Proof of being the only one.
pub struct Instance {
    _lock: File,
    request: PathBuf,
}

/// The first copy may just be quitting.
const PATIENCE: Duration = Duration::from_secs(1);

impl Instance {
    /// `None`: another copy runs already. It has been asked to show its window.
    pub fn first(data: &Path) -> io::Result<Option<Self>> {
        DirBuilder::new().recursive(true).mode(0o700).create(data)?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(data.join("instance.lock"))?;
        let request = data.join("show-window");
        let until = Instant::now() + PATIENCE;
        loop {
            match lock.try_lock() {
                Ok(()) => {
                    let _ = std::fs::remove_file(&request); // left over
                    return Ok(Some(Self { _lock: lock, request }));
                }
                Err(TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
                Err(TryLockError::WouldBlock) => {
                    OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&request)?;
                    return Ok(None);
                }
                Err(TryLockError::Error(e)) => return Err(e),
            }
        }
    }

    /// Whether another copy was started since the last call.
    pub fn is_window_wanted(&self) -> bool {
        std::fs::remove_file(&self.request).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_copy_steps_back_and_asks_for_the_window() {
        let dir = std::env::temp_dir().join(format!("sidescreen-instance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = Instance::first(&dir).unwrap().expect("nobody else");
        assert!(!first.is_window_wanted());
        for _ in 0..2 {
            assert!(Instance::first(&dir).unwrap().is_none());
            assert!(first.is_window_wanted());
            assert!(!first.is_window_wanted(), "once");
        }
        // Another user's or a test's copy has other files.
        assert!(Instance::first(&dir.join("other")).unwrap().is_some());
        // Started while the first one quits.
        let waiting = std::thread::spawn({
            let dir = dir.clone();
            move || Instance::first(&dir).unwrap().is_some()
        });
        std::thread::sleep(Duration::from_millis(200));
        drop(first);
        assert!(waiting.join().unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A crash leaves the file behind, but not the lock.
    #[test]
    fn a_copy_that_was_killed_does_not_stay_in_the_way() {
        const INNER: &str = "SIDESCREEN_TEST_INSTANCE";
        if let Some(dir) = std::env::var_os(INNER) {
            let _mine = Instance::first(Path::new(&dir)).unwrap().unwrap();
            std::fs::write(Path::new(&dir).join("ready"), "").unwrap();
            std::thread::sleep(Duration::from_secs(20));
            return;
        }
        let dir = std::env::temp_dir().join(format!("sidescreen-killed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut other = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "instance::tests::a_copy_that_was_killed_does_not_stay_in_the_way"])
            .env(INNER, &dir)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        while !dir.join("ready").exists() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(Instance::first(&dir).unwrap().is_none(), "it runs");
        other.kill().unwrap();
        other.wait().unwrap();
        assert!(Instance::first(&dir).unwrap().is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
