//! CPace password-authenticated key exchange, suite CPACE-X25519-SHA512
//! (draft-irtf-cfrg-cpace), in the symmetric ("parallel") setting.
//!
//! Both sides derive the same secret group generator from a shared low-entropy
//! code, then run X25519 on it. An eavesdropper cannot test guesses offline,
//! and an active attacker gets one guess per run. Callers must confirm the
//! resulting key before trusting the peer.

use crate::sha512::sha512;
use crate::{elligator2, x25519, x25519_shared};

const DSI: &[u8] = b"CPace255";
const DSI_ISK: &[u8] = b"CPace255_ISK";
/// SHA-512 input block size.
const S_IN_BYTES: usize = 128;

/// Append `data` preceded by its LEB128 length.
fn push_lv(out: &mut Vec<u8>, data: &[u8]) {
    let mut n = data.len();
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
    out.extend_from_slice(data);
}

fn lv(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 2);
    push_lv(&mut out, data);
    out
}

fn calculate_generator(password: &[u8], channel: &[u8], sid: &[u8]) -> [u8; 32] {
    let mut s = lv(DSI);
    push_lv(&mut s, password);
    let zero_pad = (S_IN_BYTES - 1).saturating_sub(s.len());
    push_lv(&mut s, &vec![0u8; zero_pad]);
    push_lv(&mut s, channel);
    push_lv(&mut s, sid);
    let hash = sha512(&s);
    let mut u = [0u8; 32];
    u.copy_from_slice(&hash[..32]);
    elligator2(&u)
}

/// One side of a CPace run. Use once.
pub struct CPace {
    private: [u8; 32],
    public: [u8; 32],
    associated: Vec<u8>,
    sid: Vec<u8>,
}

impl CPace {
    /// `private` must be 32 fresh random bytes. `associated` is public data
    /// bound to this side's message.
    pub fn new(password: &[u8], channel: &[u8], sid: &[u8], associated: &[u8], private: [u8; 32]) -> Self {
        let generator = calculate_generator(password, channel, sid);
        Self {
            public: x25519(&private, &generator),
            private,
            associated: associated.to_vec(),
            sid: sid.to_vec(),
        }
    }

    /// The message to send to the peer.
    pub fn message(&self) -> [u8; 32] {
        self.public
    }

    /// Derive the shared secret. `None` if the peer sent a low-order point.
    pub fn finish(self, peer_message: &[u8; 32], peer_associated: &[u8]) -> Option<[u8; 64]> {
        let k = x25519_shared(&self.private, peer_message)?;

        let mut mine = lv(&self.public);
        push_lv(&mut mine, &self.associated);
        let mut theirs = lv(peer_message);
        push_lv(&mut theirs, peer_associated);
        let (first, second) = if mine > theirs { (mine, theirs) } else { (theirs, mine) };

        let mut s = lv(DSI_ISK);
        push_lv(&mut s, &self.sid);
        push_lv(&mut s, &k);
        s.extend_from_slice(b"oc");
        s.extend_from_slice(&first);
        s.extend_from_slice(&second);
        Some(sha512(&s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    fn arr(s: &str) -> [u8; 32] {
        hex(s).try_into().unwrap()
    }

    /// Test vectors from draft-irtf-cfrg-cpace-14, appendix B.1.
    #[test]
    fn draft_vectors() {
        let prs = hex("50617373776f7264");
        let ci = hex("6f630b425f726573706f6e6465720b415f696e69746961746f72");
        let sid = hex("7e4b4791d6a8ef019b936c79fb7f2c57");
        let g = calculate_generator(&prs, &ci, &sid);
        assert_eq!(g, arr("64e8099e3ea682cfdc5cb665c057ebb514d06bf23ebc9f743b51b82242327074"));

        let a = CPace::new(&prs, &ci, &sid, b"ADa",
            arr("21b4f4bd9e64ed355c3eb676a28ebedaf6d8f17bdc365995b319097153044080"));
        let b = CPace::new(&prs, &ci, &sid, b"ADb",
            arr("848b0779ff415f0af4ea14df9dd1d3c29ac41d836c7808896c4eba19c51ac40a"));
        let (ya, yb) = (a.message(), b.message());
        assert_eq!(ya, arr("1b02dad6dbd29a07b6d28c9e04cb2f184f0734350e32bb7e62ff9dbcfdb63d15"));
        assert_eq!(yb, arr("20cda5955f82c4931545bcbf40758ce1010d7db4db2a907013d79c7a8fcf957f"));

        let isk = hex("5cc27e49679423f81a37d7521d9fb1327c840d2ea4a1543652e7de5cabb89eba\
                       d27d24761b3288a3fd5764b441ecb78d30abc26161ff45ea297bb311dde04727");
        assert_eq!(a.finish(&yb, b"ADb").unwrap().to_vec(), isk);
        assert_eq!(b.finish(&ya, b"ADa").unwrap().to_vec(), isk);
    }

    #[test]
    fn low_order_point_is_rejected() {
        let a = CPace::new(b"123456", b"", b"", b"", [7; 32]);
        assert!(a.finish(&[0; 32], b"").is_none());
    }
}
