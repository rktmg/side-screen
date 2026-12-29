//! Sound and display wishes over the real, encrypted connection.

mod common;

use common::*;
use sidescreen_audio::{Packet, CHANNELS, PACKET_FRAMES};
use sidescreen_base::{bail, Result};
use sidescreen_protocol::{AudioState, DisplayMode, DisplayState, StreamLimit, VideoConfig, Wishes};
use sidescreen_security::{Identity, TrustStore};
use sidescreen_session::client::{Event, Problem, Remote, VideoSink};
use sidescreen_session::host::{
    ActiveDevice, AudioOutput, AudioStream, InputSink, Platform, Restart, Security, VideoOutput, VideoStream,
};
use sidescreen_video::{Codec, CodecConfig, EncodedFrame, VideoFormat};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// What the fake Mac was asked to do.
#[derive(Default)]
struct Log {
    wishes: Mutex<Vec<Wishes>>,
    videos: AtomicUsize,
    captures: AtomicUsize,
    running: AtomicUsize,
    /// The next capture cannot start.
    refuse: AtomicBool,
    /// Make the running capture give up.
    fail: AtomicBool,
    /// Deliver sound as fast as possible.
    flood: AtomicBool,
    /// Videos started and stopped, in order.
    video_events: Mutex<Vec<&'static str>>,
}

struct SoundMac(Arc<Log>);

struct Running(Arc<AtomicBool>);
impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
struct Video(VideoOutput, Wishes, Arc<Log>);
impl Drop for Video {
    fn drop(&mut self) {
        self.2.video_events.lock().unwrap().push("stop");
    }
}
impl VideoStream for Video {
    fn format(&self) -> VideoFormat {
        FORMAT
    }
    fn request_keyframe(&self) {
        let out = &self.0;
        out.codec_config(CodecConfig { codec: Codec::H264, data: PARAMS.to_vec() });
        out.frame(EncodedFrame { timestamp_micros: 1, sequence: 1, keyframe: true, format: FORMAT, bytes: vec![0; 100] });
    }
    fn display(&self) -> Option<DisplayState> {
        let (width, height) = if self.1.desktop == (0, 0) { (1280, 720) } else { self.1.desktop };
        Some(DisplayState { extended: self.1.mode == DisplayMode::Extend, width, height, fps: 60, note: String::new() })
    }
}

/// The first field stops the thread when dropped.
struct Capture(#[allow(dead_code)] Running, Arc<Log>);
impl AudioStream for Capture {}
impl Drop for Capture {
    fn drop(&mut self) {
        self.1.running.fetch_sub(1, Ordering::AcqRel);
    }
}

struct NoInput;
impl InputSink for NoInput {
    fn inject(&mut self, _: &sidescreen_protocol::InputEvent) {}
}

impl Platform for SoundMac {
    fn host_name(&self) -> String {
        "Test Mac".into()
    }
    fn start(&self, out: VideoOutput, _: StreamLimit) -> Result<Box<dyn VideoStream>> {
        self.0.videos.fetch_add(1, Ordering::AcqRel);
        let wishes = self.0.wishes.lock().unwrap().last().copied().unwrap_or_default();
        self.0.video_events.lock().unwrap().push("start");
        Ok(Box::new(Video(out, wishes, Arc::clone(&self.0))))
    }
    fn input(&self) -> Box<dyn InputSink> {
        Box::new(NoInput)
    }
    fn wishes(&self, wishes: &Wishes) {
        self.0.wishes.lock().unwrap().push(*wishes);
    }
    fn audio(&self, out: AudioOutput) -> Result<Box<dyn AudioStream>> {
        if self.0.refuse.load(Ordering::Acquire) {
            bail!("no sound on this Mac");
        }
        self.0.captures.fetch_add(1, Ordering::AcqRel);
        self.0.running.fetch_add(1, Ordering::AcqRel);
        let stop = Arc::new(AtomicBool::new(false));
        let (s, log) = (Arc::clone(&stop), Arc::clone(&self.0));
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !s.load(Ordering::Acquire) {
                if log.fail.swap(false, Ordering::AcqRel) {
                    out.failed("the audio device went away".into());
                    return;
                }
                out.packet(Packet { timestamp_micros: n * 10_000, samples: vec![7; PACKET_FRAMES * CHANNELS] });
                n += 1;
                if !log.flood.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });
        Ok(Box::new(Capture(Running(stop), Arc::clone(&self.0))))
    }
}

fn mac() -> (SocketAddr, Arc<Security>, Arc<Log>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let security = Arc::new(Security::new(Identity::generate(), TrustStore::in_memory()));
    let log = Arc::new(Log::default());
    serve_on(listener, SoundMac(Arc::clone(&log)), Arc::clone(&security), Arc::new(ActiveDevice::default()), Restart::default());
    (addr, security, log)
}

#[derive(Debug, PartialEq)]
enum Heard {
    Sound(Packet),
    State(AudioState),
    Display(DisplayState),
}

