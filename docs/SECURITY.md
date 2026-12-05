# SideScreen Security

## Transport isolation
Host binds to `127.0.0.1` only. No reachable from Wi-Fi or LAN.
ADB requires physical USB debugging approval on the Android device.

## Pairing bootstrap — IMPORTANT LIMITATION

The current protocol v2 bootstrap sends the six-digit pairing code in the
plaintext `Hello` message. The subsequent `HelloAck` is also plaintext.
Therefore a captured bootstrap can expose the PIN directly, and passive
capture enables offline guessing. The six-digit PIN is not a PAKE and must
not be described as secure authentication. Do not expose the ADB reverse
forward outside the trusted physical USB connection. A reviewed PAKE-based
handshake (SPAKE2/OPAQUE) is required before release.

The host uses a shared rate-limit counter across all `PairingCode` clones:
10 failed attempts lock the code until host restart. This does not prevent
offline guessing of a captured six-digit PIN.

## Session key derivation (after plaintext pairing)

### Pairing code
6-digit OsRng decimal code displayed on Mac. Constant-time comparison.

### Key derivation (HKDF-SHA256, directional)
Two separate 256-bit keys derived after pairing:

```
PRK = HMAC-SHA256(salt = client_nonce || host_nonce, ikm = pairing_code)
host_to_client_key = HKDF-Expand(PRK, info = "SideScreen-v2-host-to-client")
client_to_host_key = HKDF-Expand(PRK, info = "SideScreen-v2-client-to-host")
```

Host uses `host_to_client_key` to send, `client_to_host_key` to receive.
Client uses the reverse. This prevents sequence-counter collisions and
reflection attacks between the two directions.

### Frame encryption (ChaCha20-Poly1305, IETF)
Every frame after HELLO_ACK is encrypted:

```
Wire: [4-byte BE u32: encrypted_len][encrypted_bytes]
encrypted_bytes = ChaCha20Poly1305::encrypt(
    key   = directional_key,
    nonce = [4 zero bytes][8-byte seq BE],
    aad   = [8-byte seq BE],
    msg   = write_frame(kind, payload)
)
```

Replay protection: receiver rejects seq < recv_seq.
Message integrity: Poly1305 tag covers ciphertext + seq AAD.

## Cryptographic libraries
- `chacha20poly1305 = "0.10"` — RustCrypto; audited
- `hmac = "0.12"`, `sha2 = "0.10"` — RustCrypto; audited
- `rand = "0.8"` with OsRng for all random values

## Not implemented
- Certificate pinning
- Perfect forward secrecy beyond session boundary
- Pairing code expiry across sessions
- macOS Keychain / Android Keystore integration
