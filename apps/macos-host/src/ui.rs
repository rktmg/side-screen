//! The Mac app's window and life cycle, built directly on AppKit. Main thread
//! only.
//!
//! While the window is open the app is an ordinary one, with a Dock icon. When
//! it is closed, only the menu bar icon remains and the app goes on working.

use crate::approval::{action, ApprovalWindow};
use crate::menubar::MenuBar;
use crate::objc::{class, msg, object_with_methods, string, Id, Rect, Sel};
use crate::{permissions, Host};
use sidescreen_base::warn;
use sidescreen_security::PublicKey;
use sidescreen_display::{menu, menu_index, DisplayBackend, NativeDisplayBackend, Source};
use sidescreen_usb::{DeviceState, Transport, UsbStatus};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const WIDTH: f64 = 460.0;
const HEIGHT: f64 = 500.0;
const MARGIN: f64 = 24.0;
const VALUE_X: f64 = 156.0;

struct Window {
    host: Host,
    window: Id,
    menu_bar: MenuBar,
    approval: ApprovalWindow,
    mac_name: Id,
    login: Id,
    trusted: Id,
    revoke: Id,
    /// What the items of `trusted` stand for.
    trusted_entries: Mutex<Vec<(PublicKey, String)>>,
    /// Shown instead of the phone's state for a while.
    problem: Mutex<Option<(String, Instant)>>,
    /// Held while streaming, so that macOS gives the app its full attention.
    urgent: Mutex<Option<Activity>>,
    phone: Id,
    phone_hint: Id,
    mode: Id,
    mode_note: Id,
    capture: Permission,
    control: Permission,
    footer: Id,
    /// Result of a display change running in the background.
    mode_busy: AtomicBool,
    /// What the items of `mode` stand for.
    mode_entries: Mutex<Vec<(String, Source)>>,
    mode_error: Mutex<Option<String>>,
    last_stats: Mutex<Option<(Instant, u64, u64)>>,
}
struct Permission {
    status: Id,
    button: Id,
}

// Safety: the object pointers are only used by callbacks on the main thread.
unsafe impl Send for Window {}
unsafe impl Sync for Window {}

static WINDOW: OnceLock<Window> = OnceLock::new();

// ── View helpers ──────────────────────────────────────────────────────────

/// x, y, width and height, with y measured from the bottom as AppKit does.
type Frame = (f64, f64, f64, f64);

/// A frame in the main window, measured from the top.
fn from_top(x: f64, top: f64, w: f64, h: f64) -> Frame {
    (x, HEIGHT - top - h, w, h)
}

unsafe fn place(parent: Id, view: Id, (x, y, w, h): Frame) {
    unsafe {
        msg![view, "setFrame:", Rect { x, y, w, h } => Rect; ()];
        msg![parent, "addSubview:", view => Id; ()];
    }
}

pub unsafe fn label(parent: Id, text: &str, size: f64, secondary: bool, frame: Frame) -> Id {
    unsafe {
        let v = msg![class(c"NSTextField"), "wrappingLabelWithString:", string(text) => Id; Id];
        msg![v, "setFont:", msg![class(c"NSFont"), "systemFontOfSize:", size => f64; Id] => Id; ()];
        msg![v, "setSelectable:", 0 => i8; ()];
        if secondary {
            msg![v, "setTextColor:", msg![class(c"NSColor"), "secondaryLabelColor"; Id] => Id; ()];
        }
        place(parent, v, frame);
        v
    }
}

pub unsafe fn set_text(view: Id, text: &str) {
    unsafe { msg![view, "setStringValue:", string(text) => Id; ()] }
}

unsafe fn row_title(parent: Id, text: &str, top: f64) {
    unsafe {
        let v = label(parent, text, 13.0, false, from_top(MARGIN, top, VALUE_X - MARGIN - 12.0, 18.0));
        msg![v, "setAlignment:", text_alignment_right() => isize; ()];
    }
}

/// NSTextAlignmentRight has different values on Intel and Apple silicon.
fn text_alignment_right() -> isize {
    if cfg!(target_arch = "aarch64") { 2 } else { 1 }
}

