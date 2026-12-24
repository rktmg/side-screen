//! Small shared building blocks: error type, logging and random bytes.
//! Standard library only (plus the system log on Android).

pub mod handover;

use std::fmt;
use std::io::Read;

// ── Error ─────────────────────────────────────────────────────────────────

/// An error message, optionally prefixed with context.
pub struct Error(String);

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// `Error` deliberately does not implement `std::error::Error`, so this blanket
// conversion does not overlap with `From<Error> for Error`.
impl<E: std::error::Error> From<E> for Error {
    fn from(e: E) -> Self {
        Self(e.to_string())
    }
}

/// Return early with a formatted [`Error`].
#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => { return Err($crate::Error::new(format!($($arg)*))) };
}

/// Prefix an error with what was being attempted.
pub trait Context<T> {
    fn context(self, what: &str) -> Result<T>;
}

impl<T, E: fmt::Display> Context<T> for std::result::Result<T, E> {
    fn context(self, what: &str) -> Result<T> {
        self.map_err(|e| Error(format!("{what}: {e}")))
    }
}

impl<T> Context<T> for Option<T> {
    fn context(self, what: &str) -> Result<T> {
        self.ok_or_else(|| Error(what.to_string()))
    }
}

// ── Logging ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
}

#[doc(hidden)]
pub fn log(level: Level, args: fmt::Arguments<'_>) {
    #[cfg(target_os = "android")]
    {
        #[link(name = "log")]
        extern "C" {
            fn __android_log_write(prio: i32, tag: *const std::ffi::c_char, text: *const std::ffi::c_char) -> i32;
        }
        let prio = match level {
            Level::Info => 4,
            Level::Warn => 5,
        };
        if let Ok(text) = std::ffi::CString::new(args.to_string().replace('\0', " ")) {
            // Safety: both strings are valid and NUL-terminated.
            unsafe { __android_log_write(prio, c"SideScreen".as_ptr(), text.as_ptr()) };
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        let tag = match level {
            Level::Info => "INFO",
            Level::Warn => "WARN",
        };
        eprintln!("[{tag}] {args}");
    }
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::log($crate::Level::Info, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { $crate::log($crate::Level::Warn, format_args!($($arg)*)) };
}

// ── Randomness ────────────────────────────────────────────────────────────

/// Fill an array from the operating system's CSPRNG.
///
/// # Panics
/// If `/dev/urandom` cannot be read. Continuing with weak randomness would
/// silently break the encryption, so stopping is the only safe choice.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut out))
        .expect("the system random number generator is unavailable");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_prefixes_message() {
        let r: std::result::Result<(), std::io::Error> = Err(std::io::ErrorKind::NotFound.into());
        assert!(r.context("open").unwrap_err().to_string().starts_with("open: "));
        assert_eq!(None::<u8>.context("missing").unwrap_err().to_string(), "missing");
    }

    #[test]
    fn random_bytes_differ() {
        assert_ne!(random_bytes::<32>(), random_bytes::<32>());
    }
}
