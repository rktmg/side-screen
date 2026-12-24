//! USB transport: finds `adb`, watches for phones and keeps an
//! `adb reverse` tunnel open to each authorized one.
//!
//! adb can also reach phones over Wi-Fi. Those are never given a tunnel, and a
//! tunnel for SideScreen's port that already exists on one is removed.
//!
//! The host listens on 127.0.0.1 only, so nothing is reachable over Wi-Fi
//! or the local network.

use sidescreen_base::{bail, info, warn, Context, Result};
use std::path::{Path, PathBuf};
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

/// How adb reaches a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Usb,
    /// Wi-Fi, an emulator, or anything else adb does not report as USB.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub transport: Transport,
    pub state: DeviceState,
    pub model: Option<String>,
}

impl AdbDevice {
    /// Only these may be used: attached by cable and approved on the phone.
    pub fn is_usable(&self) -> bool {
        self.transport == Transport::Usb && self.state == DeviceState::Authorized
    }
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

fn adb(program: &Path, args: &[&str]) -> Result<Output> {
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
            let details: Vec<&str> = parts.collect();
            // adb prints the USB location ("usb:1-1") for cable connections
            // only. Anything without it is treated as not USB.
            let has_usb_path = details.iter().any(|p| p.strip_prefix("usb:").is_some_and(|l| !l.is_empty()));
            // Belt and braces: "address:port" and mDNS names are network serials.
            let network_serial = serial.contains(':') || serial.contains("._tcp");
            let transport = if has_usb_path && !network_serial { Transport::Usb } else { Transport::Other };
            let model = details
                .iter()
                .find_map(|p| p.strip_prefix("model:"))
                .map(|m| m.replace('_', " "));
            Some(AdbDevice { serial, transport, state, model })
        })
        .collect()
}

/// Does the device forward its `127.0.0.1:port` to anywhere on this Mac?
/// Lines look like `UsbFfs tcp:54321 tcp:54321`.
fn tunnel_target(program: &Path, serial: &str, port: u16) -> Result<Option<String>> {
    let spec = format!("tcp:{port}");
    let list = adb(program, &["-s", serial, "reverse", "--list"])?;
    Ok(String::from_utf8_lossy(&list.stdout).lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields[..] {
            [.., from, to] if from == spec => Some(to.to_string()),
            _ => None,
        }
    }))
}

/// Make sure `127.0.0.1:port` on the phone reaches the same port here.
fn ensure_tunnel(program: &Path, serial: &str, port: u16) -> Result<()> {
    let spec = format!("tcp:{port}");
    if tunnel_target(program, serial, port)?.as_deref() == Some(&spec) {
        return Ok(());
    }
    adb(program, &["-s", serial, "reverse", &spec, &spec])?;
    info!("USB tunnel ready for {serial} on port {port}");
    Ok(())
}

/// Close SideScreen's port on a device that is not attached by USB.
fn remove_tunnel(program: &Path, serial: &str, port: u16) -> Result<()> {
    if tunnel_target(program, serial, port)?.is_some() {
        adb(program, &["-s", serial, "reverse", "--remove", &format!("tcp:{port}")])?;
        warn!("Removed the tunnel of {serial}: it is not connected by USB");
    }
    Ok(())
}

