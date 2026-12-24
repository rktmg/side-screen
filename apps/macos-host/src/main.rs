//! SideScreen for macOS: streams the screen to an Android phone over USB.
//!
//! `--headless` runs without a window (add `--extend` for an extra display);
//! it is used by the automated tests.

mod capture;
mod cf;
mod encoder;
mod input;
mod objc;
mod permissions;
mod platform;
mod surface;
mod ui;

use sidescreen_base::{info, warn, Result};
use sidescreen_diagnostics::Diagnostics;
use sidescreen_protocol::DEFAULT_PORT;
use sidescreen_security::PairingCode;
use sidescreen_session::host::{bind, serve, ActiveDevice, Restart};
use sidescreen_usb::{spawn_monitor, UsbStatus};
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the window needs to know about the running server.
pub struct Host {
    pub code: String,
    pub pairing: PairingCode,
    pub usb: Arc<Mutex<UsbStatus>>,
    pub active: Arc<ActiveDevice>,
    pub diagnostics: Arc<Diagnostics>,
    pub restart: Restart,
    pub server_error: Arc<Mutex<Option<String>>>,
}

fn start_host() -> Result<Host> {
    // The code is only ever shown in the window, never logged.
    let pairing = PairingCode::from_env_or_generate();
    let host = Host {
        code: pairing.expose_for_local_ui().to_string(),
        pairing: pairing.clone(),
        usb: spawn_monitor(DEFAULT_PORT, Duration::from_secs(2))?,
        active: Arc::new(ActiveDevice::default()),
        diagnostics: Arc::new(Diagnostics::default()),
        restart: Restart::default(),
        server_error: Arc::new(Mutex::new(None)),
    };
    let mac = platform::Mac {
        diagnostics: Arc::clone(&host.diagnostics),
        display: Arc::new(AtomicU32::new(0)),
        host_name: platform::computer_name(),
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
            serve(listener, mac, pairing, diagnostics, active, restart)
        });
        if let Err(e) = result {
            warn!("{e}");
            if let Ok(mut slot) = error.lock() {
                *slot = Some(e.to_string());
            }
        }
    })?;
    Ok(host)
}

fn main() -> Result<()> {
    info!("SideScreen {}", env!("CARGO_PKG_VERSION"));
    let args: Vec<String> = std::env::args().collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);

    if has("--headless") {
        if has("--extend") {
            platform::set_extended(true)?;
        }
        info!("Screen Recording: {}, Accessibility: {}", permissions::can_capture(), permissions::can_control());
        let host = start_host()?;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            if let Some(e) = host.server_error.lock().ok().and_then(|e| e.clone()) {
                sidescreen_base::bail!("{e}");
            }
        }
    }
    ui::run(start_host()?);
    Ok(())
}
