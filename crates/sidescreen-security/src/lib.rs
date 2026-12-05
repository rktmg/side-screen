//! Session security for SideScreen (protocol v3).
//!
//! # Pairing: SPAKE2 (password-authenticated key exchange)
//! The six-digit code shown on the Mac is **never sent over the wire**.
//! Both sides run symmetric SPAKE2 over Ed25519 with the code as password:
//!
//! ```text
//! client → host : Hello    { client_nonce, pake_message }
//! host   → client: HelloAck { host_nonce,   pake_message }
//! both          : k = SPAKE2.finish(peer_message)              (32 bytes)
//!                 (h2c, c2h) = HKDF-SHA256(ikm = k, salt = cn || hn)
//! client → host : sealed(PairingConfirm)    — proves client knows the code
//! host   → client: sealed(PairingConfirm)    — proves host knows the code
//! ```
//!
//! A passive observer cannot test code guesses offline. An active attacker
//! gets exactly one guess per connection, and the host's [`PairingCode`]
//! rate limiter slows repeated guesses with an exponential back-off instead of
//! a permanent lock-out (a permanent lock-out let any local app deny service).
//!
//! # Transport encryption
//! ChaCha20-Poly1305 with one key per direction. Every sealed frame is
//! `[u32 BE length][u64 BE sequence][ciphertext + tag]`; the sequence is the
//! AEAD nonce and AAD, and strictly increasing sequences are enforced
//! (replay protection).
//!
//! ```ignore
//! let (state, my_msg) = pake_start(code);
//! // … exchange messages …
//! let shared = state.finish(&peer_msg)?;
//! let mut keys = SessionKeys::for_client(&shared, &client_nonce, &host_nonce);
//! ```

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Nonce,
};
use hmac::{Hmac, Mac};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::io::{ErrorKind, Read};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;

type HmacSha256 = Hmac<Sha256>;

/// SPAKE2 identity string; both sides must use the same value.
const PAKE_IDENTITY: &[u8] = b"SideScreen-v3-usb-pairing";
/// Payloads of the key-confirmation messages.
pub const CLIENT_CONFIRM: &[u8] = b"SideScreen-v3 client confirm";
pub const HOST_CONFIRM:   &[u8] = b"SideScreen-v3 host confirm";

/// Failed attempts allowed before back-off starts.
const FREE_ATTEMPTS: u32 = 3;
/// Upper bound for the back-off delay.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

// ── Pairing code + rate limiter ───────────────────────────────────────────

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PairingError {
    #[error("pairing code must be exactly six decimal digits")]
    InvalidFormat,
    #[error("pairing code did not match")]
    Mismatch,
    #[error("too many failed attempts — try again in {retry_after_secs} s")]
    RateLimited { retry_after_secs: u64 },
    #[error("malformed key-exchange message")]
    BadPakeMessage,
}

pub fn is_valid_code_format(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Default)]
struct Limiter {
    failures:      u32,
    blocked_until: Option<Instant>,
}

impl Limiter {
    fn check(&self, now: Instant) -> Result<(), PairingError> {
        match self.blocked_until {
            Some(t) if t > now => {
                let secs = (t - now).as_secs_f64().ceil() as u64;
                Err(PairingError::RateLimited { retry_after_secs: secs.max(1) })
            }
            _ => Ok(()),
        }
    }
    fn fail(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        if self.failures > FREE_ATTEMPTS {
            let exp = (self.failures - FREE_ATTEMPTS - 1).min(16);
            let delay = Duration::from_secs(1u64 << exp).min(MAX_BACKOFF);
            self.blocked_until = Some(now + delay);
        }
    }
    fn succeed(&mut self) {
        self.failures = 0;
        self.blocked_until = None;
    }
}

/// The host's pairing code. Clones share one rate limiter.
#[derive(Debug, Clone)]
pub struct PairingCode {
    code:    String,
    limiter: Arc<Mutex<Limiter>>,
}

impl PairingCode {
    /// Uniformly random six-digit code (rejection sampling, no modulo bias).
    pub fn generate() -> Self {
        const LIMIT: u32 = u32::MAX - (u32::MAX % 1_000_000);
        let n = loop {
            let v = OsRng.next_u32();
            if v < LIMIT { break v % 1_000_000; }
        };
        Self::from_code(format!("{n:06}"))
    }

    fn from_code(code: String) -> Self {
        Self { code, limiter: Arc::new(Mutex::new(Limiter::default())) }
    }

