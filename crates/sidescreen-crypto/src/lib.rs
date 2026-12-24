//! Zero-dependency cryptographic primitives for SideScreen.
//!
//! Implemented from their specifications and checked against the official
//! test vectors (FIPS 180-4, RFC 2104, RFC 5869, RFC 7748, RFC 8439).
//!
//! **Not independently audited.** Constant-time behaviour is designed in
//! (no secret-dependent branches or table lookups) but has not been measured
//! on hardware. Get an external review before shipping.

#![forbid(unsafe_code)]

// ── SHA-256 (FIPS 180-4) ──────────────────────────────────────────────────

mod cpace;
mod noise;
mod sha512;
pub use cpace::CPace;
pub use noise::{Finished, Handshake, NoiseError};
pub use sha512::sha512;

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming SHA-256 hasher.
#[derive(Clone)]
pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

impl Default for Sha256 {
    fn default() -> Self { Self::new() }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            h: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                compress256(&mut self.h, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let (block, rest) = data.split_at(64);
            compress256(&mut self.h, block.try_into().expect("64 bytes"));
            data = rest;
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..] { *b = 0; }
            let block = self.buf;
            compress256(&mut self.h, &block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] { *b = 0; }
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        compress256(&mut self.h, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

fn compress256(h: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes(block[4 * i..4 * i + 4].try_into().expect("4 bytes"));
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K256[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g; g = f; f = e;
        e = d.wrapping_add(t1);
        d = c; c = b; b = a;
        a = t1.wrapping_add(t2);
    }
    for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
        *x = x.wrapping_add(y);
    }
}

/// One-shot SHA-256.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}

// ── HMAC-SHA256 (RFC 2104) ────────────────────────────────────────────────

pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..32].copy_from_slice(&sha256(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize()
}

// ── HKDF-SHA256 (RFC 5869) ────────────────────────────────────────────────

pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    // An empty salt means a string of zeros, per RFC 5869 §2.2.
    if salt.is_empty() {
        hmac_sha256(&[0u8; 32], ikm)
    } else {
        hmac_sha256(salt, ikm)
    }
}

/// Fills `out` with output keying material. Panics if `out` is longer than
/// 255 × 32 bytes (the RFC limit).
pub fn hkdf_expand(prk: &[u8; 32], info: &[u8], out: &mut [u8]) {
    assert!(out.len() <= 255 * 32, "HKDF output too long");
    let mut t = [0u8; 32];
    let mut prev_len = 0usize;
    for (counter, chunk) in out.chunks_mut(32).enumerate() {
        let mut msg = Vec::with_capacity(prev_len + info.len() + 1);
        msg.extend_from_slice(&t[..prev_len]);
        msg.extend_from_slice(info);
        msg.push((counter + 1) as u8);
        t = hmac_sha256(prk, &msg);
        prev_len = 32;
        chunk.copy_from_slice(&t[..chunk.len()]);
    }
}

// ── ChaCha20 (RFC 8439) ───────────────────────────────────────────────────

