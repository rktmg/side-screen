//! Render every screen to PPM files, for comparing with real screenshots:
//!
//! `cargo run --example render -- <font.ttf> <dir> [width height [density [font-scale [left top right bottom]]]]`
//!
//! Also writes `positions.txt` with the middle of the buttons a test taps on.
//! `RENDER_NUMBER` is the number to compare, `RENDER_MAC` the Mac's name.
use sidescreen_input::fit_viewport;
use sidescreen_ui::{Button, Canvas, Font, Mac, Metrics, Missing, Rect, Status, Tone, Ui};
use std::time::{Duration, Instant};

const VIDEO: (u32, u32) = (1920, 1080);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, font, dir, numbers @ ..] = &args[..] else {
        panic!("usage: render <font.ttf> <output dir> [width height [density [font-scale [insets]]]]")
    };
    let mut font = Font::load(&[font.as_str()]).expect("usable font");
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
    let (vx, vy, vw, vh) = fit_viewport(VIDEO.0, VIDEO.1, w as u32, h as u32).expect("screen size");
    let video = Rect::new(vx as f32, vy as f32, vw as f32, vh as f32);

    let mut positions = String::new();
    let mut save = |file: &str, setup: &dyn Fn(&mut Ui)| {
        let mut ui = Ui::new();
        ui.resize(w, h);
        ui.set_metrics(metrics);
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
        ] {
            if let Some((x, y)) = ui.position_of(button) {
                positions += &format!("{file} {label} {x:.0} {y:.0}\n");
            }
        }
        let mut c = Canvas::new(w, h);
        ui.draw(&mut c, &mut font);
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        out.extend(c.pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
        std::fs::write(format!("{dir}/{file}.ppm"), out).expect("write");
    };
    let list = |ui: &mut Ui, status, trusted| {
        ui.set_macs(vec![Mac { id: [1; 32], name: name.into(), status, trusted }], Missing::Unknown);
    };
    let streaming = |ui: &mut Ui| {
        ui.show_connected(name);
        ui.set_video(Some((video, VIDEO)));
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
    std::fs::write(format!("{dir}/positions.txt"), positions).expect("write");
}