struct Phone(mpsc::Sender<Heard>);
impl VideoSink for Phone {
    fn configure(&mut self, _: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> {
        Ok(())
    }
    fn sound(&mut self, packet: Packet) {
        let _ = self.0.send(Heard::Sound(packet));
    }
}

/// Connect with these wishes and let `script` drive.
struct Leaving(Remote);
impl Drop for Leaving {
    fn drop(&mut self) {
        self.0.disconnect();
    }
}

fn session(addr: SocketAddr, security: &Security, first: Wishes, script: impl FnOnce(&Remote, &mpsc::Receiver<Heard>) + Send + 'static) {
    let conn = dial(addr, &trusted(security, "phone")).unwrap();
    conn.remote.wishes(first);
    conn.remote.start();
    let remote = conn.remote.clone();
    let (tx, rx) = mpsc::channel();
    let driver = std::thread::spawn(move || {
        // Also when the script fails, or the test would hang instead.
        let remote = Leaving(remote);
        script(&remote.0, &rx);
    });
    let events = tx.clone();
    conn.run(&mut Phone(tx), &mut |e| {
        let _ = match e {
            Event::Sound(s) => events.send(Heard::State(s)),
            Event::Display(d) => events.send(Heard::Display(d)),
            _ => Ok(()),
        };
    })
    .unwrap();
    driver.join().unwrap();
}

fn until(rx: &mpsc::Receiver<Heard>, what: &str, wanted: impl Fn(&Heard) -> bool) -> Heard {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let heard = rx.recv_timeout(end.saturating_duration_since(Instant::now())).unwrap_or_else(|_| panic!("never heard: {what}"));
        if wanted(&heard) {
            return heard;
        }
    }
}

fn state(capturing: bool) -> impl Fn(&Heard) -> bool {
    move |h| matches!(h, Heard::State(s) if s.capturing == capturing)
}
fn is_sound(h: &Heard) -> bool {
    matches!(h, Heard::Sound(_))
}
const SOUND: Wishes = Wishes { audio: true, mode: DisplayMode::Mac, desktop: (0, 0), fps: 0 };

#[test]
fn sound_starts_stops_and_starts_again_without_touching_the_picture() {
    let (addr, security, log) = mac();
    let seen = Arc::clone(&log);
    session(addr, &security, SOUND, move |remote, rx| {
        until(rx, "capturing", state(true));
        let Heard::Sound(p) = until(rx, "sound", is_sound) else { unreachable!() };
        assert_eq!(p.samples, vec![7; PACKET_FRAMES * CHANNELS]);
        remote.wishes(Wishes { audio: false, ..SOUND });
        until(rx, "stopped", state(false));
        eventually("the capture ends", || seen.running.load(Ordering::Acquire) == 0);
        remote.wishes(SOUND);
        until(rx, "capturing again", state(true));
        until(rx, "sound again", is_sound);
        assert_eq!((seen.captures.load(Ordering::Acquire), seen.videos.load(Ordering::Acquire)), (2, 1));
    });
    eventually("nothing runs after the phone left", || log.running.load(Ordering::Acquire) == 0);
    eventually("the wishes are forgotten", || log.wishes.lock().unwrap().last() == Some(&Wishes::default()));
}

#[test]
fn without_the_wish_no_sound_is_captured() {
    let (addr, security, log) = mac();
    session(addr, &security, Wishes::default(), |_, rx| {
        until(rx, "display", |h| matches!(h, Heard::Display(_)));
        std::thread::sleep(Duration::from_millis(200));
        assert!(rx.try_iter().all(|h| !matches!(h, Heard::Sound(_) | Heard::State(_))));
    });
    assert_eq!(log.captures.load(Ordering::Acquire), 0);
}

#[test]
fn a_capture_that_cannot_start_or_breaks_is_said_and_the_picture_goes_on() {
    let (addr, security, log) = mac();
    log.refuse.store(true, Ordering::Release);
    let l = Arc::clone(&log);
    session(addr, &security, SOUND, move |remote, rx| {
        let Heard::State(s) = until(rx, "refused", state(false)) else { unreachable!() };
        assert_eq!(s.reason, "no sound on this Mac");
        // Asking again tries again.
        l.refuse.store(false, Ordering::Release);
        remote.wishes(Wishes { audio: false, ..SOUND });
        remote.wishes(SOUND);
        until(rx, "capturing", state(true));
        l.fail.store(true, Ordering::Release);
        let Heard::State(s) = until(rx, "broke", state(false)) else { unreachable!() };
        assert_eq!(s.reason, "the audio device went away");
        eventually("released", || l.running.load(Ordering::Acquire) == 0);
        assert_eq!(l.videos.load(Ordering::Acquire), 1);
        // What broke is tried again by itself, after a pause.
        until(rx, "capturing again", state(true));
        until(rx, "heard again", is_sound);
        assert_eq!(l.captures.load(Ordering::Acquire), 2);
    });
}