#[inline(always)]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]); s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]); s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]); s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]); s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x6170_7865;
    state[1] = 0x3320_646e;
    state[2] = 0x7962_2d32;
    state[3] = 0x6b20_6574;
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes(key[4 * i..4 * i + 4].try_into().expect("4 bytes"));
    }
    state[12] = counter;
    for i in 0..3 {
        state[13 + i] = u32::from_le_bytes(nonce[4 * i..4 * i + 4].try_into().expect("4 bytes"));
    }
    let mut working = state;
    for _ in 0..10 {
        quarter_round(&mut working, 0, 4, 8, 12);
        quarter_round(&mut working, 1, 5, 9, 13);
        quarter_round(&mut working, 2, 6, 10, 14);
        quarter_round(&mut working, 3, 7, 11, 15);
        quarter_round(&mut working, 0, 5, 10, 15);
        quarter_round(&mut working, 1, 6, 11, 12);
        quarter_round(&mut working, 2, 7, 8, 13);
        quarter_round(&mut working, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        let word = working[i].wrapping_add(state[i]);
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// XORs the ChaCha20 keystream (starting at block `counter`) into `data`.
pub fn chacha20_xor(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    let mut block_counter = counter;
    for chunk in data.chunks_mut(64) {
        let ks = chacha20_block(key, block_counter, nonce);
        for (b, k) in chunk.iter_mut().zip(ks.iter()) {
            *b ^= k;
        }
        block_counter = block_counter.wrapping_add(1);
    }
}

// ── Poly1305 (RFC 8439) ───────────────────────────────────────────────────
// 130-bit arithmetic on three limbs (44, 44, 42 bits), using u128 products.

const M44: u64 = (1 << 44) - 1;
const M42: u64 = (1 << 42) - 1;

pub struct Poly1305 {
    r0: u64, r1: u64, r2: u64,
    h0: u64, h1: u64, h2: u64,
    s: u128,
    buf: [u8; 16],
    buf_len: usize,
}

impl Poly1305 {
    pub fn new(key: &[u8; 32]) -> Self {
        let r = u128::from_le_bytes(key[..16].try_into().expect("16 bytes"))
            & 0x0fff_fffc_0fff_fffc_0fff_fffc_0fff_ffff;
        let s = u128::from_le_bytes(key[16..].try_into().expect("16 bytes"));
        Self {
            r0: (r as u64) & M44,
            r1: ((r >> 44) as u64) & M44,
            r2: (r >> 88) as u64,
            h0: 0, h1: 0, h2: 0,
            s,
            buf: [0; 16],
            buf_len: 0,
        }
    }

    fn block(&mut self, m: u128, hibit: u64) {
        self.h0 += (m as u64) & M44;
        self.h1 += ((m >> 44) as u64) & M44;
        self.h2 += ((m >> 88) as u64) | hibit;

        let s1 = self.r1 * 20; // 5 · 4: 2^132 ≡ 20 (mod p) for the second limb
        let s2 = self.r2 * 20;
        let (h0, h1, h2) = (self.h0 as u128, self.h1 as u128, self.h2 as u128);
        let (r0, r1, r2) = (self.r0 as u128, self.r1 as u128, self.r2 as u128);
        let (s1, s2) = (s1 as u128, s2 as u128);

        let d0 = h0 * r0 + h1 * s2 + h2 * s1;
        let d1 = h0 * r1 + h1 * r0 + h2 * s2;
        let d2 = h0 * r2 + h1 * r1 + h2 * r0;

        let mut c = (d0 >> 44) as u64;
        let mut h0 = (d0 as u64) & M44;
        let d1 = d1 + c as u128;
        c = (d1 >> 44) as u64;
        let mut h1 = (d1 as u64) & M44;
        let d2 = d2 + c as u128;
        c = (d2 >> 42) as u64;
        let h2 = (d2 as u64) & M42;
        h0 += c * 5;
        c = h0 >> 44;
        h0 &= M44;
        h1 += c;

        self.h0 = h0; self.h1 = h1; self.h2 = h2;
    }

    pub fn update(&mut self, mut data: &[u8]) {
        if self.buf_len > 0 {
            let take = (16 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 16 {
                let m = u128::from_le_bytes(self.buf);
                self.block(m, 1 << 40);
                self.buf_len = 0;
            }
        }
        while data.len() >= 16 {
            let m = u128::from_le_bytes(data[..16].try_into().expect("16 bytes"));
            self.block(m, 1 << 40);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 16] {
        if self.buf_len > 0 {
            // Partial block: append 0x01 and do NOT set the high bit.
            let mut last = [0u8; 16];
            last[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            last[self.buf_len] = 1;
            let m = u128::from_le_bytes(last);
            self.block(m, 0);
        }

        // Full carry propagation.
        let mut h0 = self.h0; let mut h1 = self.h1; let mut h2 = self.h2;
        let mut c = h1 >> 44; h1 &= M44; h2 += c;
        c = h2 >> 42; h2 &= M42; h0 += c * 5;
        c = h0 >> 44; h0 &= M44; h1 += c;
        c = h1 >> 44; h1 &= M44; h2 += c;
        c = h2 >> 42; h2 &= M42; h0 += c * 5;
        c = h0 >> 44; h0 &= M44; h1 += c;

        // Compute h - p = h + 5 - 2^130; keep it if the result is non-negative.
        let mut g0 = h0 + 5;
        c = g0 >> 44; g0 &= M44;
        let mut g1 = h1 + c;
        c = g1 >> 44; g1 &= M44;
        let g2 = h2.wrapping_add(c).wrapping_sub(1 << 42);
        // All ones when g2 underflowed (h < p), zero otherwise. Branch-free.
        let underflow = (g2 >> 63).wrapping_neg();
        let keep_h = underflow;
        let take_g = !underflow;
        h0 = (h0 & keep_h) | (g0 & take_g);
        h1 = (h1 & keep_h) | (g1 & take_g);
        h2 = (h2 & keep_h) | ((g2 & M42) & take_g);

        let h = (h0 as u128) | ((h1 as u128) << 44) | ((h2 as u128) << 88);
        h.wrapping_add(self.s).to_le_bytes()
    }
}

pub fn poly1305(key: &[u8; 32], message: &[u8]) -> [u8; 16] {
    let mut p = Poly1305::new(key);
    p.update(message);
    p.finalize()
}

// ── ChaCha20-Poly1305 AEAD (RFC 8439 §2.8) ────────────────────────────────

pub const TAG_LEN: usize = 16;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct AuthError;

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("authentication failed")
    }
}

impl std::error::Error for AuthError {}

fn aead_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let block0 = chacha20_block(key, 0, nonce);
    let mut otk = [0u8; 32];
    otk.copy_from_slice(&block0[..32]);

    let mut p = Poly1305::new(&otk);
    p.update(aad);
    p.update(&[0u8; 16][..(16 - aad.len() % 16) % 16]);
    p.update(ciphertext);
    p.update(&[0u8; 16][..(16 - ciphertext.len() % 16) % 16]);
    p.update(&(aad.len() as u64).to_le_bytes());
    p.update(&(ciphertext.len() as u64).to_le_bytes());
    p.finalize()
}

/// Encrypts `buf` in place and returns the 16-byte tag.
pub fn seal_in_place(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; 16] {
    chacha20_xor(key, 1, nonce, buf);
    aead_tag(key, nonce, aad, buf)
}

/// Verifies the tag, then decrypts `buf` in place. On failure `buf` is left
/// untouched (still ciphertext) and no plaintext is released.
pub fn open_in_place(
    key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], buf: &mut [u8], tag: &[u8; 16],
) -> Result<(), AuthError> {
    let expected = aead_tag(key, nonce, aad, buf);
    if !ct_eq(&expected, tag) {
        return Err(AuthError);
    }
    chacha20_xor(key, 1, nonce, buf);
    Ok(())
}

/// Returns `ciphertext || tag`.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(plaintext.len() + TAG_LEN);
    out.extend_from_slice(plaintext);
    let tag = seal_in_place(key, nonce, aad, &mut out);
    out.extend_from_slice(&tag);
    out
}

