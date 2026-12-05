//! Versioned length-prefixed protocol.
//!
//! Wire frame: [4 magic][2 version][1 kind][4 payload_len][N payload]
//! Control frames use JSON payload. Video frames use binary (VideoFrameHeader + NAL).
//!
//! # Session security integration
//! After pairing (HelloAck.accepted = true), both parties call
//! `sidescreen_security::derive_session_keys(pairing_code, client_nonce, host_nonce)`.
//! Subsequent frames can be encrypted with `SessionCipher::encrypt/decrypt`.
//! The protocol framing itself carries the plaintext/ciphertext payload;
//! encryption is applied at the session layer above this module.

#![allow(clippy::match_like_matches_macro)]

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use thiserror::Error;

/// v3: SPAKE2 pairing (code never on the wire), key confirmation,
/// dedicated CodecConfig message.
pub const PROTOCOL_VERSION:  u16   = 3;
pub const DEFAULT_PORT:      u16   = 54321;
pub const MAX_CONTROL_FRAME: usize = 1024 * 1024;      // 1 MiB
pub const MAX_VIDEO_FRAME:   usize = 32 * 1024 * 1024; // 32 MiB
pub const MAX_VIDEO_CHUNK:   usize = 4  * 1024 * 1024; // 4 MiB per chunk

const MAGIC: [u8; 4] = *b"SSRN";

// ── Message kinds ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageKind {
    Hello           = 1,
    HelloAck        = 2,
    VideoConfig     = 3,
    VideoFrame      = 4,
    InputEvent      = 5,
    Ping            = 6,
    Pong            = 7,
    Error           = 8,
    Goodbye         = 9,
    DisplayInfo     = 10,
    InputAck        = 11,
    StreamStarted   = 12,
    StreamStopped   = 13,
    PairingRequired = 14,
    StreamReset     = 15,
    /// Sealed key-confirmation message sent by each side after SPAKE2.
    PairingConfirm  = 16,
    /// Codec parameter sets (SPS/PPS, plus VPS for HEVC) in Annex-B form.
    /// Payload: [codec u8 (1=H264, 2=H265)][Annex-B bytes].
    CodecConfig     = 17,
}

impl TryFrom<u8> for MessageKind {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        Ok(match v {
            1  => Self::Hello, 2  => Self::HelloAck, 3  => Self::VideoConfig,
            4  => Self::VideoFrame, 5  => Self::InputEvent, 6  => Self::Ping,
            7  => Self::Pong, 8  => Self::Error, 9  => Self::Goodbye,
            10 => Self::DisplayInfo, 11 => Self::InputAck, 12 => Self::StreamStarted,
            13 => Self::StreamStopped, 14 => Self::PairingRequired, 15 => Self::StreamReset,
            16 => Self::PairingConfirm, 17 => Self::CodecConfig,
            _  => return Err(ProtocolError::UnknownKind(v)),
        })
    }
}

// ── Control message types ─────────────────────────────────────────────────

/// Sent by Android → Mac to initiate a session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    pub protocol_version: u16,
    pub app_version:      String,
    pub device_name:      String,
    /// 32-byte random client nonce for session key derivation.
    pub client_nonce:     [u8; 32],
    /// SPAKE2 message derived from the pairing code (the code itself is
    /// never transmitted).
    pub pake_message:     Vec<u8>,
}

/// Sent by Mac → Android in response to Hello.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HelloAck {
    pub protocol_version: u16,
    pub host_name:        String,
    pub accepted:         bool,
    pub message:          String,
    /// 32-byte random host nonce for session key derivation.
    pub host_nonce:       [u8; 32],
    /// Host's SPAKE2 message. Empty when `accepted` is false.
    pub pake_message:     Vec<u8>,
}

/// Encode a CodecConfig payload.
pub fn codec_config_payload(codec_wire_id: u8, annexb: &[u8]) -> Result<Vec<u8>, ProtocolError> {
    if annexb.is_empty() { return Err(ProtocolError::EmptyPayload); }
    if annexb.len() + 1 > MAX_CONTROL_FRAME { return Err(ProtocolError::FrameTooLarge(annexb.len() + 1)); }
    let mut out = Vec::with_capacity(annexb.len() + 1);
    out.push(codec_wire_id);
    out.extend_from_slice(annexb);
    Ok(out)
}

