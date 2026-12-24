//! Session security for SideScreen (protocol v5).
//!
//! # Who is there: Noise XX
//! Every device has a key pair ([`Identity`]). Every connection begins with
//! the handshake `Noise_XX_25519_ChaChaPoly_SHA256`, which proves to each side
//! which public key the other one owns and yields fresh keys. See
//! `sidescreen_crypto::Handshake`.
//!
//! # Whether to trust it: once, by the user
//! The first time, both screens show the same number and the user confirms it
//! on both devices ([`trust`]). From then on the public key is remembered in a
//! [`TrustStore`] on each side, and nothing has to be entered or confirmed.
//!
//! # Transport encryption
//! ChaCha20-Poly1305 with one key per direction, taken from the handshake.
//! Every sealed frame is `[u32 BE length][u64 BE sequence][ciphertext + tag]`;
//! the sequence is the AEAD nonce and AAD, and strictly increasing sequences
//! are enforced (replay protection).

#![forbid(unsafe_code)]

mod identity;
pub mod trust;

pub use identity::{Identity, Kept, PublicKey, Vault, VaultError};
pub use trust::{Admission, Peer, TrustStore};

use sidescreen_base::random_bytes;
use sidescreen_crypto::{Finished, Handshake, NoiseError};
use std::fmt;
use std::io::{ErrorKind, Read};

/// Mixed into the handshake: both sides must speak the same version.
const PROLOGUE: &[u8] = b"SideScreen v5";

/// Begin a handshake as this device. The phone is the initiator.
pub fn handshake(identity: &Identity, initiator: bool) -> Handshake {
    Handshake::new(initiator, identity.private, random_bytes(), PROLOGUE)
}

pub fn generate_nonce() -> [u8; 32] {
    random_bytes()
}

// ── ChaCha20-Poly1305 ─────────────────────────────────────────────────────

pub const MAX_PLAINTEXT: usize = 33 * 1024 * 1024;

pub struct SessionCipher {
    key:      [u8; 32],
    send_seq: u64,
    recv_seq: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CipherError {
    AuthFailed,
    Replay { received: u64, expected: u64 },
    TooLarge,
    SequenceExhausted,
}

impl fmt::Display for CipherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthFailed => f.write_str("decryption failed (tag mismatch or corruption)"),
            Self::Replay { received, expected } => {
                write!(f, "replay detected: sequence {received} < expected {expected}")
            }
            Self::TooLarge => f.write_str("message too large"),
            Self::SequenceExhausted => f.write_str("send sequence exhausted"),
        }
    }
}

impl std::error::Error for CipherError {}

impl SessionCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { key: *key, send_seq: 0, recv_seq: 0 }
    }

    fn make_nonce(seq: u64) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&seq.to_be_bytes());
        n
    }

    /// Output: `[8-byte seq BE][ciphertext + 16-byte tag]`.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CipherError> {
        if plaintext.len() > MAX_PLAINTEXT { return Err(CipherError::TooLarge); }
        if self.send_seq == u64::MAX { return Err(CipherError::SequenceExhausted); }
        let seq = self.send_seq;
        let aad = seq.to_be_bytes();
        let ct  = sidescreen_crypto::seal(&self.key, &Self::make_nonce(seq), &aad, plaintext);
        self.send_seq += 1;
        let mut out = Vec::with_capacity(8 + ct.len());
        out.extend_from_slice(&aad);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    pub fn decrypt(&mut self, frame: &[u8]) -> Result<Vec<u8>, CipherError> {
        if frame.len() < 8 + 16 { return Err(CipherError::AuthFailed); }
        let seq = u64::from_be_bytes(frame[..8].try_into().expect("8 bytes"));
        if seq < self.recv_seq {
            return Err(CipherError::Replay { received: seq, expected: self.recv_seq });
        }
        let pt = sidescreen_crypto::open(&self.key, &Self::make_nonce(seq), &frame[..8], &frame[8..])
            .map_err(|_| CipherError::AuthFailed)?;
        self.recv_seq = seq.saturating_add(1);
        Ok(pt)
    }
}

/// A matched pair of directional ciphers for one endpoint.
pub struct SessionKeys {
    pub send: SessionCipher,
    pub recv: SessionCipher,
}

