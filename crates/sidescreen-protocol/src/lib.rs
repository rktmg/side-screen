//! Versioned length-prefixed protocol.
//!
//! Wire frame: [4 magic][2 version][1 kind][4 payload_len][N payload]
//! Control frames use a JSON payload (see `sidescreen-json`). Video frames
//! use a binary header followed by chunk metadata and NAL data.
//!
//! # Session security integration
//! Hello, HelloAck and Handshake carry a Noise handshake, from which both
//! parties get session keys with `sidescreen_security`. The framing here carries plaintext or sealed
//! payloads; encryption is applied at the session layer above this module.
//!
//! # JSON encoding
//! Byte fields are lowercase hex strings. Enum
//! values are lowercase snake_case strings. Unknown object keys are ignored.

#![allow(clippy::match_like_matches_macro)]

use sidescreen_json::Value;
use std::fmt;
use std::io::{Read, Write};

/// v4: CPace pairing (code never on the wire), key confirmation, dedicated
/// CodecConfig message, hex-encoded byte fields.
pub const PROTOCOL_VERSION:  u16   = 6;
/// Frame version of [`Hello`] and [`HelloAck`]. It stays the same for ever, so
/// that apps of any two versions can tell each other that they do not match.
const GREETING_VERSION:      u16   = 4;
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
    // 14 and 16 belonged to the pairing codes of protocol v4.
    StreamReset     = 15,
    /// Codec parameter sets (SPS/PPS, plus VPS for HEVC) in Annex-B form.
    /// Payload: [codec u8 (1=H264, 2=H265)][Annex-B bytes].
    CodecConfig     = 17,
    /// Phone -> Mac after each complete video frame. Payload: [sequence u64].
    FrameAck        = 18,
    /// Phone -> Mac: the third handshake message, with a sealed [`DeviceInfo`].
    Handshake       = 19,
    /// Mac -> phone: [`HostInfo`], first thing and whenever it changes.
    HostInfo        = 20,
    /// Phone -> Mac: the user wants the two devices to trust each other.
    TrustRequest    = 21,
    /// Mac -> phone: [commitment; 32]
    TrustCommit     = 22,
    /// Phone -> Mac: [nonce; 32]
    TrustNonce      = 23,
    /// Mac -> phone: [nonce; 32]. Now both can show the number.
    TrustReveal     = 24,
    /// Either way: the user's answer, [`TrustAnswer`].
    TrustAnswer     = 25,
    /// Phone -> Mac: show me the screen. Only a trusted phone gets it.
    StartStream     = 26,
    /// Phone -> Mac: how large the picture may be, [`StreamLimit`]. Before the
    /// stream or during it. Only for a Mac whose [`HostInfo`] says that it knows
    /// this message; an older one would end the connection.
    StreamLimit     = 27,
    /// Phone -> Mac: [`Wishes`], before the stream or during it.
    Wishes          = 28,
    /// Mac -> phone: [`DisplayState`], what is shown now.
    DisplayState    = 29,
    /// Mac -> phone: [`AudioState`], whether the Mac's sound is being sent.
    AudioState      = 30,
    /// Mac -> phone: a piece of the Mac's sound, see `sidescreen_audio::Packet`.
    AudioData       = 31,
}

impl MessageKind {
    fn frame_version(self) -> u16 {
        if matches!(self, Self::Hello | Self::HelloAck) { GREETING_VERSION } else { PROTOCOL_VERSION }
    }
}

impl TryFrom<u8> for MessageKind {
    type Error = ProtocolError;
    fn try_from(v: u8) -> Result<Self, ProtocolError> {
        Ok(match v {
            1  => Self::Hello, 2  => Self::HelloAck, 3  => Self::VideoConfig,
            4  => Self::VideoFrame, 5  => Self::InputEvent, 6  => Self::Ping,
            7  => Self::Pong, 8  => Self::Error, 9  => Self::Goodbye,
            10 => Self::DisplayInfo, 11 => Self::InputAck, 12 => Self::StreamStarted,
            13 => Self::StreamStopped, 15 => Self::StreamReset, 17 => Self::CodecConfig,
            18 => Self::FrameAck, 19 => Self::Handshake, 20 => Self::HostInfo,
            21 => Self::TrustRequest, 22 => Self::TrustCommit, 23 => Self::TrustNonce,
            24 => Self::TrustReveal, 25 => Self::TrustAnswer, 26 => Self::StartStream,
            27 => Self::StreamLimit,
            28 => Self::Wishes, 29 => Self::DisplayState, 30 => Self::AudioState,
            31 => Self::AudioData,
            _  => return Err(ProtocolError::UnknownKind(v)),
        })
    }
}

