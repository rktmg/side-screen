//! Which display the phone should see, and when the extended one is made and
//! removed. macOS itself is behind [`DisplayBackend`], so these rules are
//! tested without a Mac. What macOS does with a display is not.
//!
//! All changes go through one [`Screen`], which its owner keeps behind a lock:
//! there is never more than one extended display, and it is made or removed
//! by one caller at a time.

use crate::{DisplayBackend, DisplayError, DisplayMode, Idle, Source};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long macOS may take to bring a display up or to take it away.
pub const DISPLAY_TIMEOUT: Duration = Duration::from_secs(3);

/// A removal blocked by a reader for this many times the usual wait is no
/// longer an ordinary handover: something did not confirm that it stopped.
const BLOCKED_AFTER: u32 = 5;

/// What the phone asks to be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Asked {
    /// Whatever is chosen on the Mac.
    #[default]
    Mac,
    Extend,
    Mirror,
}

/// The Mac's choice and the phone's wish together.
#[derive(Debug, Clone, Copy, Default)]
pub struct Want {
    source: Source,
    asked: Asked,
    /// A wish that the user of the Mac has overruled.
    overruled: Asked,
}

impl Want {
    pub fn new(source: Source) -> Self {
        Self {
            source,
            ..Self::default()
        }
    }

    /// What was chosen on the Mac.
    pub fn source(&self) -> Source {
        self.source
    }

    /// Chosen on the Mac: this counts until the phone asks for something else.
    pub fn choose(&mut self, source: Source) {
        self.overruled = self.asked;
        self.source = source;
    }

    pub fn ask(&mut self, asked: Asked) {
        if self.asked != asked {
            self.overruled = Asked::Mac;
        }
        self.asked = asked;
    }

    pub fn is_overruled(&self) -> bool {
        self.asked != Asked::Mac && self.asked == self.overruled
    }

    /// What to show now.
    pub fn effective(&self) -> Source {
        match if self.is_overruled() { Asked::Mac } else { self.asked } {
            Asked::Mac => self.source,
            Asked::Extend => Source::Extra,
            Asked::Mirror if self.source == Source::Extra => Source::Main,
            Asked::Mirror => self.source,
        }
    }
}

/// Width, height and speed.
pub type Spec = (u32, u32, u16);

/// Where displays are on the desktop, by ID.
type Places = Vec<(u32, (i32, i32))>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// The extended display stays.
    Kept,
    /// There is no extended display.
    Gone,
    /// Something still reads it: it goes once that has stopped.
    InUse,
    /// Something has read it for far longer than a capture should ever take
    /// to stop. Likely a reader that never confirmed it was done; kept alive
    /// rather than risked, and worth telling the user about.
    Blocked,
    /// Released; macOS still lists it.
    Waiting,
    /// macOS has not taken it away in time.
    Stuck,
}

/// Held by whoever reads the extended display, such as a screen capture.
#[derive(Debug)]
pub struct InUse(Arc<AtomicUsize>);

impl Drop for InUse {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Held {
    id: String,
    spec: Spec,
    /// The other displays before this one was made, and right after.
    before: Places,
    after: Places,
}

struct Leaving {
    id: String,
    since: Instant,
    /// Displays to put back where they were.
    restore: Places,
}

/// The one extended display.
pub struct Screen<B> {
    backend: B,
    timeout: Duration,
    held: Option<Held>,
    leaving: Option<Leaving>,
    /// To be removed as soon as nothing reads it.
    unwanted: bool,
    /// Since when a reader has kept the display from being removed.
    blocked_since: Option<Instant>,
    idle: Idle,
    users: Arc<AtomicUsize>,
    /// What the last changes did, step by step, for the log. Taken by the owner.
    steps: Vec<String>,
}

impl<B: DisplayBackend + Default> Default for Screen<B> {
    fn default() -> Self {
        Self::new(B::default(), DISPLAY_TIMEOUT)
    }
}

impl<B: DisplayBackend> Screen<B> {
    pub fn new(backend: B, timeout: Duration) -> Self {
        Self {
            backend,
            timeout,
            held: None,
            leaving: None,
            unwanted: false,
            blocked_since: None,
            idle: Idle::default(),
            users: Arc::default(),
            steps: Vec::new(),
        }
    }