/// Input is `ciphertext || tag`.
pub fn open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, AuthError> {
    if sealed.len() < TAG_LEN {
        return Err(AuthError);
    }
    let (ct, tag) = sealed.split_at(sealed.len() - TAG_LEN);
    let mut out = ct.to_vec();
    let tag: [u8; 16] = tag.try_into().expect("16 bytes");
    open_in_place(key, nonce, aad, &mut out, &tag)?;
    Ok(out)
}

/// Constant-time equality for equal-length slices.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

// ── X25519 (RFC 7748) ─────────────────────────────────────────────────────
// Field GF(2^255 - 19) in five 51-bit limbs.

type Fe = [u64; 5];
const MASK51: u64 = (1 << 51) - 1;

fn fe_from_bytes(b: &[u8; 32]) -> Fe {
    let load = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"));
    [
        load(0) & MASK51,
        (load(6) >> 3) & MASK51,
        (load(12) >> 6) & MASK51,
        (load(19) >> 1) & MASK51,
        (load(24) >> 12) & MASK51,
    ]
}

fn fe_carry(h: &mut Fe) {
    for i in 0..4 {
        h[i + 1] += h[i] >> 51;
        h[i] &= MASK51;
    }
    h[0] += (h[4] >> 51) * 19;
    h[4] &= MASK51;
    h[1] += h[0] >> 51;
    h[0] &= MASK51;
}

fn fe_add(a: &Fe, b: &Fe) -> Fe {
    let mut r = [0u64; 5];
    for i in 0..5 { r[i] = a[i] + b[i]; }
    fe_carry(&mut r);
    r
}

fn fe_sub(a: &Fe, b: &Fe) -> Fe {
    // Add 2p before subtracting so no limb underflows.
    const TWO_P0: u64 = 0xf_ffff_ffff_ffda;
    const TWO_PN: u64 = 0xf_ffff_ffff_fffe;
    let mut r = [0u64; 5];
    r[0] = a[0] + TWO_P0 - b[0];
    for i in 1..5 { r[i] = a[i] + TWO_PN - b[i]; }
    fe_carry(&mut r);
    r
}