/// Decode a CodecConfig payload into `(codec_wire_id, annexb)`.
pub fn parse_codec_config(payload: &[u8]) -> Result<(u8, &[u8]), ProtocolError> {
    match payload.split_first() {
        Some((&codec, rest)) if !rest.is_empty() => Ok((codec, rest)),
        _ => Err(ProtocolError::EmptyPayload),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VideoConfig {
    pub width:       u32,
    pub height:      u32,
    pub fps:         u16,
    pub codec:       String, // "h264" or "h265"
    pub bitrate_bps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    Pointer { x: f32, y: f32, action: PointerAction, pointer_id: u32 },
    Scroll  { delta_x: f32, delta_y: f32 },
    Key     { key_code: u32, pressed: bool },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PointerAction { Down, Move, Up, Cancel }

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtocolErrorMessage {
    pub code:        String,
    pub message:     String,
    pub recoverable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamResetMessage { pub reason: String }

// ── Video frame binary header — 27 bytes (byte 26 reserved, must be 0) ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFrameHeader {
    pub timestamp_micros: u64,
    pub sequence:         u64,
    pub keyframe:         bool,
    pub width:            u32,
    pub height:           u32,
    pub codec:            u8,  // 1=H264 2=H265
}

impl VideoFrameHeader {
    pub const WIRE_LEN: usize = 27;

    pub fn encode(self) -> [u8; Self::WIRE_LEN] {
        let mut b = [0u8; Self::WIRE_LEN];
        b[0..8].copy_from_slice(&self.timestamp_micros.to_be_bytes());
        b[8..16].copy_from_slice(&self.sequence.to_be_bytes());
        b[16] = self.keyframe as u8;
        b[17..21].copy_from_slice(&self.width.to_be_bytes());
        b[21..25].copy_from_slice(&self.height.to_be_bytes());
        b[25] = self.codec;
        b
    }

    pub fn decode(b: &[u8]) -> Result<Self, ProtocolError> {
        if b.len() < Self::WIRE_LEN { return Err(ProtocolError::TruncatedHeader); }
        Ok(Self {
            timestamp_micros: u64::from_be_bytes(b[0..8].try_into().unwrap()),
            sequence:         u64::from_be_bytes(b[8..16].try_into().unwrap()),
            keyframe:         b[16] != 0,
            width:            u32::from_be_bytes(b[17..21].try_into().unwrap()),
            height:           u32::from_be_bytes(b[21..25].try_into().unwrap()),
            codec:            b[25],
        })
    }
}

// ── Error ─────────────────────────────────────────────────────────────────

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("I/O: {0}")] Io(#[from] std::io::Error),
    #[error("unknown kind {0}")] UnknownKind(u8),
    #[error("unsupported version {0}")] UnsupportedVersion(u16),
    #[error("bad magic")] BadMagic,
    #[error("frame too large: {0}")] FrameTooLarge(usize),
    #[error("JSON: {0}")] Json(#[from] serde_json::Error),
    #[error("header truncated")] TruncatedHeader,
    #[error("invalid video chunk metadata")] InvalidChunkMetadata,
    #[error("empty payload")] EmptyPayload,
}

// ── Frame I/O ─────────────────────────────────────────────────────────────

pub fn write_frame<W: Write>(w: &mut W, kind: MessageKind, payload: &[u8]) -> Result<(), ProtocolError> {
    let lim = if kind == MessageKind::VideoFrame { MAX_VIDEO_FRAME } else { MAX_CONTROL_FRAME };
    if payload.len() > lim { return Err(ProtocolError::FrameTooLarge(payload.len())); }
    w.write_all(&MAGIC)?;
    w.write_all(&PROTOCOL_VERSION.to_be_bytes())?;
    w.write_all(&[kind as u8])?;
    w.write_all(&(payload.len() as u32).to_be_bytes())?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

pub fn read_frame<R: Read>(r: &mut R) -> Result<(MessageKind, Vec<u8>), ProtocolError> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    if magic != MAGIC { return Err(ProtocolError::BadMagic); }
    let mut v = [0u8; 2]; r.read_exact(&mut v)?;
    let ver = u16::from_be_bytes(v);
    if ver != PROTOCOL_VERSION { return Err(ProtocolError::UnsupportedVersion(ver)); }
    let mut k = [0u8; 1]; r.read_exact(&mut k)?;
    let kind = MessageKind::try_from(k[0])?;
    let mut l = [0u8; 4]; r.read_exact(&mut l)?;
    let len = u32::from_be_bytes(l) as usize;
    let lim = if kind == MessageKind::VideoFrame { MAX_VIDEO_FRAME } else { MAX_CONTROL_FRAME };
    if len > lim { return Err(ProtocolError::FrameTooLarge(len)); }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((kind, payload))
}

pub fn json_payload<T: serde::Serialize>(v: &T) -> Result<Vec<u8>, ProtocolError> {
    Ok(serde_json::to_vec(v)?)
}
pub fn parse_json<T: for<'de> serde::Deserialize<'de>>(b: &[u8]) -> Result<T, ProtocolError> {
    Ok(serde_json::from_slice(b)?)
}

// ── Video payload helpers ─────────────────────────────────────────────────

pub fn build_video_payload(hdr: &VideoFrameHeader, nal: &[u8]) -> Result<Vec<u8>, ProtocolError> {
    if nal.is_empty() { return Err(ProtocolError::EmptyPayload); }
    let total = VideoFrameHeader::WIRE_LEN + nal.len();
    if total > MAX_VIDEO_FRAME { return Err(ProtocolError::FrameTooLarge(total)); }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(nal);
    Ok(out)
}

/// Metadata prepended to every video chunk after VideoFrameHeader.
/// Wire layout: [chunk_index:u32][chunk_count:u32][total_frame_len:u32].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoChunkHeader {
    pub index: u32,
    pub count: u32,
    pub total_len: u32,
}

impl VideoChunkHeader {
    pub const WIRE_LEN: usize = 12;
    pub fn encode(self) -> [u8; Self::WIRE_LEN] {
        let mut out = [0u8; Self::WIRE_LEN];
        out[0..4].copy_from_slice(&self.index.to_be_bytes());
        out[4..8].copy_from_slice(&self.count.to_be_bytes());
        out[8..12].copy_from_slice(&self.total_len.to_be_bytes());
        out
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() < Self::WIRE_LEN { return Err(ProtocolError::TruncatedHeader); }
        let h = Self {
            index: u32::from_be_bytes(bytes[0..4].try_into().unwrap()),
            count: u32::from_be_bytes(bytes[4..8].try_into().unwrap()),
            total_len: u32::from_be_bytes(bytes[8..12].try_into().unwrap()),
        };
        if h.count == 0 || h.count > 64 || h.index >= h.count || h.total_len == 0
            || h.total_len as usize > MAX_VIDEO_FRAME {
            return Err(ProtocolError::InvalidChunkMetadata);
        }
        Ok(h)
    }
}

/// Reassembles sequentially delivered chunks for one encoded frame.
#[derive(Debug, Default)]
pub struct VideoChunkAssembler {
    sequence: Option<u64>,
    count: u32,
    total_len: usize,
    received: usize,
    chunks: Vec<Option<Vec<u8>>>,
    first_header: Option<VideoFrameHeader>,
}

impl VideoChunkAssembler {
    pub fn reset(&mut self) { *self = Self::default(); }

    pub fn push(&mut self, frame: &VideoFrameHeader, chunk: &VideoChunkHeader, data: &[u8])
        -> Result<Option<(VideoFrameHeader, Vec<u8>)>, ProtocolError>
    {
        if data.is_empty() { return Err(ProtocolError::EmptyPayload); }
        if data.len() > MAX_VIDEO_CHUNK { return Err(ProtocolError::FrameTooLarge(data.len())); }
        if self.sequence != Some(frame.sequence) {
            if chunk.index != 0 { self.reset(); return Ok(None); }
            self.reset();
            self.sequence = Some(frame.sequence);
            self.count = chunk.count;
            self.total_len = chunk.total_len as usize;
            self.chunks.resize_with(chunk.count as usize, || None);
            self.first_header = Some(*frame);
        }
        if self.count != chunk.count || self.total_len != chunk.total_len as usize
            || chunk.index as usize >= self.chunks.len() {
            self.reset();
            return Err(ProtocolError::InvalidChunkMetadata);
        }
        if self.chunks[chunk.index as usize].is_some() {
            self.reset();
            return Err(ProtocolError::InvalidChunkMetadata);
        }
        self.received = self.received.saturating_add(data.len());
        if self.received > self.total_len { self.reset(); return Err(ProtocolError::FrameTooLarge(self.received)); }
        self.chunks[chunk.index as usize] = Some(data.to_vec());
        if self.chunks.iter().any(Option::is_none) { return Ok(None); }
        if self.received != self.total_len { self.reset(); return Err(ProtocolError::TruncatedHeader); }
        let mut out = Vec::with_capacity(self.total_len);
        for part in &mut self.chunks { out.extend_from_slice(part.take().as_deref().unwrap_or_default()); }
        let header = self.first_header.take().ok_or(ProtocolError::TruncatedHeader)?;
        self.reset();
        Ok(Some((header, out)))
    }
}

pub fn split_video_payload(hdr: &VideoFrameHeader, nal: &[u8]) -> Result<Vec<Vec<u8>>, ProtocolError> {
    if nal.is_empty() { return Err(ProtocolError::EmptyPayload); }
    if nal.len() > MAX_VIDEO_FRAME { return Err(ProtocolError::FrameTooLarge(nal.len())); }
    let chunk_data = MAX_VIDEO_CHUNK - VideoFrameHeader::WIRE_LEN - VideoChunkHeader::WIRE_LEN;
    let count = nal.len().div_ceil(chunk_data);
    if count > 64 { return Err(ProtocolError::FrameTooLarge(nal.len())); }
    let mut result = Vec::with_capacity(count);
    for index in 0..count {
        let start = index * chunk_data;
        let end = (start + chunk_data).min(nal.len());
        let chunk_hdr = VideoFrameHeader { keyframe: index == 0 && hdr.keyframe, ..*hdr };
        let meta = VideoChunkHeader { index: index as u32, count: count as u32, total_len: nal.len() as u32 };
        let mut payload = Vec::with_capacity(VideoFrameHeader::WIRE_LEN + VideoChunkHeader::WIRE_LEN + end-start);
        payload.extend_from_slice(&chunk_hdr.encode());
        payload.extend_from_slice(&meta.encode());
        payload.extend_from_slice(&nal[start..end]);
        result.push(payload);
    }
    Ok(result)
}

// ── Stream state machine ──────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState { AwaitingConfig, AwaitingKeyframe, Running, Stopped, Error }

#[derive(Debug, Default)]
pub struct VideoStreamReceiver {
    pub state:              StreamState,
    pub config:             Option<VideoConfig>,
    pub last_sequence:      u64,
    pub frames_received:    u64,
    pub frames_dropped:     u64,
    pub keyframes_received: u64,
}

impl Default for StreamState {
    fn default() -> Self { Self::AwaitingConfig }
}

impl VideoStreamReceiver {
    pub fn new() -> Self { Self { state: StreamState::AwaitingConfig, ..Default::default() } }

    pub fn on_config(&mut self, cfg: VideoConfig) {
        self.config        = Some(cfg);
        self.state         = StreamState::AwaitingKeyframe;
        self.last_sequence = 0;
    }

    /// Ok(true)=decode, Ok(false)=skip, Err=protocol error.
    pub fn on_frame(&mut self, hdr: &VideoFrameHeader) -> Result<bool, StreamError> {
        match self.state {
            StreamState::AwaitingConfig   => return Err(StreamError::ConfigNotReceived),
            StreamState::AwaitingKeyframe => {
                if !hdr.keyframe { self.frames_dropped += 1; return Ok(false); }
                self.state = StreamState::Running;
            }
            StreamState::Running => {}
            StreamState::Stopped | StreamState::Error => return Err(StreamError::NotRunning),
        }
        if self.frames_received > 0 {
            let gap = hdr.sequence.wrapping_sub(self.last_sequence).saturating_sub(1);
            self.frames_dropped += gap;
        }
        self.last_sequence   = hdr.sequence;
        self.frames_received += 1;
        if hdr.keyframe { self.keyframes_received += 1; }
        Ok(true)
    }

    pub fn on_stream_started(&mut self) {
        if self.config.is_some() { self.state = StreamState::AwaitingKeyframe; }
    }
    pub fn on_stream_stopped(&mut self) { self.state = StreamState::Stopped; }
    pub fn on_reset(&mut self) { self.state = StreamState::AwaitingKeyframe; self.last_sequence = 0; }
    pub fn is_running(&self) -> bool { self.state == StreamState::Running }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StreamError {
    #[error("video config not received")] ConfigNotReceived,
    #[error("stream not running")]        NotRunning,
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip() {
        let mut b = Vec::new();
        write_frame(&mut b, MessageKind::Ping, b"ok").unwrap();
        let (k, p) = read_frame(&mut b.as_slice()).unwrap();
        assert_eq!(k, MessageKind::Ping);
        assert_eq!(p, b"ok");
    }
    #[test]
    fn rejects_bad_magic() {
        assert!(matches!(read_frame(&mut b"NOPE\0\x01\x06\0\0\0\0".as_slice()), Err(ProtocolError::BadMagic)));
    }
    #[test]
    fn rejects_oversized() {
        let mut b = Vec::new();
        b.extend_from_slice(b"SSRN");
        b.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
        b.push(MessageKind::Hello as u8);
        b.extend_from_slice(&(MAX_CONTROL_FRAME as u32 + 1).to_be_bytes());
        assert!(matches!(read_frame(&mut b.as_slice()), Err(ProtocolError::FrameTooLarge(_))));
    }
    #[test]
    fn video_header_roundtrip() {
        let h = VideoFrameHeader { timestamp_micros:7, sequence:9, keyframe:true, width:1920, height:1080, codec:1 };
        assert_eq!(VideoFrameHeader::decode(&h.encode()).unwrap(), h);
    }
    #[test]
    fn build_and_split_roundtrip() {
        let h   = VideoFrameHeader { timestamp_micros:5, sequence:7, keyframe:true, width:1920, height:1080, codec:2 };
        let nal = vec![0x55u8; MAX_VIDEO_CHUNK + 100];
        let chunks = split_video_payload(&h, &nal).unwrap();
        assert!(chunks.len() >= 2);
        assert!(VideoFrameHeader::decode(&chunks[0]).unwrap().keyframe);
        assert!(!VideoFrameHeader::decode(&chunks[1]).unwrap().keyframe);
        let mut assembler = VideoChunkAssembler::default();
        let mut rebuilt = None;
        for payload in &chunks {
            let h = VideoFrameHeader::decode(payload).unwrap();
            let m = VideoChunkHeader::decode(&payload[VideoFrameHeader::WIRE_LEN..]).unwrap();
            let data = &payload[VideoFrameHeader::WIRE_LEN + VideoChunkHeader::WIRE_LEN..];
            if let Some(result) = assembler.push(&h, &m, data).unwrap() { rebuilt = Some(result); }
        }
        assert_eq!(rebuilt.unwrap().1, nal);
    }
    #[test]
    fn stream_receiver_lifecycle() {
        let mut rx = VideoStreamReceiver::new();
        let hdr    = VideoFrameHeader { timestamp_micros:0, sequence:1, keyframe:false, width:1920, height:1080, codec:1 };
        assert!(rx.on_frame(&hdr).is_err());
        rx.on_config(VideoConfig { width:1920, height:1080, fps:60, codec:"h264".into(), bitrate_bps:10_000_000 });
        assert_eq!(rx.on_frame(&hdr).unwrap(), false);
        let kf = VideoFrameHeader { keyframe:true, sequence:2, ..hdr };
        assert_eq!(rx.on_frame(&kf).unwrap(), true);
        assert_eq!(rx.state, StreamState::Running);
        rx.on_reset();
        assert_eq!(rx.state, StreamState::AwaitingKeyframe);
    }
    #[test]
    fn hello_serde() {
        let h = Hello { protocol_version:PROTOCOL_VERSION, app_version:"0.4".into(), device_name:"Phone".into(),
            client_nonce:[1u8;32], pake_message: vec![9u8; 33] };
        assert_eq!(parse_json::<Hello>(&json_payload(&h).unwrap()).unwrap(), h);
    }
    #[test]
    fn hello_ack_serde() {
        let a = HelloAck { protocol_version:PROTOCOL_VERSION, host_name:"Mac".into(), accepted:true,
            message:"OK".into(), host_nonce:[2u8;32], pake_message: vec![7u8; 33] };
        assert_eq!(parse_json::<HelloAck>(&json_payload(&a).unwrap()).unwrap(), a);
    }
    #[test]
    fn new_kinds_roundtrip() {
        for k in [MessageKind::PairingConfirm, MessageKind::CodecConfig] {
            assert_eq!(MessageKind::try_from(k as u8).unwrap(), k);
        }
        assert!(MessageKind::try_from(18).is_err());
    }
    #[test]
    fn codec_config_roundtrip() {
        let p = codec_config_payload(2, &[0, 0, 0, 1, 0x40, 1]).unwrap();
        assert_eq!(parse_codec_config(&p).unwrap(), (2, &[0u8, 0, 0, 1, 0x40, 1][..]));
        assert!(parse_codec_config(&[1]).is_err());
        assert!(codec_config_payload(1, &[]).is_err());
    }
}
