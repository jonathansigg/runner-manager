#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// TODO: remove once the pages use everything in ops, widgets and the backend
#![allow(dead_code)]

mod app;
#[cfg(debug_assertions)]
mod capture;
mod config;
mod gh;
mod i18n;
mod logs;
mod look;
mod ops;
mod pages;
mod runners;
mod sys;
mod task;
mod ui_texts;
mod vars;
mod wallpaper;
mod widgets;

pub use app::App;

use rust_glass::{run, Options, WindowIcon};

/// The window icon from the PNG in icons/.
fn icon() -> Option<WindowIcon> {
    let png = std::io::Cursor::new(include_bytes!("../icons/icon.png"));
    let mut reader = png::Decoder::new(png).read_info().ok()?;
    let mut rgba = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut rgba).ok()?;
    let is_rgba8 = info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight;
    is_rgba8.then_some(WindowIcon { width: info.width, height: info.height, rgba })
}

fn main() -> Result<(), String> {
    #[cfg(debug_assertions)]
    if std::env::args().nth(1).as_deref() == Some("--capture") {
        return capture::main();
    }
    let options = Options {
        title: "Runner Manager".into(),
        size: (1320.0, 860.0),
        min_size: Some((900.0, 600.0)),
        icon: icon(),
        ..Default::default()
    };
    run(options, App::new())
}

#[cfg(test)]
mod tests {
    #[test]
    fn icon_decodes() {
        let i = super::icon().unwrap();
        assert_eq!(i.rgba.len(), (i.width * i.height * 4) as usize);
    }
}