// ── JSON helpers (traits and field accessors come from sidescreen-json) ──

pub use sidescreen_json::{FromJson, ToJson};
use sidescreen_json::{
    hex_encode, required_bool as bool_field, required_f64, required_hex as bytes_field,
    required_str as str_field, required_uint as uint_field, SchemaError,
};

fn f32_field(v: &Value, key: &'static str) -> Result<f32, SchemaError> {
    Ok(required_f64(v, key)? as f32)
}

// ── Control message types ─────────────────────────────────────────────────

/// Phone -> Mac, unencrypted: begins the handshake.
///
/// Version 4 used the same two messages with more fields. They are still
/// written, empty, so that an old app understands enough to say that the
/// versions differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub protocol_version: u16,
    pub app_version:      String,
    /// First handshake message.
    pub handshake:        Vec<u8>,
    /// Show a Mac that trusts this phone who is there, see
    /// `sidescreen_security::Admission`. All together, 32 bytes each.
    pub passes:           Vec<u8>,
}

const NO_NONCE: [u8; 32] = [0; 32];

impl ToJson for Hello {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("protocol_version", self.protocol_version.into()),
            ("app_version", self.app_version.as_str().into()),
            ("handshake", hex_encode(&self.handshake).into()),
            ("passes", hex_encode(&self.passes).into()),
            ("device_name", "".into()),
            ("client_nonce", hex_encode(&NO_NONCE).into()),
            ("pake_message", "".into()),
        ])
    }
}

/// Absent in messages from version 4.
fn new_field(v: &Value, key: &'static str) -> Result<Vec<u8>, SchemaError> {
    if v.get(key).is_some() { bytes_field(v, key) } else { Ok(Vec::new()) }
}

impl FromJson for Hello {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            protocol_version: uint_field(v, "protocol_version")?,
            app_version:      str_field(v, "app_version")?,
            handshake:        new_field(v, "handshake")?,
            passes:           new_field(v, "passes")?,
        })
    }
}

/// Mac -> phone, unencrypted: the answer to [`Hello`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloAck {
    pub protocol_version: u16,
    pub accepted:         bool,
    /// Why not, for the user.
    pub message:          String,
    /// Second handshake message.
    pub handshake:        Vec<u8>,
}

impl ToJson for HelloAck {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("protocol_version", self.protocol_version.into()),
            ("accepted", self.accepted.into()),
            ("message", self.message.as_str().into()),
            ("handshake", hex_encode(&self.handshake).into()),
            ("host_name", "".into()),
            ("host_nonce", hex_encode(&NO_NONCE).into()),
            ("pake_message", "".into()),
        ])
    }
}

impl FromJson for HelloAck {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            protocol_version: uint_field(v, "protocol_version")?,
            accepted:         bool_field(v, "accepted")?,
            message:          str_field(v, "message")?,
            handshake:        new_field(v, "handshake")?,
        })
    }
}

/// About the phone. Encrypted, inside the last handshake message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name:        String,
    pub app_version: String,
}

impl ToJson for DeviceInfo {
    fn to_json(&self) -> Value {
        Value::object(vec![("name", self.name.as_str().into()), ("app_version", self.app_version.as_str().into())])
    }
}
impl FromJson for DeviceInfo {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self { name: str_field(v, "name")?, app_version: str_field(v, "app_version")? })
    }
}

/// About the Mac, as seen by the phone it is sent to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostInfo {
    /// The computer's name in the system settings.
    pub name:    String,
    /// Whether the Mac trusts this phone.
    pub trusted: bool,
    /// Whether it shows its screen to another phone now.
    pub busy:    bool,
    /// Whether it knows [`StreamLimit`]. Absent in older apps.
    pub limits:  bool,
}

