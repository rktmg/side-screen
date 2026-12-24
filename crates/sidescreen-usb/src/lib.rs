//! USB transport: watches for phones and keeps an `adb reverse` tunnel open to
//! each authorized one.
//!
//! It talks to the adb server directly ([`server`]), which reports phones as
//! they come and go. The `adb` program is started only if no server is running.
//!
//! adb can also reach phones over Wi-Fi. Those are never given a tunnel, and a
//! tunnel for SideScreen's port that already exists on one is removed.
//!
//! The host listens on 127.0.0.1 only, so nothing is reachable over Wi-Fi
//! or the local network.

mod server;

use server::Server;
use sidescreen_base::{bail, info, warn, Context, Result};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

/// Parse a device list with details, as `adb devices -l` prints it below its
/// headline.
fn parse_devices(text: &str) -> Vec<AdbDevice> {
    text.lines()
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

/// Which address on this Mac the phone's `127.0.0.1:port` leads to, if any.
/// Lines look like `UsbFfs tcp:54321 tcp:54321`.
fn tunnel_target(server: &Server, serial: &str, port: u16) -> Result<Option<String>> {
    let spec = format!("tcp:{port}");
    Ok(server.reverse_list(serial)?.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields[..] {
            [.., from, to] if from == spec => Some(to.to_string()),
            _ => None,
        }
    }))
}

/// Make sure `127.0.0.1:port` on the phone reaches the same port here.
fn ensure_tunnel(server: &Server, serial: &str, port: u16) -> Result<()> {
    let spec = format!("tcp:{port}");
    if tunnel_target(server, serial, port)?.as_deref() == Some(&spec) {
        return Ok(());
    }
    server.reverse(serial, &format!("forward:{spec};{spec}"))?;
    info!("USB tunnel ready for {serial} on port {port}");
    Ok(())
}

/// Close SideScreen's port on a device that is not attached by USB.
fn remove_tunnel(server: &Server, serial: &str, port: u16) -> Result<()> {
    if tunnel_target(server, serial, port)?.is_some() {
        server.reverse(serial, &format!("killforward:tcp:{port}"))?;
        warn!("Removed the tunnel of {serial}: it is not connected by USB");
    }
    Ok(())
}

/// Set up or remove tunnels. Returns how many work, and whether all could be
/// dealt with.
fn update_tunnels(server: &Server, devices: &[AdbDevice], port: u16) -> (usize, bool) {
    let (mut tunnels, mut all_done) = (0, true);
    for d in devices.iter().filter(|d| d.state == DeviceState::Authorized) {
        let result = if d.is_usable() {
            ensure_tunnel(server, &d.serial, port).map(|()| tunnels += 1)
        } else {
            remove_tunnel(server, &d.serial, port)
        };
        if let Err(e) = result {
            warn!("USB tunnel for {}: {e}", d.serial);
            all_done = false;
        }
    }
    (tunnels, all_done)
}

// ── Monitor ───────────────────────────────────────────────────────────────

/// Look after the tunnels this often even if nothing changes, in case another
/// program removed one. This only talks to the running adb server.
const CHECK_EVERY: Duration = Duration::from_secs(30);
/// A phone that was just plugged in may need a moment.
const RETRY_TUNNELS: Duration = Duration::from_secs(1);
/// Pauses between attempts to start the adb server.
const RESTART_PAUSES: [Duration; 4] =
    [Duration::from_millis(500), Duration::from_secs(3), Duration::from_secs(10), Duration::from_secs(30)];

type Report<'a> = &'a mut dyn FnMut(UsbStatus);

/// Follow the adb server's messages until it ends. adb reports every change by
/// itself, so nothing is polled and no program is started.
fn follow(server: &Server, port: u16, report: Report) -> Result<()> {
    let mut changes = server.track()?;
    // The server first sends the current state, then one message per change.
    let mut wait = CHECK_EVERY;
    loop {
        if changes.wait(wait)? {
            // Several changes in a row need only one look.
            while changes.wait(Duration::from_millis(1))? {}
        }
        let devices = parse_devices(&server.devices()?);
        let (tunnels, all_done) = update_tunnels(server, &devices, port);
        report(UsbStatus::Devices { devices, tunnels });
        wait = if all_done { CHECK_EVERY } else { RETRY_TUNNELS };
    }
}

