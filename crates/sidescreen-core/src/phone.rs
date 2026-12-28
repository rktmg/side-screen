//! What the user has chosen in the phone app. Nothing in here is secret, and
//! nothing in here decides about trust or security.

use sidescreen_json::{FromJson, SchemaError, ToJson, Value};
use sidescreen_storage::{load_json, save_json_private, StorageError};
use std::path::Path;

/// How the phone app may turn with the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Rotation {
    /// Whichever way the phone is held.
    #[default]
    Auto,
    Portrait,
    Landscape,
}

/// How the Mac's picture is placed on a screen of another shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Scaling {
    /// All of it, with black bars.
    #[default]
    Fit,
    /// No bars; the edges are cut off.
    Fill,
    /// One pixel of the picture on one pixel of the phone.
    Native,
    /// Sized and placed by the user, see [`CustomPicture`].
    Custom,
}

impl Scaling {
    pub const ALL: [Self; 4] = [Self::Fit, Self::Fill, Self::Native, Self::Custom];

    /// As the user knows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Fit => "Fit",
            Self::Fill => "Fill",
            Self::Native => "1:1",
            Self::Custom => "Custom",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Fit => "fit",
            Self::Fill => "fill",
            Self::Native => "native",
            Self::Custom => "custom",
        }
    }
}

/// The user's own size and place for the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CustomPicture {
    /// Of the size that fits, in percent.
    pub zoom: u16,
    /// From -100 (left) over 0 (centered) to 100 (right).
    pub across: i16,
    /// From -100 (top) to 100 (bottom).
    pub down: i16,
    /// Cover the phone's shape instead of keeping the picture's.
    pub stretch: bool,
}

impl CustomPicture {
    /// Small enough to overview, large enough to read, never out of reach.
    pub const ZOOM: (u16, u16) = (25, 400);
}

impl Default for CustomPicture {
    fn default() -> Self {
        Self { zoom: 100, across: 0, down: 0, stretch: false }
    }
}

/// How large the Mac's picture may be. Without an extended desktop the Mac
/// never sends a larger one than its own screen has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Resolution {
    /// The size of this phone's screen.
    Native,
    Hd,
    #[default]
    FullHd,
    Qhd,
    Uhd,
    /// [`PhoneSettings::custom`].
    Custom,
}

impl Resolution {
    pub const ALL: [Self; 6] = [Self::Native, Self::Hd, Self::FullHd, Self::Qhd, Self::Uhd, Self::Custom];

    /// As the user knows it, and in the file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::Hd => "720p",
            Self::FullHd => "1080p",
            Self::Qhd => "1440p",
            Self::Uhd => "4K",
            Self::Custom => "Custom",
        }
    }
}

/// The sizes that a picture or desktop may have: the longer side from 640 to
/// 3840, the shorter from 360 to 2160, both even.
pub fn is_supported_size((w, h): (u32, u32)) -> bool {
    (640..=3840).contains(&w.max(h)) && (360..=2160).contains(&w.min(h)) && w % 2 == 0 && h % 2 == 0
}

/// The nearest supported size, keeping which side is the longer one.
fn supported((w, h): (u32, u32)) -> (u32, u32) {
    let long = w.max(h).clamp(640, 3840) & !1;
    let short = w.min(h).clamp(360, 2160) & !1;
    if h > w { (short, long) } else { (long, short) }
}

/// Which screen of the Mac to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScreenMode {
    /// What is chosen on the Mac.
    #[default]
    Mac,
    Extend,
    Mirror,
}

impl ScreenMode {
    pub const ALL: [Self; 3] = [Self::Mac, Self::Extend, Self::Mirror];