fn fe_mul(a: &Fe, b: &Fe) -> Fe {
    let (a0, a1, a2, a3, a4) = (a[0] as u128, a[1] as u128, a[2] as u128, a[3] as u128, a[4] as u128);
    let (b0, b1, b2, b3, b4) = (b[0] as u128, b[1] as u128, b[2] as u128, b[3] as u128, b[4] as u128);
    let (b1_19, b2_19, b3_19, b4_19) = (b1 * 19, b2 * 19, b3 * 19, b4 * 19);

    let t0 = a0 * b0 + a1 * b4_19 + a2 * b3_19 + a3 * b2_19 + a4 * b1_19;
    let t1 = a0 * b1 + a1 * b0 + a2 * b4_19 + a3 * b3_19 + a4 * b2_19;
    let t2 = a0 * b2 + a1 * b1 + a2 * b0 + a3 * b4_19 + a4 * b3_19;
    let t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + a4 * b4_19;
    let t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

    let mut r = [0u64; 5];
    let mut c;
    c = t0 >> 51; r[0] = (t0 as u64) & MASK51; let t1 = t1 + c;
    c = t1 >> 51; r[1] = (t1 as u64) & MASK51; let t2 = t2 + c;
    c = t2 >> 51; r[2] = (t2 as u64) & MASK51; let t3 = t3 + c;
    c = t3 >> 51; r[3] = (t3 as u64) & MASK51; let t4 = t4 + c;
    c = t4 >> 51; r[4] = (t4 as u64) & MASK51;
    r[0] += (c as u64) * 19;
    r[1] += r[0] >> 51;
    r[0] &= MASK51;
    r
}

/// Multiply by a small constant (used for a24 = 121665).
fn fe_mul_small(a: &Fe, k: u64) -> Fe {
    let mut out = [0u64; 5];
    let mut c: u128 = 0;
    for i in 0..5 {
        let t = a[i] as u128 * k as u128 + c;
        out[i] = (t as u64) & MASK51;
        c = t >> 51;
    }
    out[0] += (c as u64) * 19;
    out[1] += out[0] >> 51;
    out[0] &= MASK51;
    out
}

fn fe_cswap(swap: u64, a: &mut Fe, b: &mut Fe) {
    let mask = swap.wrapping_neg();
    for i in 0..5 {
        let x = mask & (a[i] ^ b[i]);
        a[i] ^= x;
        b[i] ^= x;
    }
}

fn fe_to_bytes(h: &Fe) -> [u8; 32] {
    let mut t = *h;
    fe_carry(&mut t);
    fe_carry(&mut t);

    // Compute t - p; if it does not underflow, use it.
    let mut q = (t[0] + 19) >> 51;
    q = (t[1] + q) >> 51;
    q = (t[2] + q) >> 51;
    q = (t[3] + q) >> 51;
    q = (t[4] + q) >> 51;
    t[0] += 19 * q;
    let mut c;
    c = t[0] >> 51; t[0] &= MASK51;
    t[1] += c; c = t[1] >> 51; t[1] &= MASK51;
    t[2] += c; c = t[2] >> 51; t[2] &= MASK51;
    t[3] += c; c = t[3] >> 51; t[3] &= MASK51;
    t[4] += c; t[4] &= MASK51;

    // Pack five 51-bit limbs into 255 bits, least significant first.
    let mut out = [0u8; 32];
    let mut acc: u128 = 0;
    let mut acc_bits = 0u32;
    let mut idx = 0usize;
    for limb in t.iter() {
        acc |= (*limb as u128) << acc_bits;
        acc_bits += 51;
        while acc_bits >= 8 && idx < 32 {
            out[idx] = acc as u8;
            acc >>= 8;
            acc_bits -= 8;
            idx += 1;
        }
    }
    if idx < 32 {
        out[idx] = acc as u8;
    }
    out
}

/// z^exp for a fixed, public little-endian exponent.
fn fe_pow(z: &Fe, exp: &[u8; 32]) -> Fe {
    let mut result: Fe = [1, 0, 0, 0, 0];
    for byte in exp.iter().rev() {
        for bit in (0..8).rev() {
            result = fe_mul(&result, &result);
            if (byte >> bit) & 1 == 1 {
                result = fe_mul(&result, z);
            }
        }
    }
    result
}

