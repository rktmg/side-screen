//! Who a device is: a key pair made once and kept in a private file.

use sidescreen_base::{random_bytes, warn, Context, Result};
use sidescreen_crypto::{hmac_sha256, x25519_public};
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
    /// For [`Identity::tag`]. A key of its own, because Noise asks that a
    /// static key is used for nothing else.
    storage: [u8; 32],
}

/// Keeps secrets under a key that cannot be read, not even by this app. On
/// Android that is the Keystore.
pub trait Vault {
    fn seal(&self, secret: &[u8]) -> Result<Vec<u8>, VaultError>;
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, VaultError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultError {
    /// It will never open: the vault's key is gone, or was never here.
    Lost(String),
    /// Not now. It may work the next time.
    Unavailable(String),
}

/// What became of the identity that [`Identity::load_or_create_in`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kept {
    /// Sealed by the vault.
    Sealed,
    /// In a private file only, because the vault did not accept it.
    Plain,
    /// Not at all: the one on file cannot be read right now. That file is left
    /// alone. This one is only good until the app ends, and so is any trust.
    Temporary,
}

impl Identity {
    pub fn generate() -> Self {
        Self { private: random_bytes(), storage: random_bytes() }
    }

    pub fn public(&self) -> PublicKey {
        PublicKey(x25519_public(&self.private))
    }

    /// Marks data as written by this identity.
    pub(crate) fn tag(&self, data: &[u8]) -> [u8; 32] {
        hmac_sha256(&self.storage, data)
    }

    /// Read the key from `path`; make and save one if there is none yet.
    ///
    /// A damaged file is replaced. The device then counts as a new one, and
    /// the others ask before they trust it again.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match load_json::<Stored>(path) {
            Ok(Stored::Plain(identity)) => return Ok(identity),
            Ok(Stored::Sealed(_)) => warn!("this device's key was sealed elsewhere and will be replaced"),
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            // Not readable at the moment: do not throw a good key away.
            Err(StorageError::Io(e)) => return Err(e).context("reading this device's key"),
            Err(e) => warn!("this device's key is damaged and will be replaced: {e}"),
        }
        let identity = Self::generate();
        save_json_private(path, &Stored::Plain(identity.clone())).context("saving this device's key")?;
        Ok(identity)
    }

    /// The same with a vault. Always returns an identity to work with.
    pub fn load_or_create_in(path: &Path, vault: &dyn Vault) -> (Self, Kept) {
        let identity = match load_json::<Stored>(path) {
            Ok(Stored::Sealed(sealed)) => match vault.open(&sealed).map(|s| Self::from_bytes(&s)) {
                Ok(Some(identity)) => return (identity, Kept::Sealed),
                Ok(None) => {
                    warn!("this device's key is damaged and will be replaced");
                    Self::generate()
                }
                Err(VaultError::Lost(why)) => {
                    // For example after the files were copied to a new phone.
                    warn!("this device's key cannot be opened and will be replaced: {why}");
                    Self::generate()
                }
                Err(VaultError::Unavailable(why)) => {
                    warn!("this device's key cannot be opened now: {why}");
                    return (Self::generate(), Kept::Temporary);
                }
            },
            // The vault did not work the last time.
            Ok(Stored::Plain(identity)) => identity,
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Self::generate(),
            Err(StorageError::Io(e)) => {
                warn!("this device's key cannot be read now: {e}");
                return (Self::generate(), Kept::Temporary);
            }
            Err(e) => {
                warn!("this device's key is damaged and will be replaced: {e}");
                Self::generate()
            }
        };
        let (stored, kept) = match vault.seal(&identity.to_bytes()) {
            Ok(sealed) => (Stored::Sealed(sealed), Kept::Sealed),
            Err(VaultError::Lost(why) | VaultError::Unavailable(why)) => {
                warn!("no vault for this device's key: {why}");
                (Stored::Plain(identity.clone()), Kept::Plain)
            }
        };
        match save_json_private(path, &stored) {
            Ok(()) => (identity, kept),
            Err(e) => {
                warn!("this device's key cannot be saved: {e}");
                (identity, Kept::Temporary)
            }
        }
    }

    fn to_bytes(&self) -> Vec<u8> {
        [self.private, self.storage].concat()
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (private, storage) = bytes.split_at_checked(32)?;
        Some(Self { private: private.try_into().ok()?, storage: storage.try_into().ok()? })
    }
}

impl fmt::Debug for Identity {
    /// Never prints the private key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.public())
    }
}

/// The content of the file.
enum Stored {
    Plain(Identity),
    Sealed(Vec<u8>),
}

