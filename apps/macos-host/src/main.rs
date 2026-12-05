//! SideScreen macOS Host — entry point.

#![allow(clippy::redundant_closure)]

mod capture;
mod encoder;
mod input;
mod session;

use anyhow::Result;
use sidescreen_diagnostics::Diagnostics;
use sidescreen_display::{DisplayBackend, DisplayMode, NativeDisplayBackend};
use sidescreen_security::PairingCode;
use sidescreen_usb::{detect_devices, DeviceState};
use session::{HostConfig, run_usb_host};
use std::{sync::Arc, thread, time::Duration};
use tracing::info;

slint::include_modules!();

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();

    let pairing     = PairingCode::from_env_or_generate();
    let config      = HostConfig::default();
    let diagnostics = Arc::new(Diagnostics::default());

    // The pairing code is shown only in the window; it is never logged.
    info!("SideScreen starting — USB only, no Wi-Fi");

    let ui = MainWindow::new()?;
    ui.set_pairing_code(pairing.expose_for_local_ui().into());
    ui.set_connection_status(usb_status_str());
    ui.set_detail_status("ADB monitor running. Connect Android via USB.".into());
    ui.set_display_status(display_status_str());
    ui.set_stream_stats("".into());
    ui.set_is_streaming(false);

    // ── Refresh USB ──────────────────────────────────────────────────
    {
        let w = ui.as_weak();
        ui.on_refresh_requested(move || {
            let Some(w) = w.upgrade() else { return };
            w.set_connection_status(usb_status_str());
            w.set_detail_status(usb_detail_str().into());
        });
    }

    // ── Connect (manual trigger) ──────────────────────────────────────
    {
        let w = ui.as_weak();
        ui.on_connect_requested(move || {
            let Some(w) = w.upgrade() else { return };
            w.set_connection_status(usb_status_str());
            w.set_detail_status(
                "ADB reverse is managed automatically.\n\
                 Connect Android via USB and approve debugging on the device.".into()
            );
        });
    }

    // ── Enumerate displays ────────────────────────────────────────────
    {
        let w = ui.as_weak();
        ui.on_enumerate_displays_requested(move || {
            let Some(w) = w.upgrade() else { return };
            w.set_display_status(display_status_str());
        });
    }

    // ── Create virtual display ────────────────────────────────────────
    {
        let w = ui.as_weak();
        ui.on_create_virtual_display_requested(move || {
            let Some(w) = w.upgrade() else { return };
            match NativeDisplayBackend.create_virtual(1920, 1080, 60, false) {
                Ok(d) => w.set_display_status(format!(
                    "Virtual display created: id={} {}×{} {}Hz.\n\
                     New connections will stream this display.",
                    d.id, d.width, d.height, d.refresh_hz
                ).into()),
                Err(e) => w.set_display_status(format!("Create failed: {e}").into()),
            }
        });
    }

    // ── Remove virtual display ────────────────────────────────────────
    {
        let w = ui.as_weak();
        ui.on_remove_virtual_display_requested(move || {
            let Some(w) = w.upgrade() else { return };
            let vid = NativeDisplayBackend.enumerate().ok()
                .and_then(|ds| ds.into_iter().find(|d| d.is_virtual))
                .map(|d| d.id);
            match vid {
                Some(id) => match NativeDisplayBackend.remove_virtual(&id) {
                    Ok(())  => w.set_display_status(format!("Removed display {id}.").into()),
                    Err(e)  => w.set_display_status(format!("Remove failed: {e}").into()),
                },
                None => w.set_display_status("No virtual display found.".into()),
            }
        });
    }

    // ── Mirror / Extend mode buttons ──────────────────────────────────
    {
        let w = ui.as_weak();
        ui.on_set_mirror_requested(move || {
            let Some(w) = w.upgrade() else { return };
            match NativeDisplayBackend.enumerate().ok()
                .and_then(|ds| ds.into_iter().find(|d| d.is_virtual))
                .and_then(|d| d.id.parse::<u32>().ok())
            {
                Some(did) => match NativeDisplayBackend.set_mode(did, DisplayMode::Mirror) {
                    Ok(())  => w.set_display_status(format!("Display {did}: Mirror mode set.").into()),
                    Err(e)  => w.set_display_status(format!("Mirror failed: {e}").into()),
                },
                None => w.set_display_status("No virtual display to mirror.".into()),
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_set_extend_requested(move || {
            let Some(w) = w.upgrade() else { return };
            match NativeDisplayBackend.enumerate().ok()
                .and_then(|ds| ds.into_iter().find(|d| d.is_virtual))
                .and_then(|d| d.id.parse::<u32>().ok())
            {
                Some(did) => match NativeDisplayBackend.set_mode(did, DisplayMode::Extended) {
                    Ok(())  => w.set_display_status(format!("Display {did}: Extended mode set.").into()),
                    Err(e)  => w.set_display_status(format!("Extend failed: {e}").into()),
                },
                None => w.set_display_status("No virtual display to extend.".into()),
            }
        });
    }

    // ── Diagnostics refresh every 5 s ─────────────────────────────────
    {
        let w    = ui.as_weak();
        let diag = Arc::clone(&diagnostics);
        slint::Timer::default().start(slint::TimerMode::Repeated, Duration::from_secs(5), move || {
            let Some(w) = w.upgrade() else { return };
            let snap = diag.snapshot();
            w.set_stream_stats(format!(
                "Encoded: {}  Dropped: {}  Sent: {} KB  Avg latency: {}µs  Reconnects: {}",
                snap.frames_encoded, snap.frames_dropped,
                snap.bytes_sent / 1024, snap.avg_latency_us, snap.reconnects
            ).into());
            w.set_is_streaming(snap.frames_encoded > 0);
        });
    }

    // ── USB server thread ─────────────────────────────────────────────
    {
        let p = pairing.clone();
        let c = config.clone();
        let d = Arc::clone(&diagnostics);
        thread::Builder::new()
            .name("sidescreen-usb-host".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all().build().expect("Tokio runtime");
                if let Err(e) = rt.block_on(run_usb_host(c, p, d)) {
                    eprintln!("USB host stopped: {e:#}");
                }
            })?;
    }

    ui.run()?;
    Ok(())
}

fn usb_status_str() -> slint::SharedString {
    match detect_devices() {
        Ok(ds) => {
            let n = ds.iter().filter(|d| d.state == DeviceState::Authorized).count();
            if n > 0 { format!("USB: {n} authorized device(s)").into() }
            else { "USB: waiting for authorized device".into() }
        }
        Err(_) => "ADB not found — install android-platform-tools".into(),
    }
}

fn usb_detail_str() -> String {
    match detect_devices() {
        Ok(ds) => {
            let auth   = ds.iter().filter(|d| d.state == DeviceState::Authorized).count();
            let unauth = ds.iter().filter(|d| d.state == DeviceState::Unauthorized).count();
            let models: Vec<_> = ds.iter().filter_map(|d| d.model.as_deref()).collect();
            format!("{auth} authorized, {unauth} unauthorized. {}",
                if models.is_empty() { "No devices visible.".into() } else { models.join(", ") })
        }
        Err(e) => format!("ADB error: {e}"),
    }
}

fn display_status_str() -> slint::SharedString {
    match NativeDisplayBackend.enumerate() {
        Ok(ds) if ds.is_empty() => "No displays found.".into(),
        Ok(ds) => ds.iter().map(|d| format!(
            "[{}] {} {}×{} {}Hz{}",
            d.id, d.name, d.width, d.height, d.refresh_hz,
            if d.is_virtual { " (virtual)" } else { "" }
        )).collect::<Vec<_>>().join("\n").into(),
        Err(e) => format!("Enumeration failed: {e}").into(),
    }
}
