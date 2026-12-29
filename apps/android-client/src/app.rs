//! The render thread: event loop, input handling and connection control.

use crate::ffi::*;
use crate::gl::{system_font, Renderer};
use crate::keystore::{private_directory, Keystore};
use crate::video::{FrameSource, Picture, Player};
use crate::sound::Controls;
use crate::system::Environment;
use crate::{Glue, Looper, Resources};
use sidescreen_base::handover::Wake;
use sidescreen_base::{info, warn, Error};
use sidescreen_core::phone::{PhoneSettings, ScreenMode};
use sidescreen_core::played::Played;
use sidescreen_diagnostics::FrameMeter;
use sidescreen_input::{Gesture, Gestures, Placement};
use sidescreen_protocol::{AudioState, DisplayMode, InputEvent, PointerAction, DEFAULT_PORT, StreamLimit, Wishes};
use sidescreen_security::trust::Comparison;
use sidescreen_security::{Identity, Kept, PublicKey, TrustStore};
use sidescreen_session::client::{self, connect, Cancel, Failure, HostInfo, Me, Problem, Remote};
use sidescreen_session::discovery::{self, Do, Kind, Macs, Phase, Usb};
use sidescreen_ui::{About, Action, Back, Canvas, Diagnostics, Direction, Font, Mac, Missing, Page, Rect, Screen, Shown, Sound, Status, Tone, Touch, TrustedMac, Ui};
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Pause before drawing to a window again that has refused a picture.
const WINDOW_RETRY: Duration = Duration::from_secs(1);
/// Pauses before looking for a Mac again: after there was none, and after a
/// connection that ended normally.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
const RENEW: Duration = Duration::from_millis(300);
/// Pictures to draw after a resize. Graphics drivers may already hold a buffer
/// of the old size, so the first picture can still come out wrong.
const DRAWS_AFTER_RESIZE: u32 = 3;

/// How often the values on the diagnostics page are read again.
const DIAGNOSE_EVERY: Duration = Duration::from_secs(1);
const NO_SIZE: &str = "This phone cannot play the picture at this size or any smaller one. Choose Reset all in Settings to try again.";
const NOT_SAVED: &str = "This phone could not save the settings. Is its storage full?";

/// How far a finger may tremble and still tap, in dp.
const TOUCH_SLOP: f32 = 8.0;
/// Two fingers that cross the whole picture turn the wheel this often.
const NOTCHES_PER_PICTURE: f32 = 25.0;
const BUTTON_SECONDARY: i32 = 2;

const KEY_BACK: i32 = 4;
const KEY_ESCAPE: i32 = 111;
/// Volume, power, mute, media: always left to the phone.
const SYSTEM_KEYS: [i32; 11] = [3, 24, 25, 26, 79, 85, 126, 127, 164, 220, 221];

/// From session threads to the render thread.
enum Event {
    /// A secure connection to a Mac exists.
    Found(Remote, PublicKey, HostInfo),
    News(client::Event),
    Video(Arc<FrameSource>),
    /// `Ok` if the Mac ended it.
    Ended(Result<(), Failure>),
}

/// The connection through the cable, or the attempt to get one.
struct Link {
    id: u64,
    cancel: Cancel,
    /// Once a Mac has answered.
    mac: Option<(Remote, PublicKey)>,
}

struct App {
    activity: *mut ANativeActivity,
    looper: *mut ALooper,
    ui: Ui,
    font: Font,
    window: *mut ANativeWindow,
    renderer: Option<Renderer>,
    /// Set after the window stopped accepting pictures. Some Android versions
    /// take it away before they say so.
    retry_window_at: Option<Instant>,
    /// Pictures still to be drawn although nothing changes.
    extra_draws: u32,
    canvas: Canvas,
    environment: Environment,
    settings: PhoneSettings,
    settings_file: Option<PathBuf>,
    me: Arc<Me>,
    trusted: Arc<TrustStore>,
    macs: Macs,
    /// How the last connection or attempt ended.
    last_end: Problem,
    usb: Usb,
    /// What the number on the screen stands for.
    comparison: Option<Comparison>,
    link: Option<Link>,
    /// When to look for a Mac again, if there is no link.
    look_at: Instant,
    links: u64,
    /// Events carry the number of the link they belong to.
    tx: Sender<(u64, Event)>,
    screen_kept_on: bool,
    source: Option<Arc<FrameSource>>,
    /// The pictures of this connection.
    meter: FrameMeter,
    /// Volume and state of the sound of the connection.
    sound: Arc<Controls>,
    /// What the Mac last said about its sound and its screen.
    mac_sound: Option<AudioState>,
    shown: Option<Shown>,
    /// The phone's screen, longer side first.
    screen_size: (u32, u32),
    /// Which picture sizes this phone can and cannot play.
    played: Played,
    played_file: Option<PathBuf>,
    /// The size last handed to the decoder of this connection.
    attempted: (u32, u32),
    /// A picture has come out of the present decoder.
    proven: bool,
    /// For the user, with the time.
    last_error: Option<String>,
    last_connection: Option<String>,
    /// While the diagnostics are on the screen: when to read them again.
    diagnose_at: Option<Instant>,
    /// Newest picture first. The older one is kept for one more frame because
    /// the GPU may still be reading it.
    pictures: [Option<Picture>; 2],
    /// When the UI wants to change by itself.
    ui_wakes_at: Option<Instant>,
    /// Where the finger is that started on the video, relative to it.
    gestures: Gestures,
    /// Whether the gesture in progress started beside the video.
    touching_ui: bool,
    /// The control under a screen reader user's exploring finger.
    hover: Option<usize>,
}