impl ToJson for Stored {
    fn to_json(&self) -> Value {
        Value::object(match self {
            Self::Plain(i) => vec![
                ("private_key", hex_encode(&i.private).into()),
                ("storage_key", hex_encode(&i.storage).into()),
            ],
            Self::Sealed(bytes) => vec![("sealed", hex_encode(bytes).into())],
        })
    }
}
impl FromJson for Stored {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        if v.get("sealed").is_some() {
            return Ok(Self::Sealed(required_hex(v, "sealed")?));
        }
        let key = |name| required_hex(v, name)?.try_into().map_err(|_| SchemaError(name));
        Ok(Self::Plain(Identity { private: key("private_key")?, storage: key("storage_key")? }))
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

    use std::cell::RefCell;

    /// Seals by flipping bits. `error` makes it fail.
    #[derive(Default)]
    struct TestVault {
        error: RefCell<Option<VaultError>>,
    }
    impl Vault for TestVault {
        fn seal(&self, secret: &[u8]) -> Result<Vec<u8>, VaultError> {
            self.error.borrow().clone().map_or_else(|| Ok(secret.iter().map(|b| !b).collect()), Err)
        }
        fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
            self.seal(sealed)
        }
    }

    fn file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sidescreen-vault-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("identity.json")
    }

    #[test]
    fn a_sealed_key_is_not_readable_in_the_file() {
        let (path, vault) = (file("sealed"), TestVault::default());
        let (first, kept) = Identity::load_or_create_in(&path, &vault);
        assert_eq!(kept, Kept::Sealed);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(!content.contains(&hex_encode(&first.private)) && !content.contains(&hex_encode(&first.storage)));
        let (again, kept) = Identity::load_or_create_in(&path, &vault);
        assert_eq!((again.public(), again.storage, kept), (first.public(), first.storage, Kept::Sealed));
        // Without the vault the file is worthless.
        assert_ne!(Identity::load_or_create(&path).unwrap().public(), first.public());
    }

    #[test]
    fn files_copied_to_another_phone_give_a_new_identity() {
        let (path, vault) = (file("copied"), TestVault::default());
        let (old, _) = Identity::load_or_create_in(&path, &vault);
        vault.error.replace(Some(VaultError::Lost("no such key".into())));
        // The new phone's vault works, but has never seen this key.
        struct NewPhone(TestVault);
        impl Vault for NewPhone {
            fn seal(&self, s: &[u8]) -> Result<Vec<u8>, VaultError> { TestVault::default().seal(s) }
            fn open(&self, s: &[u8]) -> Result<Vec<u8>, VaultError> { self.0.open(s) }
        }
        let (new, kept) = Identity::load_or_create_in(&path, &NewPhone(vault));
        assert_ne!(new.public(), old.public());
        assert_eq!(kept, Kept::Sealed);
    }

    /// A phone that has just started may not reach its vault for a moment.
    #[test]
    fn a_vault_that_does_not_answer_costs_no_key() {
        let (path, vault) = (file("locked"), TestVault::default());
        let (first, _) = Identity::load_or_create_in(&path, &vault);
        let before = std::fs::read(&path).unwrap();
        vault.error.replace(Some(VaultError::Unavailable("busy".into())));
        let (other, kept) = Identity::load_or_create_in(&path, &vault);
        assert_eq!(kept, Kept::Temporary);
        assert_ne!(other.public(), first.public());
        assert_eq!(std::fs::read(&path).unwrap(), before, "the file is left alone");
        vault.error.replace(None);
        assert_eq!(Identity::load_or_create_in(&path, &vault).0.public(), first.public());
    }

    #[test]
    fn a_phone_without_a_vault_works_and_seals_later() {
        let (path, vault) = (file("later"), TestVault::default());
        vault.error.replace(Some(VaultError::Unavailable("not on this phone".into())));
        let (first, kept) = Identity::load_or_create_in(&path, &vault);
        assert_eq!(kept, Kept::Plain);
        assert_eq!(Identity::load_or_create_in(&path, &vault).0.public(), first.public());
        vault.error.replace(None);
        let (sealed, kept) = Identity::load_or_create_in(&path, &vault);
        assert_eq!((sealed.public(), kept), (first.public(), Kept::Sealed));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("private_key"));
    }

    #[test]
    fn damaged_or_unusable_files_never_stop_the_app() {
        let (path, vault) = (file("damaged"), TestVault::default());
        for bad in ["", "{ damaged", "{}", "{\"sealed\":\"zz\"}", "{\"sealed\":\"\"}", "{\"sealed\":\"00ff\"}", "{\"private_key\":\"00\"}"] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bad).unwrap();
            let (new, kept) = Identity::load_or_create_in(&path, &vault);
            assert_eq!(kept, Kept::Sealed, "{bad}");
            assert_eq!(Identity::load_or_create_in(&path, &vault).0.public(), new.public(), "{bad}");
        }
        // A place that can be neither read nor written.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir_all(path.join("x")).unwrap();
        assert_eq!(Identity::load_or_create_in(&path, &vault).1, Kept::Temporary);
    }
}