impl ToJson for HostInfo {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("name", self.name.as_str().into()),
            ("trusted", self.trusted.into()),
            ("busy", self.busy.into()),
            ("limits", self.limits.into()),
        ])
    }
}
impl FromJson for HostInfo {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            name:    str_field(v, "name")?,
            trusted: bool_field(v, "trusted")?,
            busy:    bool_field(v, "busy")?,
            limits:  v.get("limits").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

/// "The numbers match" from one of the two users, or why there is no trust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAnswer {
    pub accepted:     bool,
    pub message:      String,
    /// If accepted, the proof of which number this side's user confirmed.
    pub confirmation: Vec<u8>,
}

impl TrustAnswer {
    pub fn yes(confirmation: &[u8; 32]) -> Self {
        Self { accepted: true, message: String::new(), confirmation: confirmation.to_vec() }
    }
    pub fn no(message: &str) -> Self {
        Self { accepted: false, message: message.into(), confirmation: Vec::new() }
    }
}

impl ToJson for TrustAnswer {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("accepted", self.accepted.into()),
            ("message", self.message.as_str().into()),
            ("confirmation", hex_encode(&self.confirmation).into()),
        ])
    }
}
impl FromJson for TrustAnswer {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            accepted:     bool_field(v, "accepted")?,
            message:      str_field(v, "message")?,
            confirmation: bytes_field(v, "confirmation")?,
        })
    }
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

/// The phone's wish for the largest picture. The Mac keeps the shape of its
/// screen and never makes the picture larger than that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamLimit {
    pub width:  u32,
    pub height: u32,
}

impl Default for StreamLimit {
    fn default() -> Self {
        Self { width: 1920, height: 1080 }
    }
}

impl StreamLimit {
    pub const WIRE_LEN: usize = 8;
    const SMALLEST: Self = Self { width: 640, height: 360 };
    const LARGEST:  Self = Self { width: 3840, height: 2160 };

    pub fn encode(self) -> Vec<u8> {
        [self.width.to_be_bytes(), self.height.to_be_bytes()].concat()
    }

    /// `None` for anything that no app asks for.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        let (w, h) = payload.split_at_checked(4)?;
        let limit = Self { width: u32::from_be_bytes(w.try_into().ok()?), height: u32::from_be_bytes(h.try_into().ok()?) };
        let is_right = (Self::SMALLEST.width..=Self::LARGEST.width).contains(&limit.width)
            && (Self::SMALLEST.height..=Self::LARGEST.height).contains(&limit.height);
        is_right.then_some(limit)
    }
}

/// Which screen the phone wants to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DisplayMode {
    /// What is chosen on the Mac.
    #[default]
    Mac,
    /// A desktop of its own.
    Extend,
    /// What the Mac's main screen shows.
    Mirror,
}

impl DisplayMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mac => "mac",
            Self::Extend => "extend",
            Self::Mirror => "mirror",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Mac, Self::Extend, Self::Mirror].into_iter().find(|m| m.name() == name)
    }
}

/// What else the phone wants, besides the largest picture ([`StreamLimit`]).
/// The Mac does what it can and says what it did in [`DisplayState`] and
/// [`AudioState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Wishes {
    /// Send the Mac's sound.
    pub audio:   bool,
    pub mode:    DisplayMode,
    /// The size of an extended desktop; zero for the Mac's choice.
    pub desktop: (u32, u32),
    /// 30 or 60 pictures per second at most; zero for the Mac's choice.
    pub fps:     u16,
}

impl Wishes {
    /// Whether a desktop of this size may be asked for.
    pub fn is_desktop_size((w, h): (u32, u32)) -> bool {
        let long = w.max(h);
        let short = w.min(h);
        (640..=3840).contains(&long) && (360..=2160).contains(&short) && w % 2 == 0 && h % 2 == 0
    }
}

impl ToJson for Wishes {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("audio", self.audio.into()),
            ("mode", self.mode.name().into()),
            ("width", self.desktop.0.into()),
            ("height", self.desktop.1.into()),
            ("fps", self.fps.into()),
        ])
    }
}