pub(crate) fn run(glue: &Glue, activity: *mut ANativeActivity) {
    let font = match system_font() {
        Ok(f) => f,
        Err(e) => {
            warn!("{e}");
            unsafe { ANativeActivity_finish(activity) };
            return;
        }
    };
    let looper = unsafe {
        let l = ALooper_prepare(1); // allow polling without callbacks
        // Decoder listeners may still wake the looper after this thread ended,
        // so one reference is kept for the life of the process.
        ALooper_acquire(l);
        l
    };
    // From here on every hand-over wakes this thread, including one that was
    // requested while the font was still loading.
    glue.handover.attach(Looper(looper));

    let directory = own_directory(activity);
    let (me, trusted) = open_identity(activity, directory.as_deref());
    let played_file = directory.as_ref().map(|d| d.join("sizes.json"));
    let device = format!("{} {}", property(c"ro.build.fingerprint").unwrap_or_default(), env!("CARGO_PKG_VERSION"));
    let played = played_file.as_deref().map_or_else(|| Played::new(&*device), |f| Played::load(f, &device));
    let settings_file = directory.map(|d| d.join("settings.json"));
    let settings = open_settings(settings_file.as_deref());
    let (tx, rx) = mpsc::channel();
    let mut app = App {
        activity,
        looper,
        ui: Ui::new(),
        font,
        window: null_mut(),
        renderer: None,
        retry_window_at: None,
        extra_draws: 0,
        canvas: Canvas::new(0, 0),
        environment: Environment::default(),
        settings,
        settings_file,
        me: Arc::new(me),
        macs: Macs::new(Arc::clone(&trusted)),
        trusted,
        last_end: Problem::NoCable,
        usb: glue.usb(),
        comparison: None,
        link: None,
        look_at: Instant::now(),
        links: 0,
        tx,
        screen_kept_on: false,
        source: None,
        meter: FrameMeter::default(),
        sound: Controls::new(settings.volume, settings.muted),
        mac_sound: None,
        shown: None,
        screen_size: (1920, 1080),
        played,
        played_file,
        attempted: (0, 0),
        proven: false,
        last_error: None,
        last_connection: None,
        diagnose_at: None,
        pictures: [None, None],
        ui_wakes_at: None,
        gestures: Gestures::default(),
        touching_ui: false,
        hover: None,
    };

    app.ui.set_font(&mut app.font);
    app.ui.set_about(about());
    app.ui.set_settings(settings);

    loop {
        let deadline = [app.ui_wakes_at, app.retry_window_at, app.next_look(), app.macs.deadline(), app.diagnose_at].into_iter().flatten().min();
        let timeout = match deadline {
            _ if app.extra_draws > 0 && app.renderer.is_some() => 16,
            Some(t) => t.saturating_duration_since(Instant::now()).as_millis() as i32 + 1,
            None => -1,
        };
        unsafe { ALooper_pollOnce(timeout, null_mut(), null_mut(), null_mut()) };

        let Some(Resources { queue, .. }) = glue.handover.sync(|old, new| app.apply(old, new)) else {
            break;
        };
        app.set_environment(glue.environment());
        app.set_usb(glue.usb());
        if !queue.is_null() {
            app.read_input(queue);
        }
        while let Ok((link, event)) = rx.try_recv() {
            // Without a Mac, what the phone knows about the cable may help.
            if matches!(event, Event::Ended(Err(_))) && app.is_visible() {
                glue.ask_usb();
            }
            app.on_event(link, event);
        }
        app.look_after_link();
        app.sound.set_paused(!app.is_visible());
        app.ui.set_live(app.live_display(), app.sound_state());
        glue.set_rotation(app.settings.rotation);
        app.diagnose(glue);
        if app.retry_window_at.is_some_and(|t| Instant::now() >= t) {
            app.open_window();
        }
        // A hidden screen need not change.
        app.ui_wakes_at = if app.renderer.is_some() { app.ui.tick(Instant::now()) } else { None };
        app.render();
        app.update_screen_reader(glue);
    }
    app.close_link();
}

/// This phone's key and the Macs it trusts, from the app's private directory.
/// If they cannot be read or kept now, everything works, but the Mac asks again
/// after the next start. The files are not touched then.
fn open_identity(activity: *mut ANativeActivity, directory: Option<&Path>) -> (Me, Arc<TrustStore>) {
    let (identity, trusted) = match directory {
        Some(d) => match Identity::load_or_create_in(&d.join("identity.json"), &Keystore(activity)) {
            (identity, Kept::Temporary) => (identity, TrustStore::in_memory()),
            (identity, _) => {
                let trusted = TrustStore::open(&d.join("trusted.json"), &identity);
                (identity, trusted)
            }
        },
        None => (Identity::generate(), TrustStore::in_memory()),
    };
    let trusted = Arc::new(trusted);
    info!("This phone is {}, trusted Macs: {}", identity.public(), trusted.list().len());
    (Me { identity, name: device_name(), app_version: env!("CARGO_PKG_VERSION").into(), trusted: Arc::clone(&trusted) }, trusted)
}

