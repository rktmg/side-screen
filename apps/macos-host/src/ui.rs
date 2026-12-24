//! The Mac window, built directly on AppKit. Main thread only.

use crate::objc::{class, msg, object_with_methods, string, Id, Rect, Sel};
use crate::{permissions, Host};
use sidescreen_base::warn;
use sidescreen_display::{menu, menu_index, DisplayBackend, NativeDisplayBackend, Source};
use sidescreen_usb::{DeviceState, Transport, UsbStatus};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const WIDTH: f64 = 460.0;
const HEIGHT: f64 = 452.0;
const MARGIN: f64 = 24.0;
const VALUE_X: f64 = 156.0;

struct Window {
    host: Host,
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

// ── View helpers (coordinates measured from the top left) ─────────────────

unsafe fn place(parent: Id, view: Id, x: f64, top: f64, w: f64, h: f64) {
    unsafe {
        msg![view, "setFrame:", Rect { x, y: HEIGHT - top - h, w, h } => Rect; ()];
        msg![parent, "addSubview:", view => Id; ()];
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn label(parent: Id, text: &str, size: f64, secondary: bool, x: f64, top: f64, w: f64, h: f64) -> Id {
    unsafe {
        let v = msg![class(c"NSTextField"), "wrappingLabelWithString:", string(text) => Id; Id];
        msg![v, "setFont:", msg![class(c"NSFont"), "systemFontOfSize:", size => f64; Id] => Id; ()];
        msg![v, "setSelectable:", 0 => i8; ()];
        if secondary {
            msg![v, "setTextColor:", msg![class(c"NSColor"), "secondaryLabelColor"; Id] => Id; ()];
        }
        place(parent, v, x, top, w, h);
        v
    }
}

unsafe fn set_text(view: Id, text: &str) {
    unsafe { msg![view, "setStringValue:", string(text) => Id; ()] }
}

unsafe fn row_title(parent: Id, text: &str, top: f64) {
    unsafe {
        let v = label(parent, text, 13.0, false, MARGIN, top, VALUE_X - MARGIN - 12.0, 18.0);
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
        place(parent, v, MARGIN, top, WIDTH - 2.0 * MARGIN, 1.0);
    }
}

unsafe fn button(parent: Id, title: &str, target: Id, action: Sel, x: f64, top: f64, w: f64) -> Id {
    unsafe {
        let v = msg![class(c"NSButton"), "buttonWithTitle:target:action:",
            string(title) => Id, target => Id, action => Sel; Id];
        place(parent, v, x, top, w, 28.0);
        v
    }
}

fn selector(name: &std::ffi::CStr) -> Sel {
    unsafe { crate::objc::sel_registerName(name.as_ptr()) }
}

// ── Callbacks ─────────────────────────────────────────────────────────────

extern "C" fn on_tick(_: Id, _: Sel, _: Id) {
    if let Some(w) = WINDOW.get() {
        unsafe { w.refresh() };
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

extern "C" fn close_quits(_: Id, _: Sel, _: Id) -> i8 {
    1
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
                (format!("{} is ready", names.join(", ")), "Open SideScreen on the phone and enter the code.")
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
    unsafe fn refresh(&self) {
        let h = &self.host;
        unsafe {
            let (text, hint) = if let Some(e) = h.server_error.lock().ok().and_then(|e| e.clone()) {
                (e, "Quit the other copy and open SideScreen again.")
            } else if let Some(name) = h.active.name() {
                (format!("Streaming to {name}"), "")
            } else if h.pairing.is_being_guessed() {
                ("Wrong codes keep coming in".into(), "If this is not you, an app on the phone or Mac may be guessing the code.")
            } else {
                usb_text(&h.usb.lock().map(|s| s.clone()).unwrap_or_default())
            };
            set_text(self.phone, &text);
            set_text(self.phone_hint, hint);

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

    /// Update the menu items if displays came or went. Returns the index of
    /// the entry to select.
    unsafe fn show_entries(&self, entries: &[(String, Source)], shown: Option<&sidescreen_display::DisplayDescriptor>) -> isize {
        let Ok(mut current) = self.mode_entries.lock() else { return 0 };
        if *current != entries {
            unsafe {
                msg![self.mode, "removeAllItems"; ()];
                for (title, _) in entries {
                    msg![self.mode, "addItemWithTitle:", string(title) => Id; ()];
                }
            }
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

/// Show the window and run until the user quits. Must be called on the main
/// thread.
pub fn run(host: Host) {
    unsafe {
        let app = msg![class(c"NSApplication"), "sharedApplication"; Id];
        msg![app, "setActivationPolicy:", 0 => isize; i8];

        let one_arg = c"v@:@";
        let controller = object_with_methods(c"SideScreenController", &[
            (c"tick:", on_tick as extern "C" fn(Id, Sel, Id) as *const c_void, one_arg),
            (c"modeChanged:", on_mode as extern "C" fn(Id, Sel, Id) as *const c_void, one_arg),
            (c"allowCapture:", on_allow_capture as extern "C" fn(Id, Sel, Id) as *const c_void, one_arg),
            (c"allowControl:", on_allow_control as extern "C" fn(Id, Sel, Id) as *const c_void, one_arg),
            (c"applicationShouldTerminateAfterLastWindowClosed:",
                close_quits as extern "C" fn(Id, Sel, Id) -> i8 as *const c_void, c"c@:@"),
        ]);
        msg![app, "setDelegate:", controller => Id; ()];
        msg![app, "setMainMenu:", main_menu() => Id; ()];
        stay_responsive();

        // Titled, closable, miniaturizable; buffered.
        let window = msg![msg![class(c"NSWindow"), "alloc"; Id], "initWithContentRect:styleMask:backing:defer:",
            Rect { x: 0.0, y: 0.0, w: WIDTH, h: HEIGHT } => Rect, 7 => usize, 2 => usize, 0 => i8; Id];
        msg![window, "setTitle:", string("SideScreen") => Id; ()];
        msg![window, "setReleasedWhenClosed:", 0 => i8; ()];
        let view = msg![window, "contentView"; Id];

        // ── Pairing code ──────────────────────────────────────────────
        let full = WIDTH - 2.0 * MARGIN;
        let code = &host.code;
        label(view, "Enter this code on the phone", 13.0, true, MARGIN, 20.0, full, 18.0);
        let (left, right) = code.split_at(code.len() / 2);
        let v = label(view, &format!("{left} {right}"), 13.0, false, MARGIN, 40.0, full, 62.0);
        // 0.23 is NSFontWeightMedium
        let font = msg![class(c"NSFont"), "monospacedDigitSystemFontOfSize:weight:", 50.0 => f64, 0.23 => f64; Id];
        msg![v, "setFont:", font => Id; ()];
        msg![v, "setSelectable:", 1 => i8; ()];
        separator(view, 116.0);

        // ── Rows ──────────────────────────────────────────────────────
        let value_w = WIDTH - VALUE_X - MARGIN;
        row_title(view, "Phone:", 134.0);
        let phone = label(view, "", 13.0, false, VALUE_X, 134.0, value_w, 18.0);
        let phone_hint = label(view, "", 11.0, true, VALUE_X, 154.0, value_w, 32.0);

        row_title(view, "Phone shows:", 200.0);
        let mode = msg![msg![class(c"NSPopUpButton"), "alloc"; Id], "initWithFrame:pullsDown:",
            Rect { x: 0.0, y: 0.0, w: 10.0, h: 10.0 } => Rect, 0 => i8; Id];
        msg![mode, "setTarget:", controller => Id; ()];
        msg![mode, "setAction:", selector(c"modeChanged:") => Sel; ()];
        place(view, mode, VALUE_X - 3.0, 196.0, value_w + 3.0, 26.0);
        let mode_note = label(view, "", 11.0, true, VALUE_X, 226.0, value_w, 32.0);

        let permission = |title: &str, action: &std::ffi::CStr, top: f64| {
            row_title(view, title, top);
            Permission {
                status: label(view, "", 13.0, false, VALUE_X, top, value_w - 96.0, 52.0),
                button: button(view, "Allow…", controller, selector(action), WIDTH - MARGIN - 86.0, top - 5.0, 90.0),
            }
        };
        let capture = permission("Screen Recording:", c"allowCapture:", 272.0);
        let control = permission("Accessibility:", c"allowControl:", 336.0);

        separator(view, 406.0);
        let footer = label(view, "", 11.0, true, MARGIN, 418.0, full, 16.0);

        let _ = WINDOW.set(Window {
            host, phone, phone_hint, mode, mode_note, capture, control, footer,
            mode_busy: AtomicBool::new(false),
            mode_entries: Mutex::new(Vec::new()),
            mode_error: Mutex::new(None),
            last_stats: Mutex::new(None),
        });
        on_tick(null_mut(), null_mut(), null_mut());
        msg![class(c"NSTimer"), "scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:",
            1.0 => f64, controller => Id, selector(c"tick:") => Sel, null_mut() => Id, 1 => i8; Id];

        msg![window, "center"; ()];
        msg![window, "makeKeyAndOrderFront:", null_mut() => Id; ()];
        msg![app, "activateIgnoringOtherApps:", 1 => i8; ()];
        msg![app, "run"; ()];
    }
}

/// Application menu with the standard Quit item.
unsafe fn main_menu() -> Id {
    unsafe {
        let new = |c: &std::ffi::CStr| msg![class(c), "new"; Id];
        let (bar, item, menu) = (new(c"NSMenu"), new(c"NSMenuItem"), new(c"NSMenu"));
        msg![menu, "addItemWithTitle:action:keyEquivalent:",
            string("Quit SideScreen") => Id, selector(c"terminate:") => Sel, string("q") => Id; Id];
        msg![item, "setSubmenu:", menu => Id; ()];
        msg![bar, "addItem:", item => Id; ()];
        bar
    }
}

/// Without this, macOS slows the app down as soon as its window is covered.
unsafe fn stay_responsive() {
    // NSActivityUserInitiatedAllowingIdleSystemSleep | NSActivityLatencyCritical
    const OPTIONS: u64 = 0x00EF_FFFF | 0xFF_0000_0000;
    unsafe {
        let info = msg![class(c"NSProcessInfo"), "processInfo"; Id];
        let token = msg![info, "beginActivityWithOptions:reason:",
            OPTIONS => u64, string("Streaming the screen to a phone") => Id; Id];
        msg![token, "retain"; Id];
    }
}
