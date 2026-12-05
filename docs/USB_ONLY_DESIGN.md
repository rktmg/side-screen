# USB-only connection design

## Selected initial transport

Use ADB reverse with a loopback TCP socket:

- Mac Host runs `adb -s <serial> reverse tcp:54321 tcp:54321`.
- Mac Host binds its server only to `127.0.0.1:54321`.
- Android Client connects to Android loopback `127.0.0.1:54321`.
- ADB forwards that Android-side connection over the physical USB debugging channel to the Mac loopback listener.

This is not Wi-Fi or LAN streaming. TCP is only the socket protocol carried by ADB reverse.

## Security boundary

ADB authorization confirms that the Android device is authorized for USB debugging; it does not authenticate the SideScreen application session. The current HELLO/HELLO_ACK is only protocol negotiation. A production implementation must add a pairing/authentication design, fresh nonces, replay resistance, key storage and authenticated encryption before untrusted use.

## Required production behavior

- Validate ADB serial and device state.
- Handle `unauthorized`, `offline`, missing device and multiple-device cases explicitly.
- Configure and remove reverse mappings on lifecycle transitions.
- Bind only to IPv4 loopback unless a tested platform requirement dictates otherwise.
- Enforce message and frame-size limits.
- Apply read/write timeouts and backpressure.
- Tear down sessions and release resources on USB disconnect.
- Never fall back to Wi-Fi, LAN or public network interfaces.

## Open implementation work

- Android app lifecycle and reverse-side connection startup.
- Robust ADB process supervision and reconnect state machine.
- Production session authentication and encryption.
- Physical device tests across supported Android versions and macOS versions.
