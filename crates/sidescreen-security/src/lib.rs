//! Session security for SideScreen (protocol v4).
//!
//! # Pairing: CPace (password-authenticated key exchange)
//! The six-digit code shown on the Mac is **never sent over the wire**.
//! Both sides run CPace over X25519 with the code as password:
//!
//! ```text
//! client -> host : Hello    { client_nonce, pake_message }
//! host   -> client: HelloAck { host_nonce,   pake_message }
//! both           : k = CPace(code, peer_message)               (64 bytes)
//!                  (h2c, c2h) = HKDF-SHA256(ikm = k, salt = cn || hn)
//! client -> host : sealed(PairingConfirm)    proves the client knows the code
//! host   -> client: sealed(PairingConfirm)   proves the host knows the code
//! ```
//!
//! A passive observer cannot test code guesses offline. An active attacker
//! gets exactly one guess per connection, and [`PairingCode::try_guess`]
//! slows repeated guesses down.
//!
//! The limiter must not become a way to lock the real user out, so
//! * only a finished, wrong guess counts; broken or abandoned connections,
//!   which reveal nothing about the code, do not;
//! * the wait is short and capped, and forgotten after a quiet period;
//! * it never affects a phone that is already connected.
//!
//! # Transport encryption
//! ChaCha20-Poly1305 with one key per direction. Every sealed frame is
//! `[u32 BE length][u64 BE sequence][ciphertext + tag]`; the sequence is the
//! AEAD nonce and AAD, and strictly increasing sequences are enforced
//! (replay protection).

#![forbid(unsafe_code)]

use sidescreen_base::random_bytes;
use sidescreen_crypto::{hkdf_expand, hkdf_extract, CPace};
use std::fmt;
use std::io::{ErrorKind, Read};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// CPace channel identifier; both sides must use the same value.
const PAKE_CHANNEL: &[u8] = b"SideScreen-v4-usb-pairing";
/// Payloads of the key-confirmation messages.
pub const CLIENT_CONFIRM: &[u8] = b"SideScreen-v4 client confirm";
pub const HOST_CONFIRM:   &[u8] = b"SideScreen-v4 host confirm";

/// Failed attempts allowed before back-off starts.
const FREE_ATTEMPTS: u32 = 3;
/// Upper bound for the back-off delay. A compromise: at one guess per 15 s,
/// trying all codes takes 173 days (and the code changes at every launch),
/// while the user never waits longer than this once wrong guesses stop.
const MAX_BACKOFF: Duration = Duration::from_secs(15);
/// Earlier failures no longer count after this long without a new one.
const FORGET_AFTER: Duration = Duration::from_secs(120);

// ── Pairing code + rate limiter ───────────────────────────────────────────

#[derive(Debug, PartialEq, Eq)]
pub enum PairingError {
    RateLimited { retry_after_secs: u64 },
    BadPakeMessage,
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited { retry_after_secs } => {
                write!(f, "Too many wrong codes. Try again in {retry_after_secs} s.")
            }
            Self::BadPakeMessage => f.write_str("malformed key-exchange message"),
        }
    }
}

impl std::error::Error for PairingError {}

pub fn is_valid_code_format(code: &str) -> bool {
    code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Default)]
struct Limiter {
    failures:      u32,
    last_failure:  Option<Instant>,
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
    fn recent_failures(&self, now: Instant) -> u32 {
        match self.last_failure {
            Some(t) if now.saturating_duration_since(t) < FORGET_AFTER => self.failures,
            _ => 0,
        }
    }
    fn fail(&mut self, now: Instant) {
        self.failures = self.recent_failures(now).saturating_add(1);
        self.last_failure = Some(now);
        if self.failures > FREE_ATTEMPTS {
            let exp = (self.failures - FREE_ATTEMPTS - 1).min(16);
            let delay = Duration::from_secs(1u64 << exp).min(MAX_BACKOFF);
            self.blocked_until = Some(now + delay);
        }
    }
    fn succeed(&mut self) { *self = Self::default(); }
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
            let v = u32::from_le_bytes(random_bytes());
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

    /// Would a guess be accepted right now? Lets the host answer early; the
    /// decision is made by [`try_guess`](Self::try_guess).
    pub fn check_allowed(&self) -> Result<(), PairingError> { self.lock().check(Instant::now()) }