unsafe fn separator(parent: Id, top: f64) {
    unsafe {
        let v = msg![msg![class(c"NSBox"), "alloc"; Id], "init"; Id];
        msg![v, "setBoxType:", 2 => usize; ()];
        place(parent, v, from_top(MARGIN, top, WIDTH - 2.0 * MARGIN, 1.0));
    }
}

pub unsafe fn button(parent: Id, title: &str, target: Id, action: Sel, frame: Frame) -> Id {
    unsafe {
        let v = msg![class(c"NSButton"), "buttonWithTitle:target:action:",
            string(title) => Id, target => Id, action => Sel; Id];
        place(parent, v, frame);
        v
    }
}

unsafe fn popup(parent: Id, target: Id, action: Option<Sel>, frame: Frame) -> Id {
    unsafe {
        let v = msg![msg![class(c"NSPopUpButton"), "alloc"; Id], "initWithFrame:pullsDown:",
            Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 } => Rect, 0 => i8; Id];
        if let Some(action) = action {
            msg![v, "setTarget:", target => Id; ()];
            msg![v, "setAction:", action => Sel; ()];
        }
        place(parent, v, frame);
        v
    }
}

/// Fill a pop-up menu, if its items have changed.
unsafe fn set_items(popup: Id, titles: impl Iterator<Item = impl AsRef<str>>) {
    unsafe {
        msg![popup, "removeAllItems"; ()];
        for title in titles {
            msg![popup, "addItemWithTitle:", string(title.as_ref()) => Id; ()];
        }
    }
}

pub fn selector(name: &std::ffi::CStr) -> Sel {
    unsafe { crate::objc::sel_registerName(name.as_ptr()) }
}

// ── Callbacks ─────────────────────────────────────────────────────────────

extern "C" fn on_tick(_: Id, _: Sel, _: Id) {
    if let Some(w) = WINDOW.get() {
        unsafe {
            // Without a window hours can pass until the next event, and only
            // then would AppKit release what this creates.
            let pool = msg![class(c"NSAutoreleasePool"), "new"; Id];
            if w.host.instance.is_window_wanted() {
                w.open(); // the user has started the app again
            }
            w.refresh();
            msg![pool, "drain"; ()];
        }
    }
}

extern "C" fn on_mode(_: Id, _: Sel, _: Id) {
    let Some(w) = WINDOW.get() else { return };
    let index = unsafe { msg![w.mode, "indexOfSelectedItem"; isize] };
    let entry = w.mode_entries.lock().ok().and_then(|e| e.get(usize::try_from(index).ok()?).map(|e| e.1));
    let Some(source) = entry else { return };
    if w.mode_busy.swap(true, Ordering::AcqRel) {
        return;
    }
    // Creating a display takes a moment; keep the window responsive.
    std::thread::spawn(move || {
        let result = w.host.selection.switch(source);
        if let Err(e) = &result {
            warn!("switching display: {e}");
        }
        *w.mode_error.lock().unwrap_or_else(|e| e.into_inner()) = result.err().map(|e| e.to_string());
        w.host.restart.request();
        w.mode_busy.store(false, Ordering::Release);
    });
}

extern "C" fn on_allow_capture(_: Id, _: Sel, _: Id) {
    permissions::request_capture();
    open_settings("Privacy_ScreenCapture");
}

extern "C" fn on_allow_control(_: Id, _: Sel, _: Id) {
    permissions::request_control();
    open_settings("Privacy_Accessibility");
}

extern "C" fn on_open(_: Id, _: Sel, _: Id) {
    if let Some(w) = WINDOW.get() {
        unsafe { w.open() };
    }
}

/// A click on the Dock icon, or opening the app again.
extern "C" fn on_reopen(_: Id, _: Sel, _: Id, _: i8) -> i8 {
    on_open(null_mut(), null_mut(), null_mut());
    1
}

/// The window closes; the app stays in the menu bar.
extern "C" fn on_close(_: Id, _: Sel, _: Id) {
    unsafe { set_dock_icon(false) };
}

