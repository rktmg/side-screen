//! Platform-neutral session logic (protocol v6) for both ends of the cable.
//!
//! ```text
//! phone -> Mac   Hello{e}                            (plaintext)
//! Mac   -> phone HelloAck{e, ee, s, es}              Noise XX, see
//! phone -> Mac   Handshake{s, se, DeviceInfo}        sidescreen-security
//!                                                    everything below is sealed
//! Mac   -> phone HostInfo{name, trusted, busy, limits}  the phone lists the Mac
//!
//! only the first time, when the user asks for it:
//! phone -> Mac   TrustRequest
//! Mac   -> phone TrustCommit
//! phone -> Mac   TrustNonce
//! Mac   -> phone TrustReveal                         both show the number
//! both ways      TrustAnswer                         both users confirmed it
//!                once per connection, in this order; anything else ends it
//!
//! when the user taps the Mac's name:
//! phone -> Mac   StreamLimit                        how large, also later
//! phone -> Mac   Wishes                             sound, mode, also later
//! phone -> Mac   StartStream
//! Mac   -> phone VideoConfig, StreamStarted, CodecConfig, VideoFrame...
//! Mac   -> phone DisplayState, AudioState, AudioData
//! phone -> Mac   InputEvent / Ping / StreamReset / Goodbye
//! ```
//!
//! Each side uses one reading and one writing thread per connection. Capture,
//! encoding, decoding and input injection are supplied by the platform through
//! the traits in [`host`] and [`client`], so the complete exchange can be
//! tested on any machine.

#![forbid(unsafe_code)]

pub mod approval;
pub mod client;
pub mod discovery;
mod door;
pub mod host;
mod limits;

use sidescreen_base::Result;
use sidescreen_protocol::{read_frame, write_frame, MessageKind};
use sidescreen_security::{seal, ChannelError, SealedReader, SessionCipher, SessionKeys};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

/// Total time for the handshake, no matter how slowly data trickles in.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest message accepted before streaming begins.
const MAX_SMALL_MESSAGE: usize = 4 * 1024;
/// Largest message a phone may send before that, once the handshake is complete.
const MAX_LOBBY_MESSAGE: usize = 1024;
/// Largest answer about trust. A genuine one has some 130 bytes.
const SMALL_ANSWER: usize = 512;
/// A ping comes back with what it carried.
const PING_LIMIT: usize = 64;
/// Largest message a streaming phone may send. It only sends input and requests.
const MAX_PHONE_MESSAGE: usize = 64 * 1024;
/// Largest message a streaming Mac may send: one video chunk plus headers.
const MAX_MAC_MESSAGE: usize = sidescreen_protocol::MAX_VIDEO_CHUNK + 1024;
const PING_INTERVAL: Duration = Duration::from_secs(2);
const PEER_SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How long a blocking read waits before checking for a stop request.
const READ_TICK: Duration = Duration::from_millis(500);
/// How long the user may take to compare the numbers.
const TRUST_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the other app may take for each step before that. No user is
/// involved in them.
const TRUST_REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Encrypting half of a connection.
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

/// Decrypting half of a connection.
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

impl Receiver {
    /// Streaming begins: allow messages up to this size.
    fn allow(&mut self, max_message: usize) {
        self.reader.set_limit(max_message + FRAME_HEADER);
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

/// Split a stream into its two halves once the handshake is complete.
fn split(stream: TcpStream, keys: SessionKeys) -> Result<(Sender, Receiver)> {
    stream.set_read_timeout(Some(READ_TICK))?;
    let writer = stream.try_clone()?;
    let mut receiver = Receiver { stream, cipher: keys.recv, reader: SealedReader::new() };
    receiver.allow(MAX_SMALL_MESSAGE);
    Ok((Sender { stream: writer, cipher: keys.send }, receiver))
}

/// Names come from the other side: keep them short, printable, and free of
/// characters that reverse the text around them.
fn clean_name(name: &str) -> String {
    let harmless = |c: &char| {
        !c.is_control() && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let clean: String = name.chars().filter(harmless).take(64).collect();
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