    pub fn name(self) -> &'static str {
        match self {
            Self::Mac => "As on Mac",
            Self::Extend => "Extend",
            Self::Mirror => "Mirror",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Mac => "mac",
            Self::Extend => "extend",
            Self::Mirror => "mirror",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhoneSettings {
    pub rotation: Rotation,
    /// Touches and pointers on the picture control the Mac.
    pub touch: bool,
    pub scaling: Scaling,
    pub resolution: Resolution,
    pub picture: CustomPicture,
    /// The size for [`Resolution::Custom`]. May be unsupported while the user
    /// is changing it.
    pub custom: (u32, u32),
    /// Pictures per second at most: 30, 60, or 0 for the Mac's choice.
    pub fps: u16,
    pub mode: ScreenMode,
    /// Play the Mac's sound.
    pub audio: bool,
    pub muted: bool,
    /// Of the phone's media volume, in percent.
    pub volume: u8,
}

impl Default for PhoneSettings {
    fn default() -> Self {
        Self {
            rotation: Rotation::Auto,
            touch: true,
            scaling: Scaling::Fit,
            resolution: Resolution::FullHd,
            picture: CustomPicture::default(),
            custom: (1920, 1080),
            fps: 0,
            mode: ScreenMode::Mac,
            audio: true,
            muted: false,
            volume: 100,
        }
    }
}

/// One thing that the user changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Change {
    Mode(ScreenMode),
    Resolution(Resolution),
    /// Make the custom size this much wider or higher.
    Width(i32),
    Height(i32),
    Fps(u16),
    Scaling(Scaling),
    Zoom(i16),
    Across(i16),
    Down(i16),
    Center,
    Stretch(bool),
    ResetPicture,
    Audio(bool),
    Muted(bool),
    Volume(i16),
    SetVolume(u8),
    ResetAll,
}

impl PhoneSettings {
    pub fn with(mut self, change: Change) -> Self {
        let moved = |v: i16, by: i16| v.saturating_add(by).clamp(-100, 100);
        let side = |v: u32, by: i32| v.saturating_add_signed(by).clamp(360, 3840);
        match change {
            Change::Mode(mode) => self.mode = mode,
            Change::Resolution(r) => self.resolution = r,
            Change::Width(by) => self.custom.0 = side(self.custom.0, by),
            Change::Height(by) => self.custom.1 = side(self.custom.1, by),
            Change::Fps(fps) => self.fps = if matches!(fps, 30 | 60) { fps } else { 0 },
            Change::Scaling(s) => self.scaling = s,
            Change::Zoom(by) => {
                let (least, most) = CustomPicture::ZOOM;
                self.picture.zoom = self.picture.zoom.saturating_add_signed(by).clamp(least, most);
            }
            Change::Across(by) => self.picture.across = moved(self.picture.across, by),
            Change::Down(by) => self.picture.down = moved(self.picture.down, by),
            Change::Center => (self.picture.across, self.picture.down) = (0, 0),
            Change::Stretch(stretch) => self.picture.stretch = stretch,
            Change::ResetPicture => (self.scaling, self.picture) = (Scaling::Fit, CustomPicture::default()),
            Change::Audio(on) => self.audio = on,
            Change::Muted(muted) => self.muted = muted,
            Change::Volume(by) => self.volume = i16::from(self.volume).saturating_add(by).clamp(0, 100) as u8,
            Change::SetVolume(v) => self.volume = v.min(100),
            Change::ResetAll => self = Self::default(),
        }
        self
    }

