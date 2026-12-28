//! Appearance: light or dark, wallpaper, the numbers of the glass, export and import. The page
//! edits `App::look`; every change shows in the next frame. It is hidden, see `App::toggle_lab`;
//! the settings show `card`, with light or dark and the wallpaper.

use super::vars::{card_head, field};
use crate::app::mode_choice;
use crate::look::{Glass as Preset, Look, FIELDS, LENS_RANGE, TINT_RANGE};
use crate::ui_texts::{t, tf};
use crate::wallpaper::{IMAGE, WALLPAPERS};
use crate::widgets;
use crate::App;
use rust_glass::animation::Tuning;
use rust_glass::prelude::{
    vec2, Button, ComboBox, Corner, Fill, Glass, Icon, Id, Material, Panel, Rect, ScrollArea, Segmented, Sense, Slider, TextEdit,
    TextStyle, Ui, Vec2, Weight,
};

/// From this width on the sliders have a panel of their own beside the page.
const SIDE_BY_SIDE: f32 = 860.0;
const LAB_WIDTH: f32 = 390.0;
const LENS_ROOM: f32 = 250.0;

/// This page's own state between frames.
#[derive(Default)]
pub struct State {
    /// Which glass the sliders change: controls, panels or thumbs.
    target: usize,
    /// Center of the lens, as a part of the room it has; `None` = the middle.
    lens: Option<Vec2>,
    /// The path in the field; `None` shows the one in use.
    path: Option<String>,
    /// Shows the export. It follows the sliders.
    pub(crate) exported: bool,
    import: String,
}

enum Action {
    UseImage(String),
    Export,
    Import,
    Reset,
}

fn glass_of(look: &mut Look, target: usize) -> &mut Preset {
    match target {
        0 => &mut look.controls,
        1 => &mut look.panels,
        _ => &mut look.thumbs,
    }
}

pub fn show(app: &mut App, ui: &mut Ui) {
    let mut st = std::mem::take(&mut app.look_ui);
    let mut look = app.look.clone();
    let mut action = None;

    let all = ui.available();
    let wide = all.width() >= SIDE_BY_SIDE;
    if wide {
        // first, so the page beside it already sees what was moved
        let r = Rect { min: vec2(all.max.x - LAB_WIDTH, all.min.y + 14.0), max: all.max - vec2(0.0, 14.0) };
        Panel::new("material lab", r).padding(16.0).show(ui.ctx, |ui| lab(&mut st, &mut look, ui, true));
    }
    let left = Rect { min: all.min, max: vec2(all.max.x - if wide { LAB_WIDTH + 20.0 } else { 0.0 }, all.max.y) };
    ui.in_rect("look", left, |ui| {
        ScrollArea::new().insets(24.0, 24.0).content_width(760.0).show(ui, |ui| {
            ui.spacing = 16.0;
            widgets::page_head(ui, &t("nav.look"), &t("look.sub"), |ui| {
                ui.add_enabled(app.look != Look::default(), |ui| {
                    if ui.button(&t("look.reset")).clicked() {
                        action = Some(Action::Reset);
                    }
                });
            });
            ui.card(|ui| general(app, &mut st, &mut look, ui, &mut action));
            let material = glass_of(&mut look, st.target).material;
            lens(&mut st, ui, material, look.lens_size);
            if !wide {
                ui.card(|ui| lab(&mut st, &mut look, ui, false));
            }
            ui.card(|ui| share(&mut st, &look, ui, &mut action));
        });
    });

    app.look_ui = st;
    if app.look != look {
        app.set_look(look);
        ui.ctx.request_repaint();
    }
    if let Some(a) = action {
        run(app, ui, a);
        ui.ctx.request_repaint();
    }
}

fn run(app: &mut App, ui: &mut Ui, action: Action) {
    match action {
        Action::UseImage(path) => {
            app.look_ui.path = None;
            app.use_image(&path);
        }
        Action::Export => {
            app.look_ui.exported = true;
            ui.ctx.copy_text(app.look.to_text());
            app.toast(t("look.copied"));
        }
        Action::Import => match Look::from_text(&app.look_ui.import) {
            Ok(look) => {
                app.set_look(look);
                app.look_ui.import.clear();
                app.look_ui.path = None;
                app.toast(t("look.imported"));
            }
            Err(e) => app.toast_err(tf("look.import_bad", &[("error", &e)])),
        },
        Action::Reset => {
            app.confirm(t("look.reset_title"), t("look.reset_text"), t("look.reset"), false, |app| {
                app.set_look(Look::default());
                app.look_ui.path = None;
            });
        }
    }
}