#[test]
fn a_new_start_of_the_picture_tries_a_refused_capture_again() {
    let (addr, security, log) = mac();
    log.refuse.store(true, Ordering::Release);
    let l = Arc::clone(&log);
    session(addr, &security, SOUND, move |remote, rx| {
        until(rx, "refused", state(false));
        l.refuse.store(false, Ordering::Release);
        remote.wishes(Wishes { mode: DisplayMode::Extend, ..SOUND });
        until(rx, "capturing", state(true));
    });
}

#[test]
fn a_flood_of_sound_neither_grows_nor_ends_the_connection() {
    let (addr, security, log) = mac();
    log.flood.store(true, Ordering::Release);
    session(addr, &security, SOUND, |remote, rx| {
        let end = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < end {
            let _ = rx.recv_timeout(Duration::from_millis(100));
        }
        // Still answers.
        remote.wishes(Wishes { audio: false, ..SOUND });
        until(rx, "stopped", state(false));
    });
}

#[test]
fn another_mode_or_desktop_starts_the_picture_anew_and_keeps_the_sound() {
    let (addr, security, log) = mac();
    let l = Arc::clone(&log);
    session(addr, &security, SOUND, move |remote, rx| {
        until(rx, "first", |h| matches!(h, Heard::Display(d) if !d.extended));
        remote.wishes(Wishes { mode: DisplayMode::Extend, desktop: (1080, 1920), fps: 30, ..SOUND });
        until(rx, "extended", |h| matches!(h, Heard::Display(d) if d.extended && (d.width, d.height) == (1080, 1920)));
        until(rx, "sound goes on", is_sound);
        assert_eq!((l.videos.load(Ordering::Acquire), l.captures.load(Ordering::Acquire)), (2, 1));
    });
}

/// The Mac removes the extended display when it starts the mirrored video, so
/// the video that read it must be gone by then. It must also learn that the
/// phone has left.
#[test]
fn the_old_video_has_stopped_before_the_next_one_starts() {
    let (addr, security, log) = mac();
    session(addr, &security, Wishes { mode: DisplayMode::Extend, ..SOUND }, |remote, rx| {
        until(rx, "extended", |h| matches!(h, Heard::Display(d) if d.extended));
        remote.wishes(Wishes { mode: DisplayMode::Mirror, ..SOUND });
        until(rx, "mirrored", |h| matches!(h, Heard::Display(d) if !d.extended));
        remote.wishes(Wishes { mode: DisplayMode::Extend, ..SOUND });
        until(rx, "extended again", |h| matches!(h, Heard::Display(d) if d.extended));
    });
    eventually("told that the phone left", || log.wishes.lock().unwrap().last() == Some(&Wishes::default()));
    assert_eq!(*log.video_events.lock().unwrap(), ["start", "stop", "start", "stop", "start", "stop"]);
}

/// Every connection starts from nothing, as after a cable or a sleeping Mac.
#[test]
fn sound_comes_back_on_every_new_connection() {
    let (addr, security, log) = mac();
    for _ in 0..5 {
        session(addr, &security, SOUND, |_, rx| {
            until(rx, "sound", is_sound);
        });
        eventually("released", || log.running.load(Ordering::Acquire) == 0);
    }
    assert_eq!(log.captures.load(Ordering::Acquire), 5);
}

/// A decoder that cannot be set up, or that takes no picture.
struct Broken {
    setup: bool,
    tries: usize,
}
impl VideoSink for Broken {
    fn configure(&mut self, _: &VideoConfig, _: Codec, _: &[u8]) -> Result<()> {
        self.tries += 1;
        if self.setup {
            return Ok(());
        }
        bail!("video decoder setup failed: -10000");
    }
    fn decode(&mut self, _: &[u8], _: u64, _: bool) -> Result<()> {
        bail!("decoder error");
    }
}

/// How a session with this decoder ends, and the pictures that were announced.
fn ends_with(setup: bool) -> (Problem, Vec<(u32, u32)>, usize) {
    let mut sink = Broken { setup, tries: 0 };
    let (addr, security, _) = mac();
    let conn = dial(addr, &trusted(&security, "phone")).unwrap();
    conn.remote.start();
    let remote = conn.remote.clone();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        remote.disconnect();
    });
    let mut announced = Vec::new();
    let failure = conn
        .run(&mut sink, &mut |e| {
            if let Event::Picture { width, height } = e {
                announced.push((width, height));
            }
        })
        .expect_err("a decoder that cannot play must end the connection");
    drop(watchdog);
    (failure.problem, announced, sink.tries)
}

#[test]
fn a_decoder_that_cannot_be_set_up_is_blamed_on_the_picture_at_any_size() {
    let size = (FORMAT.width, FORMAT.height);
    assert!(size.0 <= 1920 && size.1 <= 1080, "an ordinary size");
    assert_eq!(ends_with(false), (Problem::Picture, vec![size], 1));
}

#[test]
fn a_decoder_that_takes_no_picture_is_blamed_on_the_picture_after_a_few_tries() {
    let size = (FORMAT.width, FORMAT.height);
    assert_eq!(ends_with(true), (Problem::Picture, vec![size], 3), "set up anew twice before giving up");
}
