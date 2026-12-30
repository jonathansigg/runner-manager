#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// TODO: remove once the pages use everything in ops, widgets and the backend
#![allow(dead_code)]

#[cfg(feature = "gui")]
mod app;
#[cfg(all(feature = "gui", debug_assertions))]
mod capture;
#[cfg(feature = "gui")]
mod config;
mod gh;
mod gh_login;
mod history;
mod hook;
mod i18n;
mod joblog;
mod logs;
#[cfg(feature = "gui")]
mod look;
#[cfg(feature = "gui")]
mod ops;
#[cfg(feature = "gui")]
mod pages;
mod runners;
mod autoscale;
mod caches;
mod cleanup;
mod cloudflare;
mod load;
mod profiles;
mod probe;
mod profile_import;
mod redact;
mod server;
mod sys;
mod tunnel;
#[cfg(feature = "gui")]
mod task;
mod ui_texts;
mod vars;
mod watch;
#[cfg(feature = "gui")]
mod wallpaper;
#[cfg(feature = "gui")]
mod widgets;
mod work;

#[cfg(feature = "gui")]
pub use app::App;

#[cfg(feature = "gui")]
use rust_glass::{run, Options, WindowIcon};

/// The window icon from the PNG in icons/.
#[cfg(feature = "gui")]
fn icon() -> Option<WindowIcon> {
    let png = std::io::Cursor::new(include_bytes!("../icons/icon.png"));
    let mut reader = png::Decoder::new(png).read_info().ok()?;
    let mut rgba = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut rgba).ok()?;
    let is_rgba8 = info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight;
    is_rgba8.then_some(WindowIcon { width: info.width, height: info.height, rgba })
}

/// For CI: what the image of a preset is built from. `None` = no such option given.
fn print_for_ci() -> Option<Result<(), String>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let text = match args.first()?.as_str() {
        "--print-presets" => Some(profiles::print_presets() + "\n"),
        "--print-dockerfile" => profiles::print_dockerfile(args.get(1).map_or("", |s| s), args.get(2).map_or("", |s| s)),
        _ => return None,
    };
    Some(text.map(|t| print!("{t}")).ok_or_else(|| "usage: --print-dockerfile <preset> [user]".into()))
}

fn main() -> Result<(), String> {
    if let Some(r) = print_for_ci() {
        return r;
    }
    // `--serve`: no window, the web UI with the Docker autoscaler (see README, "Server mode").
    // Without the `gui` feature this is the only mode.
    if cfg!(not(feature = "gui")) || std::env::args().any(|a| a == "--serve") {
        return server::main();
    }
    #[cfg(all(feature = "gui", debug_assertions))]
    if std::env::args().nth(1).as_deref() == Some("--capture") {
        return capture::main();
    }
    #[cfg(feature = "gui")]
    {
        let options = Options {
            title: "Runner Manager".into(),
            size: (1320.0, 860.0),
            min_size: Some((900.0, 600.0)),
            icon: icon(),
            ..Default::default()
        };
        run(options, App::new())
    }
    #[cfg(not(feature = "gui"))]
    unreachable!()
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "gui")]
    #[test]
    fn icon_decodes() {
        let i = super::icon().unwrap();
        assert_eq!(i.rgba.len(), (i.width * i.height * 4) as usize);
    }
}
