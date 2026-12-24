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
use sidescreen_base::{info, random_bytes, warn, Context, Result};
use sidescreen_crypto::{ct_eq, hkdf_expand, hkdf_extract, hmac_sha256, sha256};
use sidescreen_json::{hex_encode, required, required_hex, required_str, required_uint, FromJson, SchemaError, ToJson, Value};
use sidescreen_storage::{load_json, save_json_private, StorageError};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

/// A secret that both devices keep once they trust each other. With it a phone
/// shows in its very first message that it is a trusted one, so that it can be
/// preferred when many programs connect at once. It grants nothing else: the
/// handshake must still prove the key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Admission(pub(crate) [u8; 32]);

impl Admission {
    /// Goes with one handshake only, because its first message is always new.
    fn pass(&self, first_message: &[u8]) -> [u8; 32] {
        hmac_sha256(&self.0, &[b"SideScreen v5 pass".as_slice(), first_message].concat())
    }

    /// For tests that skip the comparison.
    pub fn random() -> Self {
        Self(random_bytes())
    }
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Admission(…)")
    }
}

/// How many passes a phone sends: one for each Mac it has trusted last. It is
/// always this number, so that it tells nobody how many Macs there are.
pub const PASSES: usize = 8;

/// One comparison: the number both users look at, and what it stands for.
#[derive(Clone, PartialEq, Eq)]
pub struct Comparison {
    number: String,
    by_mac: [u8; 32],
    by_phone: [u8; 32],
    admission: Admission,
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
        let mut admission = [0; 32];
        hkdf_expand(&prk, b"SideScreen v5 admission", &mut admission);
        Self { by_mac: by("Mac"), by_phone: by("phone"), number, admission: Admission(admission) }
    }

    /// To be kept with the other device's key once both users have confirmed.
    pub fn admission(&self) -> Admission {
        self.admission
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
    pub admission: Admission,
}

/// The trusted devices, kept in a private file.
///
/// The file belongs to one identity. With another one, for example because the
/// device's key was replaced or the file came from another device, it counts as
/// damaged.
///
/// Losing trust always wins over keeping it. If the file changes while the app
/// runs, devices that are gone from it are no longer trusted, but none is added.
/// If a revocation cannot be saved, the file is destroyed rather than left with
/// the old list in it.
pub struct TrustStore {
    file: Option<File>,
    state: Mutex<State>,
}

struct File {
    path: PathBuf,
    identity: Identity,
}

#[derive(Default)]
struct State {
    peers: Vec<Peer>,
    /// The file as this app last read or wrote it.
    seen: Option<Stamp>,
    /// When the file does not have the current list: the time of the last
    /// attempt to write it.
    unsaved: Option<Instant>,
}

/// Changes whenever the file is replaced or written.
type Stamp = (u64, u64, i64, i64, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.dev(), m.ino(), m.mtime(), m.mtime_nsec(), m.size()))
}

/// Pause between attempts to save what could not be saved.
const SAVE_AGAIN: Duration = Duration::from_secs(5);

impl File {
    /// `None`: there is no list that can be used.
    fn read(&self) -> Option<Vec<Peer>> {
        match load_json::<List>(&self.path) {
            Ok(list) if ct_eq(&list.tag, &self.identity.tag(&List::to_tag(&list.peers))) => return Some(list.peers),
            Ok(_) => warn!("the list of trusted devices was not written with this device's key, trusting none"),
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!("the list of trusted devices cannot be read, trusting none: {e}"),
        }
        None
    }

    fn write(&self, peers: &[Peer]) -> Result<()> {
        let list = List { tag: self.identity.tag(&List::to_tag(peers)).to_vec(), peers: peers.to_vec() };
        save_json_private(&self.path, &list).context("saving the trusted devices")
    }

    /// Make sure that nobody is trusted because of this file. Needs no space.
    fn destroy(&self) -> std::io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            // The folder may be read-only, but not the file.
            Err(_) => std::fs::OpenOptions::new().write(true).truncate(true).open(&self.path)?.sync_all(),
            Ok(()) => Ok(()),
        }
    }
}

impl Default for TrustStore {
    fn default() -> Self { Self::in_memory() }
}

impl TrustStore {
    /// Trusts nobody and forgets everything; for tests, and for a device whose
    /// storage cannot be used.
    pub fn in_memory() -> Self {
        Self { file: None, state: Mutex::default() }
    }

    /// Read the list from `path`. If it is damaged, nobody is trusted until
    /// the user approves the devices again.
    pub fn open(path: &Path, identity: &Identity) -> Self {
        let file = File { path: path.into(), identity: identity.clone() };
        // Before reading, so that a change in between is noticed later.
        let seen = stamp(path);
        let state = State { peers: file.read().unwrap_or_default(), seen, unsaved: None };
        Self { file: Some(file), state: Mutex::new(state) }
    }