extern "C" fn closing_does_not_quit(_: Id, _: Sel, _: Id) -> i8 {
    0
}

/// Say goodbye to the phone, so that it does not try to reconnect.
extern "C" fn on_quit(_: Id, _: Sel, _: Id) {
    let Some(w) = WINDOW.get() else { return };
    w.host.active.end();
    let until = Instant::now() + Duration::from_millis(500);
    while w.host.active.name().is_some() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
}

extern "C" fn on_disconnect(_: Id, _: Sel, _: Id) {
    if let Some(w) = WINDOW.get() {
        w.host.active.end();
    }
}

extern "C" fn on_toggle_login(_: Id, _: Sel, _: Id) {
    let Some(w) = WINDOW.get() else { return };
    if let Some(l) = &w.host.login {
        if let Err(e) = l.set(!l.is_wanted()) {
            w.report(&format!("Start at login: {e}"));
        }
    }
    unsafe { w.refresh() };
}

extern "C" fn on_revoke(_: Id, _: Sel, _: Id) {
    let Some(w) = WINDOW.get() else { return };
    let index = unsafe { msg![w.trusted, "indexOfSelectedItem"; isize] };
    let entry = w.trusted_entries.lock().ok().and_then(|e| e.get(usize::try_from(index).ok()?).map(|e| e.0));
    if let Some(key) = entry {
        if let Err(e) = w.host.security.revoke(&key, &w.host.active) {
            w.report(&e.to_string());
        }
        unsafe { w.refresh() };
    }
}

extern "C" fn on_allow_phone(_: Id, _: Sel, _: Id) {
    answer(true);
}

extern "C" fn on_refuse_phone(_: Id, _: Sel, _: Id) {
    answer(false);
}

fn answer(allow: bool) {
    let Some(w) = WINDOW.get() else { return };
    if let Some(shown) = w.approval.answerable(allow) {
        w.host.security.approvals.answer(&shown, allow);
        unsafe { w.refresh() };
    }
}

/// With a Dock icon and a menu while the window is open, without otherwise.
unsafe fn set_dock_icon(visible: bool) {
    unsafe {
        let app = msg![class(c"NSApplication"), "sharedApplication"; Id];
        // NSApplicationActivationPolicyRegular, NSApplicationActivationPolicyAccessory
        msg![app, "setActivationPolicy:", isize::from(!visible) => isize; i8];
    }
}

fn open_settings(pane: &str) {
    unsafe {
        let url = string(&format!("x-apple.systempreferences:com.apple.preference.security?{pane}"));
        let url = msg![class(c"NSURL"), "URLWithString:", url => Id; Id];
        let workspace = msg![class(c"NSWorkspace"), "sharedWorkspace"; Id];
        msg![workspace, "openURL:", url => Id; i8];
    }
}

/// The name macOS shows for a display, such as "DELL U2720Q".
fn screen_name(id: u32) -> Option<String> {
    unsafe {
        let screens = msg![class(c"NSScreen"), "screens"; Id];
        let count = msg![screens, "count"; usize];
        (0..count).find_map(|i| {
            let screen = msg![screens, "objectAtIndex:", i => usize; Id];
            let info = msg![screen, "deviceDescription"; Id];
            let number = msg![info, "objectForKey:", string("NSScreenNumber") => Id; Id];
            if number.is_null() || msg![number, "unsignedIntValue"; u32] != id {
                return None;
            }
            let name = msg![screen, "localizedName"; Id];
            let utf8 = msg![name, "UTF8String"; *const std::ffi::c_char];
            (!utf8.is_null()).then(|| std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned())
        })
    }
}

// ── Status ────────────────────────────────────────────────────────────────

