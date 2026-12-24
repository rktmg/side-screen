//! The Noise handshake `Noise_XX_25519_ChaChaPoly_SHA256`.
//!
//! This is the XX pattern exactly as defined in the Noise Protocol Framework,
//! revision 34 (<https://noiseprotocol.org/noise.html>), with nothing added or
//! left out:
//!
//! ```text
//! XX:  -> e
//!      <- e, ee, s, es
//!      -> s, se
//! ```
//!
//! Afterwards both sides know that the other one holds the private key of the
//! static key it presented, share fresh keys that a later theft of the static
//! keys does not reveal, and have the same transcript hash. Whether a static
//! key belongs to the right device is for the caller to decide.
//!
//! Checked against the published test vectors, and against the `snow` library
//! in both roles (see `docs/SECURITY.md`).

use crate::{hmac_sha256, open, seal, x25519_public, x25519_shared, Sha256};
use std::fmt;

const NAME: &[u8; 32] = b"Noise_XX_25519_ChaChaPoly_SHA256";
const KEY: usize = 32;
const TAG: usize = 16;
/// Limit of the specification for one handshake message.
const MAX_MESSAGE: usize = 65535;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoiseError {
    /// Too short, too long, or out of turn.
    Malformed,
    /// Altered on the way, or made with other keys.
    Authentication,
    /// The other side sent a key that would give a predictable secret.
    WeakKey,
}

impl fmt::Display for NoiseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "malformed handshake message",
            Self::Authentication => "handshake authentication failed",
            Self::WeakKey => "unusable key in the handshake",
        })
    }
}
impl std::error::Error for NoiseError {}

/// What a finished handshake yields.
pub struct Finished {
    /// Key for messages from the side that began the handshake.
    pub initiator_key: [u8; 32],
    /// Key for messages from the side that answered.
    pub responder_key: [u8; 32],
    /// The same on both sides, and different for every handshake (`h`, for
    /// channel binding).
    pub transcript: [u8; 32],
    pub remote_static: [u8; 32],
}

/// One side of a handshake. Any error is final.
pub struct Handshake {
    initiator: bool,
    /// Messages handled so far.
    step: u8,
    s: [u8; KEY],
    e: [u8; KEY],
    rs: [u8; KEY],
    re: [u8; KEY],
    // SymmetricState and CipherState
    ck: [u8; 32],
    h: [u8; 32],
    k: Option<[u8; 32]>,
    n: u64,
}

impl Handshake {
    /// `ephemeral` must be random and never used again. Both sides must pass
    /// the same `prologue`.
    pub fn new(initiator: bool, static_private: [u8; 32], ephemeral: [u8; 32], prologue: &[u8]) -> Self {
        // The name is exactly 32 bytes long, so it is the initial hash as is.
        let mut hs = Self {
            initiator, step: 0, s: static_private, e: ephemeral, rs: [0; KEY], re: [0; KEY],
            ck: *NAME, h: *NAME, k: None, n: 0,
        };
        hs.mix_hash(prologue);
        hs
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut hash = Sha256::new();
        hash.update(&self.h);
        hash.update(data);
        self.h = hash.finalize();
    }

    /// The specification's HKDF with two outputs.
    fn hkdf(ck: &[u8; 32], input: &[u8]) -> ([u8; 32], [u8; 32]) {
        let temp = hmac_sha256(ck, input);
        let first = hmac_sha256(&temp, &[1]);
        let mut second = [0u8; 33];
        second[..32].copy_from_slice(&first);
        second[32] = 2;
        (first, hmac_sha256(&temp, &second))
    }

    fn mix_key(&mut self, private: [u8; 32], public: [u8; 32]) -> Result<(), NoiseError> {
        let shared = x25519_shared(&private, &public).ok_or(NoiseError::WeakKey)?;
        let (ck, k) = Self::hkdf(&self.ck, &shared);
        (self.ck, self.k, self.n) = (ck, Some(k), 0);
        Ok(())
    }