/// Result of a handshake: ciphers, and who the other side is.
pub struct Secured {
    pub keys: SessionKeys,
    pub peer: PublicKey,
    pub transcript: [u8; 32],
}

impl Secured {
    pub fn new(done: Handshake, initiator: bool) -> Result<Self, NoiseError> {
        let Finished { initiator_key, responder_key, transcript, remote_static } = done.finish()?;
        let (send, recv) = if initiator { (initiator_key, responder_key) } else { (responder_key, initiator_key) };
        Ok(Self {
            keys: SessionKeys { send: SessionCipher::new(&send), recv: SessionCipher::new(&recv) },
            peer: PublicKey(remote_static),
            transcript,
        })
    }
}

// ── Sealed stream framing ─────────────────────────────────────────────────

const MIN_SEALED: usize = 8 + 16;
const MAX_SEALED: usize = MAX_PLAINTEXT + 8 + 16;

/// Encrypt `plaintext` and prepend the 4-byte length prefix.
pub fn seal(cipher: &mut SessionCipher, plaintext: &[u8]) -> Result<Vec<u8>, CipherError> {
    let ct = cipher.encrypt(plaintext)?;
    let mut out = Vec::with_capacity(4 + ct.len());
    out.extend_from_slice(&(ct.len() as u32).to_be_bytes());
    out.extend_from_slice(&ct);
    Ok(out)
}