/// z^(p-2) = 1/z. p - 2 in little-endian bytes: 0xEB, 0xFF x 30, 0x7F.
fn fe_invert(z: &Fe) -> Fe {
    let mut exp = [0xffu8; 32];
    exp[0] = 0xeb;
    exp[31] = 0x7f;
    fe_pow(z, &exp)
}

/// Elligator 2 map onto Curve25519 (RFC 9380, Z = 2); returns the
/// u-coordinate. Runs in constant time because the input depends on a secret.
pub fn elligator2(r: &[u8; 32]) -> [u8; 32] {
    const ONE: Fe = [1, 0, 0, 0, 0];
    const J: Fe = [486_662, 0, 0, 0, 0];
    let r = fe_from_bytes(r);
    let t = fe_mul_small(&fe_mul(&r, &r), 2);
    let minus_j = fe_sub(&[0; 5], &J);
    let x1 = fe_mul(&minus_j, &fe_invert(&fe_add(&ONE, &t)));
    // g(x) = x^3 + J x^2 + x = x (x (x + J) + 1)
    let gx = fe_mul(&x1, &fe_add(&fe_mul(&x1, &fe_add(&x1, &J)), &ONE));
    // Euler's criterion: g^((p-1)/2) is p - 1 exactly for non-squares.
    // (p - 1) / 2 = 2^254 - 10, little-endian 0xF6, 0xFF x 30, 0x3F.
    let mut exp = [0xffu8; 32];
    exp[0] = 0xf6;
    exp[31] = 0x3f;
    let chi = fe_to_bytes(&fe_pow(&gx, &exp));
    let non_square = u64::from((chi[1] & 1) & (chi[2] & 1)); // p - 1 = EC FF FF ... 7F
    let mut x = x1;
    let mut x2 = fe_sub(&minus_j, &x1);
    fe_cswap(non_square, &mut x, &mut x2);
    fe_to_bytes(&x)
}

fn x25519_ladder(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    let mut k = *scalar;
    k[0] &= 248;
    k[31] &= 127;
    k[31] |= 64;

    let x1 = fe_from_bytes(u);
    let mut x2: Fe = [1, 0, 0, 0, 0];
    let mut z2: Fe = [0; 5];
    let mut x3 = x1;
    let mut z3: Fe = [1, 0, 0, 0, 0];
    let mut swap = 0u64;

    for t in (0..255).rev() {
        let bit = ((k[t / 8] >> (t % 8)) & 1) as u64;
        swap ^= bit;
        fe_cswap(swap, &mut x2, &mut x3);
        fe_cswap(swap, &mut z2, &mut z3);
        swap = bit;

        let a = fe_add(&x2, &z2);
        let aa = fe_mul(&a, &a);
        let b = fe_sub(&x2, &z2);
        let bb = fe_mul(&b, &b);
        let e = fe_sub(&aa, &bb);
        let c = fe_add(&x3, &z3);
        let d = fe_sub(&x3, &z3);
        let da = fe_mul(&d, &a);
        let cb = fe_mul(&c, &b);
        x3 = fe_mul(&fe_add(&da, &cb), &fe_add(&da, &cb));
        let dm = fe_sub(&da, &cb);
        z3 = fe_mul(&x1, &fe_mul(&dm, &dm));
        x2 = fe_mul(&aa, &bb);
        z2 = fe_mul(&e, &fe_add(&aa, &fe_mul_small(&e, 121665)));
    }
    fe_cswap(swap, &mut x2, &mut x3);
    fe_cswap(swap, &mut z2, &mut z3);

    fe_to_bytes(&fe_mul(&x2, &fe_invert(&z2)))
}

/// X25519 scalar multiplication: `scalar · u`.
pub fn x25519(scalar: &[u8; 32], u: &[u8; 32]) -> [u8; 32] {
    x25519_ladder(scalar, u)
}

/// The Curve25519 base point (u = 9).
pub const X25519_BASEPOINT: [u8; 32] = {
    let mut b = [0u8; 32];
    b[0] = 9;
    b
};

/// Public key for a private scalar.
pub fn x25519_public(private: &[u8; 32]) -> [u8; 32] {
    x25519_ladder(private, &X25519_BASEPOINT)
}

/// Shared secret. Returns `None` for the all-zero output (low-order point).
pub fn x25519_shared(private: &[u8; 32], peer_public: &[u8; 32]) -> Option<[u8; 32]> {
    let out = x25519_ladder(private, peer_public);
    if ct_eq(&out, &[0u8; 32]) { None } else { Some(out) }
}

