//! Render every screen to PPM files, for comparing with real screenshots:
//!
//! `cargo run --example render -- <font.ttf> <dir> [width height [density [font-scale [left top right bottom]]]]`
//!
//! Also writes `positions.txt` with the middle of the buttons a test taps on.
use sidescreen_input::fit_viewport;
use sidescreen_ui::{Button, Canvas, Font, Metrics, Rect, Tone, Ui};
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
    let (vx, vy, vw, vh) = fit_viewport(VIDEO.0, VIDEO.1, w as u32, h as u32).expect("screen size");
    let video = Rect::new(vx as f32, vy as f32, vw as f32, vh as f32);

    let mut positions = String::new();
    let mut save = |name: &str, setup: &dyn Fn(&mut Ui)| {
        let mut ui = Ui::new();
        ui.resize(w, h);
        ui.set_metrics(metrics);
        setup(&mut ui);
        let named = [
            ("menu", Button::Menu),
            ("disconnect", Button::Disconnect),
            ("keep", Button::Resume),
            ("cancel", Button::Cancel),
            ("connect", Button::Connect),
            ("backspace", Button::Backspace),
        ];
        let digits = (0..10).map(|d| (d.to_string(), Button::Digit(d)));
        for (label, button) in named.map(|(l, b)| (l.to_string(), b)).into_iter().chain(digits) {
            if let Some((x, y)) = ui.position_of(button) {
                positions += &format!("{name} {label} {x:.0} {y:.0}\n");
            }
        }
        let mut c = Canvas::new(w, h);
        ui.draw(&mut c, &mut font);
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        out.extend(c.pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
        std::fs::write(format!("{dir}/{name}.ppm"), out).expect("write");
    };
    let digits = |ui: &mut Ui, n: u8| (0..n).for_each(|d| { ui.press(Button::Digit(d + 3)); });
    let streaming = |ui: &mut Ui| {
        ui.show_connected("Test Mac");
        ui.set_video(Some((video, VIDEO)));
        ui.show_picture();
    };
    save("start", &|_| {});
    save("typing", &|ui| digits(ui, 3));
    save("ready", &|ui| digits(ui, 6));
    save("connecting", &|ui| {
        digits(ui, 6);
        ui.press(Button::Connect);
    });
    save("error", &|ui| {
        digits(ui, 6);
        ui.show_connect(
            "Can't reach the Mac. Check the cable, allow USB debugging on this phone, and open SideScreen on the Mac.",
            Tone::Error,
        );
    });
    save("wrong-code", &|ui| ui.show_connect("Wrong code. Enter the 6 digits shown on the Mac.", Tone::WrongCode));
    save("disconnected", &|ui| ui.show_connect("Disconnected.", Tone::Info));
    save("waiting", &|ui| ui.show_connected("Test Mac"));
    save("no-picture", &|ui| {
        ui.show_connected("Test Mac");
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