    /// 32 zero bits, then the counter in little-endian order.
    fn nonce(&mut self) -> [u8; 12] {
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&self.n.to_le_bytes());
        self.n += 1;
        nonce
    }

    fn encrypt_and_hash(&mut self, plain: &[u8], out: &mut Vec<u8>) {
        let cipher = match self.k {
            Some(k) => seal(&k, &self.nonce(), &self.h, plain),
            None => plain.to_vec(),
        };
        self.mix_hash(&cipher);
        out.extend_from_slice(&cipher);
    }

    fn decrypt_and_hash(&mut self, cipher: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let plain = match self.k {
            Some(k) => open(&k, &self.nonce(), &self.h, cipher).map_err(|_| NoiseError::Authentication)?,
            None => cipher.to_vec(),
        };
        self.mix_hash(cipher);
        Ok(plain)
    }

    fn my_turn(&self) -> bool {
        self.step < 3 && self.initiator == self.step.is_multiple_of(2)
    }

    /// The next message to send, carrying `payload`. The payload of the first
    /// message is not encrypted.
    pub fn write(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if !self.my_turn() || payload.len() > MAX_MESSAGE - 2 * KEY - 2 * TAG {
            return Err(NoiseError::Malformed);
        }
        let mut out = Vec::new();
        if self.step < 2 {
            let e = x25519_public(&self.e);
            out.extend_from_slice(&e);
            self.mix_hash(&e);
        }
        if self.step == 1 {
            self.mix_key(self.e, self.re)?; // ee
            self.encrypt_and_hash(&x25519_public(&self.s), &mut out); // s
            self.mix_key(self.s, self.re)?; // es
        }
        if self.step == 2 {
            self.encrypt_and_hash(&x25519_public(&self.s), &mut out); // s
            self.mix_key(self.s, self.re)?; // se
        }
        self.encrypt_and_hash(payload, &mut out);
        self.step += 1;
        Ok(out)
    }

    /// Take the other side's next message; returns its payload.
    pub fn read(&mut self, message: &[u8]) -> Result<Vec<u8>, NoiseError> {
        if self.step >= 3 || self.my_turn() || message.len() > MAX_MESSAGE {
            return Err(NoiseError::Malformed);
        }
        let mut rest = message;
        let mut take = |n: usize| -> Result<&[u8], NoiseError> {
            let (head, tail) = rest.split_at_checked(n).ok_or(NoiseError::Malformed)?;
            rest = tail;
            Ok(head)
        };
        if self.step < 2 {
            self.re = take(KEY)?.try_into().map_err(|_| NoiseError::Malformed)?;
            self.mix_hash(&{ self.re });
        }
        if self.step > 0 {
            let sealed_static = take(KEY + TAG)?;
            if self.step == 1 {
                self.mix_key(self.e, self.re)?; // ee
            }
            self.rs = self.decrypt_and_hash(sealed_static)?.try_into().map_err(|_| NoiseError::Malformed)?;
            self.mix_key(self.e, self.rs)?; // es for the initiator, se for the responder
        }
        let payload = self.decrypt_and_hash(rest)?;
        self.step += 1;
        Ok(payload)
    }

    /// After all three messages.
    pub fn finish(self) -> Result<Finished, NoiseError> {
        if self.step != 3 {
            return Err(NoiseError::Malformed);
        }
        let (initiator_key, responder_key) = Self::hkdf(&self.ck, &[]);
        Ok(Finished { initiator_key, responder_key, transcript: self.h, remote_static: self.rs })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    fn key(s: &str) -> [u8; 32] {
        hex(s).try_into().unwrap()
    }

    struct Vector {
        prologue: &'static str,
        /// Private static and ephemeral keys.
        initiator: [&'static str; 2],
        responder: [&'static str; 2],
        transcript: Option<&'static str>,
        /// Payload and ciphertext: three handshake messages, then transport
        /// messages from the responder and the initiator in turn.
        messages: &'static [[&'static str; 2]],
    }

    /// The published vectors for this pattern: from the cacophony library, and
    /// from the snow library.
    const VECTORS: &[Vector] = &[
        Vector {
            prologue: "4a6f686e2047616c74",
            initiator: ["e61ef9919cde45dd5f82166404bd08e38bceb5dfdfded0a34c8df7ed542214d1", "893e28b9dc6ca8d611ab664754b8ceb7bac5117349a4439a6b0569da977c464a"],
            responder: ["4a3acbfdb163dec651dfa3194dece676d437029c62a408b4c5ea9114246e4893", "bbdb4cdbd309f1a1f2e1456967fe288cadd6f712d65dc7b7793d5e63da6b375b"],
            transcript: Some("c8e5f64e846193be2a834104c2a009868d6c9f3bd3c186299888b488b2f1f58e"),
            messages: &[
                ["4c756477696720766f6e204d69736573",
                 "ca35def5ae56cec33dc2036731ab14896bc4c75dbb07a61f879f8e3afa4c79444c756477696720766f6e204d69736573"],
                ["4d757272617920526f746862617264",
                 "95ebc60d2b1fa672c1f46a8aa265ef51bfe38e7ccb39ec5be34069f14480884381cbad1f276e038c48378ffce2b65285e08d6b68aaa3629a5a8639392490e5b9bd5269c2f1e4f488ed8831161f19b7815528f8982ffe09be9b5c412f8a0db50f8814c7194e83f23dbd8d162c9326ad"],
                ["462e20412e20486179656b",
                 "c7195ffacac1307ff99046f219750fc47693e23c3cb08b89c2af808b444850a80ae475b9df0f169ae80a89be0865b57f58c9fea0d4ec82a286427402f113e4b6ae769a1d95941d49b25030"],
                ["4361726c204d656e676572",
                 "96763ed773f8e47bb3712f0e29b3060ffc956ffc146cee53d5e1df"],
                ["4a65616e2d426170746973746520536179",
                 "3e40f15f6f3a46ae446b253bf8b1d9ffb6ed9b174d272328ff91a7e2e5c79c07f5"],
                ["457567656e2042f6686d20766f6e2042617765726b",
                 "eb3f3515110702e047a6c9da4478b6ead94873c11c0f2d710ddb3f09fce024b3a58502ae3f"],
            ],
        },
        Vector {
            prologue: "5468657265206973206e6f20726967687420616e642077726f6e672e2054686572652773206f6e6c792066756e20616e6420626f72696e672e",
            initiator: ["dab4be55bd94d644dd4a7e19cf956bb943d0ec2b14f5b94fa4d095401d2ee59a", "06382acb02bb823f8bd44c48b31d73d985162d540e38f86edd24fea02d0ff6e2"],
            responder: ["899abec47f5fdbc165af6e9b79540dc1f87561a494e86e7cb72b9ff6100be08c", "e49eb9324a4d4c090fc939018574e5be3fde515fca0ba14701357084dd9c2cd9"],
            transcript: None,
            messages: &[
                ["acdcb64d3e73672d8aaefbaf9837d3e5900989081c653a6d7c65033002427ac3",
                 "27ad4035b31f8e7a1782a2627aa5dedb7b855542cce2a4be40982c151606f77cacdcb64d3e73672d8aaefbaf9837d3e5900989081c653a6d7c65033002427ac3"],
                ["ca9d4a467552befa1a173c0683d3f9f98067be5c09ac7b9e98af2df186a5ba42",
                 "9bdcb63322dd83aada19cf3b6efd6d37efbc016d9ac0d3657b24669f27a86972363a0124a9876858dd41790463c85b4f4232ec234a84fc7c27239c962287da1b0d9f2a6240059fa23d8465ce72b308a505b88673953a0dae230f4f1b95725fefde6a47b08ab66ff36dcaccc4634b204128340f0bad4d5500ce4c314b97a8c87d"],
                ["4e04af6fda545c2b76e0e1146e9b2bdb3d5b469ec31bfde34a79d52224a65f2d",
                 "af67c1f4fef00fdd8432b05897091e8c88ebffe1d3450762fb504941699a188855d7ca26d16ac0120f8a6048ccd26f08ce74c74a86c4e6031593b44e9328775b842ab7ddffed63909c0af61c33a0f2aa5af926a4dedaff35f806ceb8e45dfcab"],
            ],
        },
    ];

    #[test]
    fn matches_the_published_vectors() {
        for v in VECTORS {
            let prologue = hex(v.prologue);
            let mut a = Handshake::new(true, key(v.initiator[0]), key(v.initiator[1]), &prologue);
            let mut b = Handshake::new(false, key(v.responder[0]), key(v.responder[1]), &prologue);
            for (i, [payload, wire]) in v.messages[..3].iter().enumerate() {
                let (from, to) = if i % 2 == 0 { (&mut a, &mut b) } else { (&mut b, &mut a) };
                let message = from.write(&hex(payload)).unwrap();
                assert_eq!(message, hex(wire), "message {i}");
                assert_eq!(to.read(&message).unwrap(), hex(payload));
            }
            let (a, b) = (a.finish().unwrap(), b.finish().unwrap());
            assert_eq!(a.transcript, b.transcript);
            if let Some(h) = v.transcript {
                assert_eq!(a.transcript, key(h));
            }
            assert_eq!(a.remote_static, x25519_public(&key(v.responder[0])));
            assert_eq!(b.remote_static, x25519_public(&key(v.initiator[0])));
            assert_eq!((a.initiator_key, a.responder_key), (b.initiator_key, b.responder_key));
            // The keys are right too: they produce the transport messages.
            for (i, [payload, wire]) in v.messages[3..].iter().enumerate() {
                let k = if i % 2 == 0 { a.responder_key } else { a.initiator_key };
                let mut nonce = [0; 12];
                nonce[4..].copy_from_slice(&(i as u64 / 2).to_le_bytes());
                assert_eq!(seal(&k, &nonce, &[], &hex(payload)), hex(wire), "transport message {i}");
            }
        }
    }

    fn pair(prologue_a: &[u8], prologue_b: &[u8]) -> (Handshake, Handshake) {
        (Handshake::new(true, [1; 32], [2; 32], prologue_a), Handshake::new(false, [3; 32], [4; 32], prologue_b))
    }

    /// Changing any byte of any message must stop the handshake.
    #[test]
    fn every_altered_byte_is_noticed() {
        let lengths = {
            let (mut a, mut b) = pair(b"", b"");
            let m1 = a.write(b"").unwrap();
            b.read(&m1).unwrap();
            let m2 = b.write(b"x").unwrap();
            a.read(&m2).unwrap();
            [m1.len(), m2.len(), a.write(b"y").unwrap().len()]
        };
        for (n, length) in lengths.into_iter().enumerate() {
            for i in 0..length {
                let (mut a, mut b) = pair(b"", b"");
                let mut attempt = || -> Result<(), NoiseError> {
                    for step in 0..3 {
                        let (from, to) = if step == 1 { (&mut b, &mut a) } else { (&mut a, &mut b) };
                        let mut m = from.write(if step == 0 { b"" } else { b"x" })?;
                        if step == n {
                            m[i] ^= 1;
                        }
                        to.read(&m)?;
                    }
                    Ok(())
                };
                assert!(attempt().is_err(), "message {n}, byte {i}");
            }
        }
    }

    #[test]
    fn different_prologues_do_not_match() {
        let (mut a, mut b) = pair(b"version 5", b"version 6");
        b.read(&a.write(b"").unwrap()).unwrap();
        assert_eq!(a.read(&b.write(b"").unwrap()), Err(NoiseError::Authentication));
    }

    #[test]
    fn weak_keys_and_wrong_order_are_refused() {
        let (mut a, mut b) = pair(b"", b"");
        assert_eq!(b.write(b""), Err(NoiseError::Malformed), "the responder does not begin");
        assert_eq!(a.read(&[0; 32]), Err(NoiseError::Malformed));
        b.read(&[0; 32]).unwrap(); // the all-zero point
        assert_eq!(b.write(b""), Err(NoiseError::WeakKey));
        let (mut a, mut b) = pair(b"", b"");
        assert_eq!(b.read(&[1; 31]), Err(NoiseError::Malformed), "too short");
        a.write(b"").unwrap();
        assert!(a.finish().is_err(), "unfinished");
    }

    /// The third message of a phone that names another phone's public key as its
    /// own. Everything else is done right, with the only private key it has.
    fn write_third_message_as(hs: &mut Handshake, claimed: &[u8; 32]) -> Vec<u8> {
        let mut out = Vec::new();
        hs.encrypt_and_hash(claimed, &mut out);
        hs.mix_key(hs.s, hs.re).unwrap();
        hs.encrypt_and_hash(b"", &mut out);
        out
    }

    /// Knowing a trusted device's public key is not enough: the last part of the
    /// message can only be made with its private key.
    #[test]
    fn a_public_key_cannot_be_claimed_without_its_private_key() {
        let victim = [77; 32];
        for claimed in [x25519_public(&[1; 32]), x25519_public(&victim)] {
            // `pair` gives the initiator a private key; find out which.
            let (mut a, mut b) = pair(b"", b"");
            let own = x25519_public(&a.s);
            b.read(&a.write(b"").unwrap()).unwrap();
            a.read(&b.write(b"").unwrap()).unwrap();
            let third = write_third_message_as(&mut a, &claimed);
            let result = b.read(&third);
            assert_eq!(result.is_ok(), claimed == own, "{result:?}");
            if claimed != own {
                assert_eq!(result, Err(NoiseError::Authentication));
                assert!(b.finish().is_err(), "no keys and no identity come out of it");
            }
        }
        // The helper is right: with its own key the same message is accepted.
        let (mut a, mut b) = pair(b"", b"");
        let own = x25519_public(&a.s);
        b.read(&a.write(b"").unwrap()).unwrap();
        a.read(&b.write(b"").unwrap()).unwrap();
        b.read(&write_third_message_as(&mut a, &own)).unwrap();
        assert_eq!(b.finish().unwrap().remote_static, own);
    }
}
