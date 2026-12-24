//! Platform-neutral session logic (protocol v4) for both ends of the cable.
//!
//! ```text
//! client -> Hello{pake_message}          (plaintext)
//! host   -> HelloAck{pake_message}       (plaintext)
//!           both derive keys from the pairing code
//! client -> sealed PairingConfirm        wrong code: host answers REJECT_SENTINEL
//! host   -> sealed PairingConfirm
//! host   -> sealed VideoConfig, StreamStarted, CodecConfig, VideoFrame...
//! client -> sealed InputEvent / Ping / StreamReset / Goodbye
//! ```
//!
//! Each side uses one reading and one writing thread per connection. Capture,
//! encoding, decoding and input injection are supplied by the platform through
//! the traits in [`host`] and [`client`], so the complete exchange can be
//! tested on any machine.

#![forbid(unsafe_code)]

pub mod client;
pub mod host;

use sidescreen_base::{Error, Result};
use sidescreen_protocol::{read_frame, write_frame, MessageKind};
use sidescreen_security::{seal, ChannelError, SealedReader, SessionCipher, SessionKeys};
use std::io::Write;
use std::net::TcpStream;
use std::time::Duration;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const PING_INTERVAL: Duration = Duration::from_secs(2);
const PEER_SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How long a blocking read waits before checking for a stop request.
const READ_TICK: Duration = Duration::from_millis(500);

/// Encrypting half of a paired connection.
struct Sender {
    stream: TcpStream,
    cipher: SessionCipher,
}

impl Sender {
    /// Returns the number of bytes put on the wire.
    fn send(&mut self, kind: MessageKind, payload: &[u8]) -> Result<usize> {
        let mut frame = Vec::with_capacity(payload.len() + 11);
        write_frame(&mut frame, kind, payload)?;
        let wire = seal(&mut self.cipher, &frame)?;
        self.stream.write_all(&wire)?;
        Ok(wire.len())
    }
}

/// Decrypting half of a paired connection.
struct Receiver {
    stream: TcpStream,
    cipher: SessionCipher,
    reader: SealedReader,
}

impl Receiver {
    /// `Ok(None)` means nothing complete arrived within the read timeout.
    fn recv(&mut self) -> Result<Option<(MessageKind, Vec<u8>)>, ChannelError> {
        let Some(plain) = self.reader.poll(&mut self.stream, &mut self.cipher)? else {
            return Ok(None);
        };
        read_frame(&mut plain.as_slice())
            .map(Some)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()).into())
    }
}

/// Split a paired stream into its two halves.
fn split(stream: TcpStream, keys: SessionKeys) -> Result<(Sender, Receiver), Error> {
    stream.set_read_timeout(Some(READ_TICK))?;
    let writer = stream.try_clone()?;
    Ok((
        Sender { stream: writer, cipher: keys.send },
        Receiver { stream, cipher: keys.recv, reader: SealedReader::new() },
    ))
}
