//! Keeps the status and navigation bars hidden while the app is in front.
//!
//! Asking once is not enough on Android 9 and 10. The window manager tells the
//! system UI, another process, which bars the window in front wants to hide,
//! and the system UI reports it back. If a bar has come back in such a report,
//! the window manager takes that wish away from every window
//! (`WindowManagerService.updateStatusBarVisibilityLocked`). On a busy phone,
//! a report about the app before this one can arrive after this app has asked:
//! then its flags are gone, the navigation bar covers the edge of the picture
//! and stays. Android tells only Java listeners, which an app without Java
//! code cannot have.
//!
//! So the flags are compared when the app comes to the front, whether by
//! resuming or by getting the focus, and every second while it is there. Only
//! missing ones are asked for again: bars that the user has swiped in leave
//! the flags alone, and go away by themselves. Since Android 11 the system
//! no longer changes the flags.

use crate::accessibility::LooperCallback;
use crate::ffi::*;
use crate::system::{self, FLAGS};
use sidescreen_base::{info, warn};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::null_mut;

const LOOK_EVERY: u32 = 1; // second
/// Some situations need the bars, such as a divided screen. Then the pauses
/// double, up to 2^3 seconds.
const MOST_DOUBLINGS: u32 = 3;

/// Used on the UI thread only.
pub struct Bars {
    timer: Option<OwnedFd>,
    looper: *mut ALooper,
    resumed: bool,
    focused: bool,
    /// Whether Android has accepted the wish before.
    asked: bool,
    /// How many times in a row the flags were missing.
    missing: u32,
    /// An error is reported once, until it works again.
    complained: bool,
}

impl Bars {
    pub fn new() -> Self {
        Self { timer: None, looper: null_mut(), resumed: false, focused: false, asked: false, missing: 0, complained: false }
    }

    /// # Safety
    /// On the UI thread. `on_tick` must be ready to be called with `activity`
    /// until [`Bars::stop`].
    pub unsafe fn start(&mut self, activity: *mut ANativeActivity, on_tick: LooperCallback) {
        unsafe {
            self.looper = ALooper_forThread();
            let timer = timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK | TFD_CLOEXEC);
            if timer < 0 || self.looper.is_null() {
                warn!("the system bars are only watched when the app comes to the front: {}", std::io::Error::last_os_error());
                return;
            }
            let timer = OwnedFd::from_raw_fd(timer);
            ALooper_addFd(self.looper, timer.as_raw_fd(), ALOOPER_POLL_CALLBACK, ALOOPER_EVENT_INPUT, Some(on_tick), activity.cast());
            self.timer = Some(timer);
        }
    }

    /// # Safety
    /// On the UI thread.
    pub unsafe fn stop(&mut self) {
        if let Some(timer) = self.timer.take() {
            unsafe { ALooper_removeFd(self.looper, timer.as_raw_fd()) };
        }
    }

    /// # Safety
    /// This and the following: on the UI thread with a valid activity.
    pub unsafe fn set_resumed(&mut self, activity: *mut ANativeActivity, resumed: bool) {
        self.resumed = resumed;
        self.missing = 0;
        unsafe { self.look(activity) };
    }

    pub unsafe fn set_focused(&mut self, activity: *mut ANativeActivity, focused: bool) {
        self.focused = focused;
        self.missing = 0;
        unsafe { self.look(activity) };
    }

    pub unsafe fn tick(&mut self, activity: *mut ANativeActivity) {
        if let Some(t) = &self.timer {
            let mut times = 0u64;
            unsafe { read(t.as_raw_fd(), (&raw mut times).cast(), size_of::<u64>()) };
        }
        unsafe { self.look(activity) };
    }

    /// Ask for hidden bars unless Android still knows, and look again later.
    unsafe fn look(&mut self, activity: *mut ANativeActivity) {
        if !(self.resumed && self.focused) {
            return self.wake_in(0); // another window decides about the bars
        }
        let flags = unsafe { system::bar_flags(activity) };
        if flags.is_some_and(|f| f & FLAGS == FLAGS) {
            self.missing = 0;
            self.complained = false;
        } else {
            let accepted = unsafe { system::hide_system_bars(activity) }.is_some();
            if !accepted || flags.is_none() {
                if !self.complained {
                    warn!("{}", if accepted { "Android does not say whether the system bars are hidden" } else { "Android refused to hide the system bars" });
                }
                self.complained = true;
            } else if self.asked {
                info!("Android showed the system bars again (flags {:#x}); hiding them", flags.unwrap_or(0));
            }
            self.asked |= accepted;
            self.missing += 1;
        }
        self.wake_in(LOOK_EVERY << self.missing.saturating_sub(1).min(MOST_DOUBLINGS));
    }

    /// 0: not at all.
    fn wake_in(&self, seconds: u32) {
        let Some(t) = &self.timer else { return };
        let once = TimerSpec { value: Timespec { seconds: seconds as _, nanoseconds: 0 }, ..TimerSpec::default() };
        if unsafe { timerfd_settime(t.as_raw_fd(), 0, &once, null_mut()) } != 0 {
            warn!("the system bars are not watched: {}", std::io::Error::last_os_error());
        }
    }
}