impl FromJson for Wishes {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        let desktop = (uint_field(v, "width")?, uint_field(v, "height")?);
        if desktop != (0, 0) && !Self::is_desktop_size(desktop) {
            return Err(SchemaError("width"));
        }
        let fps = uint_field(v, "fps")?;
        if !matches!(fps, 0 | 30 | 60) {
            return Err(SchemaError("fps"));
        }
        Ok(Self {
            audio: bool_field(v, "audio")?,
            mode: DisplayMode::from_name(&str_field(v, "mode")?).ok_or(SchemaError("mode"))?,
            desktop,
            fps,
        })
    }
}

/// What the Mac shows the phone.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DisplayState {
    /// A desktop of its own, not a copy of another screen.
    pub extended: bool,
    /// The size of that screen in pixels.
    pub width:    u32,
    pub height:   u32,
    /// Pictures per second at most.
    pub fps:      u16,
    /// Why something that was asked for is not so; empty if all is.
    pub note:     String,
}

impl ToJson for DisplayState {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("extended", self.extended.into()),
            ("width", self.width.into()),
            ("height", self.height.into()),
            ("fps", self.fps.into()),
            ("note", self.note.as_str().into()),
        ])
    }
}

impl FromJson for DisplayState {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            extended: bool_field(v, "extended")?,
            width:    uint_field(v, "width")?,
            height:   uint_field(v, "height")?,
            fps:      uint_field(v, "fps")?,
            note:     str_field(v, "note")?,
        })
    }
}

/// Whether sound is on its way, and if not although it was asked for, why.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AudioState {
    pub capturing: bool,
    pub reason:    String,
}

impl ToJson for AudioState {
    fn to_json(&self) -> Value {
        Value::object(vec![("capturing", self.capturing.into()), ("reason", self.reason.as_str().into())])
    }
}

impl FromJson for AudioState {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self { capturing: bool_field(v, "capturing")?, reason: str_field(v, "reason")? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoConfig {
    pub width:       u32,
    pub height:      u32,
    pub fps:         u16,
    pub codec:       String, // "h264" or "h265"
    pub bitrate_bps: u32,
}

impl ToJson for VideoConfig {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("width", self.width.into()),
            ("height", self.height.into()),
            ("fps", self.fps.into()),
            ("codec", self.codec.as_str().into()),
            ("bitrate_bps", self.bitrate_bps.into()),
        ])
    }
}

impl FromJson for VideoConfig {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            width:       uint_field(v, "width")?,
            height:      uint_field(v, "height")?,
            fps:         uint_field(v, "fps")?,
            codec:       str_field(v, "codec")?,
            bitrate_bps: uint_field(v, "bitrate_bps")?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerAction { Down, Move, Up, Cancel }

impl PointerAction {
    fn wire_name(self) -> &'static str {
        match self {
            Self::Down => "down",
            Self::Move => "move",
            Self::Up => "up",
            Self::Cancel => "cancel",
        }
    }

