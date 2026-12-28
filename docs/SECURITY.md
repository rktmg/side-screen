# Security

**The cryptography in this repository is self-written and has not been audited.**
It passes the official test vectors, but have it reviewed before relying on it
for sensitive use.

## Transport

The Mac listens on `127.0.0.1:54321` only. `adb reverse` carries the connection
over USB. Other programs on the Mac or phone can reach that port, which is why
every connection is authenticated and encrypted anyway.

## What travels after trust (protocol v6)

The sound of the Mac, the phone's wishes for sound and screen mode, and the Mac's
answers are messages of the same encrypted connection. A device that is not
trusted gets no sound and cannot change the screen mode. Each message has a size
limit and the sound a rate limit. The handshake and trust are unchanged.

## Who is there (protocol v5 and newer)

Each device makes a key pair at its first start. Every connection begins with
the Noise handshake `Noise_XX_25519_ChaChaPoly_SHA256`, exactly as specified in
revision 34 of the [Noise Protocol Framework](https://noiseprotocol.org/noise.html).
It proves to each side which public key the other one owns and gives both fresh
keys, so recordings stay secret even if a device's key is stolen later.

The handshake is written for this project, like all its cryptography. It
reproduces the two published test vectors for this pattern (from the libraries
cacophony and snow, including the transport messages), refuses every handshake
with a changed byte, and agreed with the snow library in 8,000 random handshakes
in both roles. It has not been audited.

## Whether to trust it

A handshake proves a key, not that the key belongs to the phone on the desk. Any
app on the phone can reach the port, call itself by any name, or take the port
first and pose as the Mac. So the first time both screens show a six-digit
number, and the user confirms on **both** devices that it is the same:

1. The Mac sends a commitment to a random value, the phone sends its own random
   value, the Mac reveals the first one, and the phone checks the commitment.
2. The number is derived from the transcript hash of the handshake and both
   random values.
3. A user's "yes" travels as a value derived from the same handshake and random
   values, the number itself, and the side it comes from. It fits nothing else.
4. Each side remembers the other's public key only after both users' answers.

A program in the middle has a different handshake with each side, so the numbers
differ, except by chance in one of a million *attempts*. That is only worth
something if attempts are few:

- **One per connection.** The phone accepts a commitment only after its user has
  tapped the Mac, and only one. The Mac accepts one request. Every message has one
  place in the exchange; out of turn, twice, or unasked it ends the connection.
- **One per tap.** A new connection never asks by itself.
- **Pauses.** After an attempt that did not lead to trust the next has to wait 5,
  30, then 120 seconds, whether it was refused, withdrawn, timed out or broken off.
  Both devices count for themselves, the Mac for all phones together. Only trust,
  or ten minutes without a failure, starts the count anew; so does restarting the
  app.

This is the method of Bluetooth's "numeric comparison". Nothing is ever typed.

Afterwards the public key alone decides. A trusted phone gets the screen after a
tap; a device that is not trusted gets the Mac's name and nothing else. Its
requests for the screen are refused, and any input from it ends the connection.

- One question at a time. "Allow" reacts only after the window has been visible for
  a second.
- **Removing trust:** in the Mac's window under *Trusted phones*, or on the phone
  with the three dots beside the Mac. On the Mac it ends a running connection. Trust is
  checked when a phone asks for the screen, once more when it has got it, and then
  every second.
- **It stays removed.** The list is replaced as a whole. If that fails, for example on
  a full disk, the old list is destroyed instead, so that after a restart everybody
  has to be confirmed again rather than a removed device being trusted again. Saving is
  tried again every few seconds. Only if the old list can be neither replaced, nor
  deleted, nor emptied, could a restart bring the device back; the app says so.
- **The file counts.** A device that disappears from the list while the app runs is no
  longer trusted. One that appears there is ignored until the app starts again.
- **One copy of the Mac app** runs per user. A second one shows the first one's window
  and ends, so there are never two different lists.
- Restoring an old backup of the Mac's folder also restores the list of that time.

## Where keys are kept

| | |
|---|---|
| Mac | `~/Library/Application Support/SideScreen`, readable only by the user (0600) |
| Phone | the app's `no_backup` directory (0600), sealed by the Android Keystore |

The phone's settings (`settings.json` beside them) hold only the rotation, touch and
picture size. A damaged file gives the defaults and has no influence on trust.

**Phone.** The key file is encrypted with an AES-256-GCM key that the Keystore made
and never gives out, on most phones from secure hardware. The Keystore cannot do
the handshake itself, because X25519 came only with Android 13. So the key is in the
app's memory while it runs.

- Nothing is backed up or transferred to a new phone. `allowBackup="false"` alone
  would not stop a transfer since Android 12, so the rules in `res/xml` exclude all
  storage, and the files are where Android never copies from. Copied anyway, they
  are useless without this phone's Keystore: a new phone gets its own key.
- If the Keystore does not answer, the app works with a temporary key, trusts nobody
  and leaves the files alone. If the Keystore's key is gone, a new one is made.
- On a phone whose Keystore does not work at all, the key is in the private file only,
  and sealed as soon as that is possible.

**Mac.** Programs that run under the same user account can read the Mac's key and
change the list. The Keychain would prevent the former, but with an ad-hoc signature
macOS would ask for the password after every update.

**Both.** The list of trusted devices carries a tag made with a second secret of the
same file. A list that was edited, or that belongs to another key, trusts nobody.

## Limits

| | |
|---|---|
| Handshake message | 4 KB, and the greeting must have exactly the expected parts |
| Message to the Mac before streaming | 1 KB, and each kind only with its own size |
| Messages of one device before streaming | 30 at once, then 10 per second; more end the connection |
| Messages of all strangers together | 100 at once, then 25 per second; more have to wait |
| Messages waiting to be dealt with | 32 per connection; more are not read |
| Log lines caused by unknown devices | 10 at once, then one per second |
| Time for the handshake, in total | 15 s |
| Connections that have said nothing valid | 64 |
| Unknown devices whose handshake is not complete | 32 |
| Devices that are not trusted | 8, each for 2 minutes |
| With a trusted phone's pass, handshake not complete | 2 per phone |
| Proven connections of one trusted phone | 8 |
| Time to confirm the number | 60 s |
| Time for each step before that | 10 s |
| Message from a streaming phone | 64 KB |
| Message from a streaming Mac | one video chunk (4 MB) |

**Nothing piles up.** What a device sends is dealt with before more is read, so a
sender that does not read the answers fills only its own system's buffers. The phone
applies the same limits to a Mac. The number of threads follows from the table; 32 more
may be ending.

**Trusted phones are not kept out.** Any program can open connections, so the newest
one is never turned away. Instead the oldest of the same kind is closed. The groups in
the table do not share places, and none of them takes one from a trusted phone.

A trusted phone also shows in its very first message who it is. When two devices begin
to trust each other, both derive a secret from that handshake. The phone sends eight
*passes*, HMACs of its new handshake message, one for each Mac it has trusted last and
random ones to fill up. The Mac recognizes its own and serves that phone before others:
it does not wait while the handshakes of unknown devices are calculated, one at a time.
A pass works once, tells others nothing, and only affects the order.

A pass is not a proof. Whoever takes the Mac's port on the phone can collect first
messages with passes that were never used, and send them to the Mac. They get no further
than that, because the handshake can only be finished with the phone's private key. So
they are given nothing that belongs to the phone: two places per phone, apart from those
of proven connections, and if there are more, the oldest goes on as an unknown device.
Only what the finished handshake proves decides who is trusted. Noise itself is unchanged.

What remains: the system queues connections before the app sees them. A program that
opens them faster than they can be accepted keeps this queue full, so a phone may need
another try; the app makes one every second. A *new* phone can be delayed further,
because it cannot show that it is wanted.

## USB only

A phone is used only if adb reports a USB location for it. Phones that adb
reaches over Wi-Fi and emulators get no tunnel, and an existing tunnel for
SideScreen's port on them is removed. This relies on what adb reports; the Mac
cannot see how a connection to its local port was forwarded.

## Installing adb and the phone app

Both happen only after a button and a confirmation. Platform-Tools come from
`https://dl.google.com` with `/usr/bin/curl`, are unpacked beside their place, and
are moved there only if `adb` carries Google's signature; an existing folder is
never replaced. Google's terms do not allow passing adb on, so it is not in the
DMG. The phone app comes from inside the signed Mac app and is installed with
`adb install -r` on the one phone at the cable; nothing is ever uninstalled.

## Starting adb

SideScreen may record the screen and use mouse and keyboard, and macOS extends such
permissions to programs that an app starts. So `adb` is started only if no adb server
is running, and only like this:

- It is looked for in `/opt/homebrew/bin`, `/usr/local/bin` and
  `~/Library/Android/sdk/platform-tools`. `PATH`, other variables and the Downloads
  folder are ignored.
- The program and every folder above it must belong to the user or root, and other
  users must not be able to change them. Group "admin" is accepted, as Homebrew needs.
- It must have a valid signature from Google (team EQHXZ8M8AV).
- It answers for itself: it gets none of SideScreen's permissions, open files or
  variables. If macOS does not offer that, it is not started, and the window says how
  to start it by hand.

An adb server that runs already is used without knowing which program it is. Any local
program could pose as one. It can then only do what every local program can: connect to
SideScreen's port and be treated as an unknown device.

## Encryption

Every message is `[length u32][sequence u64][ciphertext][tag]`, using
ChaCha20-Poly1305. The sequence number is nonce and associated data and must
increase, so replayed or altered messages end the session.

## Test vectors

SHA-256 and SHA-512 (FIPS 180-4), HMAC (RFC 4231), HKDF (RFC 5869), ChaCha20,
Poly1305 and the AEAD (RFC 8439), X25519 (RFC 7748), and Noise XX (cacophony,
snow).
