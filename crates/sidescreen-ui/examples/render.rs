//! Render every screen to PPM files: `cargo run --example render -- <font.ttf> <dir> [width height]`
use sidescreen_ui::{Button, Canvas, Font, Ui};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, font, dir, size @ ..] = &args[..] else { panic!("usage: render <font.ttf> <output dir> [width height]") };
    let mut font = Font::load(&[font.as_str()]).expect("usable font");
    let (w, h) = match size {
        [w, h] => (w.parse().expect("width"), h.parse().expect("height")),
        _ => (2400, 1080),
    };
    let mut save = |name: &str, setup: &dyn Fn(&mut Ui)| {
        let mut ui = Ui::new();
        ui.resize(w, h);
        setup(&mut ui);
        let mut c = Canvas::new(w, h);
        ui.draw(&mut c, &mut font);
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        out.extend(c.pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
        std::fs::write(format!("{dir}/{name}.ppm"), out).expect("write");
    };
    let digits = |ui: &mut Ui, n: u8| (0..n).for_each(|d| { ui.press(Button::Digit(d + 3)); });
    save("start", &|_| {});
    save("typing", &|ui| digits(ui, 3));
    save("ready", &|ui| digits(ui, 6));
    save("error", &|ui| {
        ui.show_connect("Can't reach the Mac. Check the cable, USB debugging, and that SideScreen is open on the Mac.", true);
    });
    save("wrong-code", &|ui| ui.show_connect("Wrong code. Enter the 6 digits shown on the Mac.", true));
    save("disconnected", &|ui| ui.show_connect("Disconnected.", false));
    save("hint", &|ui| ui.show_streaming());
    save("menu", &|ui| { ui.show_streaming(); ui.back(); });
}