    /// Submit the outcome of one completed guess. Checking and counting happen
    /// in one step, so parallel connections cannot get extra guesses. While
    /// blocked, the outcome is not revealed, not even if it was correct.
    pub fn try_guess(&self, correct: bool) -> Result<bool, PairingError> {
        self.try_guess_at(correct, Instant::now())
    }

    fn try_guess_at(&self, correct: bool, now: Instant) -> Result<bool, PairingError> {
        let mut l = self.lock();
        l.check(now)?;
        if correct { l.succeed() } else { l.fail(now) }
        Ok(correct)
    }

    /// Wrong guesses since the last success or quiet period.
    pub fn failures(&self) -> u32 { self.lock().recent_failures(Instant::now()) }

    /// Someone keeps trying wrong codes; worth telling the user.
    pub fn is_being_guessed(&self) -> bool { self.failures() > FREE_ATTEMPTS }

    fn lock(&self) -> std::sync::MutexGuard<'_, Limiter> {
        self.limiter.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start the host side of the key exchange with this code.
    pub fn pake_start(&self) -> (PakeState, Vec<u8>) { pake_start(&self.code) }
}

// ── Key exchange ──────────────────────────────────────────────────────────

/// In-progress key exchange (one per connection attempt).
pub struct PakeState(CPace);

/// Begin the exchange. Returns the state and the message for the peer.
pub fn pake_start(code: &str) -> (PakeState, Vec<u8>) {
    let state = CPace::new(code.as_bytes(), PAKE_CHANNEL, b"", b"", random_bytes());
    let message = state.message().to_vec();
    (PakeState(state), message)
}

impl PakeState {
    /// Complete the exchange. A wrong code does NOT fail here: it produces a
    /// different key, which the key-confirmation step then detects.
    pub fn finish(self, peer_message: &[u8]) -> Result<[u8; 64], PairingError> {
        let peer: &[u8; 32] = peer_message.try_into().map_err(|_| PairingError::BadPakeMessage)?;
        // Our own message coming back is a reflection, never a real peer.
        if *peer == self.0.message() {
            return Err(PairingError::BadPakeMessage);
        }
        self.0.finish(peer, b"").ok_or(PairingError::BadPakeMessage)
    }
}

// ── Nonces ────────────────────────────────────────────────────────────────

pub fn generate_nonce() -> [u8; 32] {
    random_bytes()
}

/// Reject trivially weak nonces: all-zero or all-same byte.
pub fn validate_nonce(nonce: &[u8; 32]) -> bool {
    !nonce.windows(2).all(|w| w[0] == w[1])
}

// ── HKDF-SHA256 ───────────────────────────────────────────────────────────

