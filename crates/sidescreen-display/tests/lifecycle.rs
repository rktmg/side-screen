//! The life of the extended display, against a Mac that is made up. These
//! tests prove the order of things, not what macOS does.

use sidescreen_display::{
    Asked, DisplayBackend, DisplayDescriptor, DisplayError, DisplayMode, Removal, Screen, Source, Want, KEEP_WITHOUT_PHONE,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct World {
    /// ID and origin of every display listed; 1 is the main one.
    displays: Vec<(u32, (i32, i32))>,
    /// Extended displays that are held, not yet released.
    held: Vec<u32>,
    next: u32,
    created: usize,
    removed: usize,
    /// The most extended displays that were ever listed at once.
    most_at_once: usize,
    /// Failures to act out.
    create_fails: bool,
    never_comes_up: bool,
    remove_fails: bool,
    /// Stays listed after being released.
    lingers: bool,
    listing_fails: bool,
    /// Making a display pushes the monitor (2) this far.
    pushes: i32,
    /// A display that was released but that macOS keeps listing for a few
    /// more `enumerate` calls before it is really gone: (its id, how many).
    lingering: Option<(u32, usize)>,
    /// Set before the next `remove_virtual`: how many `enumerate` calls that
    /// removal should linger for, instead of disappearing at once.
    linger_once: Option<usize>,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn new() -> Self {
        let fake = Self::default();
        {
            let mut w = fake.world();
            w.displays = vec![(1, (0, 0)), (2, (1440, 0))];
            w.next = 100;
        }
        fake
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }

    fn extras(&self) -> usize {
        self.world().displays.iter().filter(|d| d.0 >= 100).count()
    }

    fn origin_of(&self, id: u32) -> Option<(i32, i32)> {
        self.world().displays.iter().find(|d| d.0 == id).map(|d| d.1)
    }
}

impl DisplayBackend for Fake {
    fn enumerate(&self) -> Result<Vec<DisplayDescriptor>, DisplayError> {
        let mut w = self.world();
        if w.listing_fails {
            return Err(DisplayError::Operation("listing".into()));
        }
        if let Some((id, ticks)) = w.lingering {
            if ticks == 0 {
                w.displays.retain(|d| d.0 != id);
                w.lingering = None;
            } else {
                w.lingering = Some((id, ticks - 1));
            }
        }
        Ok(w.displays
            .iter()
            .map(|&(id, _)| DisplayDescriptor {
                id: id.to_string(),
                name: format!("Display {id}"),
                width: 1920,
                height: 1080,
                scale_milli: 1000,
                is_virtual: w.held.contains(&id),
                refresh_hz: 60,
                is_main: id == 1,
            })
            .collect())
    }

    fn create_virtual(&self, _: u32, _: u32, _: u16, _: bool) -> Result<DisplayDescriptor, DisplayError> {
        let id = {
            let mut w = self.world();
            if w.create_fails {
                return Err(DisplayError::VirtualDisplayFailed("refused".into()));
            }
            w.next += 1;
            w.created += 1;
            let id = w.next;
            w.held.push(id);
            if !w.never_comes_up {
                w.displays.push((id, (3360, 0)));
                let pushes = w.pushes;
                w.displays[1].1 .0 += pushes;
                let now = w.displays.iter().filter(|d| d.0 >= 100).count();
                w.most_at_once = w.most_at_once.max(now);
            }
            id
        };
        Ok(DisplayDescriptor {
            id: id.to_string(),
            name: "extra".into(),
            width: 1920,
            height: 1080,
            scale_milli: 1000,
            is_virtual: true,
            refresh_hz: 60,
            is_main: false,
        })
    }

    fn remove_virtual(&self, id: &str) -> Result<(), DisplayError> {
        let mut w = self.world();
        if w.remove_fails {
            return Err(DisplayError::Operation("cannot remove".into()));
        }
        let id: u32 = id.parse().unwrap();
        let Some(at) = w.held.iter().position(|&h| h == id) else {
            return Err(DisplayError::NotFound(id.to_string()));
        };
        w.held.remove(at);
        w.removed += 1;
        if w.lingers {
            // Stays listed forever.
        } else if let Some(ticks) = w.linger_once.take() {
            w.lingering = Some((id, ticks));
        } else {
            w.displays.retain(|d| d.0 != id);
        }
        Ok(())
    }

    fn set_mode(&self, _: u32, _: DisplayMode) -> Result<(), DisplayError> {
        Ok(())
    }

    fn origin(&self, id: u32) -> Option<(i32, i32)> {
        self.origin_of(id)
    }

    fn move_to(&self, id: u32, origin: (i32, i32)) -> Result<(), DisplayError> {
        if let Some(d) = self.world().displays.iter_mut().find(|d| d.0 == id) {
            d.1 = origin;
        }
        Ok(())
    }
}

const HD: (u32, u32, u16) = (1920, 1080, 60);

fn screen(fake: &Fake) -> Screen<Fake> {
    Screen::new(fake.clone(), Duration::from_millis(40))
}

/// What starting the video does with the extended display.
fn follow(screen: &mut Screen<Fake>, want: &Want) {
    if want.effective() == Source::Extra {
        screen.make(HD, None).unwrap();
    } else {
        screen.remove_and_wait().unwrap();
    }
}

fn phone(source: Source, asked: Asked) -> Want {
    let mut want = Want::new(source);
    want.ask(asked);
    want
}

#[test]
fn extend_to_mirror_removes_the_display_once() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    let mut want = phone(Source::Main, Asked::Extend);
    follow(&mut screen, &want);
    assert_eq!(fake.extras(), 1);

    want.ask(Asked::Mirror);
    assert_eq!(screen.remove_and_wait().unwrap(), Removal::Gone);
    assert_eq!((fake.extras(), screen.id()), (0, None));
    assert_eq!(screen.remove_and_wait().unwrap(), Removal::Gone);
    assert_eq!(fake.world().removed, 1);
}