fn usb_text(status: &UsbStatus) -> (String, &'static str) {
    match status {
        UsbStatus::Starting => ("Looking for a phone…".into(), ""),
        UsbStatus::AdbMissing => (
            "adb is not installed".into(),
            "Install Android platform-tools, for example with: brew install android-platform-tools",
        ),
        UsbStatus::AdbError(e) => (format!("adb problem: {e}"), "SideScreen keeps retrying."),
        UsbStatus::Devices { devices, tunnels } => {
            let name = |d: &sidescreen_usb::AdbDevice| d.model.clone().unwrap_or_else(|| d.serial.clone());
            if *tunnels > 0 {
                let names: Vec<_> = devices.iter().filter(|d| d.is_usable()).map(name).collect();
                (format!("{} is ready", names.join(", ")), "Open SideScreen on the phone and tap this Mac's name.")
            } else if devices.iter().any(|d| d.state == DeviceState::Unauthorized) {
                ("Phone is waiting for permission".into(), "Unlock the phone and tap Allow for USB debugging.")
            } else if !devices.is_empty() && devices.iter().all(|d| d.transport == Transport::Other) {
                ("Phone is not connected by USB".into(), "adb reaches it over Wi-Fi only. SideScreen works only with a USB data cable.")
            } else if devices.is_empty() {
                ("No phone connected".into(), "Use a USB data cable and turn on USB debugging on the phone.")
            } else {
                ("Phone is not ready".into(), "Unplug the cable and plug it in again.")
            }
        }
    }
}

impl Window {
    /// Show a problem in the window for some seconds.
    fn report(&self, text: &str) {
        warn!("{text}");
        *self.problem.lock().unwrap_or_else(|e| e.into_inner()) = Some((text.into(), Instant::now()));
    }

    unsafe fn open(&self) {
        unsafe {
            set_dock_icon(true);
            msg![self.window, "makeKeyAndOrderFront:", null_mut() => Id; ()];
            let app = msg![class(c"NSApplication"), "sharedApplication"; Id];
            msg![app, "activateIgnoringOtherApps:", 1 => i8; ()];
            self.refresh();
        }
    }

    /// What is going on, and what the user can do about it.
    fn status(&self) -> (String, &'static str) {
        let h = &self.host;
        let problem = self.problem.lock().ok().and_then(|p| p.clone());
        if let Some(e) = h.server_error.lock().ok().and_then(|e| e.clone()) {
            (e, "Quit the other copy and open SideScreen again.")
        } else if let Some((text, _)) = problem.filter(|(_, t)| t.elapsed() < Duration::from_secs(10)) {
            (text, "")
        } else if h.security.trusted.is_unsaved() {
            ("The trusted phones cannot be saved".into(), "Is the disk full? Until this works, phones may have to be confirmed again, or a removed one may return, after a restart.")
        } else if let Some(name) = h.active.name() {
            (format!("Showing the screen on {name}"), "")
        } else {
            usb_text(&h.usb.lock().map(|s| s.clone()).unwrap_or_default())
        }
    }

    unsafe fn refresh(&self) {
        let h = &self.host;
        let (text, hint) = self.status();
        let streaming = h.active.name().is_some();
        {
            let mut urgent = self.urgent.lock().unwrap_or_else(|e| e.into_inner());
            if streaming != urgent.is_some() {
                *urgent = streaming.then(|| unsafe { Activity::begin(URGENT, "Streaming the screen to a phone") });
            }
        }
        let login = h.login.as_ref().filter(|l| l.is_possible()).map(|l| l.is_wanted());
        unsafe {
            self.approval.update(h.security.approvals.question().as_ref());
            self.menu_bar.update(&text, streaming, login);
            if msg![self.window, "isVisible"; i8] == 0 {
                return; // nobody sees the rest
            }
            // Do not change a pop-up menu while the user is choosing from it.
            let mode = msg![msg![class(c"NSRunLoop"), "currentRunLoop"; Id], "currentMode"; Id];
            if !mode.is_null() && msg![mode, "isEqualToString:", string("NSEventTrackingRunLoopMode") => Id; i8] != 0 {
                return;
            }
            set_text(self.phone, &text);
            set_text(self.phone_hint, hint);
            set_text(self.mac_name, &h.name.get());
            msg![self.login, "setEnabled:", i8::from(login.is_some()) => i8; ()];
            msg![self.login, "setState:", isize::from(login == Some(true)) => isize; ()];
            self.show_trusted();

            let busy = self.mode_busy.load(Ordering::Acquire);
            msg![self.mode, "setEnabled:", i8::from(!busy) => i8; ()];
            if !busy {
                let error = self.mode_error.lock().ok().and_then(|e| e.clone());
                let displays = NativeDisplayBackend.enumerate().unwrap_or_default();
                let d = h.selection.get().choose(&displays).cloned();
                let entries = menu(&displays, screen_name);
                msg![self.mode, "selectItemAtIndex:", self.show_entries(&entries, d.as_ref()) => isize; ()];
                let note = match (error, d) {
                    (Some(e), _) => e,
                    (None, Some(d)) if d.is_virtual => {
                        format!("{} × {}, to the right of your main screen", d.width, d.height)
                    }
                    (None, Some(d)) => format!("{} × {}", d.width, d.height),
                    (None, None) => "No display found".into(),
                };
                set_text(self.mode_note, &note);
            }

            self.capture.show(permissions::can_capture(), "Needed to show your screen. Reopen SideScreen after allowing.");
            self.control.show(permissions::can_control(), "Needed for touch and keyboard. The screen works without it.");
            set_text(self.footer, &self.stats());
        }
    }