    /// The steps taken since the last call, for the log.
    pub fn take_steps(&mut self) -> Vec<String> {
        std::mem::take(&mut self.steps)
    }

    fn step(&mut self, text: impl Into<String>) {
        self.steps.push(text.into());
    }

    /// The ID of the extended display, while there is one.
    pub fn id(&self) -> Option<&str> {
        self.held.as_ref().map(|h| h.id.as_str())
    }

    pub fn is_in_use(&self) -> bool {
        self.users.load(Ordering::Acquire) > 0
    }

    /// Keep the display `id` from being removed. `None` if it is not the
    /// extended one, which is never removed by anyone here.
    pub fn lease(&self, id: &str) -> Option<InUse> {
        (self.id() == Some(id)).then(|| {
            self.users.fetch_add(1, Ordering::AcqRel);
            InUse(Arc::clone(&self.users))
        })
    }

    /// Make sure that the extended display exists with this size and speed, at
    /// `origin` if the user once put it somewhere. Returns what could not be
    /// arranged.
    pub fn make(&mut self, spec: Spec, origin: Option<(i32, i32)>) -> Result<Vec<String>, DisplayError> {
        self.idle = Idle::default();
        self.unwanted = false;
        self.wait_until_gone()?;
        self.adopt_orphan()?;
        if let Some(held) = &self.held {
            let (same, id) = (held.spec == spec, held.id.clone());
            // After sleep macOS may have dropped it.
            if same && self.is_listed(&id)? {
                return Ok(Vec::new());
            }
            if self.is_in_use() {
                return Err(DisplayError::Operation("the second screen is still in use".into()));
            }
            self.release()?;
            self.wait_until_gone()?;
        }

        let before = self.places(None);
        let (w, h, fps) = spec;
        self.step(format!("asking macOS for a {w} x {h} display at {fps} Hz"));
        let id = self.backend.create_virtual(w, h, fps, false)?.id;
        self.step(format!("macOS created display {id}"));
        self.held = Some(Held {
            id: id.clone(),
            spec,
            before,
            after: Vec::new(),
        });
        // The new display takes a moment to come up.
        let started = Instant::now();
        let deadline = started + self.timeout;
        while !self.is_listed(&id).unwrap_or(false) {
            if Instant::now() >= deadline {
                self.step(format!("display {id} not listed after {:?}, releasing it", self.timeout));
                self.release()?;
                self.settle();
                return Err(DisplayError::VirtualDisplayFailed(
                    "macOS did not activate the extended display".into(),
                ));
            }
            self.pause();
        }
        self.step(format!("display {id} listed after {:?}", started.elapsed()));

        let mut warnings = Vec::new();
        if let Ok(number) = id.parse() {
            // macOS may remember an old "mirror" arrangement for it.
            match self.backend.set_mode(number, DisplayMode::Extended) {
                Ok(()) => self.step(format!("display {id} arranged as extended")),
                Err(e) => warnings.push(format!("arranging the extended display: {e}")),
            }
            if let Some(origin) = origin {
                match self.backend.move_to(number, origin) {
                    Ok(()) => self.step(format!("display {id} moved to {origin:?}")),
                    Err(e) => warnings.push(format!("putting the extended display back: {e}")),
                }
            }
        }
        let after = self.places(Some(&id));
        if let Some(held) = &mut self.held {
            held.after = after;
        }
        Ok(warnings)
    }

    /// Remove the extended display, unless something reads it. Does not wait.
    pub fn remove(&mut self) -> Result<Removal, DisplayError> {
        if self.held.is_some() {
            self.unwanted = true;
            if self.is_in_use() {
                return Ok(self.in_use_removal());
            }
            self.blocked_since = None;
            self.release()?;
        }
        Ok(self.check())
    }

    /// A removal that a reader is still blocking: ordinary while that reader
    /// is still shutting down, but never something to act on by force. Once
    /// it has gone on far longer than a capture should ever take to confirm
    /// that it stopped, it is reported as [`Removal::Blocked`] instead of
    /// [`Removal::InUse`] so the one case that matters is told apart — the
    /// display is kept alive either way.
    fn in_use_removal(&mut self) -> Removal {
        let since = *self.blocked_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= self.timeout * BLOCKED_AFTER {
            Removal::Blocked
        } else {
            Removal::InUse
        }
    }