    /// For development only: a fixed code from `SIDESCREEN_PAIRING_CODE`.
    pub fn from_env_or_generate() -> Self {
        std::env::var("SIDESCREEN_PAIRING_CODE")
            .ok()
            .filter(|s| is_valid_code_format(s))
            .map(Self::from_code)
            .unwrap_or_else(Self::generate)
    }

    /// Only for showing on the local Mac screen. Never log or transmit it.
    pub fn expose_for_local_ui(&self) -> &str { &self.code }

    /// Is a new pairing attempt allowed right now?
    pub fn check_allowed(&self) -> Result<(), PairingError> { self.check_allowed_at(Instant::now()) }
    pub fn record_failure(&self) { self.record_failure_at(Instant::now()) }
    pub fn record_success(&self) {
        if let Ok(mut l) = self.limiter.lock() { l.succeed(); }
    }
    pub fn failures(&self) -> u32 { self.limiter.lock().map(|l| l.failures).unwrap_or(u32::MAX) }

    fn check_allowed_at(&self, now: Instant) -> Result<(), PairingError> {
        match self.limiter.lock() {
            Ok(l) => l.check(now),
            Err(_) => Err(PairingError::RateLimited { retry_after_secs: 60 }),
        }
    }
    fn record_failure_at(&self, now: Instant) {
        if let Ok(mut l) = self.limiter.lock() { l.fail(now); }
    }

    /// Start the host side of SPAKE2 with this code.
    pub fn pake_start(&self) -> (PakeState, Vec<u8>) { pake_start(&self.code) }
}

// ── SPAKE2 ────────────────────────────────────────────────────────────────

/// In-progress SPAKE2 exchange (one per connection attempt).
pub struct PakeState(Spake2<Ed25519Group>);

/// Begin SPAKE2. Returns the state and the message to send to the peer.
pub fn pake_start(code: &str) -> (PakeState, Vec<u8>) {
    let (s, msg) = Spake2::<Ed25519Group>::start_symmetric(
        &Password::new(code.as_bytes()),
        &Identity::new(PAKE_IDENTITY),
    );
    (PakeState(s), msg)
}

impl PakeState {
    /// Complete SPAKE2. A wrong code does NOT fail here — it produces a
    /// different key, which the key-confirmation step then detects.
    pub fn finish(self, peer_message: &[u8]) -> Result<[u8; 32], PairingError> {
        let key = self.0.finish(peer_message).map_err(|_| PairingError::BadPakeMessage)?;
        let mut out = [0u8; 32];
        if key.len() < 32 { return Err(PairingError::BadPakeMessage); }
        out.copy_from_slice(&key[..32]);
        Ok(out)
    }
}

// ── Nonces ────────────────────────────────────────────────────────────────

pub fn generate_nonce() -> [u8; 32] {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    b
}

/// Reject trivially weak nonces: all-zero or all-same byte.
pub fn validate_nonce(nonce: &[u8; 32]) -> bool {
    !nonce.windows(2).all(|w| w[0] == w[1])
}

// ── HKDF-SHA256 ───────────────────────────────────────────────────────────

fn hkdf_expand(prk: &[u8; 32], info: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(prk).expect("HMAC accepts any key length");
    mac.update(info);
    mac.update(&[0x01u8]);
    mac.finalize().into_bytes().into()
}

/// Derive `(host_to_client, client_to_host)` keys from the SPAKE2 secret.
pub fn derive_session_keys(
    shared_secret: &[u8; 32],
    client_nonce:  &[u8; 32],
    host_nonce:    &[u8; 32],
) -> ([u8; 32], [u8; 32]) {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(client_nonce);
    salt[32..].copy_from_slice(host_nonce);

    let mut mac = HmacSha256::new_from_slice(&salt).expect("HMAC accepts any key length");
    mac.update(shared_secret);
    let prk: [u8; 32] = mac.finalize().into_bytes().into();

    (hkdf_expand(&prk, b"SideScreen-v3-host-to-client"),
     hkdf_expand(&prk, b"SideScreen-v3-client-to-host"))
}

// ── ChaCha20-Poly1305 ─────────────────────────────────────────────────────

pub const MAX_PLAINTEXT: usize = 33 * 1024 * 1024;

