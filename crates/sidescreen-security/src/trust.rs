//! Which other devices this one trusts, and the number that users compare
//! before they trust a device for the first time.
//!
//! # The number
//! The Noise handshake proves that the other side has *some* key, not that it
//! is the device in the user's hand: another program could sit in the middle
//! and run one handshake with each side. Both screens therefore show a number
//! made from the handshake's transcript hash, which differs between two
//! handshakes.
//!
//! Six digits alone could be forced to match by trying a million keys, so each
//! side also adds a random value, and the Mac commits to its own before it
//! sees the phone's:
//!
//! ```text
//! Mac   -> phone: commitment(transcript, mac_nonce)
//! phone -> Mac  : phone_nonce
//! Mac   -> phone: mac_nonce                (phone checks the commitment)
//! both          : number = HKDF(transcript, mac_nonce, phone_nonce) mod 10^6
//! ```
//!
//! This is the scheme of Bluetooth's "numeric comparison". A program in the
//! middle has one chance in a million **per attempt**, so attempts must be few:
//! the session layer allows one per connection, only after the user has asked
//! for it, and makes the next one wait unless it led to trust.
//!
//! # The answers
//! "The number is right" is not a bare yes. Each side answers with a
//! [`Comparison::confirmation`], which only fits this handshake, these random
//! values, this number and this side.

use crate::identity::{Identity, PublicKey};
use sidescreen_base::{warn, Context, Result};
use sidescreen_crypto::{ct_eq, hkdf_expand, hkdf_extract, sha256};
use sidescreen_json::{hex_encode, required, required_hex, required_str, required_uint, FromJson, SchemaError, ToJson, Value};
use sidescreen_storage::{load_json, save_json_private, StorageError};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Nonce = [u8; 32];

/// What the Mac sends first. Reveals nothing about the nonce and fits no other.
pub fn commitment(transcript: &[u8; 32], mac_nonce: &Nonce) -> [u8; 32] {
    sha256(&[b"SideScreen v5 trust commitment".as_slice(), transcript, mac_nonce].concat())
}

pub fn commitment_matches(commitment_: &[u8; 32], transcript: &[u8; 32], mac_nonce: &Nonce) -> bool {
    ct_eq(commitment_, &commitment(transcript, mac_nonce))
}

/// Which device confirms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Mac,
    Phone,
}

/// One comparison: the number both users look at, and what it stands for.
#[derive(Clone, PartialEq, Eq)]
pub struct Comparison {
    number: String,
    by_mac: [u8; 32],
    by_phone: [u8; 32],
}

impl Comparison {
    pub fn new(transcript: &[u8; 32], mac_nonce: &Nonce, phone_nonce: &Nonce) -> Self {
        let prk = hkdf_extract(transcript, &[mac_nonce.as_slice(), phone_nonce].concat());
        let mut out = [0; 8];
        hkdf_expand(&prk, b"SideScreen v5 comparison number", &mut out);
        let number = format!("{:06}", u64::from_be_bytes(out) % 1_000_000);
        let by = |side: &str| {
            let mut out = [0; 32];
            hkdf_expand(&prk, format!("SideScreen v5 {number} confirmed by the {side}").as_bytes(), &mut out);
            out
        };
        Self { by_mac: by("Mac"), by_phone: by("phone"), number }
    }

    /// Six digits for both users' eyes.
    pub fn number(&self) -> &str {
        &self.number
    }

    /// What this side sends once its user has confirmed the number.
    pub fn confirmation(&self, side: Side) -> &[u8; 32] {
        match side {
            Side::Mac => &self.by_mac,
            Side::Phone => &self.by_phone,
        }
    }

    pub fn is_confirmation(&self, side: Side, received: &[u8]) -> bool {
        ct_eq(self.confirmation(side), received)
    }
}

impl std::fmt::Debug for Comparison {
    /// The number is on the screen anyway; the rest is nobody's business.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Comparison({})", self.number)
    }
}