// ---------------------------------------------------------------- general

/// Light or dark and the wallpaper, for the page "Settings".
pub fn card(app: &mut App, ui: &mut Ui) {
    let mut st = std::mem::take(&mut app.look_ui);
    let mut look = app.look.clone();
    let mut action = None;
    ui.card(|ui| {
        ui.subheading(&t("nav.look"));
        basics(app, &mut st, &mut look, ui, &mut action);
    });
    app.look_ui = st;
    if app.look != look {
        app.set_look(look);
        ui.ctx.request_repaint();
    }
    if let Some(a) = action {
        run(app, ui, a);
        ui.ctx.request_repaint();
    }
}

fn general(app: &App, st: &mut State, look: &mut Look, ui: &mut Ui, action: &mut Option<Action>) {
    basics(app, st, look, ui, action);
    field(ui, &t("look.tint"), "", |ui| {
        let w = ui.available_width();
        ui.add(Slider::new(&mut look.glass_tint, TINT_RANGE.0..=TINT_RANGE.1).width(w));
    });
}

fn basics(app: &App, st: &mut State, look: &mut Look, ui: &mut Ui, action: &mut Option<Action>) {
    ui.spacing = 16.0;
    let columns = if ui.available_width() >= 480.0 { 2 } else { 1 };
    ui.grid(columns, 16.0, |ui, column| {
        ui.spacing = 16.0;
        if column == 0 {
            field(ui, &t("look.mode"), "", |ui| {
                let w = ui.available_width();
                if let Some(m) = mode_choice(ui, look.appearance, w) {
                    look.appearance = m;
                }
            });
        }
        if column + 1 == columns {
            field(ui, &t("look.wallpaper"), "", |ui| {
                let ids: Vec<&str> = WALLPAPERS.into_iter().chain([IMAGE]).collect();
                let names: Vec<String> = ids.iter().map(|w| t(&format!("wall.{w}"))).collect();
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                let mut i = ids.iter().position(|w| *w == look.wallpaper).unwrap_or(0);
                let w = ui.available_width();
                if ComboBox::new(&mut i, &names).width(w).show(ui) {
                    look.wallpaper = ids[i].into();
                }
            });
        }
    });
    if look.wallpaper == IMAGE {
        field(ui, &t("wall.image"), &t("look.image_hint"), |ui| {
            ui.horizontal(|ui| {
                let mut path = st.path.clone().unwrap_or_else(|| app.look.wallpaper_image.clone());
                Fill::new().min(160.0).show(ui, |ui| {
                    let w = ui.available_width();
                    if ui.add(TextEdit::new(&mut path).style(TextStyle::new(13.0).mono()).width(w)).changed() {
                        st.path = Some(path.clone());
                    }
                });
                ui.add_enabled(!path.trim().is_empty(), |ui| {
                    if ui.add(Button::new(&t("look.image_use")).icon(Icon::Photo)).clicked() {
                        *action = Some(Action::UseImage(path.clone()));
                    }
                });
            });
        });
    }
}

// ---------------------------------------------------------------- lens

/// A piece of the glass being edited, right on the wallpaper. It can be dragged around.
fn lens(st: &mut State, ui: &mut Ui, material: Material, tall: f32) {
    let w = ui.available_width();
    let area = ui.allocate(vec2(w, LENS_ROOM));
    let size = vec2((tall * 1.7).min(area.width()), tall);
    let room = area.size() - size;
    let at = st.lens.unwrap_or(vec2(0.5, 0.5));
    let rest = Rect::from_min_size(area.min + vec2(room.x * at.x, room.y * at.y), size);
    let id = Id::new("look lens");
    let r = ui.interact(id, rest, Sense::Drag);
    if r.held {
        let part = |now: f32, moved: f32, room: f32| if room > 0.0 { (now + moved / room).clamp(0.0, 1.0) } else { 0.5 };
        st.lens = Some(vec2(part(at.x, r.delta.x, room.x), part(at.y, r.delta.y, room.y)));
        ui.ctx.request_repaint();
    }
    // Liquid glass trails the pointer and stretches with its speed. Relative to the area, so
    // scrolling the page does not count as moving.
    let liquid = material.liquidity;
    let mix = |a: f32, b: f32| a + (b - a) * liquid;
    let motion = ui.ctx.animate_vec2(id.with("motion"), rest.center() - area.min, Tuning::new(mix(0.14, 0.30), mix(1.0, 0.38)));
    let speed = motion.velocity();
    let stretch = |v: f32| (v.abs() / 2500.0 * liquid).min(0.1 + 0.2 * liquid);
    let (sx, sy) = (stretch(speed.x), stretch(speed.y));
    let grown = vec2(size.x * (1.0 + sx - sy * 0.6), size.y * (1.0 + sy - sx * 0.6));
    let body = Rect::from_center_size(area.min + motion.value(), grown);
    let mut g = Glass::new(body, Corner::Radius(tall * 0.36), material);
    g.light_bend = (speed.x / 2500.0).clamp(-0.5, 0.5);
    let c = ui.ctx.prepare_glass(id, &mut g, false).surface().text_color();
    let l = ui.layout_text(&t("look.lens"), &TextStyle::new(17.0).weight(Weight::Semibold));
    let mut p = ui.painter();
    p.glass(&g);
    p.text_centered(body, &l, c, 1.0);
}