pub struct SessionCipher {
    cipher:   ChaCha20Poly1305,
    send_seq: u64,
    recv_seq: u64,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CipherError {
    #[error("decryption failed (authentication tag mismatch or corruption)")]
    AuthFailed,
    #[error("replay detected: seq {received} < expected {expected}")]
    Replay { received: u64, expected: u64 },
    #[error("message too large")]
    TooLarge,
    #[error("send sequence exhausted")]
    SequenceExhausted,
}

impl SessionCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { cipher: ChaCha20Poly1305::new(key.into()), send_seq: 0, recv_seq: 0 }
    }

    fn make_nonce(seq: u64) -> Nonce {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&seq.to_be_bytes());
        Nonce::from(n)
    }

    /// Output: `[8-byte seq BE][ciphertext + 16-byte tag]`.
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CipherError> {
        if plaintext.len() > MAX_PLAINTEXT { return Err(CipherError::TooLarge); }
        if self.send_seq == u64::MAX { return Err(CipherError::SequenceExhausted); }
        let seq = self.send_seq;
        let aad = seq.to_be_bytes();
        let ct  = self.cipher
            .encrypt(&Self::make_nonce(seq), Payload { msg: plaintext, aad: &aad })
            .map_err(|_| CipherError::AuthFailed)?;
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
        let pt = self.cipher
            .decrypt(&Self::make_nonce(seq), Payload { msg: &frame[8..], aad: &frame[..8] })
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

impl SessionKeys {
    /// Host sends on host→client and receives on client→host.
    pub fn for_host(secret: &[u8; 32], client_nonce: &[u8; 32], host_nonce: &[u8; 32]) -> Self {
        let (h2c, c2h) = derive_session_keys(secret, client_nonce, host_nonce);
        Self { send: SessionCipher::new(&h2c), recv: SessionCipher::new(&c2h) }
    }
    /// Client sends on client→host and receives on host→client.
    pub fn for_client(secret: &[u8; 32], client_nonce: &[u8; 32], host_nonce: &[u8; 32]) -> Self {
        let (h2c, c2h) = derive_session_keys(secret, client_nonce, host_nonce);
        Self { send: SessionCipher::new(&c2h), recv: SessionCipher::new(&h2c) }
    }
}

// ── Sealed stream framing ─────────────────────────────────────────────────

/// A zero length prefix is never a valid sealed frame. The host sends it,
/// unencrypted, to say "key confirmation failed — wrong pairing code".
pub const REJECT_SENTINEL: [u8; 4] = [0, 0, 0, 0];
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

#[derive(Debug, Error)]
pub enum ChannelError {
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("peer closed the connection")]
    Closed,
    #[error("peer rejected pairing (wrong code)")]
    Rejected,
    #[error("invalid sealed frame length {0}")]
    BadLength(usize),
    #[error("{0}")]
    Cipher(#[from] CipherError),
}

/// Incremental reader of sealed frames. Keeps partial data across read
/// timeouts, so it is safe to use with short socket timeouts for polling.
#[derive(Debug, Default)]
pub struct SealedReader {
    buffer:   Vec<u8>,
    expected: Option<usize>,
}

impl SealedReader {
    pub fn new() -> Self { Self::default() }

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
            if len == 0 { return Err(ChannelError::Rejected); }
            if !(MIN_SEALED..=MAX_SEALED).contains(&len) { return Err(ChannelError::BadLength(len)); }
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

// ── Serialisable nonce ────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionNonce {
    pub nonce: [u8; 32],
}

impl SessionNonce {
    pub fn generate() -> Self { Self { nonce: generate_nonce() } }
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

    fn shared(code_a: &str, code_b: &str) -> ([u8; 32], [u8; 32]) {
        let (a, ma) = pake_start(code_a);
        let (b, mb) = pake_start(code_b);
        (a.finish(&mb).unwrap(), b.finish(&ma).unwrap())
    }

    #[test]
    fn code_is_six_digits() {
        for _ in 0..100 {
            let c = PairingCode::generate();
            assert!(is_valid_code_format(c.expose_for_local_ui()));
        }
    }
    #[test]
    fn code_format_validation() {
        assert!(is_valid_code_format("012345"));
        assert!(!is_valid_code_format("12345"));
        assert!(!is_valid_code_format("1234567"));
        assert!(!is_valid_code_format("12a456"));
    }
    #[test]
    fn pake_same_code_same_key() {
        let (a, b) = shared("482915", "482915");
        assert_eq!(a, b);
    }
    #[test]
    fn pake_wrong_code_different_key() {
        let (a, b) = shared("482915", "482916");
        assert_ne!(a, b);
    }
    #[test]
    fn pake_rejects_garbage() {
        let (a, _) = pake_start("123456");
        assert_eq!(a.finish(&[1, 2, 3]), Err(PairingError::BadPakeMessage));
    }
    #[test]
    fn limiter_allows_free_attempts_then_backs_off() {
        let c = PairingCode::generate();
        let t0 = Instant::now();
        for _ in 0..FREE_ATTEMPTS {
            assert!(c.check_allowed_at(t0).is_ok());
            c.record_failure_at(t0);
        }
        assert!(c.check_allowed_at(t0).is_ok());
        c.record_failure_at(t0); // 4th failure → 1 s
        assert!(matches!(c.check_allowed_at(t0), Err(PairingError::RateLimited { .. })));
        assert!(c.check_allowed_at(t0 + Duration::from_secs(2)).is_ok());
    }
    #[test]
    fn limiter_backoff_is_capped_and_not_permanent() {
        let c = PairingCode::generate();
        let t0 = Instant::now();
        for _ in 0..40 { c.record_failure_at(t0); }
        assert!(c.check_allowed_at(t0 + MAX_BACKOFF + Duration::from_secs(1)).is_ok());
    }
    #[test]
    fn limiter_shared_by_clones_and_reset_on_success() {
        let a = PairingCode::generate();
        let b = a.clone();
        for _ in 0..5 { a.record_failure(); }
        assert!(b.check_allowed().is_err());
        b.record_success();
        assert!(a.check_allowed().is_ok());
        assert_eq!(a.failures(), 0);
    }
    #[test]
    fn nonce_checks() {
        assert!(!validate_nonce(&[0u8; 32]));
        assert!(!validate_nonce(&[0xAA; 32]));
        assert!(validate_nonce(&generate_nonce()));
    }
    #[test]
    fn keys_directional_and_secret_sensitive() {
        let (cn, hn) = ([1u8; 32], [2u8; 32]);
        let (h2c, c2h) = derive_session_keys(&[7u8; 32], &cn, &hn);
        assert_ne!(h2c, c2h);
        let (h2c_b, _) = derive_session_keys(&[8u8; 32], &cn, &hn);
        assert_ne!(h2c, h2c_b);
        assert_eq!(derive_session_keys(&[7u8; 32], &cn, &hn), (h2c, c2h));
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
    fn full_session_with_confirmation() {
        let (cn, hn) = (generate_nonce(), generate_nonce());
        let (ks_c, ks_h) = shared("135790", "135790");
        let mut client = SessionKeys::for_client(&ks_c, &cn, &hn);
        let mut host   = SessionKeys::for_host(&ks_h, &cn, &hn);

        let wire = seal(&mut client.send, CLIENT_CONFIRM).unwrap();
        let mut r = SealedReader::new();
        assert_eq!(r.poll(&mut wire.as_slice(), &mut host.recv).unwrap().unwrap(), CLIENT_CONFIRM);

        let wire = seal(&mut host.send, HOST_CONFIRM).unwrap();
        let mut r = SealedReader::new();
        assert_eq!(r.poll(&mut wire.as_slice(), &mut client.recv).unwrap().unwrap(), HOST_CONFIRM);
    }
    #[test]
    fn wrong_code_fails_confirmation() {
        let (cn, hn) = (generate_nonce(), generate_nonce());
        let (ks_c, ks_h) = shared("111111", "222222");
        let mut client = SessionKeys::for_client(&ks_c, &cn, &hn);
        let mut host   = SessionKeys::for_host(&ks_h, &cn, &hn);
        let wire = seal(&mut client.send, CLIENT_CONFIRM).unwrap();
        let mut r = SealedReader::new();
        assert!(matches!(r.poll(&mut wire.as_slice(), &mut host.recv),
            Err(ChannelError::Cipher(CipherError::AuthFailed))));
    }
    #[test]
    fn reader_handles_partial_frames_and_sentinel() {
        let key = [3u8; 32];
        let mut enc = SessionCipher::new(&key);
        let mut dec = SessionCipher::new(&key);
        let wire = seal(&mut enc, b"split me").unwrap();
        let mut r = SealedReader::new();
        let (a, b) = wire.split_at(5);
        // First half arrives, then the socket times out.
        assert!(r.poll(&mut TimeoutReader(a.to_vec()), &mut dec).unwrap().is_none());
        assert_eq!(r.poll(&mut TimeoutReader(b.to_vec()), &mut dec).unwrap().unwrap(), b"split me");

        let mut r = SealedReader::new();
        assert!(matches!(r.poll(&mut &REJECT_SENTINEL[..], &mut dec), Err(ChannelError::Rejected)));
    }
}