/// Never a reason not to start: what cannot be read is replaced by a default.
fn open_settings(file: Option<&Path>) -> PhoneSettings {
    let settings = file.map_or_else(|| Ok(PhoneSettings::default()), PhoneSettings::load).unwrap_or_else(|e| {
        warn!("the settings are damaged, using the defaults: {e}");
        PhoneSettings::default()
    });
    info!("{settings:?}");
    settings
}

/// The app's private directory, which is never backed up or copied.
fn own_directory(activity: *mut ANativeActivity) -> Option<PathBuf> {
    // Safety: the activity outlives this thread, and the path never changes.
    let files = unsafe {
        let p = (*activity).internal_data_path;
        (!p.is_null()).then(|| PathBuf::from(OsStr::from_bytes(CStr::from_ptr(p).to_bytes())))
    };
    let no_backup = unsafe { private_directory(activity) };
    if let (Some(old), Some(new)) = (&files, &no_backup) {
        // Test versions kept them where Android 12 could transfer them.
        for name in ["identity.json", "trusted.json"] {
            if old != new && std::fs::remove_file(old.join(name)).is_ok() {
                warn!("removed an unprotected {name}");
            }
        }
    }
    no_backup.or(files)
}

impl App {
    /// Switch to a new window and input queue, releasing the old ones.
    fn apply(&mut self, old: Resources, new: Resources) {
        if old.queue != new.queue {
            unsafe {
                if !old.queue.is_null() {
                    AInputQueue_detachLooper(old.queue);
                }
                if !new.queue.is_null() {
                    AInputQueue_attachLooper(new.queue, self.looper, 1, std::ptr::null(), null_mut());
                }
            }
        }
        if old.window != new.window {
            self.window = new.window;
            self.open_window();
        }
    }

    /// (Re)create the renderer for the current window, if there is one.
    fn open_window(&mut self) {
        self.renderer = None;
        self.retry_window_at = None;
        if self.window.is_null() {
            return;
        }
        // Safety: `window` stays valid until `apply` replaces it.
        match unsafe { Renderer::new(self.window) } {
            Ok(r) => {
                info!("Window {}x{}", r.width, r.height);
                self.renderer = Some(r);
                self.resize();
            }
            Err(e) => {
                warn!("graphics: {e}");
                self.retry_window_at = Some(Instant::now() + WINDOW_RETRY);
            }
        }
    }

    fn set_environment(&mut self, new: Environment) {
        if new != self.environment {
            let m = new.metrics;
            info!("Display density {} text {} insets {:?} screen reader {}", m.density, m.font_scale, m.insets, new.screen_reader);
            self.environment = new;
            self.ui.set_metrics(m);
        }
    }

    fn set_usb(&mut self, new: Usb) {
        if new != self.usb {
            info!("USB debugging {:?}, power {:?}", new.debugging, new.power);
            self.usb = new;
        }
    }

    fn update_screen_reader(&mut self, glue: &Glue) {
        let say = self.ui.take_announcement();
        if self.environment.screen_reader {
            glue.screen_reader.update(self.ui.nodes(), self.hover, say);
        } else {
            self.hover = None;
            glue.screen_reader.update(Vec::new(), None, None); // free if nothing changed
        }
    }

