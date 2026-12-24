//! Talks to the adb server, which runs on this computer and owns the USB
//! connections to all phones.
//!
//! The protocol is public (`SERVICES.TXT` and `OVERVIEW.TXT` in adb's source).
//! A request is its length as four hex digits followed by the text. The answer
//! begins with `OKAY`, or with `FAIL` and a reason. Longer texts come with
//! their length in front, too.

use sidescreen_base::{bail, Context, Result};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const DEFAULT_PORT: u16 = 5037;
/// The server is on this computer: it answers at once or not at all. Talking
/// to a phone may take it a little longer.
const TIMEOUT: Duration = Duration::from_secs(5);

pub struct Server(SocketAddr);

/// Reports that something about the connected devices changed.
pub struct Changes(TcpStream);

fn send(s: &mut TcpStream, service: &str) -> Result<()> {
    s.write_all(format!("{:04x}{service}", service.len()).as_bytes())?;
    expect_okay(s, service)
}

fn expect_okay(s: &mut TcpStream, service: &str) -> Result<()> {
    let mut status = [0; 4];
    s.read_exact(&mut status).context(service)?;
    match &status {
        b"OKAY" => Ok(()),
        b"FAIL" => bail!("{service}: {}", read_text(s).unwrap_or_else(|_| "failed".into())),
        _ => bail!("{service}: this is not an adb server"),
    }
}

/// Four hex digits, then as many bytes.
fn read_text(s: &mut TcpStream) -> Result<String> {
    let mut length = [0; 4];
    s.read_exact(&mut length)?;
    let length = std::str::from_utf8(&length).ok().and_then(|l| usize::from_str_radix(l, 16).ok()).context("adb: bad length")?;
    let mut text = vec![0; length];
    s.read_exact(&mut text)?;
    Ok(String::from_utf8_lossy(&text).into_owned())
}

impl Server {
    /// The usual address, or the port that adb itself was told to use.
    pub fn local() -> Self {
        let port = std::env::var("ANDROID_ADB_SERVER_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
        Self::at(port)
    }

    fn at(port: u16) -> Self {
        Self((Ipv4Addr::LOCALHOST, port).into())
    }

    fn connect(&self) -> Result<TcpStream> {
        let s = TcpStream::connect_timeout(&self.0, TIMEOUT).context("adb server")?;
        s.set_read_timeout(Some(TIMEOUT))?;
        s.set_write_timeout(Some(TIMEOUT))?;
        s.set_nodelay(true)?;
        Ok(s)
    }

    pub fn is_running(&self) -> bool {
        self.connect().is_ok()
    }

    pub fn track(&self) -> Result<Changes> {
        let mut s = self.connect()?;
        send(&mut s, "host:track-devices")?;
        Ok(Changes(s))
    }

    /// All devices with details, one per line.
    pub fn devices(&self) -> Result<String> {
        let mut s = self.connect()?;
        send(&mut s, "host:devices-l")?;
        read_text(&mut s)
    }

    /// Speak to one phone. Its serial number comes from [`devices`](Self::devices).
    fn phone(&self, serial: &str) -> Result<TcpStream> {
        let mut s = self.connect()?;
        send(&mut s, &format!("host:transport:{serial}"))?;
        Ok(s)
    }

    pub fn reverse_list(&self, serial: &str) -> Result<String> {
        let mut s = self.phone(serial)?;
        send(&mut s, "reverse:list-forward")?;
        read_text(&mut s)
    }

    /// `forward:<from>;<to>` or `killforward:<from>`
    pub fn reverse(&self, serial: &str, command: &str) -> Result<()> {
        let service = format!("reverse:{command}");
        let mut s = self.phone(serial)?;
        send(&mut s, &service)?; // the phone received it
        expect_okay(&mut s, &service) // and did it
    }
}

impl Changes {
    /// Wait for a change. False if there was none in this time.
    pub fn wait(&mut self, time: Duration) -> Result<bool> {
        // Peek first: a time-out in the middle of a message would lose data.
        self.0.set_read_timeout(Some(time))?;
        match self.0.peek(&mut [0]) {
            Ok(0) => bail!("the adb server ended"),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => return Ok(false),
            Err(e) => return Err(e).context("adb server"),
        }
        self.0.set_read_timeout(Some(TIMEOUT))?;
        read_text(&mut self.0)?; // lacks the details; they are asked for separately
        Ok(true)
    }
}

#[cfg(test)]
pub mod fake {
    //! An adb server without phones, for tests.