    /// Like [`Self::remove`], and give macOS time to take the display away.
    pub fn remove_and_wait(&mut self) -> Result<Removal, DisplayError> {
        Ok(match self.remove()? {
            Removal::Waiting => self.settle(),
            other => other,
        })
    }

    /// Call now and then. `watched`: a phone is connected.
    pub fn tend(&mut self, watched: bool, now: Instant) -> Result<Removal, DisplayError> {
        if self.leaving.is_some() {
            return Ok(self.check());
        }
        if self.held.is_none() {
            return Ok(Removal::Gone);
        }
        // So that a loose cable does not move every window, a display without
        // a phone is kept for a while.
        if self.unwanted || self.idle.should_remove(now, watched) {
            return self.remove();
        }
        Ok(Removal::Kept)
    }

    /// Where a released display stands.
    fn check(&mut self) -> Removal {
        let Some(leaving) = &self.leaving else { return Removal::Gone };
        if matches!(self.is_listed(&leaving.id), Ok(false)) {
            for (id, origin) in self.leaving.take().map(|l| l.restore).unwrap_or_default() {
                // Best effort: macOS has the last word on the arrangement.
                let _ = self.backend.move_to(id, origin);
            }
            Removal::Gone
        } else if leaving.since.elapsed() >= self.timeout {
            Removal::Stuck
        } else {
            Removal::Waiting
        }
    }

    fn settle(&mut self) -> Removal {
        loop {
            match self.check() {
                Removal::Waiting => self.pause(),
                other => return other,
            }
        }
    }

    /// A fresh process starts not holding anything, which is not the same as
    /// there being nothing to hold: a previous run may have made the
    /// extended display and then ended (a crash, say) before it let go. If
    /// macOS still lists one and this `Screen` does not know about it,
    /// adopt it instead of creating a second one alongside it.
    fn adopt_orphan(&mut self) -> Result<(), DisplayError> {
        if self.held.is_some() {
            return Ok(());
        }
        let Some(found) = self.backend.enumerate()?.into_iter().find(|d| d.is_virtual) else {
            return Ok(());
        };
        let spec = (found.width, found.height, found.refresh_hz);
        let before = self.places(Some(&found.id));
        self.held = Some(Held { id: found.id, spec, before, after: Vec::new() });
        Ok(())
    }

    fn wait_until_gone(&mut self) -> Result<(), DisplayError> {
        match self.settle() {
            Removal::Gone => Ok(()),
            _ => Err(DisplayError::Operation(
                "macOS has not removed the old second screen yet".into(),
            )),
        }
    }

    /// Give the display back to macOS. On failure it is still held.
    fn release(&mut self) -> Result<(), DisplayError> {
        let Some(held) = &self.held else { return Ok(()) };
        let now = self.places(Some(&held.id));
        match self.backend.remove_virtual(&held.id) {
            // Not found: it has been released before.
            Ok(()) | Err(DisplayError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
        if let Some(held) = self.held.take() {
            // Only undo what making the display did; what the user has
            // arranged since then stays.
            let at = |places: &Places, id| places.iter().find(|p| p.0 == id).map(|p| p.1);
            let restore = held
                .before
                .iter()
                .filter(|(id, origin)| {
                    let made = at(&held.after, *id);
                    made.is_some() && made != Some(*origin) && at(&now, *id) == made
                })
                .copied()
                .collect();
            self.leaving = Some(Leaving {
                id: held.id,
                since: Instant::now(),
                restore,
            });
        }
        self.unwanted = false;
        Ok(())
    }

    fn is_listed(&self, id: &str) -> Result<bool, DisplayError> {
        Ok(self.backend.enumerate()?.iter().any(|d| d.id == id))
    }

    /// The displays that can be moved: all but the main one and `ours`.
    fn places(&self, ours: Option<&str>) -> Places {
        self.backend
            .enumerate()
            .unwrap_or_default()
            .iter()
            .filter(|d| !d.is_main && Some(d.id.as_str()) != ours)
            .filter_map(|d| d.numeric_id())
            .filter_map(|id| Some((id, self.backend.origin(id)?)))
            .collect()
    }

    fn pause(&self) {
        std::thread::sleep((self.timeout / 10).min(Duration::from_millis(50)));
    }
}