    unsafe fn show_trusted(&self) {
        let entries = self.host.security.trusted.labels();
        let Ok(mut current) = self.trusted_entries.lock() else { return };
        let is_empty = entries.is_empty();
        unsafe {
            // An empty menu is only filled once, when the window is built.
            if *current != entries {
                if is_empty {
                    set_items(self.trusted, ["None yet"].iter());
                } else {
                    set_items(self.trusted, entries.iter().map(|e| &e.1));
                }
                *current = entries;
            }
            msg![self.trusted, "setEnabled:", i8::from(!is_empty) => i8; ()];
            msg![self.revoke, "setEnabled:", i8::from(!is_empty) => i8; ()];
        }
    }

    /// Update the menu items if displays came or went. Returns the index of
    /// the entry to select.
    unsafe fn show_entries(&self, entries: &[(String, Source)], shown: Option<&sidescreen_display::DisplayDescriptor>) -> isize {
        let Ok(mut current) = self.mode_entries.lock() else { return 0 };
        if *current != entries {
            unsafe { set_items(self.mode, entries.iter().map(|e| &e.0)) };
            *current = entries.to_vec();
        }
        menu_index(entries, shown) as isize
    }

    fn stats(&self) -> String {
        const IDLE: &str = "USB only. The picture and your input are encrypted.";
        let s = self.host.diagnostics.snapshot();
        let now = Instant::now();
        let Ok(mut last) = self.last_stats.lock() else { return IDLE.into() };
        let previous = last.replace((now, s.frames_encoded, s.bytes_sent));
        match previous {
            Some((t, frames, bytes)) if self.host.active.name().is_some() => {
                let secs = (now - t).as_secs_f64().max(0.001);
                format!(
                    "{:.0} frames per second, {:.1} Mbit/s",
                    s.frames_encoded.saturating_sub(frames) as f64 / secs,
                    s.bytes_sent.saturating_sub(bytes) as f64 * 8.0 / 1e6 / secs
                )
            }
            _ => IDLE.into(),
        }
    }
}

impl Permission {
    unsafe fn show(&self, granted: bool, why: &str) {
        unsafe {
            set_text(self.status, if granted { "Allowed" } else { why });
            msg![self.button, "setHidden:", i8::from(granted) => i8; ()];
        }
    }
}

// ── Setup ─────────────────────────────────────────────────────────────────