    fn from_wire_name(s: &str) -> Option<Self> {
        match s {
            "down" => Some(Self::Down),
            "move" => Some(Self::Move),
            "up" => Some(Self::Up),
            "cancel" => Some(Self::Cancel),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    Pointer { x: f32, y: f32, action: PointerAction, pointer_id: u32 },
    Scroll  { delta_x: f32, delta_y: f32 },
    Key     { key_code: u32, pressed: bool },
    /// A right click. An older Mac app does not know it and only notes that.
    SecondaryClick { x: f32, y: f32 },
}

impl ToJson for InputEvent {
    fn to_json(&self) -> Value {
        match *self {
            Self::Pointer { x, y, action, pointer_id } => Value::object(vec![
                ("type", "pointer".into()),
                ("x", Value::from_f32(x)),
                ("y", Value::from_f32(y)),
                ("action", action.wire_name().into()),
                ("pointer_id", pointer_id.into()),
            ]),
            Self::Scroll { delta_x, delta_y } => Value::object(vec![
                ("type", "scroll".into()),
                ("delta_x", Value::from_f32(delta_x)),
                ("delta_y", Value::from_f32(delta_y)),
            ]),
            Self::Key { key_code, pressed } => Value::object(vec![
                ("type", "key".into()),
                ("key_code", key_code.into()),
                ("pressed", pressed.into()),
            ]),
            Self::SecondaryClick { x, y } => Value::object(vec![
                ("type", "secondary_click".into()),
                ("x", Value::from_f32(x)),
                ("y", Value::from_f32(y)),
            ]),
        }
    }
}

impl FromJson for InputEvent {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        match str_field(v, "type")?.as_str() {
            "pointer" => {
                let action_name = str_field(v, "action")?;
                let action = PointerAction::from_wire_name(&action_name)
                    .ok_or(SchemaError("action"))?;
                Ok(Self::Pointer {
                    x:          f32_field(v, "x")?,
                    y:          f32_field(v, "y")?,
                    action,
                    pointer_id: uint_field(v, "pointer_id")?,
                })
            }
            "scroll" => Ok(Self::Scroll {
                delta_x: f32_field(v, "delta_x")?,
                delta_y: f32_field(v, "delta_y")?,
            }),
            "key" => Ok(Self::Key {
                key_code: uint_field(v, "key_code")?,
                pressed:  bool_field(v, "pressed")?,
            }),
            "secondary_click" => Ok(Self::SecondaryClick { x: f32_field(v, "x")?, y: f32_field(v, "y")? }),
            _ => Err(SchemaError("type")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolErrorMessage {
    pub code:        String,
    pub message:     String,
    pub recoverable: bool,
}

impl ToJson for ProtocolErrorMessage {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("code", self.code.as_str().into()),
            ("message", self.message.as_str().into()),
            ("recoverable", self.recoverable.into()),
        ])
    }
}

impl FromJson for ProtocolErrorMessage {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            code:        str_field(v, "code")?,
            message:     str_field(v, "message")?,
            recoverable: bool_field(v, "recoverable")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamResetMessage { pub reason: String }

impl ToJson for StreamResetMessage {
    fn to_json(&self) -> Value {
        Value::object(vec![("reason", self.reason.as_str().into())])
    }
}

impl FromJson for StreamResetMessage {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self { reason: str_field(v, "reason")? })
    }
}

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
            timestamp_micros: u64::from_be_bytes(be_array(&b[0..8])),
            sequence:         u64::from_be_bytes(be_array(&b[8..16])),
            keyframe:         b[16] != 0,
            width:            u32::from_be_bytes(be_array(&b[17..21])),
            height:           u32::from_be_bytes(be_array(&b[21..25])),
            codec:            b[25],
        })
    }
}

/// Copy a fixed-size slice into an array. Callers pass exactly `N` bytes.
fn be_array<const N: usize>(s: &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    out.copy_from_slice(s);
    out
}

// ── Error ─────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum ProtocolError {
    Io(std::io::Error),
    UnknownKind(u8),
    UnsupportedVersion(u16),
    BadMagic,
    FrameTooLarge(usize),
    Json(sidescreen_json::Error),
    /// A JSON field is missing or has the wrong type or value.
    Schema(&'static str),
    TruncatedHeader,
    InvalidChunkMetadata,
    EmptyPayload,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O: {e}"),
            Self::UnknownKind(k) => write!(f, "unknown kind {k}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported version {v}"),
            Self::BadMagic => write!(f, "bad magic"),
            Self::FrameTooLarge(n) => write!(f, "frame too large: {n}"),
            Self::Json(e) => write!(f, "JSON: {e}"),
            Self::Schema(field) => write!(f, "invalid or missing field `{field}`"),
            Self::TruncatedHeader => write!(f, "header truncated"),
            Self::InvalidChunkMetadata => write!(f, "invalid video chunk metadata"),
            Self::EmptyPayload => write!(f, "empty payload"),
        }
    }
}

impl std::error::Error for ProtocolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for ProtocolError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<SchemaError> for ProtocolError {
    fn from(e: SchemaError) -> Self {
        Self::Schema(e.0)
    }
}

impl From<sidescreen_json::Error> for ProtocolError {
    fn from(e: sidescreen_json::Error) -> Self {
        Self::Json(e)
    }
}

// ── Frame I/O ─────────────────────────────────────────────────────────────

