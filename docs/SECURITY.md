# Security

**The cryptography in this repository is self-written and has not been audited.**
It passes the official test vectors, but have it reviewed before relying on it
for sensitive use.

## Transport

The Mac listens on `127.0.0.1:54321` only. `adb reverse` carries the connection
over USB. Other programs on the Mac or phone can reach that port, which is why
the connection is authenticated and encrypted anyway.

## Pairing (protocol v4)

The Mac shows a random six-digit code, new at every launch. It is never sent or
logged. Both sides run CPace (`draft-irtf-cfrg-cpace`, suite X25519/SHA-512) with
the code as password, then derive one key per direction with HKDF-SHA256 from
the shared secret and two random nonces. Each side proves it has the same key
before anything else is accepted.

- Recording the cable traffic does not allow guessing the code offline.
- An attacker gets one guess per connection. After three wrong codes the Mac
  waits 1, 2, 4 … up to 60 seconds between attempts.

## Encryption

Every message is `[length u32][sequence u64][ciphertext][tag]`, using
ChaCha20-Poly1305. The sequence number is nonce and associated data and must
increase, so replayed or altered messages end the session.

## Test vectors

SHA-256 and SHA-512 (FIPS 180-4), HMAC (RFC 4231), HKDF (RFC 5869), ChaCha20,
Poly1305 and the AEAD (RFC 8439), X25519 (RFC 7748), CPace (draft 14, B.1).