    /// The size to ask for, on a phone with this screen (either way round).
    /// Upright only if the user holds the app upright on purpose. An
    /// unsupported custom size counts as 1080p.
    pub fn size(&self, screen: (u32, u32)) -> (u32, u32) {
        let upright = self.rotation == Rotation::Portrait;
        let turned = |(w, h): (u32, u32)| if upright { (h, w) } else { (w, h) };
        match self.resolution {
            Resolution::Native => supported(turned((screen.0.max(screen.1), screen.0.min(screen.1)))),
            Resolution::Hd => turned((1280, 720)),
            Resolution::FullHd => turned((1920, 1080)),
            Resolution::Qhd => turned((2560, 1440)),
            Resolution::Uhd => turned((3840, 2160)),
            Resolution::Custom if is_supported_size(self.custom) => self.custom,
            Resolution::Custom => turned((1920, 1080)),
        }
    }
}

impl PhoneSettings {
    /// The saved settings. Without a file, or with a damaged one, the defaults;
    /// a value that this version does not know leaves the others alone.
    pub fn load(path: &Path) -> Result<Self, StorageError> {
        match load_json(path) {
            Err(StorageError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            other => other,
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), StorageError> {
        save_json_private(path, self)
    }
}

impl ToJson for PhoneSettings {
    fn to_json(&self) -> Value {
        let rotation = match self.rotation {
            Rotation::Auto => "auto",
            Rotation::Portrait => "portrait",
            Rotation::Landscape => "landscape",
        };
        Value::object(vec![
            ("rotation", rotation.into()),
            ("touch", self.touch.into()),
            ("scaling", self.scaling.key().into()),
            ("resolution", self.resolution.name().into()),
            ("zoom", u32::from(self.picture.zoom).into()),
            ("across", f64::from(self.picture.across).into()),
            ("down", f64::from(self.picture.down).into()),
            ("stretch", self.picture.stretch.into()),
            ("width", self.custom.0.into()),
            ("height", self.custom.1.into()),
            ("fps", self.fps.into()),
            ("mode", self.mode.key().into()),
            ("audio", self.audio.into()),
            ("muted", self.muted.into()),
            ("volume", u32::from(self.volume).into()),
        ])
    }
}

impl FromJson for PhoneSettings {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        if !matches!(v, Value::Object(_)) {
            return Err(SchemaError("settings"));
        }
        let text = |key| v.get(key).and_then(Value::as_str);
        let flag = |key, or| v.get(key).and_then(Value::as_bool).unwrap_or(or);
        // A number within its range, or the usual one.
        let number = |key, least: i64, most: i64, or: i64| {
            v.get(key).and_then(Value::as_f64).filter(|n| n.fract() == 0.0 && *n >= least as f64 && *n <= most as f64).map_or(or, |n| n as i64)
        };
        let default = Self::default();
        let (least, most) = CustomPicture::ZOOM;
        Ok(Self {
            rotation: match text("rotation") {
                Some("portrait") => Rotation::Portrait,
                Some("landscape") => Rotation::Landscape,
                _ => default.rotation,
            },
            touch: flag("touch", default.touch),
            scaling: Scaling::ALL.into_iter().find(|s| text("scaling") == Some(s.key())).unwrap_or_default(),
            resolution: Resolution::ALL.into_iter().find(|r| text("resolution") == Some(r.name())).unwrap_or_default(),
            picture: CustomPicture {
                zoom: number("zoom", least.into(), most.into(), 100) as u16,
                across: number("across", -100, 100, 0) as i16,
                down: number("down", -100, 100, 0) as i16,
                stretch: flag("stretch", false),
            },
            custom: (number("width", 360, 3840, 1920) as u32, number("height", 360, 3840, 1080) as u32),
            fps: match number("fps", 0, 60, 0) {
                30 => 30,
                60 => 60,
                _ => 0,
            },
            mode: ScreenMode::ALL.into_iter().find(|m| text("mode") == Some(m.key())).unwrap_or_default(),
            audio: flag("audio", default.audio),
            muted: flag("muted", default.muted),
            volume: number("volume", 0, 100, 100) as u8,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn file(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sidescreen-phone-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("settings.json")
    }

    #[test]
    fn a_first_start_uses_the_defaults_and_writes_nothing() {
        let path = file("first");
        let s = PhoneSettings::load(&path).unwrap();
        assert_eq!((s.rotation, s.touch, s.scaling, s.resolution), (Rotation::Auto, true, Scaling::Fit, Resolution::FullHd));
        assert_eq!((s.audio, s.muted, s.volume, s.fps, s.mode), (true, false, 100, 0, ScreenMode::Mac));
        assert!(!path.exists());
    }

    #[test]
    fn every_choice_survives_a_restart() {
        let path = file("restart");
        for rotation in [Rotation::Auto, Rotation::Portrait, Rotation::Landscape] {
            for (touch, scaling) in [(true, Scaling::Fit), (false, Scaling::Fit), (true, Scaling::Fill), (false, Scaling::Fill)] {
                for resolution in Resolution::ALL {
                    let s = PhoneSettings { rotation, touch, scaling, resolution, ..PhoneSettings::default() };
                    s.save(&path).unwrap();
                    assert_eq!(PhoneSettings::load(&path).unwrap(), s);
                }
            }
        }
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn damaged_or_unknown_values_are_replaced_by_safe_ones() {
        let path = file("damaged");
        PhoneSettings { rotation: Rotation::Portrait, ..PhoneSettings::default() }.save(&path).unwrap();
        for text in ["", "{", "{ \"rotation\": \"portrait\"", "[]", "null", "\"fill\"", "\0\u{1}\u{2}"] {
            std::fs::write(&path, text).unwrap();
            assert!(PhoneSettings::load(&path).is_err(), "{text:?} is reported");
        }
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(PhoneSettings::load(&path).is_err());
        for (text, expected) in [
            ("{}", PhoneSettings::default()),
            (r#"{"rotation":"upside down","touch":"yes","scaling":7}"#, PhoneSettings::default()),
            (r#"{"rotation":null,"touch":0,"scaling":"stretch","resolution":"8K","future":true}"#, PhoneSettings::default()),
            (r#"{"rotation":"sideways","touch":false,"scaling":"fill"}"#, PhoneSettings { touch: false, scaling: Scaling::Fill, ..PhoneSettings::default() }),
            // Saved before there was a choice of resolution.
            (r#"{"rotation":"portrait","touch":true,"scaling":"fit"}"#, PhoneSettings { rotation: Rotation::Portrait, ..PhoneSettings::default() }),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(PhoneSettings::load(&path).unwrap(), expected, "{text}");
        }
        // Saving repairs the file.
        std::fs::write(&path, "{").unwrap();
        PhoneSettings::default().save(&path).unwrap();
        assert_eq!(PhoneSettings::load(&path).unwrap(), PhoneSettings::default());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_file_holds_the_choices_and_nothing_else() {
        let text = PhoneSettings::default().to_json().to_json_string().unwrap();
        assert_eq!(
            text,
            r#"{"rotation":"auto","touch":true,"scaling":"fit","resolution":"1080p","zoom":100,"across":0,"down":0,"stretch":false,"width":1920,"height":1080,"fps":0,"mode":"mac","audio":true,"muted":false,"volume":100}"#
        );
    }

    #[test]
    fn everything_new_survives_a_restart_and_nonsense_is_refused() {
        let path = file("new");
        let s = PhoneSettings {
            scaling: Scaling::Custom,
            resolution: Resolution::Custom,
            picture: CustomPicture { zoom: 250, across: -100, down: 30, stretch: true },
            custom: (1366, 768),
            fps: 30,
            mode: ScreenMode::Extend,
            audio: false,
            muted: true,
            volume: 30,
            ..PhoneSettings::default()
        };
        s.save(&path).unwrap();
        assert_eq!(PhoneSettings::load(&path).unwrap(), s);
        std::fs::write(&path, r#"{"zoom":100000,"across":-101,"down":0.5,"width":1,"height":99999,"fps":144,"mode":"window","volume":-1}"#).unwrap();
        assert_eq!(PhoneSettings::load(&path).unwrap(), PhoneSettings::default());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn changes_stay_within_their_limits() {
        let mut s = PhoneSettings::default();
        for _ in 0..100 {
            s = s.with(Change::Zoom(25)).with(Change::Across(10)).with(Change::Down(-10)).with(Change::Width(100)).with(Change::Height(-100)).with(Change::Volume(10));
        }
        assert_eq!((s.picture.zoom, s.picture.across, s.picture.down, s.custom, s.volume), (400, 100, -100, (3840, 360), 100));
        for _ in 0..100 {
            s = s.with(Change::Zoom(-25)).with(Change::Volume(-10));
        }
        assert_eq!((s.picture.zoom, s.volume), (25, 0));
        assert_eq!(s.with(Change::Fps(144)).fps, 0);
        assert_eq!(s.with(Change::ResetPicture).picture, CustomPicture::default());
        assert_eq!(s.with(Change::ResetAll), PhoneSettings::default());
    }

    #[test]
    fn the_size_asked_for_is_always_one_that_can_be_shown() {
        let with = |resolution, rotation| PhoneSettings { resolution, rotation, ..PhoneSettings::default() };
        // The screen may be given either way round.
        for screen in [(1080, 2340), (2340, 1080)] {
            assert_eq!(with(Resolution::Native, Rotation::Auto).size(screen), (2340, 1080));
            assert_eq!(with(Resolution::Native, Rotation::Portrait).size(screen), (1080, 2340));
        }
        assert_eq!(with(Resolution::Native, Rotation::Auto).size((2961, 1849)), (2960, 1848));
        assert_eq!(with(Resolution::Native, Rotation::Auto).size((480, 320)), (640, 360));
        assert_eq!(with(Resolution::Native, Rotation::Auto).size((5120, 2880)), (3840, 2160));
        assert_eq!(with(Resolution::Uhd, Rotation::Portrait).size((1, 1)), (2160, 3840));
        let custom = |custom| PhoneSettings { resolution: Resolution::Custom, custom, ..PhoneSettings::default() }.size((1, 1));
        assert_eq!(custom((1366, 768)), (1366, 768));
        assert_eq!(custom((768, 1366)), (768, 1366));
        for unsupported in [(1365, 768), (3840, 3840), (360, 360)] {
            assert_eq!(custom(unsupported), (1920, 1080), "{unsupported:?}");
        }
        for r in Resolution::ALL {
            for rotation in [Rotation::Auto, Rotation::Portrait, Rotation::Landscape] {
                assert!(is_supported_size(with(r, rotation).size((720, 1280))), "{r:?} {rotation:?}");
            }
        }
    }
}
