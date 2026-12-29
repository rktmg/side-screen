//! Which picture sizes this phone has played and which it could not, so that a
//! size that failed is not asked for again.
//!
//! Sizes are (longer side, shorter side): a picture held upright is as much
//! work for the decoder as one held sideways.

use sidescreen_json::{FromJson, SchemaError, ToJson, Value};
use sidescreen_storage::{load_json, save_json_private, StorageError};
use std::path::Path;

/// The presets to step down through, largest first.
const STEPS: [(u32, u32); 3] = [(2560, 1440), (1920, 1080), (1280, 720)];
/// More failures than this cannot happen with sizes that only get smaller.
const MOST_FAILED: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Played {
    /// What this was learned on. Anything else starts anew.
    device: String,
    /// The last size of which a picture came out of the decoder.
    confirmed: Option<(u32, u32)>,
    failed: Vec<(u32, u32)>,
}

fn long_first((w, h): (u32, u32)) -> (u32, u32) {
    (w.max(h), w.min(h))
}

/// Is `a` at least as large as `b`, both ways?
fn covers(a: (u32, u32), b: (u32, u32)) -> bool {
    a.0 >= b.0 && a.1 >= b.1
}

impl Played {
    /// `device` names what decides what can be played, like the system build
    /// and the app version.
    pub fn new(device: impl Into<String>) -> Self {
        Self {
            device: device.into(),
            ..Self::default()
        }
    }

    /// What was learned on this very device. Nothing, if there is no file, it
    /// is damaged, or it was written before something changed.
    pub fn load(path: &Path, device: &str) -> Self {
        load_json::<Self>(path)
            .ok()
            .filter(|p| p.device == device)
            .unwrap_or_else(|| Self::new(device))
    }

    pub fn save(&self, path: &Path) -> Result<(), StorageError> {
        save_json_private(path, self)
    }

    /// Nothing is known to be at least as large as this and to have failed.
    fn may_work(&self, size: (u32, u32)) -> bool {
        !self.failed.iter().any(|&f| covers(size, f))
    }

    /// The size to ask for when the user wants `wanted`: that, else the last
    /// one that worked, else the next preset down. `None` if nothing is left.
    pub fn choose(&self, wanted: (u32, u32)) -> Option<(u32, u32)> {
        let wanted = long_first(wanted);
        if self.may_work(wanted) {
            return Some(wanted);
        }
        let fits = |s: &(u32, u32)| covers(wanted, *s) && self.may_work(*s);
        self.confirmed.filter(fits).or_else(|| STEPS.into_iter().find(fits))
    }

    /// A picture of this size came out of the decoder. True if that is news.
    pub fn confirm(&mut self, size: (u32, u32)) -> bool {
        let size = long_first(size);
        let before = self.clone();
        self.failed.retain(|&f| !covers(size, f));
        self.confirmed = Some(size);
        *self != before
    }

    /// The decoder could not play this size. A size that had worked before gets
    /// one more try. False if nothing was learned, so trying again is useless.
    pub fn refuse(&mut self, size: (u32, u32)) -> bool {
        let size = long_first(size);
        if self.confirmed == Some(size) {
            self.confirmed = None;
            return true;
        }
        if !self.may_work(size) || self.failed.len() >= MOST_FAILED {
            return false;
        }
        self.failed.push(size);
        self.confirmed = self.confirmed.filter(|&c| !covers(c, size));
        true
    }

    /// Try everything again.
    pub fn forget(&mut self) {
        *self = Self::new(std::mem::take(&mut self.device));
    }
}

fn pair(v: &Value) -> Option<(u32, u32)> {
    let side = |key| {
        v.get(key)
            .and_then(Value::as_f64)
            .filter(|n| n.fract() == 0.0 && (1.0..=16384.0).contains(n))
            .map(|n| n as u32)
    };
    side("width").zip(side("height"))
}