/// Look at all devices once and set up or remove tunnels.
fn poll(program: &Path, port: u16) -> UsbStatus {
    let devices = match adb(program, &["devices", "-l"]) {
        Ok(out) => parse_devices(&String::from_utf8_lossy(&out.stdout)),
        Err(e) => return UsbStatus::AdbError(e.to_string()),
    };
    let mut tunnels = 0;
    for d in devices.iter().filter(|d| d.state == DeviceState::Authorized) {
        if d.is_usable() {
            match ensure_tunnel(program, &d.serial, port) {
                Ok(()) => tunnels += 1,
                Err(e) => warn!("USB tunnel for {} failed: {e}", d.serial),
            }
        } else if let Err(e) = remove_tunnel(program, &d.serial, port) {
            warn!("Closing the tunnel of {} failed: {e}", d.serial);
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
            let now = find_adb().map_or(UsbStatus::AdbMissing, |program| poll(&program, port));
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
        assert_eq!(d.iter().map(|d| d.is_usable()).collect::<Vec<_>>(), [true, false, false]);
    }

    fn only(line: &str) -> AdbDevice {
        parse_devices(&format!("List of devices attached\n{line}\n")).remove(0)
    }

    #[test]
    fn cable_connections_are_usb_on_linux_and_macos() {
        assert!(only("R58M device usb:3-2.1 product:x model:M device:d transport_id:1").is_usable());
        assert!(only("R58M device usb:336592896X product:x model:M device:d transport_id:1").is_usable());
    }

    #[test]
    fn network_devices_and_emulators_are_not_usb() {
        for line in [
            "192.168.1.23:5555 device product:x model:Pixel_6 device:oriole transport_id:3",
            "[fe80::1]:5555 device product:x model:P device:d transport_id:3",
            "adb-R58M-abc123._adb-tls-connect._tcp device product:x model:P device:d transport_id:4",
            "adb-R58M-abc123._adb-tls-connect._tcp. device product:x model:P device:d transport_id:4",
            "emulator-5554 device product:sdk model:sdk device:emu transport_id:5",
            // A network device cannot pass by carrying "usb" in its details.
            "192.168.1.23:5555 device usb:1-1 product:x model:P device:d transport_id:3",
            "10.0.0.2:5555 device product:usb:1-1 model:usb:1-1 device:d transport_id:3",
            "R58M device usb: product:x",
        ] {
            assert_eq!(only(line).transport, Transport::Other, "{line}");
        }
    }

    /// A stand-in for adb that logs its arguments and keeps tunnels in files.
    struct FakeAdb {
        dir: PathBuf,
    }
    impl FakeAdb {
        fn new(name: &str, devices: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("sidescreen-adb-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("devices"), format!("List of devices attached\n{devices}\n")).unwrap();
            let script = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo "$*" >> calls
[ "$1" = devices ] && exec cat devices
serial=$2; shift 3
case "$1" in
    --list) [ -f "tunnel-$serial" ] && echo "host-1 $(cat "tunnel-$serial")" ;;
    --remove) rm "tunnel-$serial" ;;
    *) echo "$1 $2" > "tunnel-$serial" ;;
esac
exit 0
"#;
            std::fs::write(dir.join("adb"), script).unwrap();
            std::fs::set_permissions(dir.join("adb"), std::fs::Permissions::from_mode(0o755)).unwrap();
            Self { dir }
        }
        fn poll(&self) -> UsbStatus {
            poll(&self.dir.join("adb"), 54321)
        }
        fn tunnel(&self, serial: &str) -> Option<String> {
            std::fs::read_to_string(self.dir.join(format!("tunnel-{serial}"))).ok()
        }
        fn calls(&self) -> String {
            std::fs::read_to_string(self.dir.join("calls")).unwrap()
        }
    }
    impl Drop for FakeAdb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const USB: &str = "R58M device usb:1-1 product:x model:SM_G991B device:o transport_id:1";
    const WIFI: &str = "192.168.1.23:5555 device product:x model:Pixel_6 device:oriole transport_id:2";

    #[test]
    fn usb_phone_gets_a_tunnel_once() {
        let adb = FakeAdb::new("usb", USB);
        for _ in 0..3 {
            assert!(matches!(adb.poll(), UsbStatus::Devices { tunnels: 1, .. }));
        }
        assert_eq!(adb.tunnel("R58M").unwrap().trim(), "tcp:54321 tcp:54321");
        assert_eq!(adb.calls().matches("reverse tcp:54321 tcp:54321").count(), 1);
    }

    #[test]
    fn wifi_phone_never_gets_a_tunnel() {
        let adb = FakeAdb::new("wifi", WIFI);
        assert!(matches!(adb.poll(), UsbStatus::Devices { tunnels: 0, .. }));
        assert_eq!(adb.tunnel("192.168.1.23:5555"), None);
        assert!(!adb.calls().contains("reverse tcp:"), "{}", adb.calls());
    }

    #[test]
    fn existing_tunnel_over_wifi_is_removed_and_usb_kept() {
        let adb = FakeAdb::new("both", &format!("{WIFI}\n{USB}"));
        std::fs::write(adb.dir.join("tunnel-192.168.1.23:5555"), "tcp:54321 tcp:54321").unwrap();
        assert!(matches!(adb.poll(), UsbStatus::Devices { tunnels: 1, .. }));
        assert_eq!(adb.tunnel("192.168.1.23:5555"), None);
        assert!(adb.tunnel("R58M").is_some());
    }

    #[test]
    fn other_ports_on_a_wifi_phone_are_left_alone() {
        let adb = FakeAdb::new("ports", WIFI);
        std::fs::write(adb.dir.join("tunnel-192.168.1.23:5555"), "tcp:8081 tcp:8081").unwrap();
        adb.poll();
        assert!(adb.tunnel("192.168.1.23:5555").is_some());
    }

    #[test]
    fn empty_list() {
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }
}
