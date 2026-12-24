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
pub mod reconnect;

use sidescreen_base::{Error, Result};
use sidescreen_protocol::{read_frame, write_frame, MessageKind};
use sidescreen_security::{seal, ChannelError, SealedReader, SessionCipher, SessionKeys};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Total time for pairing, no matter how slowly data trickles in.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest message accepted from a peer that has not proven the code yet.
const MAX_UNPAIRED_MESSAGE: usize = 4 * 1024;
/// Largest message a paired phone may send. It only sends input and requests.
const MAX_PHONE_MESSAGE: usize = 64 * 1024;
/// Largest message a paired Mac may send: one video chunk plus headers.
const MAX_MAC_MESSAGE: usize = sidescreen_protocol::MAX_VIDEO_CHUNK + 1024;
const PING_INTERVAL: Duration = Duration::from_secs(2);
const PEER_SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How long a blocking read waits before checking for a stop request.
const READ_TICK: Duration = Duration::from_millis(500);

/// Answer to a second phone. The phone recognizes it by this text.
const BUSY: &str = "Another device is already connected to this Mac.";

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
    /// Set while pairing: nothing is read after this moment.
    deadline: Option<Instant>,
}

impl Receiver {
    /// `Ok(None)` means nothing complete arrived within the read timeout.
    fn recv(&mut self) -> Result<Option<(MessageKind, Vec<u8>)>, ChannelError> {
        let plain = match self.deadline {
            Some(at) => self.reader.poll(&mut Until { stream: &self.stream, at }, &mut self.cipher)?,
            None => self.reader.poll(&mut self.stream, &mut self.cipher)?,
        };
        let Some(plain) = plain else {
            return Ok(None);
        };
        read_frame(&mut plain.as_slice())
            .map(Some)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()).into())
    }
}

impl Receiver {
    /// Pairing succeeded: lift the pairing limits.
    fn paired(&mut self, max_message: usize) -> Result<()> {
        self.deadline = None;
        self.reader.set_limit(max_message + FRAME_HEADER);
        self.stream.set_read_timeout(Some(READ_TICK))?;
        Ok(())
    }
}

/// Size of the header `write_frame` puts before the payload.
const FRAME_HEADER: usize = 11;

/// Reads from a socket until a fixed moment. A plain read timeout is not
/// enough: a peer that sends one byte now and then would never exceed it.
struct Until<'a> {
    stream: &'a TcpStream,
    at: Instant,
}

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.at.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        self.stream.read(buf)
    }
}

/// Split a stream into its two halves for key confirmation.
fn split(stream: TcpStream, keys: SessionKeys, deadline: Instant) -> Result<(Sender, Receiver), Error> {
    let writer = stream.try_clone()?;
    let mut reader = SealedReader::new();
    reader.set_limit(MAX_UNPAIRED_MESSAGE);
    Ok((
        Sender { stream: writer, cipher: keys.send },
        Receiver { stream, cipher: keys.recv, reader, deadline: Some(deadline) },
    ))
}

/// Names come from the other side: keep them short and printable.
fn clean_name(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let clean = clean.trim();
    if clean.is_empty() { "Unknown device".into() } else { clean.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trickling_data_cannot_outlast_the_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut slow = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        std::thread::spawn(move || {
            while slow.write_all(&[1]).is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let start = Instant::now();
        let mut until = Until { stream: &stream, at: start + Duration::from_millis(300) };
        let error = until.read_exact(&mut [0; 4096]).unwrap_err();
        assert!(matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock), "{error}");
        assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
    }

    #[test]
    fn names_are_shortened_and_printable() {
        assert_eq!(clean_name("Pixel 6"), "Pixel 6");
        assert_eq!(clean_name("a\n[INFO] forged\u{1b}[2J"), "a[INFO] forged[2J");
        assert_eq!(clean_name(&"x".repeat(1000)).len(), 64);
        assert_eq!(clean_name(" \t\n"), "Unknown device");
    }
}
