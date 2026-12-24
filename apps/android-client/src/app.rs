//! The render thread: event loop, input handling and connection control.

use crate::ffi::*;
use crate::gl::{system_font, Renderer};
use crate::video::{FrameSource, Picture, Player};
use crate::{Glue, Looper, Resources};
use sidescreen_base::handover::Wake;
use sidescreen_base::{info, warn, Error, Result};
use sidescreen_input::fit_viewport;
use sidescreen_protocol::{InputEvent, PointerAction, DEFAULT_PORT};
use sidescreen_session::client::{connect, Remote};
use sidescreen_ui::{Action, Button, Canvas, Font, Screen, Touch, Ui};
use std::ffi::CStr;
use std::ptr::null_mut;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HINT_TIME: Duration = Duration::from_secs(4);
/// Pause before drawing to a window again that has refused a picture.
const WINDOW_RETRY: Duration = Duration::from_secs(1);
/// Pictures to draw after a resize. Graphics drivers may already hold a buffer
/// of the old size, so the first picture can still come out wrong.
const DRAWS_AFTER_RESIZE: u32 = 3;

const KEY_BACK: i32 = 4;
const KEY_DEL: i32 = 67;
/// Volume, power, mute, media: always left to the phone.
const SYSTEM_KEYS: [i32; 11] = [3, 24, 25, 26, 79, 85, 126, 127, 164, 220, 221];

