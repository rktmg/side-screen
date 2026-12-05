//! Shared application settings and types used by both host and client.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodecPref { H265WithFallback, H264Only }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayMode { Extended, Mirror }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_settings_roundtrip() {
        let s   = AppSettings::default();
        let j   = serde_json::to_string(&s).unwrap();
        let s2: AppSettings = serde_json::from_str(&j).unwrap();
        assert_eq!(s, s2);
    }
}
