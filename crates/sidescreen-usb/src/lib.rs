//! USB transport: finds `adb`, watches for phones and keeps an
//! `adb reverse` tunnel open to each authorized one.
//!
//! The host listens on 127.0.0.1 only, so nothing is reachable over Wi-Fi
//! or the local network.

use sidescreen_base::{bail, info, warn, Context, Result};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceState {
    Authorized,
    Unauthorized,
    Offline,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: DeviceState,
    pub model: Option<String>,
}

/// What the USB monitor last saw.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UsbStatus {
    #[default]
    Starting,
    AdbMissing,
    AdbError(String),
    /// All attached phones, and how many have a working tunnel.
    Devices { devices: Vec<AdbDevice>, tunnels: usize },
}

/// Locate `adb`. Apps started from Finder get a minimal PATH, so the usual
/// install locations are checked explicitly.
pub fn find_adb() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("SIDESCREEN_ADB") {
        candidates.push(p.into());
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join("adb")));
    }
    for sdk in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(dir) = std::env::var_os(sdk) {
            candidates.push(PathBuf::from(dir).join("platform-tools/adb"));
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        candidates.push(home.join("Library/Android/sdk/platform-tools/adb"));
        candidates.push(home.join("Android/Sdk/platform-tools/adb"));
        candidates.push(home.join("platform-tools/adb"));
        candidates.push(home.join("Downloads/platform-tools/adb"));
    }
    candidates.push("/opt/homebrew/bin/adb".into());
    candidates.push("/usr/local/bin/adb".into());
    candidates.into_iter().find(|p| p.is_file())
}

fn adb(program: &PathBuf, args: &[&str]) -> Result<Output> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("cannot run adb")?;
    if !out.status.success() {
        bail!("adb {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out)
}

/// Parse the output of `adb devices -l`.
fn parse_devices(text: &str) -> Vec<AdbDevice> {
    text.lines()
        .skip_while(|l| !l.starts_with("List of devices"))
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?.to_string();
            let state = match parts.next()? {
                "device" => DeviceState::Authorized,
                "unauthorized" => DeviceState::Unauthorized,
                "offline" => DeviceState::Offline,
                other => DeviceState::Other(other.to_string()),
            };
            let model = parts
                .find_map(|p| p.strip_prefix("model:"))
                .map(|m| m.replace('_', " "));
            Some(AdbDevice { serial, state, model })
        })
        .collect()
}

/// Make sure `127.0.0.1:port` on the phone reaches the same port here.
fn ensure_tunnel(program: &PathBuf, serial: &str, port: u16) -> Result<()> {
    let spec = format!("tcp:{port}");
    let list = adb(program, &["-s", serial, "reverse", "--list"])?;
    let wanted = format!("{spec} {spec}");
    if String::from_utf8_lossy(&list.stdout).contains(&wanted) {
        return Ok(());
    }
    adb(program, &["-s", serial, "reverse", &spec, &spec])?;
    info!("USB tunnel ready for {serial} on port {port}");
    Ok(())
}

fn poll(port: u16) -> UsbStatus {
    let Some(program) = find_adb() else {
        return UsbStatus::AdbMissing;
    };
    let devices = match adb(&program, &["devices", "-l"]) {
        Ok(out) => parse_devices(&String::from_utf8_lossy(&out.stdout)),
        Err(e) => return UsbStatus::AdbError(e.to_string()),
    };
    let mut tunnels = 0;
    for d in devices.iter().filter(|d| d.state == DeviceState::Authorized) {
        match ensure_tunnel(&program, &d.serial, port) {
            Ok(()) => tunnels += 1,
            Err(e) => warn!("USB tunnel for {} failed: {e}", d.serial),
        }
    }
    UsbStatus::Devices { devices, tunnels }
}

/// Start the background monitor. The returned value always holds the most
/// recent status.
pub fn spawn_monitor(port: u16, interval: Duration) -> Result<Arc<Mutex<UsbStatus>>> {
    let status = Arc::new(Mutex::new(UsbStatus::Starting));
    let shared = Arc::clone(&status);
    std::thread::Builder::new()
        .name("sidescreen-usb".into())
        .spawn(move || loop {
            let now = poll(port);
            if let Ok(mut s) = shared.lock() {
                if *s != now {
                    info!("USB status: {now:?}");
                    *s = now;
                }
            }
            std::thread::sleep(interval);
        })?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_list_with_daemon_noise() {
        let text = "* daemon not running; starting now at tcp:5037\n\
                    * daemon started successfully\n\
                    List of devices attached\n\
                    R58M123 device usb:1-1 product:x model:SM_G991B device:o1s transport_id:1\n\
                    emulator-5554 unauthorized transport_id:2\n\
                    ZY22 offline\n\n";
        let d = parse_devices(text);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].state, DeviceState::Authorized);
        assert_eq!(d[0].model.as_deref(), Some("SM G991B"));
        assert_eq!(d[1].state, DeviceState::Unauthorized);
        assert_eq!(d[2].state, DeviceState::Offline);
    }

    #[test]
    fn empty_list() {
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }
}
