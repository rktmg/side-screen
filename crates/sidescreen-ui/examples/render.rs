//! Render every screen to PPM files, for comparing with real screenshots:
//!
//! `cargo run --example render -- <font.ttf> <dir> [width height [density [font-scale [left top right bottom]]]]`
//!
//! Also writes `positions.txt` with the middle of the buttons a test taps on.
//! `RENDER_NUMBER` is the number to compare, `RENDER_MAC` the Mac's name.
//! `RENDER_SHOWN` (like `1920x1080@30`) and `RENDER_SOUND=playing` say what a
//! connected Mac shows and sends.
use sidescreen_core::phone::{Change, PhoneSettings, Resolution, Rotation, Scaling, ScreenMode};
use sidescreen_input::Placement;
use sidescreen_ui::{About, Button, Canvas, Font, Mac, Metrics, Missing, Page, Rect, Shown, Sound, Status, Tone, TrustedMac, Ui};
use std::time::{Duration, Instant};

const VIDEO: (u32, u32) = (1920, 1080);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, font, dir, numbers @ ..] = &args[..] else {
        panic!("usage: render <font.ttf> <output dir> [width height [density [font-scale [insets]]]]")
    };
    let fonts = std::cell::RefCell::new(Font::load(&[font.as_str()]).expect("usable font"));
    let n: Vec<f32> = numbers.iter().map(|s| s.parse().expect("number")).collect();
    let get = |i: usize, default: f32| n.get(i).copied().unwrap_or(default);
    let (w, h) = (get(0, 2400.0) as usize, get(1, 1080.0) as usize);
    let metrics = Metrics {
        density: get(2, 2.625),
        font_scale: get(3, 1.0),
        insets: [get(4, 0.0), get(5, 0.0), get(6, 0.0), get(7, 0.0)],
    };
    let env = |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    let (name, number) = (env("RENDER_MAC", "Test Mac"), env("RENDER_NUMBER", "482913"));
    let name = name.as_str();
    let place = |fill| {
        let p = Placement::new(fill, VIDEO.0, VIDEO.1, w as u32, h as u32).expect("screen size");
        Rect::new(p.x, p.y, p.w, p.h)
    };

    // What the app reports about itself and the phone; the test says what to expect.
    let about = About {
        version: env!("CARGO_PKG_VERSION").into(),
        build: env("RENDER_BUILD", "Local build"),
        android: env("RENDER_ANDROID", "9 (API 28)"),
        phone: env("RENDER_PHONE", "Pixel 6"),
    };
    let key = env("RENDER_KEY", "1a2b3c4d");
    let since = Some(env("RENDER_SINCE", "25 Dec 2026")).filter(|s| !s.is_empty());

    let shown = std::env::var("RENDER_SHOWN").ok().and_then(|s| {
        let (size, fps) = s.split_once('@')?;
        let (w, h) = size.split_once('x')?;
        Some(Shown { extended: false, width: w.parse().ok()?, height: h.parse().ok()?, fps: fps.parse().ok()?, note: String::new(), video: (0, 0) })
    });
    // The picture has the size of the screen unless said otherwise.
    let shown = shown.map(|mut s| {
        let video = std::env::var("RENDER_VIDEO").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| w.parse().ok().zip(h.parse().ok())));
        s.video = video.unwrap_or((s.width, s.height));
        s
    });
    let sound = match env("RENDER_SOUND", "").as_str() {
        "playing" => Sound::Playing,
        _ => Sound::Unknown,
    };

    let mut positions = String::new();
    let mut save = |file: &str, setup: &dyn Fn(&mut Ui)| {
        let mut ui = Ui::new();
        ui.resize(w, h);
        ui.set_metrics(metrics);
        ui.set_font(&mut fonts.borrow_mut());
        ui.set_about(about.clone());
        ui.set_live(shown.clone(), sound.clone());
        setup(&mut ui);
        for (label, button) in [
            ("mac", Button::Mac([1; 32])),
            ("options", Button::Options([1; 32])),
            ("forget", Button::Forget),
            ("matches", Button::Matches),
            ("menu", Button::Menu),
            ("disconnect", Button::Disconnect),
            ("keep", Button::Resume),
            ("cancel", Button::Cancel),
            ("dismiss", Button::Dismiss),
            ("keep-mac", Button::Keep),
            ("open-menu", Button::Open(Page::Menu)),
            ("trusted", Button::Open(Page::Trusted)),
            ("help", Button::Open(Page::Help)),
            ("about", Button::Open(Page::About)),
            ("settings", Button::Open(Page::Settings)),
            ("diagnostics", Button::Open(Page::Diagnostics)),
            ("auto", Button::Rotation(Rotation::Auto)),
            ("portrait", Button::Rotation(Rotation::Portrait)),
            ("landscape", Button::Rotation(Rotation::Landscape)),
            ("touch-on", Button::TouchInput(true)),
            ("touch-off", Button::TouchInput(false)),
            ("720p", Button::Resolution(Resolution::Hd)),
            ("1080p", Button::Resolution(Resolution::FullHd)),
            ("1440p", Button::Resolution(Resolution::Qhd)),
            ("fit", Button::Scaling(Scaling::Fit)),
            ("fill", Button::Scaling(Scaling::Fill)),
            ("home", Button::Home),
            ("extend", Button::Change(Change::Mode(ScreenMode::Extend))),
            ("as-on-mac", Button::Change(Change::Mode(ScreenMode::Mac))),
            ("audio-on", Button::Change(Change::Audio(true))),
            ("audio-off", Button::Change(Change::Audio(false))),
            ("quieter", Button::Change(Change::Volume(-10))),
            ("mute", Button::Change(Change::Muted(true))),
            ("unmute", Button::Change(Change::Muted(false))),
            ("reset-all", Button::Change(Change::ResetAll)),
            ("up", Button::Up),
            ("next", Button::NextLeaf),
            ("previous", Button::PreviousLeaf),
        ] {
            if let Some((x, y)) = ui.position_of(button) {
                positions += &format!("{file} {label} {x:.0} {y:.0}\n");
            }
        }
        let mut c = Canvas::new(w, h);
        ui.draw(&mut c, &mut fonts.borrow_mut());
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        out.extend(c.pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
        std::fs::write(format!("{dir}/{file}.ppm"), out).expect("write");
        ui.position_of(Button::NextLeaf).is_some()
    };
    let list = |ui: &mut Ui, status, trusted| {
        ui.set_macs(vec![Mac { id: [1; 32], name: name.into(), status, trusted }], Missing::Unknown);
    };
    let streaming = |ui: &mut Ui| {
        ui.show_connected(name);
        ui.set_video(Some((place(false), VIDEO)));
        ui.show_picture();
    };
    save("no-mac", &|ui| ui.set_macs(Vec::new(), Missing::Unknown));
    save("no-debugging", &|ui| ui.set_macs(Vec::new(), Missing::Debugging));
    save("no-cable", &|ui| ui.set_macs(Vec::new(), Missing::Cable));
    save("no-mac-app", &|ui| ui.set_macs(Vec::new(), Missing::MacApp));
    save("new", &|ui| list(ui, Status::Available, false));
    save("number", &|ui| ui.show_number(name, &number));
    save("number-confirmed", &|ui| {
        ui.show_number(name, &number);
        ui.press(Button::Matches);
    });
    save("refused", &|ui| {
        list(ui, Status::Available, false);
        ui.set_message(Some(("The Mac did not allow this phone.", Tone::Warning)));
    });
    save("available", &|ui| list(ui, Status::Available, true));
    save("ended", &|ui| {
        list(ui, Status::Available, true);
        ui.set_message(Some(("Disconnected.", Tone::Info)));
    });
    save("disconnected", &|ui| list(ui, Status::Disconnected, true));
    save("broke", &|ui| {
        list(ui, Status::Disconnected, true);
        ui.set_message(Some((&format!("The connection to {name} broke. Check the cable."), Tone::Error)));
    });
    save("no-debugging-trusted", &|ui| {
        ui.set_macs(vec![Mac { id: [1; 32], name: name.into(), status: Status::Disconnected, trusted: true }], Missing::Debugging);
    });
    save("several", &|ui| {
        let mac = |id, name: &str, status| Mac { id: [id; 32], name: name.into(), status, trusted: true };
        ui.set_macs(vec![mac(1, name, Status::Available), mac(2, "Office iMac", Status::Disconnected), mac(3, "Old MacBook", Status::Disconnected)], Missing::Unknown);
    });
    save("two-macs", &|ui| {
        let mac = |id, status, trusted| Mac { id: [id; 32], name: name.into(), status, trusted };
        ui.set_macs(vec![mac(1, Status::Available, false), mac(2, Status::Disconnected, true)], Missing::Unknown);
    });
    save("forget", &|ui| {
        list(ui, Status::Available, true);
        ui.press(Button::Options([1; 32]));
    });
    save("connecting", &|ui| ui.show_connecting(name));
    save("waiting", &|ui| ui.show_connected(name));
    save("no-picture", &|ui| {
        ui.show_connected(name);
        let now = Instant::now();
        ui.tick(now);
        ui.tick(now + Duration::from_secs(9));
    });
    save("streaming", &|ui| streaming(ui));
    // Without the name of the Mac, which disappears after a few seconds.
    save("streaming-later", &|ui| {
        streaming(ui);
        let now = Instant::now();
        ui.tick(now);
        ui.tick(now + Duration::from_secs(5));
    });
    save("menu", &|ui| {
        streaming(ui);
        ui.back();
    });
    save("reconnecting", &|ui| {
        streaming(ui);
        ui.show_reconnecting();
    });
    // The pages behind the menu, for one trusted Mac that is there.
    let page = |ui: &mut Ui, page| {
        if ui.is_connected() {
            ui.set_macs(vec![Mac { id: [1; 32], name: name.into(), status: Status::Connected, trusted: true }], Missing::Unknown);
        } else {
            list(ui, Status::Available, true);
        }
        ui.set_trusted(vec![TrustedMac { id: [1; 32], name: name.into(), key: key.clone(), since: since.clone() }]);
        ui.press(Button::Open(page));
    };
    save("page-menu", &|ui| page(ui, Page::Menu));
    save("page-menu-connected", &|ui| {
        streaming(ui);
        page(ui, Page::Menu);
    });
    save("page-trusted", &|ui| page(ui, Page::Trusted));
    save("page-trusted-connected", &|ui| {
        streaming(ui);
        page(ui, Page::Trusted);
    });
    save("page-trusted-forgotten", &|ui| {
        list(ui, Status::Available, false);
        ui.set_message(Some((&format!("{name} is no longer trusted."), Tone::Info)));
        ui.press(Button::Open(Page::Trusted));
    });
    save("page-trusted-none", &|ui| ui.press(Button::Open(Page::Trusted)).map_or((), drop));
    save("page-forget-connected", &|ui| {
        streaming(ui);
        page(ui, Page::Trusted);
        ui.press(Button::Options([1; 32]));
    });
    for leaf in 0..3 {
        save(&format!("page-help-{}", leaf + 1), &|ui| {
            page(ui, Page::Help);
            (0..leaf).for_each(|_| drop(ui.press(Button::NextLeaf)));
        });
    }
    // Every leaf of the settings, before and after changing all of them.
    let changed = PhoneSettings { rotation: Rotation::Landscape, touch: false, scaling: Scaling::Fill, resolution: Resolution::Hd, ..PhoneSettings::default() };
    for (label, settings) in [("page-settings", PhoneSettings::default()), ("page-settings-changed", changed), ("page-settings-silent", PhoneSettings { audio: false, ..PhoneSettings::default() })] {
        for leaf in 0.. {
            let more = save(&format!("{label}-{}", leaf + 1), &|ui| {
                ui.set_settings(settings);
                if shown.is_some() {
                    streaming(ui); // the settings of a connected phone
                }
                page(ui, Page::Settings);
                (0..leaf).for_each(|_| drop(ui.press(Button::NextLeaf)));
            });
            if !more {
                break;
            }
        }
    }
    save("page-settings-not-saved", &|ui| {
        ui.set_settings(PhoneSettings { scaling: Scaling::Fill, ..PhoneSettings::default() });
        page(ui, Page::Settings);
        ui.set_message(Some(("This phone could not save the settings. Is its storage full?", Tone::Error)));
    });
    save("page-menu-touch-off", &|ui| {
        ui.set_settings(changed);
        page(ui, Page::Menu);
    });
    save("page-diagnostics", &|ui| page(ui, Page::Diagnostics));
    save("streaming-touch-off", &|ui| {
        ui.set_settings(PhoneSettings { touch: false, ..PhoneSettings::default() });
        streaming(ui);
        let now = Instant::now();
        ui.tick(now);
        ui.tick(now + Duration::from_secs(5));
    });
    save("streaming-fill", &|ui| {
        streaming(ui);
        ui.set_video(Some((place(true), VIDEO)));
        let now = Instant::now();
        ui.tick(now);
        ui.tick(now + Duration::from_secs(5));
    });
    save("page-about", &|ui| page(ui, Page::About));
    std::fs::write(format!("{dir}/positions.txt"), positions).expect("write");
}
