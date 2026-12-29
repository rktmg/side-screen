//! Shared application settings and types used by both host and client.

pub mod instance;
pub mod login_item;
pub mod phone;
pub mod played;

use sidescreen_json::{required, required_uint, FromJson, SchemaError, ToJson, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSettings {
    pub preferred_codec:    VideoCodecPref,
    pub width:              u32,
    pub height:             u32,
    pub fps:                u16,
    pub bitrate_bps:        u32,
    pub display_mode:       DisplayMode,
    pub last_device_serial: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            preferred_codec:    VideoCodecPref::H265WithFallback,
            width:              1920,
            height:             1080,
            fps:                60,
            bitrate_bps:        20_000_000,
            display_mode:       DisplayMode::Extended,
            last_device_serial: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodecPref { H265WithFallback, H264Only }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMode { Extended, Mirror }

impl ToJson for VideoCodecPref {
    fn to_json(&self) -> Value {
        Value::from(match self {
            Self::H265WithFallback => "h265_with_fallback",
            Self::H264Only => "h264_only",
        })
    }
}

impl FromJson for VideoCodecPref {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        match v.as_str() {
            Some("h265_with_fallback") => Ok(Self::H265WithFallback),
            Some("h264_only") => Ok(Self::H264Only),
            _ => Err(SchemaError("preferred_codec")),
        }
    }
}

impl ToJson for DisplayMode {
    fn to_json(&self) -> Value {
        Value::from(match self {
            Self::Extended => "extended",
            Self::Mirror => "mirror",
        })
    }
}

impl FromJson for DisplayMode {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        match v.as_str() {
            Some("extended") => Ok(Self::Extended),
            Some("mirror") => Ok(Self::Mirror),
            _ => Err(SchemaError("display_mode")),
        }
    }
}

impl ToJson for AppSettings {
    fn to_json(&self) -> Value {
        Value::object(vec![
            ("preferred_codec", self.preferred_codec.to_json()),
            ("width", self.width.into()),
            ("height", self.height.into()),
            ("fps", self.fps.into()),
            ("bitrate_bps", self.bitrate_bps.into()),
            ("display_mode", self.display_mode.to_json()),
            (
                "last_device_serial",
                match &self.last_device_serial {
                    Some(serial) => serial.as_str().into(),
                    None => Value::Null,
                },
            ),
        ])
    }
}

impl FromJson for AppSettings {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        Ok(Self {
            preferred_codec: VideoCodecPref::from_json(required(v, "preferred_codec")?)?,
            width: required_uint(v, "width")?,
            height: required_uint(v, "height")?,
            fps: required_uint(v, "fps")?,
            bitrate_bps: required_uint(v, "bitrate_bps")?,
            display_mode: DisplayMode::from_json(required(v, "display_mode")?)?,
            // A missing key and an explicit null both mean "no device yet".
            last_device_serial: match v.get("last_device_serial") {
                None | Some(Value::Null) => None,
                Some(serial) => Some(
                    serial
                        .as_str()
                        .ok_or(SchemaError("last_device_serial"))?
                        .to_owned(),
                ),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(s: &AppSettings) -> AppSettings {
        let text = s.to_json().to_json_string().unwrap();
        AppSettings::from_json(&sidescreen_json::parse(text.as_bytes()).unwrap()).unwrap()
    }

    #[test]
    fn default_settings_roundtrip() {
        let s = AppSettings::default();
        assert_eq!(roundtrip(&s), s);
    }

    #[test]
    fn serial_and_modes_roundtrip() {
        let s = AppSettings {
            preferred_codec: VideoCodecPref::H264Only,
            display_mode: DisplayMode::Mirror,
            last_device_serial: Some("R58M123".into()),
            ..AppSettings::default()
        };
        assert_eq!(roundtrip(&s), s);
    }

    #[test]
    fn missing_serial_is_none_and_unknown_codec_is_rejected() {
        let text = br#"{"preferred_codec":"h264_only","width":1280,"height":720,"fps":30,
            "bitrate_bps":8000000,"display_mode":"extended"}"#;
        let s = AppSettings::from_json(&sidescreen_json::parse(text).unwrap()).unwrap();
        assert_eq!(s.last_device_serial, None);
        assert_eq!(s.fps, 30);

        let bad = br#"{"preferred_codec":"vp9","width":1,"height":1,"fps":1,"bitrate_bps":1,"display_mode":"extended"}"#;
        assert_eq!(
            AppSettings::from_json(&sidescreen_json::parse(bad).unwrap()),
            Err(SchemaError("preferred_codec"))
        );
    }
}
