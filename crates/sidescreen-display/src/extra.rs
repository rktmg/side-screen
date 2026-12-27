//! The extended display's settings, and when it should exist.

use sidescreen_json::{FromJson, SchemaError, ToJson, Value};
use std::time::{Duration, Instant};

/// Without a phone for this long, the display goes away, so that no window
/// stays on a screen that nobody can see.
pub const KEEP_WITHOUT_PHONE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Size {
    Small,
    #[default]
    Medium,
    Large,
}

impl Size {
    pub const ALL: [Size; 3] = [Size::Small, Size::Medium, Size::Large];

    pub fn pixels(self) -> (u32, u32) {
        match self {
            Size::Small => (1280, 720),
            Size::Medium => (1920, 1080),
            Size::Large => (2560, 1440),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Size::Small => "1280 × 720",
            Size::Medium => "1920 × 1080",
            Size::Large => "2560 × 1440",
        }
    }
}

/// What the user chose on the Mac.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preferences {
    /// A display of its own, rather than a copy of one of the Mac's.
    pub extended: bool,
    pub size: Size,
    /// 30 or 60.
    pub fps: u16,
    /// Where the user put the extended display.
    pub origin: Option<(i32, i32)>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self { extended: false, size: Size::default(), fps: 60, origin: None }
    }
}

fn whole(v: &Value, key: &str) -> Option<i32> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.fract() == 0.0 && n.abs() <= 100_000.0).map(|n| n as i32)
}

impl ToJson for Preferences {
    fn to_json(&self) -> Value {
        let mut fields = vec![
            ("extended", self.extended.into()),
            ("width", self.size.pixels().0.into()),
            ("fps", self.fps.into()),
        ];
        if let Some((x, y)) = self.origin {
            fields.push(("x", f64::from(x).into()));
            fields.push(("y", f64::from(y).into()));
        }
        Value::object(fields)
    }
}

/// A damaged or unknown value counts as the usual one.
impl FromJson for Preferences {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        let width = whole(v, "width");
        Ok(Self {
            extended: v.get("extended").and_then(Value::as_bool).unwrap_or(false),
            size: Size::ALL.into_iter().find(|s| Some(s.pixels().0 as i32) == width).unwrap_or_default(),
            fps: if whole(v, "fps") == Some(30) { 30 } else { 60 },
            origin: whole(v, "x").zip(whole(v, "y")),
        })
    }
}

/// Says when an extended display that nobody watches has been kept long enough.
#[derive(Debug, Default)]
pub struct Idle(Option<Instant>);

impl Idle {
    pub fn should_remove(&mut self, now: Instant, watched: bool) -> bool {
        if watched {
            self.0 = None;
            return false;
        }
        now.duration_since(*self.0.get_or_insert(now)) >= KEEP_WITHOUT_PHONE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Preferences {
        Preferences::from_json(&sidescreen_json::parse(text.as_bytes()).unwrap()).unwrap()
    }

    #[test]
    fn preferences_survive_saving() {
        let p = Preferences { extended: true, size: Size::Large, fps: 30, origin: Some((-1920, 200)) };
        assert_eq!(read(&p.to_json().to_json_string().unwrap()), p);
        assert_eq!(read("{}"), Preferences::default());
        assert_eq!(read(r#"{"extended":"yes","width":5,"fps":1000,"x":1}"#), Preferences::default());
    }

    #[test]
    fn an_unwatched_display_goes_after_a_while() {
        let mut idle = Idle::default();
        let start = Instant::now();
        assert!(!idle.should_remove(start, false));
        assert!(!idle.should_remove(start + Duration::from_secs(119), false));
        assert!(!idle.should_remove(start + Duration::from_secs(119), true));
        assert!(!idle.should_remove(start + Duration::from_secs(200), false), "counted anew");
        assert!(idle.should_remove(start + Duration::from_secs(320), false));
    }
}