/// More devices than anyone has; keeps the file and the menus small.
const MAX_PEERS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub key: PublicKey,
    pub name: String,
    /// Seconds since 1970.
    pub trusted_since: u64,
}

/// The trusted devices, kept in a private file.
///
/// The file belongs to one identity. With another one, for example because the
/// device's key was replaced or the file came from another device, it counts as
/// damaged.
pub struct TrustStore {
    file: Option<(PathBuf, Identity)>,
    peers: Mutex<Vec<Peer>>,
}

impl TrustStore {
    /// Trusts nobody and forgets everything; for tests.
    pub fn in_memory() -> Self {
        Self { file: None, peers: Mutex::default() }
    }

    /// Read the list from `path`. If it is damaged, nobody is trusted until
    /// the user approves the devices again.
    pub fn open(path: &Path, identity: &Identity) -> Self {
        let peers = match load_json::<List>(path) {
            Ok(list) if ct_eq(&list.tag, &identity.tag(&List::to_tag(&list.peers))) => list.peers,
            Ok(_) => {
                warn!("the list of trusted devices was not written with this device's key, trusting none");
                Vec::new()
            }
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                warn!("the list of trusted devices cannot be read, trusting none: {e}");
                Vec::new()
            }
        };
        Self { file: Some((path.into(), identity.clone())), peers: Mutex::new(peers) }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Peer>> {
        self.peers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, peers: &[Peer]) -> Result<()> {
        let Some((path, identity)) = &self.file else { return Ok(()) };
        let list = List { tag: identity.tag(&List::to_tag(peers)).to_vec(), peers: peers.to_vec() };
        save_json_private(path, &list).context("saving the trusted devices")
    }

    pub fn list(&self) -> Vec<Peer> {
        self.lock().clone()
    }

    /// The trusted devices with names that can be told apart.
    pub fn labels(&self) -> Vec<(PublicKey, String)> {
        let peers = self.lock();
        let is_unique = |name: &str| peers.iter().filter(|p| p.name == name).count() == 1;
        peers
            .iter()
            .map(|p| (p.key, if is_unique(&p.name) { p.name.clone() } else { format!("{} ({})", p.name, p.key) }))
            .collect()
    }

    pub fn is_trusted(&self, key: &PublicKey) -> bool {
        self.lock().iter().any(|p| p.key == *key)
    }