/// Derive `(host_to_client, client_to_host)` keys from the shared secret.
pub fn derive_session_keys(
    shared_secret: &[u8; 64],
    client_nonce: &[u8; 32],
    host_nonce: &[u8; 32],
) -> ([u8; 32], [u8; 32]) {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(client_nonce);
    salt[32..].copy_from_slice(host_nonce);
    let prk = hkdf_extract(&salt, shared_secret);

    let (mut h2c, mut c2h) = ([0u8; 32], [0u8; 32]);
    hkdf_expand(&prk, b"SideScreen-v4-host-to-client", &mut h2c);
    hkdf_expand(&prk, b"SideScreen-v4-client-to-host", &mut c2h);
    (h2c, c2h)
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

impl SessionKeys {
    /// Host sends on host→client and receives on client→host.
    pub fn for_host(secret: &[u8; 64], client_nonce: &[u8; 32], host_nonce: &[u8; 32]) -> Self {
        let (h2c, c2h) = derive_session_keys(secret, client_nonce, host_nonce);
        Self { send: SessionCipher::new(&h2c), recv: SessionCipher::new(&c2h) }
    }
    /// Client sends on client→host and receives on host→client.
    pub fn for_client(secret: &[u8; 64], client_nonce: &[u8; 32], host_nonce: &[u8; 32]) -> Self {
        let (h2c, c2h) = derive_session_keys(secret, client_nonce, host_nonce);
        Self { send: SessionCipher::new(&c2h), recv: SessionCipher::new(&h2c) }
    }
}

// ── Sealed stream framing ─────────────────────────────────────────────────

/// A zero length prefix is never a valid sealed frame. The host sends it,
/// unencrypted, to say "key confirmation failed — wrong pairing code".
pub const REJECT_SENTINEL: [u8; 4] = [0, 0, 0, 0];
/// Likewise invalid as a length: "too many wrong codes, try again later".
pub const RATE_LIMIT_SENTINEL: [u8; 4] = [0, 0, 0, 1];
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
    Rejected,
    RateLimited,
    BadLength(usize),
    Cipher(CipherError),
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O: {e}"),
            Self::Closed => f.write_str("the other side closed the connection"),
            Self::Rejected => f.write_str("pairing rejected (wrong code)"),
            Self::RateLimited => f.write_str("too many wrong codes, try again in a few seconds"),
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
            if len == 0 { return Err(ChannelError::Rejected); }
            if len == 1 { return Err(ChannelError::RateLimited); }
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

    fn shared(code_a: &str, code_b: &str) -> ([u8; 64], [u8; 64]) {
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
        let (a, own) = pake_start("123456");
        assert_eq!(a.finish(&own), Err(PairingError::BadPakeMessage));
    }
    #[test]
    fn limiter_allows_free_attempts_then_backs_off() {
        let c = PairingCode::generate();
        let t0 = Instant::now();
        for _ in 0..=FREE_ATTEMPTS { assert_eq!(c.try_guess_at(false, t0), Ok(false)); }
        // Blocked: even the right code is refused, without saying it was right.
        assert_eq!(c.try_guess_at(true, t0), Err(PairingError::RateLimited { retry_after_secs: 1 }));
        assert_eq!(c.try_guess_at(true, t0 + Duration::from_secs(2)), Ok(true));
        assert_eq!(c.failures(), 0);
    }
    #[test]
    fn user_is_never_locked_out_for_long() {
        let c = PairingCode::generate();
        let mut now = Instant::now();
        // An attacker guesses at every opportunity for a long time.
        for _ in 0..200 {
            while c.try_guess_at(false, now).is_err() { now += Duration::from_millis(500); }
        }
        assert_eq!(c.try_guess_at(true, now + MAX_BACKOFF), Ok(true));
    }
    #[test]
    fn guessing_rate_is_bounded() {
        let c = PairingCode::generate();
        let start = Instant::now();
        let guesses = (0..36_000).filter(|i| c.try_guess_at(false, start + Duration::from_millis(i * 100)).is_ok()).count();
        assert!((230..=260).contains(&guesses), "{guesses} guesses in one hour");
    }
    #[test]
    fn old_failures_are_forgotten() {
        let c = PairingCode::generate();
        let t0 = Instant::now();
        for _ in 0..=FREE_ATTEMPTS { c.try_guess_at(false, t0).unwrap(); }
        assert!(c.is_being_guessed());
        let later = t0 + FORGET_AFTER + Duration::from_secs(1);
        for _ in 0..FREE_ATTEMPTS { c.try_guess_at(false, later).unwrap(); }
        assert_eq!(c.try_guess_at(true, later), Ok(true));
    }
    #[test]
    fn limiter_is_shared_by_clones() {
        let a = PairingCode::generate();
        let b = a.clone();
        for _ in 0..=FREE_ATTEMPTS { a.try_guess(false).unwrap(); }
        assert!(b.check_allowed().is_err());
    }
    #[test]
    fn parallel_guesses_are_counted_exactly() {
        let c = PairingCode::generate();
        let accepted: usize = std::thread::scope(|s| {
            let all: Vec<_> = (0..64).map(|_| s.spawn(|| usize::from(c.try_guess(false).is_ok()))).collect();
            all.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(accepted, FREE_ATTEMPTS as usize + 1);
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
        let (h2c, c2h) = derive_session_keys(&[7u8; 64], &cn, &hn);
        assert_ne!(h2c, c2h);
        let (h2c_b, _) = derive_session_keys(&[8u8; 64], &cn, &hn);
        assert_ne!(h2c, h2c_b);
        assert_eq!(derive_session_keys(&[7u8; 64], &cn, &hn), (h2c, c2h));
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
        let mut r = SealedReader::new();
        assert!(matches!(r.poll(&mut &RATE_LIMIT_SENTINEL[..], &mut dec), Err(ChannelError::RateLimited)));
    }
}
