//! Who a device is: a key pair made once and kept in a private file.

use sidescreen_base::{random_bytes, warn, Context, Result};
use sidescreen_crypto::x25519_public;
use sidescreen_json::{hex_encode, required_hex, FromJson, SchemaError, ToJson, Value};
use sidescreen_storage::{load_json, save_json_private, StorageError};
use std::fmt;
use std::path::Path;

/// Identifies a device. Not secret.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct PublicKey(pub [u8; 32]);

impl fmt::Display for PublicKey {
    /// The beginning, enough to tell devices apart in a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex_encode(&self.0[..4]))
    }
}
impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({self})")
    }
}

/// This device's own key pair. The private half never leaves the device.
#[derive(Clone)]
pub struct Identity {
    pub(crate) private: [u8; 32],
}

impl Identity {
    pub fn generate() -> Self {
        Self { private: random_bytes() }
    }

    pub fn public(&self) -> PublicKey {
        PublicKey(x25519_public(&self.private))
    }

    /// Read the key from `path`; make and save one if there is none yet.
    ///
    /// A damaged file is replaced. The device then counts as a new one, and
    /// the others ask before they trust it again.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match load_json::<Self>(path) {
            Ok(identity) => return Ok(identity),
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Not readable at the moment: do not throw a good key away.
            Err(StorageError::Io(e)) => return Err(e).context("reading this device's key"),
            Err(e) => warn!("this device's key is damaged and will be replaced: {e}"),
        }
        let identity = Self::generate();
        save_json_private(path, &identity).context("saving this device's key")?;
        Ok(identity)
    }
}

impl fmt::Debug for Identity {
    /// Never prints the private key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.public())
    }
}

impl ToJson for Identity {
    fn to_json(&self) -> Value {
        Value::object(vec![("private_key", hex_encode(&self.private).into())])
    }
}
impl FromJson for Identity {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        let private = required_hex(v, "private_key")?.try_into().map_err(|_| SchemaError("private_key"))?;
        Ok(Self { private })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_made_once_and_kept() {
        let dir = std::env::temp_dir().join(format!("sidescreen-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("identity.json");
        let first = Identity::load_or_create(&path).unwrap();
        assert_eq!(Identity::load_or_create(&path).unwrap().public(), first.public());
        assert_ne!(Identity::generate().public(), first.public());

        std::fs::write(&path, "{ damaged").unwrap();
        let new = Identity::load_or_create(&path).unwrap();
        assert_ne!(new.public(), first.public());
        assert_eq!(Identity::load_or_create(&path).unwrap().public(), new.public());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn debug_output_hides_the_private_key() {
        let i = Identity::generate();
        assert!(!format!("{i:?}").contains(&hex_encode(&i.private)[..8]));
    }
}