pub fn write_frame<W: Write>(w: &mut W, kind: MessageKind, payload: &[u8]) -> Result<(), ProtocolError> {
    let lim = if kind == MessageKind::VideoFrame { MAX_VIDEO_FRAME } else { MAX_CONTROL_FRAME };
    if payload.len() > lim { return Err(ProtocolError::FrameTooLarge(payload.len())); }
    w.write_all(&MAGIC)?;
    w.write_all(&kind.frame_version().to_be_bytes())?;
    w.write_all(&[kind as u8])?;
    w.write_all(&(payload.len() as u32).to_be_bytes())?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

/// Read one frame of any kind, up to that kind's own limit.
pub fn read_frame<R: Read>(r: &mut R) -> Result<(MessageKind, Vec<u8>), ProtocolError> {
    read_frame_limited(r, usize::MAX)
}

/// Like [`read_frame`], but refuse payloads over `max` bytes. Use this for
/// data from a peer that has not proven who it is.
pub fn read_frame_limited<R: Read>(r: &mut R, max: usize) -> Result<(MessageKind, Vec<u8>), ProtocolError> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    if magic != MAGIC { return Err(ProtocolError::BadMagic); }
    let mut v = [0u8; 2]; r.read_exact(&mut v)?;
    let ver = u16::from_be_bytes(v);
    let mut k = [0u8; 1]; r.read_exact(&mut k)?;
    let kind = MessageKind::try_from(k[0])?;
    if ver != kind.frame_version() { return Err(ProtocolError::UnsupportedVersion(ver)); }
    let mut l = [0u8; 4]; r.read_exact(&mut l)?;
    let len = u32::from_be_bytes(l) as usize;
    let lim = if kind == MessageKind::VideoFrame { MAX_VIDEO_FRAME } else { MAX_CONTROL_FRAME };
    if len > lim.min(max) { return Err(ProtocolError::FrameTooLarge(len)); }
    // Memory grows with the data that really arrives, not with the claim.
    let mut payload = Vec::with_capacity(len.min(64 * 1024));
    if r.take(len as u64).read_to_end(&mut payload)? != len {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    Ok((kind, payload))
}

/// Serialize a control message to its JSON payload bytes.
pub fn json_payload<T: ToJson>(v: &T) -> Result<Vec<u8>, ProtocolError> {
    Ok(v.to_json().to_json_string()?.into_bytes())
}

/// Parse a JSON payload into a control message.
pub fn parse_json<T: FromJson>(b: &[u8]) -> Result<T, ProtocolError> {
    let value = sidescreen_json::parse(b)?;
    Ok(T::from_json(&value)?)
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
            index: u32::from_be_bytes(be_array(&bytes[0..4])),
            count: u32::from_be_bytes(be_array(&bytes[4..8])),
            total_len: u32::from_be_bytes(be_array(&bytes[8..12])),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StreamState {
    #[default]
    AwaitingConfig,
    AwaitingKeyframe,
    Running,
    Stopped,
    Error,
}

#[derive(Debug, Default)]
pub struct VideoStreamReceiver {
    pub state:              StreamState,
    pub config:             Option<VideoConfig>,
    pub last_sequence:      u64,
    pub frames_received:    u64,
    pub frames_dropped:     u64,
    pub keyframes_received: u64,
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

#[derive(Debug, PartialEq, Eq)]
pub enum StreamError {
    ConfigNotReceived,
    NotRunning,
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigNotReceived => write!(f, "video config not received"),
            Self::NotRunning => write!(f, "stream not running"),
        }
    }
}

impl std::error::Error for StreamError {}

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
        b.push(MessageKind::Ping as u8);
        b.extend_from_slice(&(MAX_CONTROL_FRAME as u32 + 1).to_be_bytes());
        assert!(matches!(read_frame(&mut b.as_slice()), Err(ProtocolError::FrameTooLarge(_))));
    }
    #[test]
    fn caller_can_lower_the_limit_for_every_kind() {
        for kind in [MessageKind::Hello, MessageKind::VideoFrame] {
            let mut b = Vec::new();
            write_frame(&mut b, kind, &[7; 101]).unwrap();
            assert!(matches!(read_frame_limited(&mut b.as_slice(), 100), Err(ProtocolError::FrameTooLarge(101))));
            assert_eq!(read_frame_limited(&mut b.as_slice(), 101).unwrap().1, [7; 101]);
        }
    }
    #[test]
    fn claimed_but_missing_data_is_an_error() {
        let mut b = Vec::new();
        write_frame(&mut b, MessageKind::VideoFrame, &[7; 50]).unwrap();
        let claim = b.len() - 50;
        b[claim - 4..claim].copy_from_slice(&(MAX_VIDEO_FRAME as u32).to_be_bytes());
        assert!(matches!(read_frame(&mut b.as_slice()), Err(ProtocolError::Io(_))));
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
        assert!(!rx.on_frame(&hdr).unwrap());
        let kf = VideoFrameHeader { keyframe:true, sequence:2, ..hdr };
        assert!(rx.on_frame(&kf).unwrap());
        assert_eq!(rx.state, StreamState::Running);
        rx.on_reset();
        assert_eq!(rx.state, StreamState::AwaitingKeyframe);
    }
    fn roundtrip<T: ToJson + FromJson + PartialEq + fmt::Debug>(v: T) {
        assert_eq!(parse_json::<T>(&json_payload(&v).unwrap()).unwrap(), v);
    }
    #[test]
    fn greetings_and_trust_messages_roundtrip() {
        roundtrip(Hello { protocol_version: PROTOCOL_VERSION, app_version: "0.5".into(), handshake: vec![9; 32], passes: vec![1; 64] });
        roundtrip(HelloAck { protocol_version: PROTOCOL_VERSION, accepted: true, message: String::new(), handshake: vec![7; 96] });
        roundtrip(DeviceInfo { name: "सीताको \"phone\"".into(), app_version: "0.5".into() });
        roundtrip(HostInfo { name: "Ram's MacBook Pro".into(), trusted: true, busy: false, limits: true });
        roundtrip(TrustAnswer::no("No."));
        roundtrip(TrustAnswer::yes(&[7; 32]));
    }
    #[test]
    fn hello_rejects_bad_fields_and_accepts_version_4() {
        let v4 = br#"{"protocol_version":4,"app_version":"a","device_name":"d","client_nonce":"00","pake_message":"01"}"#;
        let h = parse_json::<Hello>(v4).unwrap();
        assert_eq!((h.protocol_version, h.handshake), (4, Vec::new()));
        let bad_hex = br#"{"protocol_version":5,"app_version":"a","handshake":"zz"}"#;
        assert!(matches!(parse_json::<Hello>(bad_hex), Err(ProtocolError::Schema("handshake"))));
        let too_big_version = br#"{"protocol_version":70000,"app_version":"a"}"#;
        assert!(matches!(parse_json::<Hello>(too_big_version), Err(ProtocolError::Schema("protocol_version"))));
    }
    #[test]
    fn only_greetings_may_have_the_old_frame_version() {
        for (kind, version) in [(MessageKind::Hello, 4), (MessageKind::HelloAck, 4), (MessageKind::Handshake, 6), (MessageKind::VideoFrame, 6)] {
            let mut frame = Vec::new();
            write_frame(&mut frame, kind, &[]).unwrap();
            assert_eq!(frame[5], version, "{kind:?}");
            assert_eq!(read_frame(&mut frame.as_slice()).unwrap().0, kind);
            frame[5] ^= 1; // a version that this kind does not have
            assert!(matches!(read_frame(&mut frame.as_slice()), Err(ProtocolError::UnsupportedVersion(_))));
        }
    }
    #[test]
    fn rejects_malformed_json_payload() {
        assert!(matches!(parse_json::<Hello>(b"{"), Err(ProtocolError::Json(_))));
    }
    #[test]
    fn video_config_json_roundtrip() {
        let c = VideoConfig { width:1920, height:1080, fps:60, codec:"h265".into(), bitrate_bps:12_000_000 };
        assert_eq!(parse_json::<VideoConfig>(&json_payload(&c).unwrap()).unwrap(), c);
    }
    #[test]
    fn input_events_json_roundtrip() {
        let events = [
            InputEvent::Pointer { x: 0.25, y: 0.875, action: PointerAction::Down, pointer_id: 0 },
            InputEvent::Pointer { x: 1.0, y: 0.0, action: PointerAction::Cancel, pointer_id: 3 },
            InputEvent::Scroll { delta_x: -1.5, delta_y: 40.0 },
            InputEvent::Key { key_code: 66, pressed: true },
            InputEvent::SecondaryClick { x: 0.5, y: 0.125 },
        ];
        for e in events {
            assert_eq!(parse_json::<InputEvent>(&json_payload(&e).unwrap()).unwrap(), e);
        }
    }
    #[test]
    fn input_event_rejects_unknown_type_and_action() {
        assert!(matches!(parse_json::<InputEvent>(br#"{"type":"tap"}"#), Err(ProtocolError::Schema("type"))));
        let bad = br#"{"type":"pointer","x":0,"y":0,"action":"Down","pointer_id":0}"#;
        assert!(matches!(parse_json::<InputEvent>(bad), Err(ProtocolError::Schema("action"))));
    }
    #[test]
    fn error_and_reset_messages_roundtrip() {
        let e = ProtocolErrorMessage { code: "busy".into(), message: "in use".into(), recoverable: false };
        assert_eq!(parse_json::<ProtocolErrorMessage>(&json_payload(&e).unwrap()).unwrap(), e);
        let r = StreamResetMessage { reason: "display changed".into() };
        assert_eq!(parse_json::<StreamResetMessage>(&json_payload(&r).unwrap()).unwrap(), r);
    }
    #[test]
    fn new_kinds_roundtrip() {
        for n in (1..=31).filter(|n| ![14, 16].contains(n)) {
            assert_eq!(MessageKind::try_from(n).unwrap() as u8, n);
        }
        for n in [0, 14, 16, 32, 255] {
            assert!(MessageKind::try_from(n).is_err(), "{n}");
        }
    }
    #[test]
    fn codec_config_roundtrip() {
        let p = codec_config_payload(2, &[0, 0, 0, 1, 0x40, 1]).unwrap();
        assert_eq!(parse_codec_config(&p).unwrap(), (2, &[0u8, 0, 0, 1, 0x40, 1][..]));
        assert!(parse_codec_config(&[1]).is_err());
        assert!(codec_config_payload(1, &[]).is_err());
    }

    #[test]
    fn a_limit_is_exact_or_refused() {
        for (width, height) in [(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)] {
            let l = StreamLimit { width, height };
            assert_eq!((StreamLimit::decode(&l.encode()), l.encode().len()), (Some(l), StreamLimit::WIRE_LEN));
        }
        for (width, height) in [(0, 0), (639, 360), (1920, 0), (3841, 2160), (u32::MAX, u32::MAX)] {
            assert_eq!(StreamLimit::decode(&StreamLimit { width, height }.encode()), None);
        }
        for n in [0, 3, 4, 7, 9] {
            assert_eq!(StreamLimit::decode(&vec![1; n]), None);
        }
    }

    /// Apps from before this message still work together with this one.
    #[test]
    fn an_older_mac_does_not_claim_to_know_limits() {
        let old: HostInfo = parse_json(br#"{"name":"Mac","trusted":true,"busy":false}"#).unwrap();
        assert!(!old.limits);
    }
}

#[cfg(test)]
mod wishes_tests {
    use super::*;

    #[test]
    fn wishes_and_answers_survive_the_cable() {
        let w = Wishes { audio: true, mode: DisplayMode::Extend, desktop: (1080, 1920), fps: 60 };
        assert_eq!(parse_json::<Wishes>(&json_payload(&w).unwrap()).unwrap(), w);
        assert_eq!(parse_json::<Wishes>(&json_payload(&Wishes::default()).unwrap()).unwrap(), Wishes::default());
        let d = DisplayState { extended: true, width: 2560, height: 1440, fps: 30, note: "n".into() };
        assert_eq!(parse_json::<DisplayState>(&json_payload(&d).unwrap()).unwrap(), d);
        let a = AudioState { capturing: false, reason: "why".into() };
        assert_eq!(parse_json::<AudioState>(&json_payload(&a).unwrap()).unwrap(), a);
    }

    #[test]
    fn wishes_that_no_app_has_are_refused() {
        let text = |mode, w: u32, h: u32, fps: u32| format!(r#"{{"audio":true,"mode":"{mode}","width":{w},"height":{h},"fps":{fps}}}"#);
        assert!(parse_json::<Wishes>(text("mirror", 0, 0, 0).as_bytes()).is_ok());
        for bad in [
            text("window", 0, 0, 0),
            text("mac", 100, 100, 0),
            text("mac", 1921, 1080, 0),
            text("mac", 7680, 4320, 0),
            text("mac", 0, 1080, 0),
            text("mac", 0, 0, 120),
            "{}".into(),
        ] {
            assert!(parse_json::<Wishes>(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
