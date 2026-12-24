//! The icon in the menu bar. It is there as long as the app runs.

use crate::objc::{class, msg, string, Id};
use crate::ui::selector;
use std::cell::RefCell;
use std::ptr::null_mut;

pub struct MenuBar {
    item: Id,
    status: Id,
    disconnect: Id,
    login: Id,
    shown: RefCell<Option<(String, bool, Option<bool>)>>,
}

// Safety: only used on the main thread.
unsafe impl Send for MenuBar {}
unsafe impl Sync for MenuBar {}

impl MenuBar {
    /// `target` receives `openWindow:`, `disconnectPhone:` and `toggleLogin:`.
    ///
    /// # Safety
    /// On the main thread.
    pub unsafe fn new(target: Id) -> Self {
        unsafe {
            let bar = msg![class(c"NSStatusBar"), "systemStatusBar"; Id];
            const VARIABLE_LENGTH: f64 = -1.0;
            let item = msg![bar, "statusItemWithLength:", VARIABLE_LENGTH => f64; Id];
            msg![item, "retain"; Id];

            let menu = msg![class(c"NSMenu"), "new"; Id];
            let add = |title: &str, action: Option<&std::ffi::CStr>, target: Id, key: &str| {
                let action = action.map_or(null_mut(), selector);
                let i = msg![msg![class(c"NSMenuItem"), "alloc"; Id], "initWithTitle:action:keyEquivalent:",
                    string(title) => Id, action => crate::objc::Sel, string(key) => Id; Id];
                msg![i, "setTarget:", target => Id; ()];
                msg![menu, "addItem:", i => Id; ()];
                i
            };
            let line = || {
                let i = msg![class(c"NSMenuItem"), "separatorItem"; Id];
                msg![menu, "addItem:", i => Id; ()];
            };
            // Without an action macOS shows it as text that cannot be chosen.
            let status = add("Starting…", None, null_mut(), "");
            line();
            add("Open SideScreen", Some(c"openWindow:"), target, "");
            let disconnect = add("Disconnect Phone", Some(c"disconnectPhone:"), target, "");
            let login = add("Start at Login", Some(c"toggleLogin:"), target, "");
            line();
            // No target: goes to the application itself.
            add("Quit SideScreen", Some(c"terminate:"), null_mut(), "q");
            msg![item, "setMenu:", menu => Id; ()];
            let this = Self { item, status, disconnect, login, shown: RefCell::new(None) };
            this.update("Starting…", false, None);
            this
        }
    }

    /// `login`: whether the app starts at login, `None` if it cannot.
    ///
    /// # Safety
    /// On the main thread.
    pub unsafe fn update(&self, status: &str, streaming: bool, login: Option<bool>) {
        let now = Some((status.to_string(), streaming, login));
        if self.shown.replace(now.clone()) == now {
            return;
        }
        unsafe {
            msg![self.status, "setTitle:", string(status) => Id; ()];
            msg![self.disconnect, "setHidden:", i8::from(!streaming) => i8; ()];
            msg![self.login, "setHidden:", i8::from(login.is_none()) => i8; ()];
            msg![self.login, "setState:", isize::from(login == Some(true)) => isize; ()];

            let button = msg![self.item, "button"; Id];
            // Symbols that exist since macOS 11. Drawn in the menu bar's color.
            let symbol = if streaming { "rectangle.on.rectangle.fill" } else { "rectangle.on.rectangle" };
            let image = msg![class(c"NSImage"), "imageWithSystemSymbolName:accessibilityDescription:",
                string(symbol) => Id, string(&format!("SideScreen: {status}")) => Id; Id];
            if image.is_null() {
                msg![button, "setTitle:", string("SideScreen") => Id; ()];
            } else {
                msg![button, "setImage:", image => Id; ()];
            }
            msg![button, "setToolTip:", string(&format!("SideScreen: {status}")) => Id; ()];
        }
    }
}
