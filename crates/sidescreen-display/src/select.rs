//! Which display the phone shows, and when that has changed.

use crate::DisplayDescriptor;

/// The user's choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    /// Whatever display is the main one.
    #[default]
    Main,
    /// A particular physical display, by its CoreGraphics ID.
    Physical(u32),
    /// The extra display SideScreen creates.
    Extra,
}

impl Source {
    /// The display to stream. Falls back to the main one while the chosen
    /// display is missing, for example unplugged.
    pub fn choose(self, displays: &[DisplayDescriptor]) -> Option<&DisplayDescriptor> {
        let wanted = |d: &&DisplayDescriptor| match self {
            Source::Main => d.is_main,
            Source::Physical(id) => !d.is_virtual && d.numeric_id() == Some(id),
            Source::Extra => d.is_virtual,
        };
        displays
            .iter()
            .find(wanted)
            .or_else(|| displays.iter().find(|d| d.is_main))
            .or_else(|| displays.first())
    }
}

impl DisplayDescriptor {
    pub fn numeric_id(&self) -> Option<u32> {
        self.id.parse().ok()
    }
}

/// Entries for the "Phone shows" menu. Titles are unique, because AppKit's
/// pop-up button silently drops an item that has the title of another one.
/// `name` gives the system's name for a display.
pub fn menu(
    displays: &[DisplayDescriptor],
    name: impl Fn(u32) -> Option<String>,
) -> Vec<(String, Source)> {
    let mut entries: Vec<(String, Source)> = Vec::new();
    let physical = || displays.iter().filter(|d| !d.is_virtual);
    let several = physical().count() > 1;
    let mut add = |title: String, source| {
        let mut unique = title.clone();
        let mut n = 2;
        while entries.iter().any(|(t, _)| *t == unique) {
            unique = format!("{title} ({n})");
            n += 1;
        }
        entries.push((unique, source));
    };
    let title = |d: &DisplayDescriptor| {
        d.numeric_id()
            .and_then(&name)
            .unwrap_or_else(|| d.name.clone())
    };

    match physical().find(|d| d.is_main) {
        Some(main) if several => add(format!("{} (main)", title(main)), Source::Main),
        _ => add("Mirror this Mac".into(), Source::Main),
    }
    for d in physical().filter(|d| !d.is_main) {
        if let Some(id) = d.numeric_id() {
            add(title(d), Source::Physical(id));
        }
    }
    add("Extended display (second screen)".into(), Source::Extra);
    entries
}

/// The menu entry that describes the display being shown.
pub fn menu_index(entries: &[(String, Source)], shown: Option<&DisplayDescriptor>) -> usize {
    let source = match shown {
        Some(d) if d.is_virtual => Source::Extra,
        Some(d) if !d.is_main => d.numeric_id().map_or(Source::Main, Source::Physical),
        _ => Source::Main,
    };
    entries.iter().position(|(_, s)| *s == source).unwrap_or(0)
}

/// Notices when the display being streamed is replaced or changes its size.
#[derive(Debug)]
pub struct ChangeDetector {
    shown: (String, u32, u32),
    candidate: Option<(String, u32, u32)>,
}

fn key(d: &DisplayDescriptor) -> (String, u32, u32) {
    (d.id.clone(), d.width, d.height)
}

impl ChangeDetector {
    pub fn new(shown: &DisplayDescriptor) -> Self {
        Self {
            shown: key(shown),
            candidate: None,
        }
    }