    /// The current state, after a look at the file. If nothing changed, that
    /// only reads its date.
    fn lock(&self) -> MutexGuard<'_, State> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(file) = &self.file else { return s };
        if let Some(last) = s.unsaved {
            if last.elapsed() >= SAVE_AGAIN {
                self.save_later(&mut s);
            }
            return s;
        }
        let now = stamp(&file.path);
        if now != s.seen {
            s.seen = now;
            let left = file.read().unwrap_or_default();
            s.peers.retain(|p| left.iter().any(|l| l.key == p.key));
            warn!("another program changed the trusted devices; {} are left", s.peers.len());
        }
        s
    }

    fn write(&self, s: &mut State, peers: &[Peer]) -> Result<()> {
        let Some(file) = &self.file else { return Ok(()) };
        file.write(peers)?;
        s.seen = stamp(&file.path);
        s.unsaved = None;
        Ok(())
    }

    /// Try again to save what is already in force.
    fn save_later(&self, s: &mut State) {
        let peers = s.peers.clone();
        match self.write(s, &peers) {
            Ok(()) => info!("the trusted devices are saved now"),
            Err(_) => s.unsaved = Some(Instant::now()),
        }
    }

    pub fn list(&self) -> Vec<Peer> {
        self.lock().peers.clone()
    }

    /// The trusted devices with names that can be told apart.
    pub fn labels(&self) -> Vec<(PublicKey, String)> {
        let peers = &self.lock().peers;
        let is_unique = |name: &str| peers.iter().filter(|p| p.name == name).count() == 1;
        peers
            .iter()
            .map(|p| (p.key, if is_unique(&p.name) { p.name.clone() } else { format!("{} ({})", p.name, p.key) }))
            .collect()
    }

    pub fn is_trusted(&self, key: &PublicKey) -> bool {
        self.lock().peers.iter().any(|p| p.key == *key)
    }

    /// For the phone's first message: shows a Mac that trusts it who is there, and
    /// tells nothing to anybody else.
    pub fn passes(&self, first_message: &[u8]) -> Vec<[u8; 32]> {
        let s = self.lock();
        let real = s.peers.iter().rev().map(|p| p.admission.pass(first_message));
        real.chain(std::iter::repeat_with(random_bytes)).take(PASSES).collect()
    }

    /// Which trusted phone sent this first message, going by its passes, and the
    /// pass that shows it. Until the handshake is complete this is only a claim.
    pub fn announced(&self, first_message: &[u8], passes: &[[u8; 32]]) -> Option<(PublicKey, [u8; 32])> {
        self.lock().peers.iter().find_map(|p| {
            let pass = p.admission.pass(first_message);
            passes.iter().take(PASSES).any(|q| ct_eq(q, &pass)).then_some((p.key, pass))
        })
    }

    /// The list could not be saved yet. What it says is in force until the app
    /// ends; then it depends on [`revoke`](Self::revoke)'s result.
    pub fn is_unsaved(&self) -> bool {
        self.lock().unsaved.is_some()
    }

    /// Trust a device from now on. Only call this after the user has compared
    /// the numbers. If it cannot be saved, the device is not trusted.
    pub fn trust(&self, key: PublicKey, name: &str, admission: Admission) -> Result<()> {
        let mut s = self.lock();
        let mut new = s.peers.clone();
        new.retain(|p| p.key != key);
        if new.len() >= MAX_PEERS {
            new.remove(0); // the one trusted longest ago
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        new.push(Peer { key, name: name.into(), trusted_since: now, admission });
        self.write(&mut s, &new)?;
        s.peers = new;
        Ok(())
    }

    /// Stop trusting a device, at once and for good. Returns false if it was not
    /// trusted.
    ///
    /// If the new list cannot be saved, the old one is destroyed: after a restart
    /// all devices must be confirmed again, unless saving works by then. An error
    /// means that not even that was possible. The device is blocked while the app
    /// runs, and saving is tried again and again, but a restart before it works
    /// would bring the device back. The user must be told.
    pub fn revoke(&self, key: &PublicKey) -> Result<bool> {
        let mut s = self.lock();
        let before = s.peers.len();
        s.peers.retain(|p| p.key != *key);
        if s.peers.len() == before {
            return Ok(false);
        }
        let peers = s.peers.clone();
        if let Err(e) = self.write(&mut s, &peers) {
            warn!("{e}");
            s.unsaved = Some(Instant::now());
            if let Some(Err(e)) = self.file.as_ref().map(File::destroy) {
                return Err(e).context("the device is blocked, but this could not be saved; it would be trusted again after a restart");
            }
        }
        Ok(true)
    }

    /// Devices can be renamed; show the current name.
    pub fn update_name(&self, key: &PublicKey, name: &str) {
        let mut s = self.lock();
        let Some(p) = s.peers.iter_mut().find(|p| p.key == *key && p.name != name) else { return };
        p.name = name.into();
        let peers = s.peers.clone();
        if let Err(e) = self.write(&mut s, &peers) {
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
            out.extend(p.admission.0);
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
                ("admission", hex_encode(&p.admission.0).into()),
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
                    admission: Admission(required_hex(d, "admission")?.try_into().map_err(|_| SchemaError("admission"))?),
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
        store.trust(A, "Phone \"A\" हाम्रो", Admission::random()).unwrap();
        store.trust(B, "B", Admission::random()).unwrap();
        store.trust(A, "A again", Admission::random()).unwrap(); // not listed twice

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
        TrustStore::open(&path, &me).trust(A, "A", Admission::random()).unwrap();
        for bad in ["", "{}", "{\"devices\": [{\"name\": \"x\"}]}", "{\"devices\": 7}"] {
            std::fs::write(&path, bad).unwrap();
            assert!(TrustStore::open(&path, &me).list().is_empty(), "{bad}");
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_list_belongs_to_one_identity_and_cannot_be_edited() {
        let (path, me) = (file("owner"), Identity::generate());
        TrustStore::open(&path, &me).trust(A, "A", Admission::random()).unwrap();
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
        assert!(store.trust(A, "A", Admission::random()).is_err());
        assert!(!store.is_trusted(&A));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A full disk, for example. A name this long leaves no room for the
    /// temporary file, so that replacing the list fails, but nothing else.
    fn file_that_cannot_be_replaced(name: &str, me: &Identity) -> PathBuf {
        let path = file(name);
        let store = TrustStore::open(&path, me);
        store.trust(A, "A", Admission::random()).unwrap();
        store.trust(B, "B", Admission::random()).unwrap();
        let long = path.with_file_name(format!("{}.json", "t".repeat(249)));
        std::fs::rename(&path, &long).unwrap();
        long
    }

    #[test]
    fn a_revoked_device_does_not_return_after_a_restart_even_if_saving_fails() {
        let me = Identity::generate();
        let path = file_that_cannot_be_replaced("revoke-full", &me);
        let store = TrustStore::open(&path, &me);
        assert!(store.is_trusted(&A) && store.is_trusted(&B));
        let result = store.revoke(&A);
        assert!(!store.is_trusted(&A));
        assert!(store.is_trusted(&B), "the others go on as long as the app runs");
        assert!(!TrustStore::open(&path, &me).is_trusted(&A), "back after a restart, {result:?}");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn what_could_not_be_saved_is_saved_once_that_works() {
        let me = Identity::generate();
        let path = file_that_cannot_be_replaced("revoke-later", &me);
        let mut store = TrustStore::open(&path, &me);
        assert!(store.revoke(&A).unwrap());
        assert!(store.is_unsaved() && !path.exists());
        assert!(store.trust(PublicKey([3; 32]), "C", Admission::random()).is_err(), "no new trust that cannot be saved");
        // Space again.
        let better = path.with_file_name("trusted.json");
        store.file.as_mut().unwrap().path = better.clone();
        assert!(!better.exists(), "not on every occasion");
        store.state.lock().unwrap().unsaved = Some(Instant::now() - SAVE_AGAIN);
        assert!(!store.is_unsaved());
        let after = TrustStore::open(&better, &me);
        assert!(after.is_trusted(&B) && !after.is_trusted(&A));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// The worst case: nothing at all can be written. It must not be silent.
    #[test]
    fn a_revocation_that_could_come_back_is_an_error() {
        let (path, me) = (file("revoke-gone"), Identity::generate());
        let store = TrustStore::open(&path, &me);
        store.trust(A, "A", Admission::random()).unwrap();
        // The disk is unplugged: the folder is gone, and a file is in its place.
        let (folder, away) = (path.parent().unwrap().to_path_buf(), path.parent().unwrap().with_extension("away"));
        let _ = std::fs::remove_dir_all(&away);
        std::fs::rename(&folder, &away).unwrap();
        std::fs::write(&folder, "").unwrap();
        // The list is gone, so that nobody is trusted any more…
        assert!(!store.is_trusted(&A));
        // …and it is not taken from memory when the disk returns.
        std::fs::remove_file(&folder).unwrap();
        std::fs::rename(&away, &folder).unwrap();
        assert!(!store.is_trusted(&A));

        let store = TrustStore::open(&path, &me);
        let mut s = store.lock();
        std::fs::rename(&folder, &away).unwrap();
        std::fs::write(&folder, "").unwrap();
        s.unsaved = Some(Instant::now()); // it fails between the look and the change
        drop(s);
        let e = store.revoke(&A).unwrap_err().to_string();
        assert!(e.contains("trusted again after a restart"), "{e}");
        assert!(!store.is_trusted(&A) && store.is_unsaved());
        std::fs::remove_file(&folder).unwrap();
        std::fs::rename(&away, &folder).unwrap();
        store.state.lock().unwrap().unsaved = Some(Instant::now() - SAVE_AGAIN);
        assert!(!store.is_trusted(&A) && !store.is_unsaved());
        assert!(!TrustStore::open(&path, &me).is_trusted(&A), "saved after all");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Two copies of the app must not undo each other's changes. (That there is
    /// only one is ensured elsewhere.)
    #[test]
    fn two_stores_never_bring_a_revoked_device_back() {
        let (path, me) = (file("two"), Identity::generate());
        let one = TrustStore::open(&path, &me);
        one.trust(A, "A", Admission::random()).unwrap();
        one.trust(B, "B", Admission::random()).unwrap();
        let two = TrustStore::open(&path, &me);
        two.revoke(&A).unwrap();
        one.trust(PublicKey([3; 32]), "C", Admission::random()).unwrap();
        for store in [&one, &two, &TrustStore::open(&path, &me)] {
            assert!(!store.is_trusted(&A));
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Whatever else changes the file: taking trust away counts at once, adding
    /// some never does.
    #[test]
    fn removing_from_the_file_takes_effect_while_the_app_runs() {
        let (path, me) = (file("outside"), Identity::generate());
        let running = TrustStore::open(&path, &me);
        running.trust(A, "A", Admission::random()).unwrap();
        running.trust(B, "B", Admission::random()).unwrap();
        TrustStore::open(&path, &me).revoke(&A).unwrap();
        assert!(!running.is_trusted(&A) && running.is_trusted(&B));
        // It does not write A back.
        running.update_name(&B, "renamed");
        assert!(!TrustStore::open(&path, &me).is_trusted(&A));
        let c = PublicKey([3; 32]);
        TrustStore::open(&path, &me).trust(c, "C", Admission::random()).unwrap();
        assert!(!running.is_trusted(&c));
        std::fs::remove_file(&path).unwrap();
        assert!(!running.is_trusted(&B) && running.list().is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_list_does_not_grow_without_limit() {
        let store = TrustStore::in_memory();
        for i in 0..100 {
            store.trust(PublicKey([i; 32]), "x", Admission::random()).unwrap();
        }
        assert_eq!(store.list().len(), MAX_PEERS);
        assert!(store.is_trusted(&PublicKey([99; 32])));
    }

    #[test]
    fn devices_with_the_same_name_can_be_told_apart() {
        let store = TrustStore::in_memory();
        for (k, n) in [(A, "Pixel"), (B, "Pixel"), (PublicKey([3; 32]), "Galaxy")] {
            store.trust(k, n, Admission::random()).unwrap();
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
    fn a_pass_shows_the_phone_to_its_mac_only_and_for_one_handshake() {
        let (macs, phones) = (TrustStore::in_memory(), TrustStore::in_memory());
        let secret = Admission::random();
        macs.trust(B, "another Mac", Admission::random()).unwrap();
        macs.trust(A, "Mac", secret).unwrap();
        let phone = PublicKey([7; 32]);
        phones.trust(PublicKey([8; 32]), "another phone", Admission::random()).unwrap();
        phones.trust(phone, "phone", secret).unwrap();
        let passes = macs.passes(b"first");
        assert_eq!(passes.len(), PASSES);
        assert_eq!(phones.announced(b"first", &passes).unwrap().0, phone);
        assert_eq!(phones.announced(b"other", &passes), None);
        assert_eq!(TrustStore::in_memory().announced(b"first", &passes), None);
        phones.revoke(&phone).unwrap();
        assert_eq!(phones.announced(b"first", &passes), None);
        // Somebody who trusts nobody sends as many, and they mean nothing.
        assert_eq!(TrustStore::in_memory().passes(b"first").len(), PASSES);
        let c = Comparison::new(&[1; 32], &[2; 32], &[3; 32]);
        assert_ne!(c.admission(), Comparison::new(&[9; 32], &[2; 32], &[3; 32]).admission());
        assert!(![Side::Mac, Side::Phone].iter().any(|s| *c.confirmation(*s) == c.admission().0));
        assert_eq!(format!("{secret:?}"), "Admission(…)");
    }

    #[test]
    fn a_commitment_fits_one_nonce_and_one_handshake() {
        let c = commitment(&[1; 32], &[2; 32]);
        assert!(commitment_matches(&c, &[1; 32], &[2; 32]));
        assert!(!commitment_matches(&c, &[1; 32], &[3; 32]));
        assert!(!commitment_matches(&c, &[3; 32], &[2; 32]));
    }
}