    use super::*;
    use std::collections::HashMap;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct State {
        devices: String,
        tunnels: HashMap<String, String>,
        calls: Vec<String>,
        followers: Vec<TcpStream>,
        failures: u32,
        stopped: bool,
    }

    pub struct FakeServer {
        port: u16,
        state: Arc<Mutex<State>>,
    }

    fn text(t: &str) -> Vec<u8> {
        format!("{:04x}{t}", t.len()).into_bytes()
    }

    impl FakeServer {
        pub fn new(devices: &str) -> Self {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let state = Arc::new(Mutex::new(State { devices: devices.into(), ..State::default() }));
            let shared = Arc::clone(&state);
            std::thread::spawn(move || {
                for s in l.incoming() {
                    if shared.lock().unwrap().stopped { return; }
                    let _ = Self::serve(s.unwrap(), &shared);
                }
            });
            Self { port, state }
        }

        fn serve(mut s: TcpStream, state: &Mutex<State>) -> Result<()> {
            let mut phone = String::new();
            loop {
                let service = read_text(&mut s)?;
                let mut st = state.lock().unwrap();
                st.calls.push(service.clone());
                if let Some(serial) = service.strip_prefix("host:transport:") {
                    phone = serial.into();
                    s.write_all(b"OKAY")?;
                    continue;
                }
                match service.as_str() {
                    "host:track-devices" => {
                        s.write_all(b"OKAY")?;
                        s.write_all(&text("short list"))?;
                        st.followers.push(s);
                        return Ok(());
                    }
                    "host:devices-l" => s.write_all(&[b"OKAY".to_vec(), text(&st.devices)].concat())?,
                    _ if st.failures > 0 => {
                        st.failures -= 1;
                        s.write_all(&[b"FAIL".to_vec(), text("closed")].concat())?;
                    }
                    "reverse:list-forward" => {
                        let list = st.tunnels.get(&phone).map(|t| format!("UsbFfs {t}\n")).unwrap_or_default();
                        s.write_all(&[b"OKAY".to_vec(), text(&list)].concat())?;
                    }
                    other => {
                        if let Some(t) = other.strip_prefix("reverse:forward:") {
                            st.tunnels.insert(phone.clone(), t.replace(';', " "));
                        } else if other.starts_with("reverse:killforward:") {
                            st.tunnels.remove(&phone);
                        } else {
                            panic!("unknown service {other}");
                        }
                        s.write_all(b"OKAYOKAY")?;
                    }
                }
                return Ok(());
            }
        }

        pub fn server(&self) -> Server {
            Server::at(self.port)
        }
        pub fn set_devices(&self, devices: &str) {
            let mut st = self.state.lock().unwrap();
            st.devices = devices.into();
            for f in &mut st.followers {
                let _ = f.write_all(&text("short list"));
            }
        }
        pub fn tunnel(&self, serial: &str) -> Option<String> {
            self.state.lock().unwrap().tunnels.get(serial).cloned()
        }
        pub fn set_tunnel(&self, serial: &str, t: &str) {
            self.state.lock().unwrap().tunnels.insert(serial.into(), t.into());
        }
        pub fn calls(&self) -> Vec<String> {
            self.state.lock().unwrap().calls.clone()
        }
        pub fn fail_next(&self, n: u32) {
            self.state.lock().unwrap().failures = n;
        }
        pub fn stop(&self) {
            let mut st = self.state.lock().unwrap();
            st.stopped = true;
            st.followers.clear();
        }
    }
}