/// Run until the user quits, with or without the window at first. Must be
/// called on the main thread.
pub fn run(host: Host, show_window: bool) {
    unsafe {
        let app = msg![class(c"NSApplication"), "sharedApplication"; Id];
        set_dock_icon(show_window);

        let one_arg = c"v@:@";
        let controller = object_with_methods(c"SideScreenController", &[
            (c"tick:", action(on_tick), one_arg),
            (c"modeChanged:", action(on_mode), one_arg),
            (c"allowCapture:", action(on_allow_capture), one_arg),
            (c"allowControl:", action(on_allow_control), one_arg),
            (c"openWindow:", action(on_open), one_arg),
            (c"disconnectPhone:", action(on_disconnect), one_arg),
            (c"toggleLogin:", action(on_toggle_login), one_arg),
            (c"revokePhone:", action(on_revoke), one_arg),
            (c"allowPhone:", action(on_allow_phone), one_arg),
            (c"refusePhone:", action(on_refuse_phone), one_arg),
            // Application and window delegate
            (c"windowWillClose:", action(on_close), one_arg),
            (c"applicationWillTerminate:", action(on_quit), one_arg),
            (c"applicationShouldTerminateAfterLastWindowClosed:",
                closing_does_not_quit as extern "C" fn(Id, Sel, Id) -> i8 as *const c_void, c"c@:@"),
            (c"applicationShouldHandleReopen:hasVisibleWindows:",
                on_reopen as extern "C" fn(Id, Sel, Id, i8) -> i8 as *const c_void, c"c@:@c"),
        ]);
        msg![app, "setDelegate:", controller => Id; ()];
        msg![app, "setMainMenu:", main_menu() => Id; ()];
        // Keeps macOS from slowing the app down while it has no window.
        std::mem::forget(Activity::begin(AWAKE, "Waiting for a phone"));

        // Titled, closable, miniaturizable; buffered.
        let window = msg![msg![class(c"NSWindow"), "alloc"; Id], "initWithContentRect:styleMask:backing:defer:",
            Rect { x: 0.0, y: 0.0, w: WIDTH, h: HEIGHT } => Rect, 7 => usize, 2 => usize, 0 => i8; Id];
        msg![window, "setTitle:", string("SideScreen") => Id; ()];
        msg![window, "setReleasedWhenClosed:", 0 => i8; ()];
        msg![window, "setDelegate:", controller => Id; ()];
        let view = msg![window, "contentView"; Id];

        // ── This Mac ──────────────────────────────────────────────────
        let full = WIDTH - 2.0 * MARGIN;
        label(view, "This Mac appears on the phone as", 13.0, true, from_top(MARGIN, 18.0, full, 18.0));
        let mac_name = label(view, &host.name.get(), 20.0, false, from_top(MARGIN, 38.0, full, 28.0));
        let login = msg![class(c"NSButton"), "checkboxWithTitle:target:action:",
            string("Start SideScreen at login") => Id, controller => Id, selector(c"toggleLogin:") => Sel; Id];
        place(view, login, from_top(MARGIN, 76.0, full, 20.0));
        if !host.login.as_ref().is_some_and(|l| l.is_possible()) {
            label(view, "Move SideScreen to the Applications folder first.", 11.0, true, from_top(MARGIN + 20.0, 96.0, full - 20.0, 16.0));
        }
        separator(view, 118.0);

        // ── Rows ──────────────────────────────────────────────────────
        let value_w = WIDTH - VALUE_X - MARGIN;
        row_title(view, "Phone:", 134.0);
        let phone = label(view, "", 13.0, false, from_top(VALUE_X, 134.0, value_w, 18.0));
        let phone_hint = label(view, "", 11.0, true, from_top(VALUE_X, 154.0, value_w, 32.0));

        row_title(view, "Trusted phones:", 200.0);
        let trusted = popup(view, controller, None, from_top(VALUE_X - 3.0, 196.0, value_w - 90.0, 26.0));
        set_items(trusted, ["None yet"].iter());
        let revoke = button(view, "Remove", controller, selector(c"revokePhone:"), from_top(WIDTH - MARGIN - 86.0, 195.0, 90.0, 28.0));

        row_title(view, "Phone shows:", 248.0);
        let mode = popup(view, controller, Some(selector(c"modeChanged:")), from_top(VALUE_X - 3.0, 244.0, value_w + 3.0, 26.0));
        let mode_note = label(view, "", 11.0, true, from_top(VALUE_X, 274.0, value_w, 32.0));

        let permission = |title: &str, action: &std::ffi::CStr, top: f64| {
            row_title(view, title, top);
            Permission {
                status: label(view, "", 13.0, false, from_top(VALUE_X, top, value_w - 96.0, 52.0)),
                button: button(view, "Allow…", controller, selector(action), from_top(WIDTH - MARGIN - 86.0, top - 5.0, 90.0, 28.0)),
            }
        };
        let capture = permission("Screen Recording:", c"allowCapture:", 320.0);
        let control = permission("Accessibility:", c"allowControl:", 384.0);

        separator(view, 454.0);
        let footer = label(view, "", 11.0, true, from_top(MARGIN, 466.0, full, 16.0));

        if let Some(Err(e)) = host.login.as_ref().map(|l| l.apply()) {
            warn!("start at login: {e}");
        }
        let _ = WINDOW.set(Window {
            host, window, mac_name, login, trusted, revoke, phone, phone_hint, mode, mode_note, capture, control, footer,
            menu_bar: MenuBar::new(controller),
            approval: ApprovalWindow::new(controller),
            trusted_entries: Mutex::new(Vec::new()),
            problem: Mutex::new(None),
            urgent: Mutex::new(None),
            mode_busy: AtomicBool::new(false),
            mode_entries: Mutex::new(Vec::new()),
            mode_error: Mutex::new(None),
            last_stats: Mutex::new(None),
        });
        let timer = msg![class(c"NSTimer"), "timerWithTimeInterval:target:selector:userInfo:repeats:",
            0.5 => f64, controller => Id, selector(c"tick:") => Sel, null_mut() => Id, 1 => i8; Id];
        msg![timer, "setTolerance:", 0.1 => f64; ()];
        // The common modes include the time while a menu is open.
        let run_loop = msg![class(c"NSRunLoop"), "currentRunLoop"; Id];
        msg![run_loop, "addTimer:forMode:", timer => Id, string("kCFRunLoopCommonModes") => Id; ()];

        msg![window, "center"; ()];
        if show_window {
            on_open(null_mut(), null_mut(), null_mut());
        } else {
            on_tick(null_mut(), null_mut(), null_mut());
        }
        msg![app, "run"; ()];
    }
}