#[test]
fn mirror_of_a_mac_that_chose_the_extended_display_removes_it_too() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    let mut want = Want::new(Source::Extra);
    follow(&mut screen, &want);
    want.ask(Asked::Mirror);
    assert_eq!(want.effective(), Source::Main);
    follow(&mut screen, &want);
    assert_eq!(fake.extras(), 0);
}

#[test]
fn the_mac_has_the_last_word_until_the_phone_asks_anew() {
    let mut want = phone(Source::Main, Asked::Extend);
    assert_eq!(want.effective(), Source::Extra);
    want.choose(Source::Physical(2));
    assert!(want.is_overruled());
    assert_eq!(want.effective(), Source::Physical(2));
    want.ask(Asked::Extend);
    assert_eq!(want.effective(), Source::Physical(2), "the same wish again");
    want.ask(Asked::Mirror);
    want.ask(Asked::Extend);
    assert_eq!(want.effective(), Source::Extra);
}

#[test]
fn the_arrangement_is_put_back() {
    let fake = Fake::new();
    fake.world().pushes = 500;
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    assert_eq!(fake.origin_of(2), Some((1940, 0)));
    screen.remove_and_wait().unwrap();
    assert_eq!(fake.origin_of(2), Some((1440, 0)));
}

#[test]
fn what_the_user_arranged_meanwhile_stays() {
    let fake = Fake::new();
    fake.world().pushes = 500;
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    fake.move_to(2, (-1920, 0)).unwrap();
    screen.remove_and_wait().unwrap();
    assert_eq!(fake.origin_of(2), Some((-1920, 0)));
}

#[test]
fn a_display_in_use_goes_only_after_its_reader() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    let capture = screen.lease(screen.id().unwrap()).unwrap();
    assert!(screen.lease("2").is_none(), "only the extended one");

    assert_eq!(screen.remove_and_wait().unwrap(), Removal::InUse);
    assert_eq!(screen.tend(true, Instant::now()).unwrap(), Removal::InUse);
    assert!(screen.make((2560, 1440, 60), None).is_err(), "nor is it made anew");
    assert_eq!((fake.extras(), fake.world().removed), (1, 0));

    // The failed `make` asked for the display again: say once more.
    assert_eq!(screen.remove().unwrap(), Removal::InUse);
    drop(capture);
    assert_eq!(screen.tend(true, Instant::now()).unwrap(), Removal::Gone);
    assert_eq!(fake.extras(), 0);
}