    fn resize(&mut self) {
        if let Some(r) = &self.renderer {
            let (w, h) = (r.width.max(1) as usize, r.height.max(1) as usize);
            self.canvas = Canvas::new(w, h);
            self.ui.resize(w, h);
            self.extra_draws = DRAWS_AFTER_RESIZE;
            // "Native" resolution is this screen's.
            let size = (w.max(h) as u32, w.min(h) as u32);
            if size != self.screen_size {
                let before = (self.wishes(), self.limit());
                self.screen_size = size;
                if before != (self.wishes(), self.limit()) {
                    self.limit_picture();
                    self.send_wishes();
                }
            }
        }
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    /// Where the video goes on screen.
    fn video_place(&self) -> Option<Placement> {
        let (s, r) = (self.source.as_ref()?, self.renderer.as_ref()?);
        sidescreen_ui::arrange(self.settings, (s.width, s.height), (r.width as u32, r.height as u32))
    }

    fn render(&mut self) {
        // Take pictures even while hidden, or the decoder would stall.
        let new_picture = self.source.as_ref().and_then(|s| s.latest());
        let mut redraw = new_picture.is_some();
        if let Some(p) = new_picture {
            // Only now is this size known to work.
            if let Some(source) = self.source.as_ref().filter(|_| !std::mem::replace(&mut self.proven, true)) {
                if self.played.confirm((source.width, source.height)) {
                    self.save_played();
                }
            }
            let previous = self.pictures[0].replace(p);
            self.pictures[1] = previous;
            if self.renderer.is_some() {
                self.meter.picture(); // seen, not only decoded
            }
            self.ui.show_picture();
        }

        if self.renderer.as_mut().is_some_and(Renderer::update_size) {
            if let Some(r) = &self.renderer {
                info!("Window is now {}x{}", r.width, r.height);
            }
            self.resize();
        }
        let place = self.video_place();
        let picture_size = self.source.as_ref().map(|s| (s.width, s.height));
        self.ui.set_video(place.zip(picture_size).map(|(p, size)| (Rect::new(p.x, p.y, p.w, p.h), size)));
        let Some(renderer) = &self.renderer else { return };

        let overlay = self.ui.overlay();
        if self.ui.take_dirty() {
            redraw = true;
            if overlay.is_some() {
                self.ui.draw(&mut self.canvas, &mut self.font);
                renderer.upload_ui(&self.canvas.pixels);
            }
        }
        if redraw || self.extra_draws > 0 {
            self.extra_draws = self.extra_draws.saturating_sub(1);
            let video = self.pictures[0].as_ref().zip(place);
            if !renderer.draw(video, overlay) {
                self.renderer = None;
                self.retry_window_at = Some(Instant::now() + WINDOW_RETRY);
            }
        }
    }

    /// Read the values on the diagnostics page, while it is seen.
    fn diagnose(&mut self, glue: &Glue) {
        if self.ui.screen != Screen::Page(Page::Diagnostics) || self.renderer.is_none() {
            self.diagnose_at = None;
            return;
        }
        let now = Instant::now();
        if self.diagnose_at.is_some_and(|t| now < t) {
            return;
        }
        self.diagnose_at = Some(now + DIAGNOSE_EVERY);
        glue.ask_usb();
        let is_live = self.source.is_some();
        self.ui.set_diagnostics(Diagnostics {
            debugging: self.usb.debugging,
            power: self.usb.power,
            rate: self.meter.rate(now).filter(|_| is_live),
            pictures: is_live.then(|| self.meter.pictures()),
            last_error: self.last_error.clone(),
            last_connection: self.last_connection.clone(),
        });
    }

    /// Use new settings at once, and keep them.
    fn set_settings(&mut self, new: PhoneSettings) {
        info!("{new:?}");
        if !new.touch {
            self.release_video_touch(); // while that may still be sent
        }
        let before = (self.wishes(), self.limit());
        // "Reset all" also means: try every size again.
        if new == PhoneSettings::default() && self.settings != new {
            self.played.forget();
            self.save_played();
        }
        self.settings = new;
        self.sound.set_volume(new.volume, new.muted);
        // Also in the middle of a stream.
        let after = (self.wishes(), self.limit());
        if before.1 != after.1 {
            self.limit_picture();
        }
        if before.0 != after.0 {
            self.send_wishes();
        }
        self.extra_draws = DRAWS_AFTER_RESIZE; // the picture may move
        let saved = self.settings_file.as_ref().map(|f| new.save(f));
        match saved {
            Some(Ok(())) => self.macs.take_back(NOT_SAVED),
            other => {
                warn!("the settings are not saved: {other:?}");
                self.macs.complain(NOT_SAVED);
            }
        }
    }

    /// The size that the user wants, longer side first.
    fn wanted(&self) -> (u32, u32) {
        let (w, h) = self.settings.size(self.screen_size);
        (w.max(h).clamp(640, 3840), w.min(h).clamp(360, 2160))
    }

    /// The largest picture to ask for: what the user wants, unless this phone
    /// could not play that.
    fn limit(&self) -> StreamLimit {
        let wanted = self.wanted();
        let (width, height) = self.played.choose(wanted).unwrap_or(wanted);
        StreamLimit { width, height }
    }

    /// The size of a desktop made for this phone, the way round that the user
    /// wants and no larger than [`limit`](Self::limit).
    fn desktop(&self) -> (u32, u32) {
        let (wanted, limit) = (self.settings.size(self.screen_size), self.limit());
        if (limit.width, limit.height) == self.wanted() {
            wanted
        } else if wanted.1 > wanted.0 {
            (limit.height, limit.width)
        } else {
            (limit.width, limit.height)
        }
    }

    fn save_played(&self) {
        if let Some(Err(e)) = self.played_file.as_ref().map(|f| self.played.save(f)) {
            warn!("the picture sizes are not saved: {e}");
        }
    }

    /// What the Mac shows, what of it is played, and why that may be less.
    fn live_display(&self) -> Option<Shown> {
        let mut shown = self.shown.clone()?;
        shown.video = self.source.as_ref().filter(|_| self.proven).map_or((0, 0), |s| (s.width, s.height));
        let wanted = self.wanted();
        if self.played.choose(wanted) != Some(wanted) {
            let less = format!("This phone could not play {} × {}.", wanted.0, wanted.1);
            shown.note = if shown.note.is_empty() { less } else { format!("{} {less}", shown.note) };
        }
        Some(shown)
    }

    /// What to ask of the Mac besides the size of the picture.
    fn wishes(&self) -> Wishes {
        let s = &self.settings;
        let (mode, desktop) = match s.mode {
            ScreenMode::Mac => (DisplayMode::Mac, (0, 0)),
            ScreenMode::Extend => (DisplayMode::Extend, Some(self.desktop()).filter(|&d| Wishes::is_desktop_size(d)).unwrap_or((0, 0))),
            ScreenMode::Mirror => (DisplayMode::Mirror, (0, 0)),
        };
        Wishes { audio: s.audio, mode, desktop, fps: s.fps }
    }

    /// Tell the Mac how large the picture may be, if it knows about that.
    fn limit_picture(&self) {
        if let Some(remote) = self.remote().filter(|_| self.macs.host_limits()) {
            remote.limit(self.limit());
        }
    }

    /// Every Mac that speaks this version of the protocol knows about wishes.
    fn send_wishes(&self) {
        if let Some(remote) = self.remote() {
            remote.wishes(self.wishes());
        }
    }

    /// What is known about the Mac's sound, for the settings page.
    fn sound_state(&self) -> Sound {
        if self.source.is_none() {
            return Sound::Unknown;
        }
        match (&self.mac_sound, self.sound.failure()) {
            (Some(mac), _) if !mac.capturing && !mac.reason.is_empty() => Sound::Failed(mac.reason.clone()),
            (_, Some(why)) => Sound::Failed(why),
            _ if self.sound.is_playing() => Sound::Playing,
            _ => Sound::Waiting,
        }
    }

    /// The only way for input to the Mac. Touches and pointers end here if the
    /// user has switched them off.
    fn send_to_mac(&self, event: InputEvent) {
        if !self.settings.touch && matches!(event, InputEvent::Pointer { .. } | InputEvent::Scroll { .. } | InputEvent::SecondaryClick { .. }) {
            return;
        }
        if let Some(remote) = self.remote() {
            remote.send_input(event);
        }
    }

    /// What the fingers did, told in places of the picture.
    fn send_gestures(&self, place: &Placement, gestures: &[Gesture]) {
        for &gesture in gestures {
            let pointer = |id, x, y, action| {
                let (x, y) = place.to_picture(x, y);
                InputEvent::Pointer { x, y, action, pointer_id: id }
            };
            self.send_to_mac(match gesture {
                Gesture::Down { id, x, y } => pointer(id, x, y, PointerAction::Down),
                Gesture::Move { id, x, y } => pointer(id, x, y, PointerAction::Move),
                Gesture::Up { id, x, y } => pointer(id, x, y, PointerAction::Up),
                Gesture::Cancel { id, x, y } => pointer(id, x, y, PointerAction::Cancel),
                Gesture::Hover { x, y } => pointer(0, x, y, PointerAction::Move),
                Gesture::RightClick { x, y } => {
                    let (x, y) = place.to_picture(x, y);
                    InputEvent::SecondaryClick { x, y }
                }
                // The picture follows the fingers.
                Gesture::Scroll { dx, dy } => InputEvent::Scroll {
                    delta_x: dx / place.h.max(1.0) * NOTCHES_PER_PICTURE,
                    delta_y: dy / place.h.max(1.0) * NOTCHES_PER_PICTURE,
                },
            });
        }
    }

    // ── Connection ────────────────────────────────────────────────────────

    fn is_visible(&self) -> bool {
        !self.window.is_null()
    }

    /// While the app is hidden, it neither looks for Macs nor stays listed. A
    /// connection that shows the screen goes on.
    fn wants_link(&self) -> bool {
        self.is_visible() || self.macs.phase() != Phase::List
    }

    fn next_look(&self) -> Option<Instant> {
        (self.link.is_none() && self.wants_link()).then_some(self.look_at)
    }

    /// Open or close the connection as needed, and let time pass.
    fn look_after_link(&mut self) {
        let now = Instant::now();
        if self.link.is_some() && !self.wants_link() {
            self.close_link();
        }
        if self.next_look().is_some_and(|t| now >= t) {
            self.open_link();
        }
        self.macs.tick(now);
        self.show_state();
    }

    /// Find out in the background which Mac is at the other end of the cable,
    /// and stay connected to it.
    fn open_link(&mut self) {
        // Safety: only used for waking, which is allowed from any thread.
        struct Shared(Looper);
        unsafe impl Send for Shared {}

        self.links += 1;
        let (id, cancel) = (self.links, Cancel::default());
        self.link = Some(Link { id, cancel: cancel.clone(), mac: None });
        let looper = Shared(Looper(self.looper));
        // Each connection plays through its own, so that an old one says nothing.
        self.sound = Controls::new(self.settings.volume, self.settings.muted);
        let sound = Arc::clone(&self.sound);
        let (tx, me) = (self.tx.clone(), Arc::clone(&self.me));
        // Read once, on this thread, while `self.activity` is known valid;
        // only the plain number crosses to the session thread.
        let sdk = unsafe { (*self.activity).sdk_version };
        let spawned = std::thread::Builder::new().name("sidescreen-session".into()).spawn(move || {
            let Shared(looper) = { looper };
            let send = |event| {
                let _ = tx.send((id, event));
                looper.wake();
            };
            let address = ([127, 0, 0, 1], DEFAULT_PORT).into();
            let result = connect(address, &me, &cancel).and_then(|c| {
                send(Event::Found(c.remote.clone(), c.key, c.host.clone()));
                let mut player = Player::new(looper.0, sound, sdk, |source| send(Event::Video(source)));
                let result = c.run(&mut player, &mut |news| send(Event::News(news)));
                match &result {
                    Ok(()) => info!("Session ended"),
                    Err(e) => warn!("Session: {e}"),
                }
                result
            });
            send(Event::Ended(result));
        });
        if let Err(e) = spawned {
            let _ = self.tx.send((id, Event::Ended(Err(Error::from(e).into()))));
        }
    }

    /// End the connection or the attempt to get one, whatever its state.
    fn close_link(&mut self) {
        // Whatever it still reports is no longer of interest.
        if let Some(link) = self.link.take() {
            link.cancel.cancel();
            if let Some((remote, _)) = link.mac {
                remote.disconnect();
            }
        }
        self.look_at = Instant::now() + RENEW;
        self.macs.stop(Instant::now());
        self.connection_gone();
    }

    fn connection_gone(&mut self) {
        self.comparison = None;
        self.pictures = [None, None];
        self.source = None;
        self.attempted = (0, 0);
        self.proven = false;
        self.meter = FrameMeter::default();
        self.mac_sound = None;
        self.shown = None;
        self.gestures = Gestures::default();
        self.touching_ui = false;
    }

    fn remote(&self) -> Option<&Remote> {
        self.link.as_ref()?.mac.as_ref().map(|m| &m.0)
    }

    fn on_event(&mut self, id: u64, event: Event) {
        let Some(link) = self.link.as_mut().filter(|l| l.id == id) else {
            if let Event::Found(remote, ..) = event {
                remote.disconnect(); // closed just before it was ready
            }
            return;
        };
        let next = match event {
            Event::Found(remote, key, host) => {
                link.mac = Some((remote, key));
                self.macs.found(key, host)
            }
            Event::News(client::Event::Host(host)) => self.macs.changed(host),
            Event::News(client::Event::Number(comparison)) => {
                self.ui.show_number(&self.macs.name(), comparison.number());
                self.comparison = Some(comparison);
                Do::Nothing
            }
            Event::News(client::Event::Trusted(admission)) => {
                let key = link.mac.as_ref().map(|m| m.1);
                match key.map(|k| self.trusted.trust(k, &self.macs.name(), admission)) {
                    Some(Ok(())) => {
                        info!("Trusts {} from now on", self.macs.name());
                        self.macs.trusted()
                    }
                    result => {
                        warn!("{result:?}");
                        self.macs.trust_failed("This phone could not save the Mac. Is its storage full?", true, Instant::now());
                        Do::Nothing
                    }
                }
            }
            Event::News(client::Event::TrustFailed { why, attempted }) => {
                self.macs.trust_failed(&why, attempted, Instant::now());
                Do::Nothing
            }
            Event::News(client::Event::Display(d)) => {
                info!("The Mac shows {d:?}");
                self.shown = Some(Shown { extended: d.extended, width: d.width, height: d.height, fps: d.fps, note: d.note, video: (0, 0) });
                Do::Nothing
            }
            Event::News(client::Event::Sound(state)) => {
                info!("The Mac's sound: {state:?}");
                self.mac_sound = Some(state);
                Do::Nothing
            }
            Event::News(client::Event::Streaming) => {
                self.macs.streaming();
                self.last_connection = local_day(now_since_1970()).zip(local_clock()).map(|(day, time)| format!("{day}, {time}"));
                Do::Nothing
            }
            Event::News(client::Event::Picture { width, height }) => {
                self.attempted = (width, height);
                Do::Nothing
            }
            Event::Video(source) => {
                self.proven = false;
                self.source = Some(source);
                Do::Nothing
            }
            Event::Ended(result) => {
                let key = link.mac.as_ref().map(|m| m.1);
                let attempted = self.attempted;
                self.link = None;
                self.look_at = Instant::now() + if result.is_ok() { RENEW } else { LOOK_AGAIN };
                if let Err(f) = &result {
                    if !matches!(f.problem, Problem::NoCable | Problem::NoAnswer | Problem::Cancelled) {
                        self.last_error = Some(local_clock().map_or_else(|| f.to_string(), |t| format!("{f} ({t})")));
                    }
                }
                self.last_end = result.as_ref().map_or_else(|f| f.problem, |()| Problem::NoAnswer);
                self.connection_gone();
                self.macs.gone(&result, Instant::now());
                // Never the same size again: ask for less, or stop.
                if matches!(&result, Err(f) if f.problem == Problem::Picture) && attempted != (0, 0) {
                    let learned = self.played.refuse(attempted);
                    self.save_played();
                    let (w, h) = attempted;
                    match key.filter(|_| learned).zip(self.played.choose(self.wanted())) {
                        Some((key, (width, height))) => {
                            let why = format!("This phone cannot play {w} × {h}. Trying {width} × {height}.");
                            self.macs.try_again(&key, why, Instant::now());
                        }
                        None => self.macs.give_up(NO_SIZE),
                    }
                }
                if self.macs.phase() == Phase::Reconnecting {
                    info!("Trying to reconnect");
                }
                Do::Nothing
            }
        };
        self.perform(next);
        self.show_state();
    }

    fn perform(&mut self, next: Do) {
        let Some(remote) = self.remote() else { return };
        match next {
            Do::Nothing => {}
            Do::RequestTrust => remote.request_trust(),
            Do::Start if self.played.choose(self.wanted()).is_none() => self.macs.give_up(NO_SIZE),
            Do::Start => {
                if self.macs.host_limits() {
                    remote.limit(self.limit());
                }
                remote.wishes(self.wishes());
                remote.start();
            }
        }
    }

    /// Bring the screen in line with what is going on.
    fn show_state(&mut self) {
        let macs = self.macs.entries().into_iter().map(|e| Mac {
            id: e.key.0,
            name: e.name,
            trusted: e.trusted,
            status: match e.status {
                discovery::Status::Available => Status::Available,
                discovery::Status::Connecting => Status::Connecting,
                discovery::Status::Connected => Status::Connected,
                discovery::Status::Disconnected => Status::Disconnected,
            },
        });
        self.ui.set_macs(macs.collect(), match discovery::Missing::after(self.last_end, self.usb) {
            discovery::Missing::Debugging => Missing::Debugging,
            discovery::Missing::Cable => Missing::Cable,
            discovery::Missing::Mac => Missing::Unknown,
            discovery::Missing::Answer => Missing::MacApp,
        });

        let trusted = self.trusted.list().into_iter().map(|p| TrustedMac {
            id: p.key.0,
            name: p.name,
            key: p.key.to_string(),
            since: local_day(p.trusted_since),
        });
        self.ui.set_trusted(trusted.collect());
        self.ui.set_host_limits(self.macs.host_limits());

        let phase = self.macs.phase();
        match phase {
            Phase::List => {
                if self.ui.is_connected() || !matches!(self.ui.screen, Screen::Devices | Screen::Page(_) | Screen::Forgetting(_)) {
                    self.ui.show_devices();
                }
            }
            Phase::Connecting if matches!(self.ui.screen, Screen::Comparing { .. }) => {}
            Phase::Connecting => self.ui.show_connecting(&self.macs.name()),
            Phase::Reconnecting => self.ui.show_reconnecting(),
            Phase::Connected if self.ui.is_connected() => {}
            Phase::Connected => self.ui.show_connected(&self.macs.name()),
        }
        self.ui.set_message(self.macs.notice().map(|n| {
            let tone = match n.kind {
                Kind::Info => Tone::Info,
                Kind::Problem => Tone::Error,
                Kind::Security => Tone::Warning,
            };
            (n.text.as_str(), tone)
        }));
        let keep_on = matches!(phase, Phase::Connected | Phase::Reconnecting);
        if keep_on != self.screen_kept_on {
            self.screen_kept_on = keep_on;
            self.keep_screen_on(keep_on);
        }
    }

    fn keep_screen_on(&self, on: bool) {
        let flag = AWINDOW_FLAG_KEEP_SCREEN_ON;
        let (add, remove) = if on { (flag, 0) } else { (0, flag) };
        unsafe { ANativeActivity_setWindowFlags(self.activity, add, remove) };
    }

    fn run_action(&mut self, action: Option<Action>) {
        match action {
            Some(Action::Connect(id)) => {
                let next = self.macs.tap(&PublicKey(id), Instant::now());
                self.perform(next);
            }
            Some(Action::Dismiss) => self.macs.dismiss(),
            Some(Action::Confirm(number)) => {
                // Only for the number that the user has just looked at.
                let seen = self.comparison.take().filter(|c| c.number() == number);
                if let (Some(seen), Some(remote)) = (seen, self.remote()) {
                    remote.confirm(&seen);
                }
            }
            Some(Action::Cancel) => {
                info!("Cancelled");
                self.close_link();
            }
            Some(Action::Forget(id)) => {
                let key = PublicKey(id);
                let is_used = self.link.as_ref().and_then(|l| l.mac.as_ref()).is_some_and(|m| m.1 == key);
                if is_used && self.macs.phase() != Phase::List {
                    info!("Disconnecting from a Mac that is forgotten");
                    self.close_link();
                }
                self.macs.forget(&key);
            }
            Some(Action::Disconnect) => {
                info!("Disconnecting");
                self.close_link();
                self.macs.say("Disconnected.");
            }
            Some(Action::Set(settings)) => self.set_settings(settings),
            None => {}
        }
    }

    // ── Input ─────────────────────────────────────────────────────────────

    fn read_input(&mut self, queue: *mut AInputQueue) {
        let mut event = null_mut();
        while unsafe { AInputQueue_getEvent(queue, &mut event) } >= 0 {
            if unsafe { AInputQueue_preDispatchEvent(queue, event) } != 0 {
                continue; // consumed by the input method
            }
            let handled = match unsafe { AInputEvent_getType(event) } {
                1 => self.on_key(event),
                2 => self.on_motion(event),
                _ => false,
            };
            unsafe { AInputQueue_finishEvent(queue, event, i32::from(handled)) };
        }
    }

    fn on_key(&mut self, event: *const AInputEvent) -> bool {
        let (action, key) = unsafe { (AKeyEvent_getAction(event), AKeyEvent_getKeyCode(event)) };
        let down = action == 0;
        let to_mac = self.ui.controls_mac();
        if key == KEY_BACK || (key == KEY_ESCAPE && !to_mac) {
            if self.ui.screen == Screen::Devices {
                return false; // the system closes the app
            }
            if !down {
                self.release_video_touch();
                if let Back::Handled(action) = self.ui.back() {
                    self.run_action(action);
                }
            }
            return true;
        }
        if SYSTEM_KEYS.contains(&key) {
            return false;
        }
        if to_mac {
            if matches!(action, 0 | 1) {
                self.send_to_mac(InputEvent::Key { key_code: key as u32, pressed: down });
            }
            return true;
        }
        if !down {
            return matches!(key, 19..=23 | 61 | 62 | 66 | 160);
        }
        let action = match key {
            23 | 62 | 66 | 160 => self.ui.enter(), // D-pad centre, space, both Enter keys
            19..=22 | 61 => {
                self.ui.move_focus(match key {
                    19 => Direction::Up,
                    20 => Direction::Down,
                    21 => Direction::Left,
                    22 => Direction::Right,
                    _ => Direction::Next, // Tab
                });
                None
            }
            _ => return false,
        };
        self.run_action(action);
        true
    }

    /// Let go of the Mac's mouse button if a dialog interrupts a touch.
    fn release_video_touch(&mut self) {
        let mut out = Vec::new();
        self.gestures.cancel(&mut out);
        if let Some(place) = self.video_place() {
            self.send_gestures(&place, &out);
        }
    }

    /// A touch on the app's own controls.
    fn touch_ui(&mut self, action: i32, (x, y): (f32, f32)) {
        self.hover = None;
        let phase = match action {
            0 => Touch::Down,
            1 => Touch::Up,
            2 => Touch::Move,
            3 => Touch::Cancel,
            // While a screen reader is on, one finger explores: it "hovers".
            7 | 9 => {
                if self.environment.screen_reader {
                    self.hover = self.ui.nodes().iter().rposition(|n| n.rect.contains(x, y));
                }
                return;
            }
            _ => return,
        };
        let action = self.ui.touch(phase, x, y);
        self.run_action(action);
    }

    fn on_motion(&mut self, event: *const AInputEvent) -> bool {
        let raw = unsafe { AMotionEvent_getAction(event) };
        let (action, index) = (raw & 0xff, (raw >> 8 & 0xff) as usize);
        let point = |i| unsafe { (AMotionEvent_getX(event, i), AMotionEvent_getY(event, i)) };

        if !self.ui.controls_mac() {
            self.touch_ui(action, point(0));
            return true;
        }
        let Some(place) = self.video_place() else {
            return true;
        };
        let on_video = {
            let (x, y) = point(0);
            place.contains(x, y)
        };
        // A gesture belongs to the side it started on.
        if action == 0 {
            self.touching_ui = !on_video;
        }
        let beside = self.touching_ui && matches!(action, 0..=3);
        if beside || (matches!(action, 7 | 9 | 10) && !on_video) {
            self.touching_ui &= !matches!(action, 1 | 3);
            self.touch_ui(action, point(0));
            return true;
        }

        if self.remote().is_none() {
            return true;
        }
        let count = unsafe { AMotionEvent_getPointerCount(event) };
        let fingers: Vec<(u32, f32, f32)> = (0..count)
            .map(|i| {
                let (x, y) = point(i);
                (unsafe { AMotionEvent_getPointerId(event, i) } as u32, x, y)
            })
            .collect();
        let mut out = Vec::new();
        match action {
            // The right button of a mouse.
            0 if unsafe { AMotionEvent_getButtonState(event) } & BUTTON_SECONDARY != 0 => {
                out.push(Gesture::RightClick { x: fingers[0].1, y: fingers[0].2 });
            }
            0 => {
                self.gestures = Gestures::new(TOUCH_SLOP * self.environment.metrics.density);
                self.gestures.down(fingers[0].0, fingers[0].1, fingers[0].2);
            }
            1 => self.gestures.up(fingers[0].1, fingers[0].2, &mut out),
            2 => self.gestures.moved(&fingers, &mut out),
            3 => self.gestures.cancel(&mut out),
            5 if self.gestures.is_active() => self.gestures.another(&fingers, &mut out),
            6 if index < count => self.gestures.one_lifted(fingers[index].0, &mut out),
            // A mouse or stylus hovering.
            7 => out.push(Gesture::Hover { x: fingers[0].1, y: fingers[0].2 }),
            8 => {
                let axis = |a| unsafe { AMotionEvent_getAxisValue(event, a, 0) };
                self.send_to_mac(InputEvent::Scroll { delta_x: axis(10), delta_y: axis(9) });
            }
            _ => {}
        }
        self.send_gestures(&place, &out);
        true
    }
}

/// About this app and this phone, for the user.
fn about() -> About {
    let unknown = || "Not available".to_string();
    About {
        version: env!("CARGO_PKG_VERSION").into(),
        // Set where GitHub builds the app.
        build: option_env!("GITHUB_SHA").and_then(|s| s.get(..7)).unwrap_or("Local build").into(),
        android: match (property(c"ro.build.version.release"), property(c"ro.build.version.sdk")) {
            (Some(version), Some(api)) => format!("{version} (API {api})"),
            (version, _) => version.unwrap_or_else(unknown),
        },
        phone: property(c"ro.product.model").unwrap_or_else(unknown),
    }
}

fn device_name() -> String {
    property(c"ro.product.model").unwrap_or_else(|| "Android phone".into())
}

fn property(name: &CStr) -> Option<String> {
    let mut buf = [0 as std::ffi::c_char; 92]; // PROP_VALUE_MAX
    let n = unsafe { __system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
    // Safety: the property service always NUL-terminates the value.
    (n > 0).then(|| unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned())
}

/// Seconds since 1970 in the phone's time zone. `None` if the clock was not set.
fn local_time(seconds: u64) -> Option<Tm> {
    let seconds = i64::try_from(seconds).ok().filter(|s| *s > 1_500_000_000)?;
    let mut tm = Tm::default();
    (!unsafe { localtime_r(&seconds, &mut tm) }.is_null()).then_some(tm)
}

fn now_since_1970() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The time of day, like 14:05.
fn local_clock() -> Option<String> {
    let tm = local_time(now_since_1970())?;
    Some(format!("{}:{:02}", tm.hour, tm.minute))
}

fn local_day(seconds: u64) -> Option<String> {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let tm = local_time(seconds)?;
    Some(format!("{} {} {}", tm.day, MONTHS.get(tm.month as usize)?, tm.year + 1900))
}