#[derive(Debug)]
pub enum ChannelError {
    Io(std::io::Error),
    Closed,
    BadLength(usize),
    Cipher(CipherError),
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O: {e}"),
            Self::Closed => f.write_str("the other side closed the connection"),
            Self::BadLength(n) => write!(f, "invalid sealed frame length {n}"),
            Self::Cipher(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for ChannelError {}

impl From<std::io::Error> for ChannelError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<CipherError> for ChannelError {
    fn from(e: CipherError) -> Self {
        Self::Cipher(e)
    }
}

/// Incremental reader of sealed frames. Keeps partial data across read
/// timeouts, so it is safe to use with short socket timeouts for polling.
#[derive(Debug)]
pub struct SealedReader {
    buffer:   Vec<u8>,
    expected: Option<usize>,
    max:      usize,
}

impl Default for SealedReader {
    fn default() -> Self { Self { buffer: Vec::new(), expected: None, max: MAX_SEALED } }
}

impl SealedReader {
    pub fn new() -> Self { Self::default() }

    /// Refuse frames with more than `max` bytes of plaintext from now on.
    pub fn set_limit(&mut self, max: usize) {
        self.max = max.saturating_add(MIN_SEALED).min(MAX_SEALED);
    }

    /// Returns `Ok(Some(plaintext))` for a complete frame, `Ok(None)` if the
    /// read timed out / would block before a whole frame arrived.
    pub fn poll<R: Read>(&mut self, r: &mut R, cipher: &mut SessionCipher)
        -> Result<Option<Vec<u8>>, ChannelError>
    {
        loop {
            if let Some(pt) = self.try_take(cipher)? { return Ok(Some(pt)); }
            let mut temp = [0u8; 64 * 1024];
            match r.read(&mut temp) {
                Ok(0) => return Err(ChannelError::Closed),
                Ok(n) => self.buffer.extend_from_slice(&temp[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Ok(None),
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn try_take(&mut self, cipher: &mut SessionCipher) -> Result<Option<Vec<u8>>, ChannelError> {
        if self.expected.is_none() && self.buffer.len() >= 4 {
            let len = u32::from_be_bytes(self.buffer[..4].try_into().expect("4 bytes")) as usize;
            if !(MIN_SEALED..=self.max).contains(&len) { return Err(ChannelError::BadLength(len)); }
            self.buffer.drain(..4);
            self.expected = Some(len);
        }
        if let Some(len) = self.expected {
            if self.buffer.len() >= len {
                let frame: Vec<u8> = self.buffer.drain(..len).collect();
                self.expected = None;
                return Ok(Some(cipher.decrypt(&frame)?));
            }
        }
        Ok(None)
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Yields its bytes once, then reports a read timeout (like a socket).
    struct TimeoutReader(Vec<u8>);
    impl Read for TimeoutReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0.is_empty() { return Err(ErrorKind::TimedOut.into()); }
            let n = buf.len().min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0.drain(..n);
            Ok(n)
        }
    }

    fn connect(phone: &Identity, mac: &Identity) -> (Secured, Secured) {
        let (mut p, mut m) = (handshake(phone, true), handshake(mac, false));
        m.read(&p.write(b"").unwrap()).unwrap();
        p.read(&m.write(b"").unwrap()).unwrap();
        m.read(&p.write(b"").unwrap()).unwrap();
        (Secured::new(p, true).unwrap(), Secured::new(m, false).unwrap())
    }

    #[test]
    fn both_sides_learn_who_the_other_is_and_can_talk() {
        let (phone, mac) = (Identity::generate(), Identity::generate());
        let (mut p, mut m) = connect(&phone, &mac);
        assert_eq!((p.peer, m.peer), (mac.public(), phone.public()));
        assert_eq!(p.transcript, m.transcript);
        for (from, to) in [(&mut p.keys.send, &mut m.keys.recv), (&mut m.keys.send, &mut p.keys.recv)] {
            let wire = seal(from, b"hello").unwrap();
            assert_eq!(SealedReader::new().poll(&mut wire.as_slice(), to).unwrap().unwrap(), b"hello");
        }
        // Neither direction accepts the other's messages.
        let wire = seal(&mut p.keys.send, b"echo").unwrap();
        assert!(SealedReader::new().poll(&mut wire.as_slice(), &mut p.keys.recv).is_err());
    }

    #[test]
    fn every_connection_has_new_keys() {
        let (phone, mac) = (Identity::generate(), Identity::generate());
        let (a, _) = connect(&phone, &mac);
        let (b, _) = connect(&phone, &mac);
        assert_ne!(a.transcript, b.transcript);
        assert_ne!(a.keys.send.key, b.keys.send.key);
        assert_eq!(a.peer, b.peer);
    }

    #[test]
    fn cipher_roundtrip_replay_tamper() {
        let key = [0xABu8; 32];
        let mut enc = SessionCipher::new(&key);
        let mut dec = SessionCipher::new(&key);
        let ct = enc.encrypt(b"payload").unwrap();
        assert_eq!(dec.decrypt(&ct).unwrap(), b"payload");
        assert!(matches!(dec.decrypt(&ct), Err(CipherError::Replay { .. })));
        let mut ct2 = enc.encrypt(b"x").unwrap();
        let last = ct2.len() - 1;
        ct2[last] ^= 1;
        assert_eq!(dec.decrypt(&ct2), Err(CipherError::AuthFailed));
    }
    #[test]
    fn reader_limit_applies_before_any_data_is_read() {
        let mut enc = SessionCipher::new(&[3; 32]);
        let mut dec = SessionCipher::new(&[3; 32]);
        let mut r = SealedReader::new();
        r.set_limit(100);
        let fits = seal(&mut enc, &[1; 100]).unwrap();
        assert_eq!(r.poll(&mut fits.as_slice(), &mut dec).unwrap().unwrap(), [1; 100]);
        let too_big = seal(&mut enc, &[1; 101]).unwrap();
        assert!(matches!(r.poll(&mut &too_big[..4], &mut dec), Err(ChannelError::BadLength(125))));
    }
    #[test]
    fn reader_handles_partial_frames() {
        let key = [3u8; 32];
        let mut enc = SessionCipher::new(&key);
        let mut dec = SessionCipher::new(&key);
        let wire = seal(&mut enc, b"split me").unwrap();
        let mut r = SealedReader::new();
        let (a, b) = wire.split_at(5);
        // First half arrives, then the socket times out.
        assert!(r.poll(&mut TimeoutReader(a.to_vec()), &mut dec).unwrap().is_none());
        assert_eq!(r.poll(&mut TimeoutReader(b.to_vec()), &mut dec).unwrap().unwrap(), b"split me");

        for length in [0u32, 1, 23] {
            let mut r = SealedReader::new();
            assert!(matches!(r.poll(&mut &length.to_be_bytes()[..], &mut dec), Err(ChannelError::BadLength(_))));
        }
    }
}