fn object((w, h): (u32, u32)) -> Value {
    Value::object(vec![("width", w.into()), ("height", h.into())])
}

impl ToJson for Played {
    fn to_json(&self) -> Value {
        let mut fields = vec![
            ("device", self.device.as_str().into()),
            ("failed", Value::Array(self.failed.iter().copied().map(object).collect())),
        ];
        if let Some(c) = self.confirmed {
            fields.push(("confirmed", object(c)));
        }
        Value::object(fields)
    }
}

impl FromJson for Played {
    fn from_json(v: &Value) -> Result<Self, SchemaError> {
        let failed = match v.get("failed") {
            Some(Value::Array(all)) => all.iter().filter_map(pair).take(MOST_FAILED).collect(),
            _ => Vec::new(),
        };
        Ok(Self {
            device: v.get("device").and_then(Value::as_str).unwrap_or_default().to_string(),
            confirmed: v.get("confirmed").and_then(pair),
            failed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: (u32, u32) = (3840, 2160);
    const QHD: (u32, u32) = (2560, 1440);
    const FHD: (u32, u32) = (1920, 1080);
    const HD: (u32, u32) = (1280, 720);

    #[test]
    fn a_failed_size_falls_back_to_the_last_one_that_worked() {
        let mut p = Played::new("a");
        p.confirm(HD);
        assert!(p.refuse(UHD));
        assert_eq!(p.choose(UHD), Some(HD));
        assert_eq!(p.choose(FHD), Some(FHD), "smaller than what failed may be tried");
    }

    #[test]
    fn without_one_it_steps_down_through_the_presets() {
        let mut p = Played::new("a");
        assert!(p.refuse(UHD));
        assert_eq!(p.choose(UHD), Some(QHD));
        assert!(p.refuse(QHD));
        assert_eq!(p.choose(UHD), Some(FHD));
        assert!(p.refuse(FHD));
        assert_eq!(p.choose(UHD), Some(HD));
        assert!(p.refuse(HD));
        assert_eq!(p.choose(UHD), None, "complete failure");
        assert!(!p.refuse(HD), "nothing new, so no further attempt");
    }

    #[test]
    fn a_failed_size_stays_out_either_way_round_and_so_does_anything_larger() {
        let mut p = Played::new("a");
        p.refuse((1440, 2560));
        for wanted in [QHD, (1440, 2560), UHD] {
            assert_eq!(p.choose(wanted), Some(FHD), "{wanted:?}");
        }
    }

    #[test]
    fn a_size_that_had_worked_gets_one_more_try() {
        let mut p = Played::new("a");
        p.confirm(FHD);
        assert!(p.refuse(FHD));
        assert_eq!(p.choose(FHD), Some(FHD));
        assert!(p.refuse(FHD));
        assert_eq!(p.choose(FHD), Some(HD));
    }

    #[test]
    fn a_screen_of_another_shape_also_comes_to_an_end() {
        // What the Mac sent, not what was asked for, is what failed.
        let mut p = Played::new("a");
        p.refuse((1728, 1080));
        assert_eq!(p.choose(FHD), Some(HD));
        p.refuse((1152, 720));
        assert_eq!(p.choose(FHD), None);
    }

    #[test]
    fn it_is_remembered_until_the_device_changes() {
        let file = std::env::temp_dir().join(format!("sidescreen-played-{}.json", std::process::id()));
        let mut p = Played::new("build 1");
        p.confirm(FHD);
        p.refuse(UHD);
        p.save(&file).unwrap();
        assert_eq!(Played::load(&file, "build 1"), p);
        assert_eq!(Played::load(&file, "build 2"), Played::new("build 2"));
        std::fs::write(&file, "not json").unwrap();
        assert_eq!(Played::load(&file, "build 1"), Played::new("build 1"));
        std::fs::remove_file(file).unwrap();
        p.forget();
        assert_eq!(p, Played::new("build 1"));
    }
}
