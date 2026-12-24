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
  accepts one guess every 1, 2, 4 … up to 15 seconds. The count is forgotten
  after two quiet minutes. Parallel connections get no extra guesses.
- Only a finished wrong guess counts. Broken or abandoned connections reveal
  nothing and cannot lock the user out. A connected phone is never affected.

An app on the phone or Mac that never stops guessing can still delay a *new*
pairing: every connection looks the same to the Mac, so the real user has to
compete for the next free attempt. The Mac window then says that codes are being
guessed. Closing that app solves it.

## Limits

| | |
|---|---|
| Message before the code is proven | 4 KB |
| Time to pair, in total | 15 s |
| Connections pairing at once | 8 |
| Message from a paired phone | 64 KB |
| Message from a paired Mac | one video chunk (4 MB) |

## USB only

A phone is used only if adb reports a USB location for it. Phones that adb
reaches over Wi-Fi and emulators get no tunnel, and an existing tunnel for
SideScreen's port on them is removed. This relies on what adb reports; the Mac
cannot see how a connection to its local port was forwarded.

## Encryption

Every message is `[length u32][sequence u64][ciphertext][tag]`, using
ChaCha20-Poly1305. The sequence number is nonce and associated data and must
increase, so replayed or altered messages end the session.

## Test vectors

SHA-256 and SHA-512 (FIPS 180-4), HMAC (RFC 4231), HKDF (RFC 5869), ChaCha20,
Poly1305 and the AEAD (RFC 8439), X25519 (RFC 7748), CPace (draft 14, B.1).
