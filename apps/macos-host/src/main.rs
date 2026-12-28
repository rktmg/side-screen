//! SideScreen for macOS: streams the screen to an Android phone over USB.
//!
//! The app lives in the menu bar. Closing its window does not end it.
//! `--background` starts it without the window; it is used at login.
//!
//! `--headless` runs without menu bar and window and is used by the automated
//! tests. Add `--extend` for an extra display, or `--display <id>` for a
//! particular one.

mod approval;
mod audio;
mod capture;
mod cf;
mod encoder;
mod input;
mod launch;
mod menubar;
mod objc;
mod permissions;
mod platform;
mod surface;
mod ui;

use sidescreen_base::{info, warn, Context, Result};
use sidescreen_core::instance::Instance;
use sidescreen_core::login_item::{LoginItem, BACKGROUND_FLAG};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_display::{DisplayBackend, NativeDisplayBackend, Source};
use sidescreen_protocol::DEFAULT_PORT;
use sidescreen_security::{Identity, TrustStore};
use sidescreen_session::host::{bind, serve, ActiveDevice, Restart, Security};
use sidescreen_storage::settings_dir;
use sidescreen_usb::{spawn_monitor, UsbStatus};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

/// What the window and the menu need to know about the running server.
pub struct Host {
    pub instance: Instance,
    pub name: platform::ComputerName,
    pub security: Arc<Security>,
    pub login: Option<LoginItem>,
    pub usb: Arc<Mutex<UsbStatus>>,
    pub active: Arc<ActiveDevice>,
    pub diagnostics: Arc<Diagnostics>,
    pub restart: Restart,
    pub selection: platform::Selection,
    pub server_error: Arc<Mutex<Option<String>>>,
}

/// `None`: SideScreen runs already.
/// `remember`: keep the display choice from one start to the next.
fn start_host(remember: bool) -> Result<Option<Host>> {
    let data = settings_dir()?;
    let Some(instance) = Instance::first(&data).context("the app's folder")? else {
        info!("SideScreen runs already; it shows its window");
        return Ok(None);
    };
    let identity = Identity::load_or_create(&data.join("identity.json"))?;
    let trusted = TrustStore::open(&data.join("trusted.json"), &identity);
    let security = Arc::new(Security::new(identity, trusted));
    info!("This Mac is {}, trusted phones: {}", security.identity.public(), security.trusted.list().len());
    let login = std::env::var_os("HOME").zip(std::env::current_exe().ok());
    let host = Host {
        instance,
        name: platform::ComputerName::default(),
        security: Arc::clone(&security),
        login: login.map(|(home, program)| LoginItem::new(home.as_ref(), &data, &program)),
        usb: spawn_monitor(DEFAULT_PORT, launch::MacSystem)?,
        active: Arc::new(ActiveDevice::default()),
        diagnostics: Arc::new(Diagnostics::default()),
        restart: Restart::default(),
        selection: if remember { platform::Selection::remembered(data.join("display.json")) } else { Default::default() },
        server_error: Arc::new(Mutex::new(None)),
    };
    let mac = platform::Mac {
        diagnostics: Arc::clone(&host.diagnostics),
        selection: host.selection.clone(),
        display: Arc::new(AtomicU32::new(0)),
        host_name: host.name.clone(),
    };
    let (active, diagnostics, restart, error) = (
        Arc::clone(&host.active),
        Arc::clone(&host.diagnostics),
        host.restart.clone(),
        Arc::clone(&host.server_error),
    );
    std::thread::Builder::new().name("sidescreen-server".into()).spawn(move || {
        let result = bind(DEFAULT_PORT).and_then(|listener| {
            info!("Waiting for a phone on 127.0.0.1:{DEFAULT_PORT}");
            serve(listener, mac, security, diagnostics, active, restart)
        });
        if let Err(e) = result {
            warn!("{e}");
            if let Ok(mut slot) = error.lock() {
                *slot = Some(e.to_string());
            }
        }
    })?;
    Ok(Some(host))
}

fn main() -> Result<()> {
    info!("SideScreen {}", env!("CARGO_PKG_VERSION"));
    let args: Vec<String> = std::env::args().collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    platform::follow_display_changes();

    if has("--headless") {
        info!("Screen Recording: {}, Accessibility: {}", permissions::can_capture(), permissions::can_control());
        let host = start_host(false)?.context("SideScreen runs already")?;
        if has("--extend") {
            host.selection.switch(Source::Extra)?;
        } else if let Some(i) = args.iter().position(|a| a == "--display") {
            let id = args.get(i + 1).context("--display needs an id")?.parse()?;
            host.selection.switch(Source::Physical(id))?;
        }
        for d in NativeDisplayBackend.enumerate()? {
            info!("Display {}: {} x {}{}{}", d.id, d.width, d.height,
                if d.is_main { ", main" } else { "" }, if d.is_virtual { ", extra" } else { "" });
        }
        loop {
            cf::run_event_loop(1.0);
            if let Some(e) = host.server_error.lock().ok().and_then(|e| e.clone()) {
                sidescreen_base::bail!("{e}");
            }
        }
    }
    if let Some(host) = start_host(true)? {
        ui::run(host, !has(BACKGROUND_FLAG));
    }
    Ok(())
}
