//! `runner-manager --capture out.png [page] [lang] [width height] [light|dark]
//! [wallpaper]`: draws the demo data without a
//! window and saves the picture. Debug builds only. page: runners, vars, look, look-export,
//! look-image, settings, detail,
//! detail-logs, detail-edit, detail-env, create, register, delete, confirm, op.
//! Needs a Vulkan driver; a software one will do: VK_ICD_FILENAMES=/path/to/lvp_icd.json

use crate::app::{App, Page, Tab};
use crate::look::Mode;
use crate::pages::create::{self, Dialog};
use rust_glass::headless::Headless;

pub fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let arg = |i: usize, default: &str| args.get(i).cloned().unwrap_or_else(|| default.to_string());
    let out = arg(0, "capture.png");
    crate::i18n::set_lang(&arg(2, "en"));
    let size = |i, d: &str| arg(i, d).parse::<u32>().map_err(|e| e.to_string());
    let (w, h) = (size(3, "1320")?, size(4, "860")?);

    let mut app = App::demo();
    app.look.appearance = if arg(5, "dark") == "light" { Mode::Light } else { Mode::Dark };
    app.look.wallpaper = arg(6, &app.look.wallpaper);
    app.cfg.show_lab = arg(1, "").starts_with("look");
    match arg(1, "runners").as_str() {
        "runners" => {}
        "vars" => app.go(Page::Vars),
        "look" => app.go(Page::Look),
        "look-export" => {
            app.go(Page::Look);
            app.look_ui.exported = true;
        }
        "look-image" => {
            app.go(Page::Look);
            // any image will do
            app.use_image(concat!(env!("CARGO_MANIFEST_DIR"), "/icons/icon.png"));
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        "settings" => app.go(Page::Settings),
        "detail" => app.open_detail("runner-1", Tab::Overview),
        "detail-logs" => app.open_detail("runner-1", Tab::Logs),
        "detail-edit" => app.open_detail("runner-1", Tab::Edit),
        "detail-env" => app.open_detail("runner-1", Tab::Env),
        "create" => create::open(&mut app, Dialog::Create),
        "register" => create::open(&mut app, Dialog::Register("runner-5".into())),
        "delete" => create::open(&mut app, Dialog::Delete("runner-1".into())),
        "confirm" => app.confirm("Delete it?".into(), "This cannot be undone.".into(), "Delete".into(), true, |_| {}),
        "op" => {
            let work = |log: crate::runners::Progress| {
                (1..=40).for_each(|i| log(&format!("step {i}")));
                Ok("Done.".into())
            };
            app.run_op("A long job".into(), work, |app, _| {
                app.toast("Saved");
                app.toast_err("Something went wrong, and this is a longer text that needs more than one line");
            });
            // time in here is simulated, the job's is not
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        other => return Err(format!("unknown page {other}")),
    }

    let mut host = Headless::new(w, h, 1.0)?;
    eprintln!("{}", host.describe());
    rust_glass::App::setup(&mut app, &mut host.ctx);
    host.settle(&mut app, 2.0);

    let file = std::fs::File::create(&out).map_err(|e| format!("{out}: {e}"))?;
    let mut png = png::Encoder::new(file, w, h);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    let mut writer = png.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&host.pixels()).map_err(|e| e.to_string())
}