// ── Tests (RFC / FIPS vectors) ────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    fn arr32(s: &str) -> [u8; 32] { hex(s).try_into().unwrap() }

    #[test]
    fn sha256_fips_vectors() {
        assert_eq!(sha256(b"").to_vec(), hex("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"));
        assert_eq!(sha256(b"abc").to_vec(), hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert_eq!(
            sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq").to_vec(),
            hex("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"));
    }

    #[test]
    fn sha256_streaming_matches_oneshot() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7) as u8).collect();
        let mut h = Sha256::new();
        for chunk in data.chunks(13) { h.update(chunk); }
        assert_eq!(h.finalize(), sha256(&data));
    }

    #[test]
    fn hmac_rfc4231_case2() {
        assert_eq!(
            hmac_sha256(b"Jefe", b"what do ya want for nothing?").to_vec(),
            hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"));
    }

    #[test]
    fn hkdf_rfc5869_case1() {
        let ikm = [0x0bu8; 22];
        let salt = hex("000102030405060708090a0b0c");
        let info = hex("f0f1f2f3f4f5f6f7f8f9");
        let prk = hkdf_extract(&salt, &ikm);
        let mut okm = [0u8; 42];
        hkdf_expand(&prk, &info, &mut okm);
        assert_eq!(okm.to_vec(), hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"));
    }

    #[test]
    fn chacha20_block_rfc8439() {
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let nonce: [u8; 12] = hex("000000090000004a00000000").try_into().unwrap();
        let block = chacha20_block(&key, 1, &nonce);
        assert_eq!(&block[..16], &hex("10f1e7e4d13b5915500fdd1fa32071c4")[..]);
    }

    #[test]
    fn poly1305_rfc8439() {
        let key = arr32("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
        let tag = poly1305(&key, b"Cryptographic Forum Research Group");
        assert_eq!(tag.to_vec(), hex("a8061dc1305136c6c22b8baf0c0127a9"));
    }

    #[test]
    fn aead_rfc8439_section_2_8_2() {
        let key = arr32("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
        let nonce: [u8; 12] = hex("070000004041424344454647").try_into().unwrap();
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let pt = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let sealed = seal(&key, &nonce, &aad, pt);
        assert_eq!(sealed.len(), pt.len() + 16);
        // RFC 8439 §2.8.2: ciphertext starts d31a8d34…, tag is 1ae10b59…0691.
        assert_eq!(&sealed[..16], &hex("d31a8d34648e60db7b86afbc53ef7ec2")[..]);
        assert_eq!(&sealed[sealed.len() - 16..], &hex("1ae10b594f09e26a7e902ecbd0600691")[..]);
        assert_eq!(open(&key, &nonce, &aad, &sealed).unwrap(), pt.to_vec());
    }

    #[test]
    fn aead_rejects_tampering() {
        let key = [7u8; 32];
        let nonce = [9u8; 12];
        let mut sealed = seal(&key, &nonce, b"aad", b"hello world");
        sealed[0] ^= 1;
        assert_eq!(open(&key, &nonce, b"aad", &sealed), Err(AuthError));
        let sealed = seal(&key, &nonce, b"aad", b"hello world");
        assert_eq!(open(&key, &nonce, b"other", &sealed), Err(AuthError));
        assert_eq!(open(&key, &[1u8; 12], b"aad", &sealed), Err(AuthError));
    }

    #[test]
    fn x25519_rfc7748_vector_1() {
        let scalar = arr32("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4");
        let u = arr32("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c");
        assert_eq!(x25519(&scalar, &u).to_vec(), hex("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"));
    }

    #[test]
    fn x25519_rfc7748_alice_bob() {
        let a_priv = arr32("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let a_pub = arr32("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
        let b_priv = arr32("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        let b_pub = arr32("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
        let shared = arr32("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(x25519_public(&a_priv), a_pub);
        assert_eq!(x25519_public(&b_priv), b_pub);
        assert_eq!(x25519_shared(&a_priv, &b_pub), Some(shared));
        assert_eq!(x25519_shared(&b_priv, &a_pub), Some(shared));
    }

    #[test]
    fn x25519_rejects_low_order_zero_output() {
        let priv_key = [3u8; 32];
        assert_eq!(x25519_shared(&priv_key, &[0u8; 32]), None);
    }
}