// ---------------------------------------------------------------- material lab

/// A name, a slider and its value in one row.
fn slider(ui: &mut Ui, name: &str, v: &mut f32, range: (f32, f32)) -> bool {
    const NAME: f32 = 122.0;
    const VALUE: f32 = 36.0;
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing = 8.0;
        let w = ui.available_width();
        ui.vertical(NAME, |ui| ui.caption(name));
        let width = (w - NAME - VALUE - 16.0).max(80.0);
        let r = ui.add(Slider::new(v, range.0..=range.1).width(width));
        ui.ctx.access_label(r.id, name);
        changed = r.changed();
        let digits = if range.1 - range.0 > 10.0 { 1 } else { 2 };
        ui.vertical(VALUE, |ui| ui.caption(&format!("{v:.digits$}")));
    });
    changed
}

fn lab(st: &mut State, look: &mut Look, ui: &mut Ui, own_scroll: bool) {
    ui.spacing = 10.0;
    ui.subheading(&t("look.lab"));
    let w = ui.available_width();
    let names = [t("look.controls"), t("look.panels"), t("look.thumbs")];
    if ui.add(Segmented::new(&mut st.target, &[&names[0], &names[1], &names[2]]).width(w)).changed() {
        ui.ctx.request_repaint();
    }
    ui.caption(&t(["look.controls_hint", "look.panels_hint", "look.thumbs_hint"][st.target.min(2)]));
    let glass = glass_of(look, st.target);
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        for (i, name) in ["Regular", "Clear", "Thick", "Lens"].into_iter().enumerate() {
            let b = Button::new(name).small();
            // the one in use, unless a slider was moved since
            let b = if *glass == Preset::preset(i) { b.prominent() } else { b };
            if ui.add(b).clicked() {
                *glass = Preset::preset(i);
                ui.ctx.request_repaint();
            }
        }
    });
    let mut sliders = |ui: &mut Ui| {
        ui.spacing = 4.0;
        for f in &FIELDS {
            let glass = glass_of(look, st.target);
            let mut v = f.get(&glass.material);
            if slider(ui, &t(&format!("glass.{}", f.name)), &mut v, f.range) {
                f.set(&mut glass.material, v);
            }
        }
        slider(ui, &t("look.lens_size"), &mut look.lens_size, LENS_RANGE);
    };
    if own_scroll {
        ScrollArea::new().id("sliders").fade(10.0, 24.0).insets(4.0, 12.0).show(ui, |ui| {
            ui.max_rect.max.x -= 8.0; // room for the scroll bar
            sliders(ui);
        });
    } else {
        ui.scope(sliders);
    }
}

// ---------------------------------------------------------------- export and import

fn share(st: &mut State, look: &Look, ui: &mut Ui, action: &mut Option<Action>) {
    card_head(ui, &t("look.share"), &t("look.share_sub"), |_| {});
    let mono = TextStyle::new(12.0).mono();
    let w = ui.available_width();
    if ui.add(Button::new(&t("look.export")).icon(Icon::Copy).prominent()).clicked() {
        *action = Some(Action::Export);
    }
    if st.exported {
        // a copy: what is typed in there is gone in the next frame
        let id = ui.make_id("exported");
        ui.scope_id(id, |ui| ui.add(TextEdit::new(&mut look.to_text()).style(mono).rows(10).width(w)));
    }
    let id = ui.make_id("import");
    ui.scope_id(id, |ui| {
        ui.add(TextEdit::new(&mut st.import).hint(&t("look.import_hint")).style(mono).rows(4).width(w));
        ui.add_enabled(!st.import.trim().is_empty(), |ui| {
            if ui.add(Button::new(&t("look.import")).icon(Icon::Download)).clicked() {
                *action = Some(Action::Import);
            }
        });
    });
}
