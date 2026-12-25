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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhoneSettings {
    pub rotation: Rotation,
    /// Touches and pointers on the picture control the Mac.
    pub touch: bool,
    pub scaling: Scaling,
}

impl Default for PhoneSettings {
    fn default() -> Self {
        Self { rotation: Rotation::Auto, touch: true, scaling: Scaling::Fit }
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
        let scaling = match self.scaling {
            Scaling::Fit => "fit",
            Scaling::Fill => "fill",
        };
        Value::object(vec![("rotation", rotation.into()), ("touch", self.touch.into()), ("scaling", scaling.into())])
    }
}

impl FromJson for PhoneSettings {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        if !matches!(v, Value::Object(_)) {
            return Err(SchemaError("settings"));
        }
        let text = |key| v.get(key).and_then(Value::as_str);
        let default = Self::default();
        Ok(Self {
            rotation: match text("rotation") {
                Some("portrait") => Rotation::Portrait,
                Some("landscape") => Rotation::Landscape,
                _ => default.rotation,
            },
            touch: v.get("touch").and_then(Value::as_bool).unwrap_or(default.touch),
            scaling: if text("scaling") == Some("fill") { Scaling::Fill } else { default.scaling },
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
        assert_eq!(s, PhoneSettings { rotation: Rotation::Auto, touch: true, scaling: Scaling::Fit });
        assert!(!path.exists());
    }

    #[test]
    fn every_choice_survives_a_restart() {
        let path = file("restart");
        for rotation in [Rotation::Auto, Rotation::Portrait, Rotation::Landscape] {
            for (touch, scaling) in [(true, Scaling::Fit), (false, Scaling::Fit), (true, Scaling::Fill), (false, Scaling::Fill)] {
                let s = PhoneSettings { rotation, touch, scaling };
                s.save(&path).unwrap();
                assert_eq!(PhoneSettings::load(&path).unwrap(), s);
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
            (r#"{"rotation":null,"touch":0,"scaling":"stretch","future":true}"#, PhoneSettings::default()),
            (r#"{"rotation":"sideways","touch":false,"scaling":"fill"}"#, PhoneSettings { rotation: Rotation::Auto, touch: false, scaling: Scaling::Fill }),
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
    fn the_file_holds_the_three_choices_and_nothing_else() {
        let text = PhoneSettings::default().to_json().to_json_string().unwrap();
        assert_eq!(text, r#"{"rotation":"auto","touch":true,"scaling":"fit"}"#);
    }
}