#[test]
fn a_removal_that_fails_is_tried_again() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    fake.world().remove_fails = true;
    assert!(screen.remove_and_wait().is_err());
    assert!(screen.id().is_some(), "still ours");
    assert!(screen.tend(true, Instant::now()).is_err());
    fake.world().remove_fails = false;
    assert_eq!(screen.tend(true, Instant::now()).unwrap(), Removal::Gone);
    assert_eq!(fake.extras(), 0);
}

#[test]
fn a_display_that_does_not_go_is_reported_and_not_doubled() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    fake.world().lingers = true;
    assert_eq!(screen.remove_and_wait().unwrap(), Removal::Stuck);
    assert!(screen.make(HD, None).is_err());
    assert_eq!(screen.tend(true, Instant::now()).unwrap(), Removal::Stuck);
    assert_eq!(fake.world().created, 1);

    // Much later macOS lets go of it.
    fake.world().displays.retain(|d| d.0 < 100);
    assert_eq!(screen.tend(true, Instant::now()).unwrap(), Removal::Gone);
    screen.make(HD, None).unwrap();
    assert_eq!(fake.extras(), 1);
}

#[test]
fn a_listing_that_fails_does_not_count_as_gone() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    fake.world().listing_fails = true;
    assert_eq!(screen.remove_and_wait().unwrap(), Removal::Stuck);
    fake.world().listing_fails = false;
    assert_eq!(screen.tend(false, Instant::now()).unwrap(), Removal::Gone);
}

#[test]
fn a_display_that_never_comes_up_is_given_back() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    fake.world().never_comes_up = true;
    assert!(screen.make(HD, None).is_err());
    assert_eq!((screen.id(), fake.world().held.len()), (None, 0));
    fake.world().create_fails = true;
    assert!(screen.make(HD, None).is_err());
    assert_eq!(screen.id(), None);
}

#[test]
fn rapid_switching_never_makes_two() {
    let fake = Fake::new();
    let screen = Arc::new(Mutex::new(screen(&fake)));
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let screen = Arc::clone(&screen);
            std::thread::spawn(move || {
                for n in 0..50 {
                    let asked = if (n + t) % 2 == 0 { Asked::Extend } else { Asked::Mirror };
                    follow(&mut screen.lock().unwrap(), &phone(Source::Main, asked));
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    screen.lock().unwrap().remove_and_wait().unwrap();
    let w = fake.world();
    assert_eq!(w.most_at_once, 1);
    assert_eq!(w.created, w.removed);
    assert!(w.held.is_empty());
}

#[test]
fn the_same_wish_again_changes_nothing() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    screen.make(HD, None).unwrap();
    assert_eq!(fake.world().created, 1);
    screen.make((1280, 720, 30), None).unwrap();
    assert_eq!(fake.extras(), 1);
    let w = fake.world();
    assert_eq!((w.created, w.removed), (2, 1));
}

#[test]
fn a_disconnected_phone_that_returns_finds_its_display() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    let start = Instant::now();
    screen.make(HD, None).unwrap();
    let id = screen.id().map(str::to_owned);

    assert_eq!(screen.tend(false, start).unwrap(), Removal::Kept);
    assert_eq!(screen.tend(false, start + KEEP_WITHOUT_PHONE / 2).unwrap(), Removal::Kept);
    screen.make(HD, None).unwrap();
    assert_eq!(screen.id().map(str::to_owned), id);
    assert_eq!(fake.world().created, 1);

    let later = start + KEEP_WITHOUT_PHONE * 2;
    assert_eq!(screen.tend(false, later).unwrap(), Removal::Kept, "counted anew");
    assert_eq!(screen.tend(false, later + KEEP_WITHOUT_PHONE).unwrap(), Removal::Gone);
    assert_eq!(fake.extras(), 0);
}

#[test]
fn a_display_lost_in_sleep_is_made_once_more_after_waking() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    fake.world().displays.retain(|d| d.0 < 100);
    screen.make(HD, None).unwrap();
    assert_eq!((fake.extras(), fake.world().held.len()), (1, 1));
}

#[test]
fn switching_to_mirror_after_sleep_lets_a_lost_display_go() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    fake.world().displays.retain(|d| d.0 < 100);
    assert_eq!(screen.remove_and_wait().unwrap(), Removal::Gone);
    assert!(fake.world().held.is_empty());
}