/// Application menu: close the window, or quit.
unsafe fn main_menu() -> Id {
    unsafe {
        let new = |c: &std::ffi::CStr| msg![class(c), "new"; Id];
        let (bar, item, menu) = (new(c"NSMenu"), new(c"NSMenuItem"), new(c"NSMenu"));
        msg![menu, "addItemWithTitle:action:keyEquivalent:",
            string("Close Window") => Id, selector(c"performClose:") => Sel, string("w") => Id; Id];
        msg![menu, "addItemWithTitle:action:keyEquivalent:",
            string("Quit SideScreen") => Id, selector(c"terminate:") => Sel, string("q") => Id; Id];
        msg![item, "setSubmenu:", menu => Id; ()];
        msg![bar, "addItem:", item => Id; ()];
        bar
    }
}

// ── App Nap ───────────────────────────────────────────────────────────────

/// NSActivityUserInitiatedAllowingIdleSystemSleep: no App Nap, but the Mac may
/// go to sleep. Costs nothing while the app only waits.
const AWAKE: u64 = 0x00EF_FFFF;
/// The same with NSActivityLatencyCritical, for smooth pictures.
const URGENT: u64 = AWAKE | 0xFF_0000_0000;

/// Asks macOS not to slow this app down, until it is dropped.
struct Activity(Id);

impl Activity {
    unsafe fn begin(options: u64, reason: &str) -> Self {
        unsafe {
            let info = msg![class(c"NSProcessInfo"), "processInfo"; Id];
            let token = msg![info, "beginActivityWithOptions:reason:", options => u64, string(reason) => Id; Id];
            Self(msg![token, "retain"; Id])
        }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        unsafe {
            let info = msg![class(c"NSProcessInfo"), "processInfo"; Id];
            msg![info, "endActivity:", self.0 => Id; ()];
            msg![self.0, "release"; ()];
        }
    }
}