/// From session threads to the render thread.
enum Event {
    Paired(Remote),
    Video(Arc<FrameSource>),
    Ended(Result<()>),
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
    tx: Sender<Event>,
    remote: Option<Remote>,
    source: Option<Arc<FrameSource>>,
    /// Newest picture first. The older one is kept for one more frame because
    /// the GPU may still be reading it.
    pictures: [Option<Picture>; 2],
    hint_until: Option<Instant>,
    /// Whether the gesture in progress started on the video.
    touching_video: bool,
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
    glue.0.attach(Looper(looper));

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
        tx,
        remote: None,
        source: None,
        pictures: [None, None],
        hint_until: None,
        touching_video: false,
    };

    loop {
        let deadline = app.hint_until.into_iter().chain(app.retry_window_at).min();
        let timeout = match deadline {
            _ if app.extra_draws > 0 && app.renderer.is_some() => 16,
            Some(t) => t.saturating_duration_since(Instant::now()).as_millis() as i32 + 1,
            None => -1,
        };
        unsafe { ALooper_pollOnce(timeout, null_mut(), null_mut(), null_mut()) };

        let Some(Resources { queue, .. }) = glue.0.sync(|old, new| app.apply(old, new)) else {
            break;
        };
        if !queue.is_null() {
            app.read_input(queue);
        }
        while let Ok(event) = rx.try_recv() {
            app.on_event(event);
        }
        if app.hint_until.is_some_and(|t| Instant::now() >= t) {
            app.hint_until = None;
            app.ui.hide_hint();
        }
        if app.retry_window_at.is_some_and(|t| Instant::now() >= t) {
            app.open_window();
        }
        app.render();
    }
    if let Some(r) = &app.remote {
        r.disconnect();
    }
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

    fn resize(&mut self) {
        if let Some(r) = &self.renderer {
            let (w, h) = (r.width.max(1) as usize, r.height.max(1) as usize);
            self.canvas = Canvas::new(w, h);
            self.ui.resize(w, h);
            self.extra_draws = DRAWS_AFTER_RESIZE;
        }
    }

    // ── Rendering ─────────────────────────────────────────────────────────

    fn streaming(&self) -> bool {
        matches!(self.ui.screen, Screen::Streaming { .. })
    }

    /// Where the video goes on screen: (x, y, w, h).
    fn video_area(&self) -> Option<[f32; 4]> {
        let (s, r) = (self.source.as_ref()?, self.renderer.as_ref()?);
        let (x, y, w, h) = fit_viewport(s.width, s.height, r.width as u32, r.height as u32).ok()?;
        Some([x as f32, y as f32, w as f32, h as f32])
    }

    fn render(&mut self) {
        // Take pictures even while hidden, or the decoder would stall.
        let new_picture = self.source.as_ref().and_then(|s| s.latest());
        let mut redraw = new_picture.is_some();
        if let Some(p) = new_picture {
            let previous = self.pictures[0].replace(p);
            self.pictures[1] = previous;
        }

        if self.renderer.as_mut().is_some_and(Renderer::update_size) {
            if let Some(r) = &self.renderer {
                info!("Window is now {}x{}", r.width, r.height);
            }
            self.resize();
        }
        let streaming = self.streaming();
        let area = self.video_area();
        let Some(renderer) = &self.renderer else { return };

        let show_ui = !streaming || self.ui.has_overlay();
        if self.ui.take_dirty() {
            redraw = true;
            if show_ui {
                self.ui.draw(&mut self.canvas, &mut self.font);
                renderer.upload_ui(&self.canvas.pixels);
            }
        }
        if redraw || self.extra_draws > 0 {
            self.extra_draws = self.extra_draws.saturating_sub(1);
            let video = self.pictures[0].as_ref().zip(area).filter(|_| streaming);
            if !renderer.draw(video, show_ui) {
                self.renderer = None;
                self.retry_window_at = Some(Instant::now() + WINDOW_RETRY);
            }
        }
    }

    // ── Connection ────────────────────────────────────────────────────────

    fn start_session(&mut self, code: String) {
        // Safety: only used for waking, which is allowed from any thread.
        struct Shared(Looper);
        unsafe impl Send for Shared {}

        let looper = Shared(Looper(self.looper));
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new().name("sidescreen-session".into()).spawn(move || {
            let Shared(looper) = { looper };
            let send = |event| {
                let _ = tx.send(event);
                looper.wake();
            };
            let address = ([127, 0, 0, 1], DEFAULT_PORT).into();
            let result = connect(address, &code, &device_name(), env!("CARGO_PKG_VERSION")).and_then(|c| {
                send(Event::Paired(c.remote.clone()));
                let mut player = Player::new(looper.0, |source| send(Event::Video(source)));
                c.run(&mut player)
            });
            send(Event::Ended(result));
        });
        if let Err(e) = spawned {
            let _ = self.tx.send(Event::Ended(Err(Error::from(e))));
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Paired(remote) => {
                self.remote = Some(remote);
                self.ui.show_streaming();
                self.hint_until = Some(Instant::now() + HINT_TIME);
                self.keep_screen_on(true);
            }
            Event::Video(source) => self.source = Some(source),
            Event::Ended(result) => {
                self.remote = None;
                self.pictures = [None, None];
                self.source = None;
                self.hint_until = None;
                self.touching_video = false;
                self.keep_screen_on(false);
                match result {
                    Ok(()) => {
                        info!("Session ended");
                        self.ui.show_connect("Disconnected.", false);
                    }
                    Err(e) => {
                        warn!("Session: {e}");
                        self.ui.show_connect(&e.to_string(), true);
                    }
                }
            }
        }
    }

    fn keep_screen_on(&self, on: bool) {
        let flag = AWINDOW_FLAG_KEEP_SCREEN_ON;
        let (add, remove) = if on { (flag, 0) } else { (0, flag) };
        unsafe { ANativeActivity_setWindowFlags(self.activity, add, remove) };
    }

    fn run_action(&mut self, action: Option<Action>) {
        match action {
            Some(Action::Connect { code }) => self.start_session(code),
            Some(Action::Disconnect) => {
                info!("Disconnecting");
                if let Some(r) = &self.remote {
                    r.disconnect();
                }
            }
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
        if key == KEY_BACK {
            if self.ui.screen == Screen::Connect {
                return false; // the system closes the app
            }
            if !down {
                self.ui.back();
            }
            return true;
        }
        if SYSTEM_KEYS.contains(&key) {
            return false;
        }
        if self.streaming() {
            if let (Some(r), 0 | 1) = (&self.remote, action) {
                r.send_input(InputEvent::Key { key_code: key as u32, pressed: down });
            }
            return true;
        }
        let button = match key {
            7..=16 => Button::Digit((key - 7) as u8),
            144..=153 => Button::Digit((key - 144) as u8),
            KEY_DEL => Button::Backspace,
            66 | 160 => Button::Connect,
            _ => return false,
        };
        if down {
            let action = self.ui.press(button);
            self.run_action(action);
        }
        true
    }

    fn on_motion(&mut self, event: *const AInputEvent) -> bool {
        let raw = unsafe { AMotionEvent_getAction(event) };
        let (action, index) = (raw & 0xff, (raw >> 8 & 0xff) as usize);
        let point = |i| unsafe { (AMotionEvent_getX(event, i), AMotionEvent_getY(event, i)) };

        if self.ui.screen != (Screen::Streaming { menu: false }) {
            let phase = match action {
                0 => Touch::Down,
                1 => Touch::Up,
                2 => Touch::Move,
                3 => Touch::Cancel,
                _ => return true,
            };
            let (x, y) = point(0);
            let action = self.ui.touch(phase, x, y);
            self.run_action(action);
            return true;
        }

        let (Some([vx, vy, vw, vh]), Some(remote)) = (self.video_area(), &self.remote) else {
            return true;
        };
        let send = |i: usize, action: PointerAction| {
            let (x, y) = point(i);
            remote.send_input(InputEvent::Pointer {
                x: ((x - vx) / vw).clamp(0.0, 1.0),
                y: ((y - vy) / vh).clamp(0.0, 1.0),
                action,
                pointer_id: unsafe { AMotionEvent_getPointerId(event, i) } as u32,
            });
        };
        let count = unsafe { AMotionEvent_getPointerCount(event) };
        match action {
            0 => {
                // Ignore gestures that start on the black bars.
                let (x, y) = point(0);
                self.touching_video = x >= vx && x < vx + vw && y >= vy && y < vy + vh;
                if self.touching_video {
                    send(0, PointerAction::Down);
                }
            }
            1 if self.touching_video => {
                send(0, PointerAction::Up);
                self.touching_video = false;
            }
            2 if self.touching_video => (0..count).for_each(|i| send(i, PointerAction::Move)),
            3 if self.touching_video => {
                send(0, PointerAction::Cancel);
                self.touching_video = false;
            }
            5 if self.touching_video && index < count => send(index, PointerAction::Down),
            6 if self.touching_video && index < count => send(index, PointerAction::Up),
            7 => send(0, PointerAction::Move), // mouse or stylus hovering
            8 => {
                let axis = |a| unsafe { AMotionEvent_getAxisValue(event, a, 0) };
                remote.send_input(InputEvent::Scroll { delta_x: axis(10), delta_y: axis(9) });
            }
            _ => {}
        }
        true
    }
}

fn device_name() -> String {
    let mut buf = [0 as std::ffi::c_char; 92]; // PROP_VALUE_MAX
    let n = unsafe { __system_property_get(c"ro.product.model".as_ptr(), buf.as_mut_ptr()) };
    if n <= 0 {
        return "Android phone".into();
    }
    // Safety: the property service always NUL-terminates the value.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}