fn monitor(server: &Server, port: u16, report: Report) -> ! {
    let mut failures = 0;
    loop {
        let mut connected = false;
        let end = follow(server, port, &mut |s| {
            connected = true;
            report(s);
        });
        if connected {
            info!("adb server ended");
            failures = 0;
        }
        // Only now is a program started, and only if no server is running.
        if !server.is_running() {
            match find_adb() {
                None => report(UsbStatus::AdbMissing),
                Some(program) => {
                    if let Err(e) = start_server(&program) {
                        warn!("{e}");
                        report(UsbStatus::AdbError(e.to_string()));
                    }
                }
            }
        } else if let (Err(e), false) = (end, connected) {
            report(UsbStatus::AdbError(e.to_string()));
        }
        std::thread::sleep(RESTART_PAUSES[failures.min(RESTART_PAUSES.len() - 1)]);
        failures += 1;
    }
}

fn start_server(program: &Path) -> Result<()> {
    info!("Starting the adb server");
    let out = Command::new(program).arg("start-server").stdin(Stdio::null()).output().context("cannot run adb")?;
    if !out.status.success() {
        bail!("adb start-server: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Start the background monitor. The returned value always holds the most
/// recent status.
pub fn spawn_monitor(port: u16) -> Result<Arc<Mutex<UsbStatus>>> {
    let status = Arc::new(Mutex::new(UsbStatus::Starting));
    let shared = Arc::clone(&status);
    std::thread::Builder::new().name("sidescreen-usb".into()).spawn(move || {
        monitor(&Server::local(), port, &mut |now| {
            let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
            if *s != now {
                info!("USB status: {now:?}");
                *s = now;
            }
        })
    })?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_device_list() {
        let text = "R58M123                device usb:1-1 product:x model:SM_G991B device:o1s transport_id:1\n\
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
        parse_devices(&format!("{line}\n")).remove(0)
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

    const USB: &str = "R58M device usb:1-1 product:x model:SM_G991B device:o transport_id:1";
    const WIFI: &str = "192.168.1.23:5555 device product:x model:Pixel_6 device:oriole transport_id:2";

    use server::fake::FakeServer;

    /// One look at the devices.
    fn look(adb: &FakeServer) -> (usize, bool) {
        let server = adb.server();
        update_tunnels(&server, &parse_devices(&server.devices().unwrap()), 54321)
    }

    #[test]
    fn usb_phone_gets_a_tunnel_once() {
        let adb = FakeServer::new(USB);
        for _ in 0..3 {
            assert_eq!(look(&adb), (1, true));
        }
        assert_eq!(adb.tunnel("R58M").as_deref(), Some("tcp:54321 tcp:54321"));
        assert_eq!(adb.calls().iter().filter(|c| c.contains("reverse:forward")).count(), 1);
    }

    #[test]
    fn wifi_phone_never_gets_a_tunnel() {
        let adb = FakeServer::new(WIFI);
        assert_eq!(look(&adb), (0, true));
        assert_eq!(adb.tunnel("192.168.1.23:5555"), None);
        assert!(!adb.calls().iter().any(|c| c.contains("forward:tcp")), "{:?}", adb.calls());
    }

    #[test]
    fn existing_tunnel_over_wifi_is_removed_and_usb_kept() {
        let adb = FakeServer::new(&format!("{WIFI}\n{USB}"));
        adb.set_tunnel("192.168.1.23:5555", "tcp:54321 tcp:54321");
        assert_eq!(look(&adb), (1, true));
        assert_eq!(adb.tunnel("192.168.1.23:5555"), None);
        assert!(adb.tunnel("R58M").is_some());
    }

    #[test]
    fn other_ports_on_a_wifi_phone_are_left_alone() {
        let adb = FakeServer::new(WIFI);
        adb.set_tunnel("192.168.1.23:5555", "tcp:8081 tcp:8081");
        look(&adb);
        assert!(adb.tunnel("192.168.1.23:5555").is_some());
    }

    #[test]
    fn a_tunnel_that_leads_elsewhere_is_replaced() {
        let adb = FakeServer::new(USB);
        adb.set_tunnel("R58M", "tcp:54321 tcp:9999");
        assert_eq!(look(&adb), (1, true));
        assert_eq!(adb.tunnel("R58M").as_deref(), Some("tcp:54321 tcp:54321"));
    }

    #[test]
    fn empty_list() {
        assert!(parse_devices("").is_empty());
        assert!(parse_devices("\n\n").is_empty());
    }

    /// Plugging in and out is noticed at once, without asking again and again.
    #[test]
    fn changes_are_reported_as_they_happen() {
        let adb = FakeServer::new("");
        let server = adb.server();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = follow(&server, 54321, &mut |s| { let _ = tx.send(s); });
        });
        let tunnels = || match rx.recv_timeout(Duration::from_secs(5)).expect("a report") {
            UsbStatus::Devices { devices, tunnels } => (devices.len(), tunnels),
            other => panic!("{other:?}"),
        };
        assert_eq!(tunnels(), (0, 0));
        for _ in 0..3 {
            let started = std::time::Instant::now();
            adb.set_devices(&USB.replace(" device ", " unauthorized "));
            assert_eq!(tunnels(), (1, 0));
            adb.set_devices(USB);
            assert_eq!(tunnels(), (1, 1));
            adb.set_devices("");
            assert_eq!(tunnels(), (0, 0));
            assert!(started.elapsed() < Duration::from_secs(1));
        }
        let quiet = adb.calls().len();
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(adb.calls().len(), quiet, "nothing may be asked while nothing changes");
    }

    /// Right after plugging in, adb can refuse for a moment.
    #[test]
    fn a_failed_tunnel_is_tried_again() {
        let adb = FakeServer::new(USB);
        adb.fail_next(2);
        let server = adb.server();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = follow(&server, 54321, &mut |s| { let _ = tx.send(s); });
        });
        let mut last = 0;
        for _ in 0..5 {
            if let UsbStatus::Devices { tunnels, .. } = rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                last = tunnels;
            }
            if last == 1 { break; }
        }
        assert_eq!(last, 1);
    }

    #[test]
    fn a_server_that_ends_is_noticed() {
        let adb = FakeServer::new(USB);
        let server = adb.server();
        assert!(server.is_running());
        let t = std::thread::spawn(move || follow(&server, 54321, &mut |_| {}).is_err());
        std::thread::sleep(Duration::from_millis(200));
        adb.stop();
        assert!(t.join().unwrap());
    }

    /// Against the real program: `cargo test -p sidescreen-usb -- --ignored`.
    /// Restarts the adb server of the current user. `ADB_TEST_SERIAL` names a
    /// connected device whose tunnel for port 54999 may be changed.
    #[test]
    #[ignore = "needs adb and restarts its server"]
    fn with_the_real_adb_server() {
        let adb = find_adb().expect("adb");
        let run = |arg: &str| assert!(Command::new(&adb).arg(arg).output().unwrap().status.success());
        run("kill-server");
        let server = Server::local();
        assert!(!server.is_running());
        start_server(&adb).unwrap();
        assert!(server.is_running());
        if let Ok(serial) = std::env::var("ADB_TEST_SERIAL") {
            run_connect(&adb, &serial);
            let devices = parse_devices(&server.devices().unwrap());
            println!("{devices:?}");
            assert!(devices.iter().any(|d| d.serial == serial && d.state == DeviceState::Authorized));
            ensure_tunnel(&server, &serial, 54999).unwrap();
            assert_eq!(tunnel_target(&server, &serial, 54999).unwrap().as_deref(), Some("tcp:54999"));
            ensure_tunnel(&server, &serial, 54999).unwrap();
            remove_tunnel(&server, &serial, 54999).unwrap();
            assert_eq!(tunnel_target(&server, &serial, 54999).unwrap(), None);
        }
        assert!(server.reverse_list("no-such-device").unwrap_err().to_string().contains("not found"));

        // The monitor starts the server when it is gone.
        let status = spawn_monitor(54999).unwrap();
        let ready = || matches!(*status.lock().unwrap(), UsbStatus::Devices { .. });
        let wait = |what: &str, ok: &dyn Fn() -> bool| {
            let t = std::time::Instant::now();
            while !ok() {
                assert!(t.elapsed() < Duration::from_secs(20), "{what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait("first status", &ready);
        run("kill-server");
        wait("the server is started again", &|| server.is_running());
    }

    fn run_connect(adb: &Path, serial: &str) {
        let out = Command::new(adb).args(["connect", serial]).output().unwrap();
        println!("{}", String::from_utf8_lossy(&out.stdout));
        std::thread::sleep(Duration::from_millis(500));
    }
}