    /// Trust a device from now on. Only call this after the user has compared
    /// the numbers. If it cannot be saved, the device is not trusted.
    pub fn trust(&self, key: PublicKey, name: &str) -> Result<()> {
        let mut peers = self.lock();
        let mut new = peers.clone();
        new.retain(|p| p.key != key);
        if new.len() >= MAX_PEERS {
            new.remove(0); // the one trusted longest ago
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        new.push(Peer { key, name: name.into(), trusted_since: now });
        self.save(&new)?;
        *peers = new;
        Ok(())
    }

    /// Stop trusting a device. Takes effect at once, even if saving fails.
    /// Returns false if it was not trusted.
    pub fn revoke(&self, key: &PublicKey) -> Result<bool> {
        let mut peers = self.lock();
        let before = peers.len();
        peers.retain(|p| p.key != *key);
        if peers.len() == before {
            return Ok(false);
        }
        self.save(&peers)?;
        Ok(true)
    }

    /// Devices can be renamed; show the current name.
    pub fn update_name(&self, key: &PublicKey, name: &str) {
        let mut peers = self.lock();
        let Some(p) = peers.iter_mut().find(|p| p.key == *key && p.name != name) else { return };
        p.name = name.into();
        if let Err(e) = self.save(&peers) {
            warn!("{e}");
        }
    }
}

struct List {
    peers: Vec<Peer>,
    /// Made by the owner's identity.
    tag: Vec<u8>,
}

impl List {
    /// Everything that matters, unambiguously.
    fn to_tag(peers: &[Peer]) -> Vec<u8> {
        let mut out = b"SideScreen v5 trusted devices".to_vec();
        for p in peers {
            out.extend(p.key.0);
            out.extend(p.trusted_since.to_be_bytes());
            out.extend((p.name.len() as u64).to_be_bytes());
            out.extend(p.name.as_bytes());
        }
        out
    }
}

impl ToJson for List {
    fn to_json(&self) -> Value {
        let peers = self.peers.iter().map(|p| {
            Value::object(vec![
                ("public_key", hex_encode(&p.key.0).into()),
                ("name", p.name.as_str().into()),
                ("trusted_since", p.trusted_since.into()),
            ])
        });
        Value::object(vec![("devices", Value::Array(peers.collect())), ("tag", hex_encode(&self.tag).into())])
    }
}

impl FromJson for List {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        let Value::Array(devices) = required(v, "devices")? else { return Err(SchemaError("devices")) };
        devices
            .iter()
            .map(|d| {
                Ok(Peer {
                    key: PublicKey(required_hex(d, "public_key")?.try_into().map_err(|_| SchemaError("public_key"))?),
                    name: required_str(d, "name")?,
                    trusted_since: required_uint(d, "trusted_since")?,
                })
            })
            .collect::<Result<_, _>>()
            .and_then(|peers| Ok(Self { peers, tag: required_hex(v, "tag")? }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: PublicKey = PublicKey([1; 32]);
    const B: PublicKey = PublicKey([2; 32]);

    fn file(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sidescreen-trust-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("trusted.json")
    }

    #[test]
    fn trust_survives_a_restart_and_so_does_revoking() {
        let (path, me) = (file("restart"), Identity::generate());
        let store = TrustStore::open(&path, &me);
        assert!(!store.is_trusted(&A));
        store.trust(A, "Phone \"A\" हाम्रो").unwrap();
        store.trust(B, "B").unwrap();
        store.trust(A, "A again").unwrap(); // not listed twice

        let store = TrustStore::open(&path, &me);
        assert_eq!(store.list().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["B", "A again"]);
        store.update_name(&B, "B renamed");
        assert!(store.revoke(&A).unwrap());
        assert!(!store.revoke(&A).unwrap());
        assert!(!store.is_trusted(&A));

        let store = TrustStore::open(&path, &me);
        assert!(!store.is_trusted(&A) && store.is_trusted(&B));
        assert_eq!(store.list()[0].name, "B renamed");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_damaged_list_trusts_nobody() {
        let (path, me) = (file("damaged"), Identity::generate());
        TrustStore::open(&path, &me).trust(A, "A").unwrap();
        for bad in ["", "{}", "{\"devices\": [{\"name\": \"x\"}]}", "{\"devices\": 7}"] {
            std::fs::write(&path, bad).unwrap();
            assert!(TrustStore::open(&path, &me).list().is_empty(), "{bad}");
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_list_belongs_to_one_identity_and_cannot_be_edited() {
        let (path, me) = (file("owner"), Identity::generate());
        TrustStore::open(&path, &me).trust(A, "A").unwrap();
        assert!(TrustStore::open(&path, &Identity::generate()).list().is_empty(), "another device's list");
        let good = std::fs::read_to_string(&path).unwrap();
        for (from, to) in [(hex_encode(&A.0), hex_encode(&B.0)), ("\"A\"".into(), "\"X\"".into())] {
            assert!(good.contains(&from));
            std::fs::write(&path, good.replace(&from, &to)).unwrap();
            assert!(TrustStore::open(&path, &me).list().is_empty(), "{from} to {to}");
        }
        std::fs::write(&path, good).unwrap();
        assert!(TrustStore::open(&path, &me).is_trusted(&A));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn what_cannot_be_saved_is_not_trusted() {
        // A directory where the file should be.
        let (path, me) = (file("unwritable"), Identity::generate());
        std::fs::create_dir_all(path.join("x")).unwrap();
        let store = TrustStore::open(&path, &me);
        assert!(store.trust(A, "A").is_err());
        assert!(!store.is_trusted(&A));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_list_does_not_grow_without_limit() {
        let store = TrustStore::in_memory();
        for i in 0..100 {
            store.trust(PublicKey([i; 32]), "x").unwrap();
        }
        assert_eq!(store.list().len(), MAX_PEERS);
        assert!(store.is_trusted(&PublicKey([99; 32])));
    }

    #[test]
    fn devices_with_the_same_name_can_be_told_apart() {
        let store = TrustStore::in_memory();
        for (k, n) in [(A, "Pixel"), (B, "Pixel"), (PublicKey([3; 32]), "Galaxy")] {
            store.trust(k, n).unwrap();
        }
        let labels: Vec<_> = store.labels().into_iter().map(|l| l.1).collect();
        assert_eq!(labels, ["Pixel (01010101)", "Pixel (02020202)", "Galaxy"]);
    }

    #[test]
    fn the_number_depends_on_everything() {
        let (t, m, p) = ([1; 32], [2; 32], [3; 32]);
        let c = Comparison::new(&t, &m, &p);
        let n = c.number();
        assert!(n.len() == 6 && n.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(c, Comparison::new(&t, &m, &p));
        let x = [9; 32];
        for other in [Comparison::new(&x, &m, &p), Comparison::new(&t, &x, &p), Comparison::new(&t, &m, &x), Comparison::new(&t, &p, &m)] {
            assert_ne!(n, other.number());
            for side in [Side::Mac, Side::Phone] {
                assert!(!c.is_confirmation(side, other.confirmation(side)));
            }
        }
    }

    #[test]
    fn a_confirmation_fits_one_side_of_one_comparison() {
        let c = Comparison::new(&[1; 32], &[2; 32], &[3; 32]);
        assert!(c.is_confirmation(Side::Mac, c.confirmation(Side::Mac)));
        assert!(c.is_confirmation(Side::Phone, c.confirmation(Side::Phone)));
        // Sending back what the other side sent is no confirmation.
        assert!(!c.is_confirmation(Side::Mac, c.confirmation(Side::Phone)));
        assert!(!c.is_confirmation(Side::Phone, c.confirmation(Side::Mac)));
        for wrong in [&[][..], &[0; 32], &c.confirmation(Side::Mac)[..31], c.number().as_bytes()] {
            assert!(!c.is_confirmation(Side::Mac, wrong));
        }
        assert!(!format!("{c:?}").contains(&hex_encode(c.confirmation(Side::Mac))[..8]));
    }

    /// Two comparisons can show the same six digits. An answer to one of them
    /// must still not count for the other.
    #[test]
    fn the_same_digits_from_another_handshake_do_not_count() {
        let mut seen = std::collections::HashMap::new();
        let (a, b) = (0u32..)
            .find_map(|i| {
                let mut t = [0; 32];
                t[..4].copy_from_slice(&i.to_be_bytes());
                let c = Comparison::new(&t, &[2; 32], &[3; 32]);
                seen.insert(c.number().to_string(), c.clone()).map(|earlier| (earlier, c))
            })
            .unwrap();
        assert_eq!(a.number(), b.number());
        for side in [Side::Mac, Side::Phone] {
            assert!(!a.is_confirmation(side, b.confirmation(side)));
        }
    }

    #[test]
    fn numbers_are_spread_evenly() {
        let mut first_digit = [0u32; 10];
        for i in 0..20_000u32 {
            let mut t = [0; 32];
            t[..4].copy_from_slice(&i.to_be_bytes());
            first_digit[usize::from(Comparison::new(&t, &[0; 32], &[0; 32]).number().as_bytes()[0] - b'0')] += 1;
        }
        assert!(first_digit.iter().all(|n| (1800..2200).contains(n)), "{first_digit:?}");
    }

    #[test]
    fn a_commitment_fits_one_nonce_and_one_handshake() {
        let c = commitment(&[1; 32], &[2; 32]);
        assert!(commitment_matches(&c, &[1; 32], &[2; 32]));
        assert!(!commitment_matches(&c, &[1; 32], &[3; 32]));
        assert!(!commitment_matches(&c, &[3; 32], &[2; 32]));
    }
}