    /// Call regularly with the display that should be shown now. Returns true
    /// once a different one has been seen twice in a row: displays appear,
    /// vanish and resize in several steps while macOS rearranges them.
    pub fn observe(&mut self, now: Option<&DisplayDescriptor>) -> bool {
        let now = now.map(key).filter(|k| *k != self.shown);
        let settled = now.is_some() && now == self.candidate;
        self.candidate = now;
        settled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(id: u32, w: u32, h: u32, is_main: bool, is_virtual: bool) -> DisplayDescriptor {
        DisplayDescriptor {
            id: id.to_string(),
            name: format!("Display {id}"),
            width: w,
            height: h,
            scale_milli: 1000,
            is_virtual,
            refresh_hz: 60,
            is_main,
        }
    }
    fn desk() -> Vec<DisplayDescriptor> {
        vec![
            display(1, 1440, 900, true, false),
            display(2, 1920, 1080, false, false),
            display(3, 2560, 1440, false, false),
            display(9, 1920, 1080, false, true),
        ]
    }
    fn chosen(s: Source, d: &[DisplayDescriptor]) -> Option<u32> {
        s.choose(d).and_then(|d| d.numeric_id())
    }

    #[test]
    fn every_display_can_be_chosen() {
        let d = desk();
        assert_eq!(chosen(Source::Main, &d), Some(1));
        assert_eq!(chosen(Source::Physical(2), &d), Some(2));
        assert_eq!(chosen(Source::Physical(3), &d), Some(3));
        assert_eq!(chosen(Source::Extra, &d), Some(9));
    }

    #[test]
    fn missing_display_falls_back_to_main_and_returns() {
        let mut d = desk();
        let gone = d.remove(2);
        assert_eq!(chosen(Source::Physical(3), &d), Some(1));
        d.push(gone);
        assert_eq!(chosen(Source::Physical(3), &d), Some(3));
        assert_eq!(chosen(Source::Extra, &d[..1]), Some(1));
        assert_eq!(chosen(Source::Main, &[]), None);
    }

    #[test]
    fn menu_lists_all_physical_displays() {
        let entries = menu(&desk(), |id| (id == 2).then(|| "DELL U2720Q".into()));
        assert_eq!(
            entries,
            [
                ("Display 1 (main)".to_string(), Source::Main),
                ("DELL U2720Q".to_string(), Source::Physical(2)),
                ("Display 3".to_string(), Source::Physical(3)),
                ("Extended display (second screen)".to_string(), Source::Extra),
            ]
        );
    }

    #[test]
    fn menu_keeps_its_simple_form_with_one_display() {
        let entries = menu(&desk()[..1], |_| None);
        let titles: Vec<_> = entries.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(titles, ["Mirror this Mac", "Extended display (second screen)"]);
    }

    #[test]
    fn identical_monitors_get_different_titles() {
        let entries = menu(&desk(), |_| Some("DELL".into()));
        let titles: Vec<_> = entries.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            titles,
            ["DELL (main)", "DELL", "DELL (2)", "Extended display (second screen)"]
        );
    }

    #[test]
    fn menu_index_follows_the_shown_display() {
        let d = desk();
        let entries = menu(&d, |_| None);
        let index: Vec<_> = d.iter().map(|d| menu_index(&entries, Some(d))).collect();
        assert_eq!(index, [0, 1, 2, 3]);
        assert_eq!(menu_index(&entries, None), 0);
    }

    #[test]
    fn resolution_change_is_reported_once_settled() {
        let mut c = ChangeDetector::new(&display(1, 1440, 900, true, false));
        assert!(!c.observe(Some(&display(1, 1440, 900, true, false))));
        assert!(
            !c.observe(Some(&display(1, 1024, 768, true, false))),
            "still settling"
        );
        assert!(
            !c.observe(Some(&display(1, 1280, 800, true, false))),
            "changed again"
        );
        assert!(c.observe(Some(&display(1, 1280, 800, true, false))));
    }

    #[test]
    fn short_disappearance_is_not_a_change() {
        let shown = display(1, 1440, 900, true, false);
        let mut c = ChangeDetector::new(&shown);
        assert!(!c.observe(None));
        assert!(!c.observe(None));
        assert!(!c.observe(Some(&display(2, 1, 1, true, false))));
        assert!(!c.observe(Some(&shown)));
        assert!(!c.observe(Some(&display(2, 1, 1, true, false))));
        assert!(c.observe(Some(&display(2, 1, 1, true, false))));
    }
}
