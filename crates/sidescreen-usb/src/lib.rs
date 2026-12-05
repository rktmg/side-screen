//! USB transport: ADB device detection, reverse setup, loopback listener.
//!
//! All communication is USB-only via ADB reverse tunnels.
//! The host binds exclusively to 127.0.0.1 — no Wi-Fi, no LAN.

use anyhow::{bail, Context, Result};
use std::{collections::HashMap, ffi::OsStr, process::Command, sync::{Arc, Mutex}, time::{Duration, Instant}};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceState { Authorized, Unauthorized, Offline, Other(String) }

impl DeviceState {
    pub fn is_usable(&self) -> bool { *self == DeviceState::Authorized }
}

#[derive(Debug, Clone)]
pub struct AdbDevice {
    pub serial: String,
    pub state:  DeviceState,
    pub model:  Option<String>,
}

fn adb<I, S>(args: I) -> Result<std::process::Output>
where I: IntoIterator<Item = S>, S: AsRef<OsStr> {
    Command::new("adb").args(args).output()
        .context("ADB not found — install android-platform-tools and ensure 'adb' is in PATH")
}

pub fn detect_devices() -> Result<Vec<AdbDevice>> {
    let o = adb(["devices", "-l"])?;
    if !o.status.success() { bail!("adb devices failed: {}", String::from_utf8_lossy(&o.stderr)); }
    let mut out = Vec::new();
    for line in String::from_utf8_lossy(&o.stdout).lines().skip(1) {
        let line = line.trim();
        if line.is_empty() { continue; }
        let mut parts = line.split_whitespace();
        let serial = match parts.next() { Some(s) => s, None => continue };
        let state_str = match parts.next() { Some(s) => s, None => continue };
        let state = match state_str {
            "device"       => DeviceState::Authorized,
            "unauthorized" => DeviceState::Unauthorized,
            "offline"      => DeviceState::Offline,
            x              => DeviceState::Other(x.into()),
        };
        let model = line.split_whitespace()
            .find(|s| s.starts_with("model:"))
            .map(|s| s.trim_start_matches("model:").replace('_', " "));
        out.push(AdbDevice { serial: serial.into(), state, model });
    }
    Ok(out)
}

pub fn configure_reverse(serial: &str, port: u16) -> Result<()> {
    let spec = format!("tcp:{port}");
    let o = adb(["-s", serial, "reverse", spec.as_str(), spec.as_str()])?;
    if !o.status.success() {
        bail!("adb reverse failed for {serial}: {}", String::from_utf8_lossy(&o.stderr));
    }
    info!(serial, port, "ADB reverse configured");
    Ok(())
}

pub fn remove_all_reverse(serial: &str) -> Result<()> {
    let o = adb(["-s", serial, "reverse", "--remove-all"])?;
    if !o.status.success() {
        warn!(serial, "adb reverse --remove-all failed (device may be gone)");
    }
    Ok(())
}

pub async fn bind_loopback(port: u16) -> Result<TcpListener> {
    TcpListener::bind(format!("127.0.0.1:{port}")).await
        .with_context(|| format!("Cannot bind USB-only loopback at 127.0.0.1:{port}"))
}

pub async fn connect_device_loopback(port: u16, wait: Duration) -> Result<TcpStream> {
    tokio::time::timeout(wait, async {
        loop {
            match TcpStream::connect(format!("127.0.0.1:{port}")).await {
                Ok(s)  => return Ok::<TcpStream, anyhow::Error>(s),
                Err(_) => tokio::time::sleep(Duration::from_millis(300)).await,
            }
        }
    }).await.context("Timed out waiting for USB ADB reverse bridge")?
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReverseState { Pending, Active, Lost }

pub struct AdbMonitor {
    port:          u16,
    poll_interval: Duration,
    state:         Arc<Mutex<HashMap<String, ReverseState>>>,
}

impl AdbMonitor {
    pub fn new(port: u16, poll_interval: Duration) -> Self {
        Self { port, poll_interval, state: Arc::new(Mutex::new(HashMap::new())) }
    }

    pub fn spawn(self) -> Arc<Mutex<HashMap<String, ReverseState>>> {
        let state_clone = Arc::clone(&self.state);
        std::thread::Builder::new()
            .name("sidescreen-adb-monitor".into())
            .spawn(move || self.run())
            .expect("spawn ADB monitor");
        state_clone
    }

    fn run(self) {
        let mut last: std::collections::HashSet<String> = Default::default();
        loop {
            if let Ok(devices) = detect_devices() {
                let cur: std::collections::HashSet<String> = devices.iter().map(|d| d.serial.clone()).collect();
                // Handle lost devices
                for lost in last.difference(&cur) {
                    warn!(serial = lost, "USB device disappeared");
                    let _ = remove_all_reverse(lost);
                    self.state.lock().unwrap().insert(lost.clone(), ReverseState::Lost);
                }
                // Handle present devices
                for d in &devices {
                    if d.state == DeviceState::Authorized {
                        let already = self.state.lock().unwrap().get(&d.serial) == Some(&ReverseState::Active);
                        if !already {
                            match configure_reverse(&d.serial, self.port) {
                                Ok(()) => { self.state.lock().unwrap().insert(d.serial.clone(), ReverseState::Active); }
                                Err(e) => { warn!(serial = d.serial, error = %e, "reverse setup failed"); }
                            }
                        }
                    } else if d.state == DeviceState::Unauthorized {
                        warn!(serial = d.serial, "Device unauthorized — approve USB debugging on the Android screen");
                        self.state.lock().unwrap().entry(d.serial.clone()).or_insert(ReverseState::Pending);
                    }
                }
                last = cur;
            }
            std::thread::sleep(self.poll_interval);
        }
    }
}

pub fn wait_for_authorized_device(deadline: Duration) -> Option<AdbDevice> {
    let start = Instant::now();
    while start.elapsed() < deadline {
        if let Ok(ds) = detect_devices() {
            if let Some(d) = ds.into_iter().find(|d| d.state == DeviceState::Authorized) {
                return Some(d);
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn device_state_usable() { assert!(DeviceState::Authorized.is_usable()); assert!(!DeviceState::Offline.is_usable()); }
}