/// A reader that stops shortly after being asked to: `remove_and_wait` still
/// confirms the display is gone, it only takes a couple of looks.
#[test]
fn a_display_that_takes_a_moment_to_go_is_still_confirmed_gone() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    fake.world().linger_once = Some(3);
    assert_eq!(screen.remove_and_wait().unwrap(), Removal::Gone);
    assert_eq!(fake.extras(), 0);
}

/// A reader that never confirms it let go, such as a capture whose stop was
/// never acknowledged: the display is kept alive and the problem is told
/// apart from an ordinary, still-in-progress handover.
#[test]
fn a_reader_that_never_lets_go_is_reported_instead_of_losing_the_display() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    let capture = screen.lease(screen.id().unwrap()).unwrap();

    assert_eq!(screen.remove().unwrap(), Removal::InUse, "ordinary, at first");
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(screen.remove().unwrap(), Removal::InUse, "still well within bounds");
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(screen.remove().unwrap(), Removal::Blocked, "far too long to be ordinary");
    assert_eq!(fake.extras(), 1, "never removed while the reader has not let go");
    assert_eq!(fake.world().removed, 0);

    // Once it does let go, the display goes exactly as it would otherwise.
    drop(capture);
    assert_eq!(screen.remove_and_wait().unwrap(), Removal::Gone);
    assert_eq!(fake.extras(), 0);
}

/// A reader releasing and a fresh `make` racing the same moment never leaves
/// two displays, or removes the wrong one.
#[test]
fn a_reader_letting_go_just_as_a_new_size_is_asked_for_is_not_a_problem() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, None).unwrap();
    let capture = screen.lease(screen.id().unwrap()).unwrap();
    assert!(screen.make((2560, 1440, 60), None).is_err(), "still in use");
    drop(capture);
    screen.make((2560, 1440, 60), None).unwrap();
    assert_eq!((fake.extras(), fake.world().created), (1, 2));
}

/// A fresh `Screen` starts not holding anything, but macOS may already list
/// an extended display left over from a previous run that ended abruptly.
/// It is adopted, not duplicated.
#[test]
fn an_orphaned_display_from_a_previous_run_is_adopted_not_duplicated() {
    let fake = Fake::new();
    {
        // As if an earlier process had made this and never let go of it.
        let mut w = fake.world();
        w.held.push(200);
        w.displays.push((200, (3360, 0)));
    }
    let mut screen = screen(&fake);
    assert_eq!(screen.id(), None, "a fresh Screen knows nothing about it yet");
    screen.make(HD, None).unwrap();
    assert_eq!(screen.id(), Some("200"));
    assert_eq!(fake.world().created, 0, "adopted, not created");
    assert_eq!(fake.extras(), 1, "never a second one next to the orphan");
}

/// The orphan's own size does not match what is wanted now: it is replaced
/// exactly as an ordinary resize would be, not left in place or duplicated.
#[test]
fn an_orphaned_display_of_the_wrong_size_is_replaced_once() {
    let fake = Fake::new();
    {
        let mut w = fake.world();
        w.held.push(200);
        w.displays.push((200, (3360, 0)));
    }
    let mut screen = screen(&fake);
    screen.make((2560, 1440, 60), None).unwrap();
    assert_ne!(screen.id(), Some("200"), "the orphan, of the wrong size, is gone");
    assert_eq!(fake.world().created, 1);
    assert_eq!(fake.extras(), 1, "never two at once");
}

#[test]
fn making_the_display_logs_each_step_in_order() {
    let fake = Fake::new();
    let mut screen = screen(&fake);
    screen.make(HD, Some((0, 0))).unwrap();
    let steps = screen.take_steps();
    let asked = steps.iter().position(|s| s.starts_with("asking macOS")).expect("asked");
    let made = steps.iter().position(|s| s.starts_with("macOS created")).expect("created");
    let listed = steps.iter().position(|s| s.contains("listed after")).expect("listed");
    assert!(asked < made && made < listed, "steps out of order: {steps:?}");
    assert!(screen.take_steps().is_empty(), "steps are taken once");
}
