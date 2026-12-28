//! The runner list and, when `app.detail` is set, one runner's tabs (overview, logs, edit, env).
//!
//! Drawing only reads `App`; what was clicked is collected as `Act`s and done after the frame's
//! layout by `apply`.

use crate::app::{Page, Remote, Tab};
use crate::gh::Scope;
use crate::logs::{LogFile, Tail};
use crate::ops;
use crate::pages::create::fields::{account_kind, check, field, text, ChipEditor, ModeFields};
use crate::pages::create::{self, Dialog};
use crate::runners::{EditOpts, Group, LocalRunner, Registration, RemoteRunner, ServiceOpts};
use crate::task::Task;
use crate::ui_texts::{t, tf};
use crate::widgets::{self, colors, dot, fmt_bytes, fmt_time, ink, mono, pill};
use crate::App;
use rust_glass::accessibility::Role;
use rust_glass::context::Cursor;
use rust_glass::prelude::{
    vec2, Button, Color, ComboBox, Corner, Fill, Icon, Id, MenuButton, MenuItem, Rect, Response, ScrollArea, Segmented, Sense,
    Spinner, TextEdit, TextStyle, Ui, Vec2, Weight,
};
use rust_glass::widgets::scroll::{scroll_offset, set_scroll_offset};
use std::time::Duration;

const PAGE_WIDTH: f32 = 1180.0;
const TABS: [Tab; 4] = [Tab::Overview, Tab::Logs, Tab::Edit, Tab::Env];
/// Pills that say nothing good or bad.
const NEUTRAL: Color = Color::hex(0xB4BAC8);
/// Glass tints of the start and stop buttons: green and red, dark enough for white text.
const START_TINT: Color = Color::hex(0x1F7A55);
const STOP_TINT: Color = Color::hex(0x7A2A3C);

/// This page's own state between frames.
#[derive(Default)]
pub struct State {
    /// Path of the only repository/organization to list ("" = runners without one); `None` = all.
    filter: Option<String>,
    logs: Logs,
    /// Unsaved input of the edit and the .env tab; gone when the tab is left.
    edit: Option<EditForm>,
    env: Option<EnvForm>,
}

/// What a click asks for.
enum Act {
    Refresh,
    RecheckGh,
    FoldGroup(String),
    FoldRunner(String),
    Open(String, Tab),
    Back,
    Start(String),
    Stop(String),
    Restart(String),
    Folder(String),
    Url(String),
    Vars(Scope),
    Dialog(Dialog),
    RemoteDelete(Scope, u64, String),
    SaveLabels(Scope, u64, Vec<String>),
    MoveGroup(String, u64, u64),
    Reregister(String, Box<EditOpts>),
    SetMode(String, String, ServiceOpts, bool),
    SaveEnv(String, Vec<(String, String)>, bool),
    Error(String),
}
type Acts = Vec<Act>;

pub fn show(app: &mut App, ui: &mut Ui) {
    // taken out meanwhile, so drawing can read the rest of `app`
    let mut st = std::mem::take(&mut app.runners_ui);
    let mut acts = Vec::new();
    let runner = app.detail.as_ref().and_then(|d| app.runner(d)).cloned();
    if runner.is_none() || app.tab != Tab::Edit {
        st.edit = None;
    }
    if runner.is_none() || app.tab != Tab::Env {
        st.env = None;
    }
    match runner {
        Some(l) => {
            if let Some(tab) = detail(app, &mut st, ui, &l, &mut acts) {
                app.tab = tab;
                ui.ctx.request_relayout();
            }
        }
        None => list(app, &mut st, ui, &mut acts),
    }
    app.runners_ui = st;
    if !acts.is_empty() {
        ui.ctx.request_repaint();
    }
    for a in acts {
        apply(app, a);
    }
}

fn apply(app: &mut App, act: Act) {
    match act {
        Act::Refresh => {
            app.toast(t("toast.refreshing"));
            app.refresh_all();
        }
        Act::RecheckGh => app.check_gh(),
        Act::FoldGroup(key) => {
            toggle(&mut app.cfg.folded_groups, key);
            save_folds(app);
        }
        Act::FoldRunner(folder) => {
            toggle(&mut app.cfg.folded_runners, folder);
            save_folds(app);
        }
        Act::Open(folder, tab) => app.open_detail(&folder, tab),
        Act::Back => app.detail = None,
        Act::Start(f) => app.quick(&f, t("busy.starting"), ops::runner_start),
        Act::Stop(f) => {
            let working = app.runner(&f).is_some_and(|l| matches!(app.remote_for(l), Remote::Found(r) if r.busy));
            let stop = move |app: &mut App| app.quick(&f, t("busy.stopping"), ops::runner_stop);
            if working {
                app.confirm(t("stop.busy_title"), t("stop.busy_text"), t("act.stop_anyway"), true, stop);
            } else {
                stop(app);
            }
        }
        Act::Restart(f) => app.quick(&f, t("busy.restarting"), ops::runner_restart),
        Act::Folder(f) => {
            if let Err(e) = ops::open_folder(&f) {
                app.toast_err(e);
            }
        }
        Act::Url(u) => {
            if let Err(e) = ops::open_url(&u) {
                app.toast_err(e);
            }
        }
        Act::Vars(scope) => {
            super::vars::open(app, scope);
            app.go(Page::Vars)
        }
        Act::Dialog(d) => create::open(app, d),
        Act::RemoteDelete(scope, id, name) => {
            let text = tf("remote.delete_text_html", &[("name", &name), ("scope", &scope.path)]);
            app.confirm(t("remote.delete_title"), text, t("act.remove"), true, move |app| {
                app.spawn_toast(t("toast.removed"), move || ops::delete_remote(&scope, id), |app| app.refresh_remote());
            });
        }
        Act::SaveLabels(scope, id, labels) => app.spawn(
            move || ops::set_labels(&scope, id, &labels),
            |app, r| {
                if let Some(e) = &mut app.runners_ui.edit {
                    e.saving_labels = false;
                }
                match r {
                    Ok(()) => {
                        app.toast(t("toast.labels_saved"));
                        app.refresh_remote();
                    }
                    Err(e) => app.toast_err(e),
                }
            },
        ),
        Act::MoveGroup(org, group, runner) => {
            app.spawn_toast(t("toast.moved"), move || ops::move_to_group(&org, group, runner), |app| {
                if let Some(e) = &mut app.runners_ui.edit {
                    e.group = None;
                }
                app.refresh_remote();
            });
        }
        Act::Reregister(folder, opts) => {
            let Some(l) = app.runner(&folder) else { return };
            let key = if l.running { "edit.confirm_text_running_html" } else { "edit.confirm_text_html" };
            let text = tf(key, &[("old", &l.name), ("name", &opts.reg.name)]);
            let title = tf("op.reregister", &[("name", &l.name)]);
            app.confirm(t("edit.confirm_title"), text, t("edit.reregister"), false, move |app| {
                app.run_op(title, move |log| ops::reconfigure_runner(&folder, &opts, log), |_, _| {});
            });
        }
        Act::SetMode(folder, mode, svc, start) => {
            let ask = mode == "service" && svc.account == "user" && svc.password.is_empty();
            let go = move |app: &mut App| {
                app.quick(&folder, t("busy.setting_up"), move |f| ops::set_mode(f, &mode, &svc, start));
            };
            if ask {
                app.confirm(t("svc.no_password_title"), t("svc.no_password_text"), t("act.continue_anyway"), false, go);
            } else {
                go(app);
            }
        }
        Act::SaveEnv(folder, vars, restart) => match ops::env_write(&folder, &vars) {
            Ok(()) => {
                app.toast(t("toast.env_saved"));
                if restart {
                    app.quick(&folder, t("busy.restarting"), ops::runner_restart);
                }
            }
            Err(e) => app.toast_err(e),
        },
        Act::Error(e) => app.toast_err(e),
    }
}

fn toggle(list: &mut Vec<String>, key: String) {
    match list.iter().position(|x| *x == key) {
        Some(i) => {
            list.remove(i);
        }
        None => list.push(key),
    }
}

/// Only writes the file; `App::save_config` would also load everything again.
fn save_folds(app: &mut App) {
    if !app.demo {
        if let Err(e) = crate::config::save(&app.cfg) {
            app.toast_err(e);
        }
    }
}

// ---------------------------------------------------------------- shared by list and detail

fn status_of(app: &App, l: &LocalRunner) -> (Color, String) {
    if let Some(b) = app.busy.get(&l.folder) {
        return (colors::BUSY, b.clone());
    }
    let r = app.remote_for(l);
    let online = |s: &str| matches!(r, Remote::Found(r) if r.status == s);
    let (color, key) = if !l.configured {
        (colors::WARN, "st.unregistered")
    } else if matches!(r, Remote::Missing) {
        (colors::ERR, "st.not_on_github")
    } else if l.running {
        if matches!(r, Remote::Found(r) if r.busy) {
            (colors::BUSY, "st.busy")
        } else if online("online") {
            (colors::OK, "st.online_ready")
        } else if online("offline") {
            (colors::WARN, "st.connecting")
        } else {
            (colors::OK, "st.running")
        }
    } else if online("online") {
        (colors::OK, "st.online")
    } else {
        (colors::MUTED, "st.stopped")
    };
    (color, t(key))
}

const MODES: [&str; 3] = ["manual", "logon", "service"];

fn mode_index(mode: &str) -> usize {
    MODES.iter().position(|m| *m == mode).unwrap_or(0)
}
fn mode_label(mode: &str) -> String {
    t(&format!("mode.{}", MODES[mode_index(mode)]))
}
fn mode_desc(mode: &str) -> String {
    t(&format!("mode.{}_desc", MODES[mode_index(mode)]))
}

fn mode_pill(ui: &mut Ui, mode: &str) {
    pill(ui, &mode_label(mode), NEUTRAL).on_hover_text(ui, &mode_desc(mode));
}

/// The runner's page in GitHub's settings.
fn github_url(l: &LocalRunner) -> Option<String> {
    let s = l.scope.as_ref().filter(|_| l.agent_id != 0)?;
    let base = if s.kind == "org" { format!("organizations/{}", s.path) } else { s.path.clone() };
    Some(format!("https://github.com/{base}/settings/actions/runners/{}", l.agent_id))
}

fn display_name(l: &LocalRunner) -> &str {
    if l.name.is_empty() { &l.folder } else { &l.name }
}

/// Default labels first, then the custom ones.
fn labels_of(r: &RemoteRunner, custom: bool) -> Vec<String> {
    r.labels.iter().filter(|l| l.custom == custom).map(|l| l.name.clone()).collect()
}

fn chips(ui: &mut Ui, r: &RemoteRunner) {
    ui.horizontal(|ui| {
        ui.spacing = 6.0;
        for custom in [false, true] {
            let (color, hint) = if custom { (colors::ACCENT_TEXT, "labels.custom") } else { (NEUTRAL, "labels.default") };
            for name in labels_of(r, custom) {
                pill(ui, &name, color).on_hover_text(ui, &t(hint));
            }
        }
    });
}

fn remote_chips(ui: &mut Ui, r: Remote) {
    match r {
        Remote::Unknown => { pill(ui, &t("labels.loading"), NEUTRAL); }
        Remote::Missing => { pill(ui, "—", NEUTRAL); }
        Remote::Found(r) => chips(ui, r),
    }
}

/// What a widget drawn here needs to act as a button: keyboard focus, a name, the hand cursor.
fn clickable(ui: &mut Ui, r: &Response, name: &str) {
    if let Some(n) = ui.access(r.id, Role::Button, r.rect) {
        n.label(name);
    }
    ui.focusable(r.id);
    if r.hovered {
        ui.ctx.cursor = Cursor::Pointer;
    }
}

/// An icon and a small text on one line; a link when `link`.
fn meta(ui: &mut Ui, icon: Icon, text: &str, size: f32, link: bool) -> Response {
    let room = (ui.available().max.x - ui.used().min.x - 20.0).max(40.0);
    let l = ui.layout_text(text, &TextStyle::new(size).truncate(room));
    let r = ui.allocate_response(l.size + vec2(19.0, 2.0), if link { Sense::Click } else { Sense::Hover });
    let (c, muted) = (ui.surface.text_color(), ui.surface.secondary_color());
    let color = if link { c } else { muted };
    if link {
        clickable(ui, &r, &text);
        ui.focus_ring(r.id, r.rect, 5.0);
    }
    let y = r.rect.center().y;
    let at = vec2(r.rect.min.x + 19.0, y - l.size.y * 0.5);
    let mut p = ui.painter();
    p.icon(vec2(r.rect.min.x + 7.0, y), 13.0, icon, muted);
    p.text(at, &l, color);
    if link && r.hovered {
        let base = at.y + l.size.y - 1.0;
        p.line(vec2(at.x, base), vec2(at.x + l.size.x, base), 1.0, color);
    }
    r
}

fn scope_link(ui: &mut Ui, s: Option<&Scope>, size: f32, acts: &mut Acts) {
    match s {
        None => { ui.secondary("—"); }
        Some(s) => {
            let icon = if s.kind == "org" { Icon::Grid } else { Icon::Layers };
            if meta(ui, icon, &s.path, size, true).clicked() {
                acts.push(Act::Url(format!("https://github.com/{}", s.path)));
            }
        }
    }
}

fn start_stop(app: &App, ui: &mut Ui, l: &LocalRunner, small: bool, acts: &mut Acts) {
    let folder = || l.folder.clone();
    let put = |ui: &mut Ui, label: &str, icon: Option<Icon>, tint: Option<Color>| {
        let mut b = Button::new(label);
        if let Some(i) = icon {
            b = b.icon(i);
        }
        b = match tint {
            // light glass lets more light through; the text on it is white
            Some(c) => b.tinted(c.lerp(Color::BLACK, 0.2 * (1.0 - ui.surface.darkness()))),
            None => b.prominent(),
        };
        ui.add(if small { b.small() } else { b }).clicked()
    };
    if !l.configured {
        if put(ui, &t("act.register"), Some(Icon::Plus), None) {
            acts.push(Act::Dialog(Dialog::Register(folder())));
        }
    } else if let Some(b) = app.busy.get(&l.folder) {
        ui.add(Spinner::new().size(16.0));
        ui.secondary(b);
    } else if l.running {
        if put(ui, &t("act.stop"), None, Some(STOP_TINT)) {
            acts.push(Act::Stop(folder()));
        }
    } else if put(ui, &t("act.start"), Some(Icon::Play), Some(START_TINT)) {
        acts.push(Act::Start(folder()));
    }
}

/// The "…" menu of a runner.
fn runner_menu(ui: &mut Ui, l: &LocalRunner, small: bool, acts: &mut Acts) {
    let before = acts.len();
    let height = ui.ctx.theme.control_height;
    if small {
        ui.ctx.theme.control_height = height * 0.8; // as tall as the small buttons beside it
    }
    let menu = MenuButton::new("").icon(Icon::Ellipsis).show(ui, |ui| {
        let folder = || l.folder.clone();
        let mut item = |ui: &mut Ui, label: &str, icon: Icon, act: Act| {
            if ui.add(MenuItem::new(&t(label)).icon(icon)).clicked() {
                acts.push(act);
            }
        };
        if l.configured && l.running {
            item(ui, "act.restart", Icon::Play, Act::Restart(folder()));
        }
        item(ui, "tab.logs", Icon::Copy, Act::Open(folder(), Tab::Logs));
        item(ui, "tab.edit", Icon::Pencil, Act::Open(folder(), Tab::Edit));
        item(ui, "tab.env", Icon::Sliders, Act::Open(folder(), Tab::Env));
        ui.separator();
        item(ui, "act.open_folder", Icon::Folder, Act::Folder(folder()));
        if let Some(url) = github_url(l) {
            item(ui, "act.open_github", Icon::Link, Act::Url(url));
        }
        if let Some(s) = &l.scope {
            item(ui, "nav.vars", Icon::Sliders, Act::Vars(s.clone()));
        }
        ui.separator();
        if ui.add(MenuItem::new(&t("act.delete_dots")).icon(Icon::Trash).destructive()).clicked() {
            acts.push(Act::Dialog(Dialog::Delete(folder())));
        }
    });
    ui.ctx.theme.control_height = height;
    ui.ctx.access_label(menu.id, t("act.more"));
    if acts.len() > before {
        ui.ctx.set_popup(menu.id, false);
    }
}

/// Title and a line below it at the start of a card, buttons at its end.
fn card_head(ui: &mut Ui, title: &str, sub: &str, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        Fill::new().min(220.0).show(ui, |ui| {
            ui.spacing = 3.0;
            ui.subheading(title);
            if !sub.is_empty() {
                ui.caption(sub);
            }
        });
        actions(ui);
    });
}

// ---------------------------------------------------------------- list

fn list(app: &App, st: &mut State, ui: &mut Ui, acts: &mut Acts) {
    let width = ui.available_width().min(PAGE_WIDTH);
    ScrollArea::new().id("list").content_width(width).insets(24.0, 24.0).show(ui, |ui| {
        ui.spacing = 14.0;
        let running = app.local.iter().filter(|l| l.running).count();
        let sub = tf("list.sub", &[("root", &app.cfg.root), ("count", &app.local.len()), ("running", &running)]);
        ui.scope_id(ui.make_id("head"), |ui| {
            ui.spacing = 6.0;
            widgets::page_head(ui, &t("nav.runners"), &sub, |ui| {
                if ui.button(&t("act.refresh")).clicked() {
                    acts.push(Act::Refresh);
                }
                if ui.add(Button::new(&t("act.new_runner")).icon(Icon::Plus).prominent()).clicked() {
                    acts.push(Act::Dialog(Dialog::Create));
                }
            });
        });

        if let Some(g) = app.gh.as_ref().filter(|g| !g.signed_in) {
            let text = t(if g.installed { "gh.not_signed_in_html" } else { "gh.missing_html" });
            if banner(ui, colors::ERR, &text, Some(&t("act.recheck"))) {
                acts.push(Act::RecheckGh);
            }
        }
        for r in &app.remote {
            if let Some(e) = &r.error {
                banner(ui, colors::WARN, &format!("{}: {e}", r.scope.path), None);
            }
        }

        // ids of their own, so banners that come and go do not move the state below them
        ui.scope_id(ui.make_id("local"), |ui| {
            ui.spacing = 14.0;
            if !app.local_loaded {
                ui.card(|ui| {
                    ui.horizontal_centered(|ui| {
                        ui.add(Spinner::new().size(18.0));
                        ui.secondary(&t("list.loading"));
                    });
                });
            } else if app.local.is_empty() {
                empty(app, ui, acts);
            } else {
                groups(app, &mut st.filter, ui, acts);
            }
        });
        ui.scope_id(ui.make_id("remote"), |ui| remote_only(app, ui, acts));
    });
}

fn empty(app: &App, ui: &mut Ui, acts: &mut Acts) {
    ui.card(|ui| {
        ui.space(14.0);
        ui.horizontal_centered(|ui| ui.subheading(&tf("list.empty_title", &[("root", &app.cfg.root)])));
        ui.horizontal_centered(|ui| ui.secondary(&t("list.empty_text")));
        ui.space(8.0);
        ui.horizontal_centered(|ui| {
            if ui.add(Button::new(&t("act.new_runner")).icon(Icon::Plus).prominent()).clicked() {
                acts.push(Act::Dialog(Dialog::Create));
            }
        });
        ui.space(14.0);
    });
}

/// A message across the page. Returns whether its button was clicked.
fn banner(ui: &mut Ui, color: Color, text: &str, button: Option<&str>) -> bool {
    let mut clicked = false;
    let (_, rect) = ui.scope(|ui| {
        ui.card(|ui| {
            ui.horizontal(|ui| {
                dot(ui, color);
                Fill::new().min(200.0).show(ui, |ui| ui.label(text));
                if let Some(b) = button {
                    clicked = ui.add(Button::new(b).small()).clicked();
                }
            });
        });
    });
    ui.painter().stroke(rect, Corner::Radius(20.0), 1.0, color.alpha(0.4));
    clicked
}

/// The runners by repository/organization, sorted by its path; runners without one come first.
fn by_scope(local: &[LocalRunner]) -> Vec<(String, Vec<&LocalRunner>)> {
    let mut out: Vec<(String, Vec<&LocalRunner>)> = Vec::new();
    for l in local {
        let key = l.scope.as_ref().map(|s| s.path.as_str()).unwrap_or("");
        match out.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
            Some((_, v)) => v.push(l),
            None => out.push((key.to_string(), vec![l])),
        }
    }
    out.sort_by_key(|(k, _)| k.to_lowercase());
    out
}

fn groups(app: &App, filter: &mut Option<String>, ui: &mut Ui, acts: &mut Acts) {
    let groups = by_scope(&app.local);
    let title = |k: &str| if k.is_empty() { t("list.no_scope") } else { k.to_string() };
    if groups.len() > 1 {
        let mut names = vec![format!("{} ({})", t("list.all"), app.local.len())];
        names.extend(groups.iter().map(|(k, v)| format!("{} ({})", title(k), v.len())));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut i = filter.as_ref().and_then(|f| groups.iter().position(|(k, _)| k == f)).map_or(0, |i| i + 1);
        ui.horizontal(|ui| {
            ui.secondary(&t("list.filter"));
            let width = 300f32.min(ui.available_width());
            if ComboBox::new(&mut i, &names).width(width).show(ui) {
                ui.ctx.request_relayout();
            }
        });
        *filter = (i > 0).then(|| groups[i - 1].0.clone());
    } else {
        *filter = None;
    }

    for (key, runners) in groups.iter().filter(|(k, _)| filter.as_ref().is_none_or(|f| f == k)) {
        let folded = app.cfg.folded_groups.contains(key);
        ui.scope_id(ui.make_id(("group", key)), |ui| {
            ui.spacing = 12.0;
            if group_head(ui, &title(key), runners.len(), folded) {
                acts.push(Act::FoldGroup(key.clone()));
            }
            if folded {
                return;
            }
            let gap = 14.0;
            let columns = if ui.available_width() >= 2.0 * 460.0 + gap { 2 } else { 1 };
            for row in runners.chunks(columns) {
                ui.grid(columns, gap, |ui, i| {
                    if let Some(l) = row.get(i) {
                        ui.scope_id(Id::new(("runner card", &l.folder)), |ui| runner_card(app, ui, l, acts));
                    }
                });
            }
        });
    }
}

fn chevron(ui: &mut Ui, center: Vec2, folded: bool, color: Color) {
    ui.painter().icon(center, 14.0, if folded { Icon::ChevronRight } else { Icon::ChevronDown }, color);
}

/// Returns whether it was clicked.
fn group_head(ui: &mut Ui, title: &str, count: usize, folded: bool) -> bool {
    let w = ui.available_width();
    let r = ui.allocate_response(vec2(w, 28.0), Sense::Click);
    clickable(ui, &r, &title);
    let style = TextStyle::new(15.0).weight(Weight::Semibold);
    let l = ui.layout_text(title, &style.truncate(w - 70.0));
    let n = ui.layout_text(&count.to_string(), &TextStyle::new(12.5));
    let (c, muted) = (ui.surface.text_color(), ui.surface.secondary_color());
    let y = r.rect.center().y;
    chevron(ui, vec2(r.rect.min.x + 9.0, y), folded, if r.hovered { c } else { muted });
    let mut p = ui.painter();
    p.text(vec2(r.rect.min.x + 24.0, y - l.size.y * 0.5), &l, c);
    p.text(vec2(r.rect.min.x + 32.0 + l.size.x, y - n.size.y * 0.5), &n, muted);
    ui.focus_ring(r.id, r.rect, 8.0);
    r.clicked()
}

/// The whole card opens the runner; what is on it does its own thing.
fn runner_card(app: &App, ui: &mut Ui, l: &LocalRunner, acts: &mut Acts) {
    let folder = || l.folder.clone();
    let remote = app.remote_for(l);
    let folded = app.cfg.folded_runners.contains(&l.folder);

    // sensed before the content, which so gets its clicks first; the size is the last frame's
    let id = ui.make_id("card");
    let size: Vec2 = ui.ctx.get(id);
    let card = ui.interact(id, Rect::from_min_size(ui.next_pos(), size), Sense::Click);
    clickable(ui, &card, &display_name(l));
    if card.clicked() {
        acts.push(Act::Open(folder(), Tab::Overview));
    }

    let (_, rect) = ui.scope(|ui| {
        ui.card(|ui| {
            ui.spacing = 11.0;
            let (color, status) = status_of(app, l);
            ui.horizontal(|ui| {
                let r = ui.allocate_response(vec2(18.0, 26.0), Sense::Click);
                clickable(ui, &r, &t("list.fold"));
                ui.focus_ring(r.id, r.rect, 6.0);
                let c = if r.hovered { ui.surface.text_color() } else { ui.surface.secondary_color() };
                chevron(ui, r.rect.center(), folded, c);
                if r.on_hover_text(ui, &t("list.fold")).clicked() {
                    acts.push(Act::FoldRunner(folder()));
                }
                dot(ui, color);
                Fill::new().min(110.0).show(ui, |ui| {
                    let style = TextStyle::new(16.0).weight(Weight::Semibold).truncate(ui.available_width());
                    let c = ui.surface.text_color();
                    ui.styled_text(display_name(l), style, c);
                });
                ui.horizontal(|ui| {
                    ui.spacing = 6.0;
                    pill(ui, &status, color);
                    mode_pill(ui, &l.mode);
                });
            });
            if folded {
                return;
            }
            ui.horizontal(|ui| {
                ui.spacing = 14.0;
                if l.scope.is_some() {
                    scope_link(ui, l.scope.as_ref(), 12.5, acts);
                }
                meta(ui, Icon::Folder, &l.folder, 12.5, false);
                if !l.version.is_empty() {
                    meta(ui, Icon::Info, &format!("v{}", l.version), 12.5, false);
                }
                if let Remote::Found(r) = remote {
                    if !r.group.is_empty() {
                        meta(ui, Icon::Grid, &r.group, 12.5, false).on_hover_text(ui, &t("ov.group"));
                    }
                }
            });
            if l.configured {
                remote_chips(ui, remote);
            }
            line(ui);
            ui.horizontal(|ui| {
                ui.spacing = 8.0;
                start_stop(app, ui, l, true, acts);
                if ui.add(Button::new(&t("tab.logs")).small()).clicked() {
                    acts.push(Act::Open(folder(), Tab::Logs));
                }
                if ui.add(Button::new(&t("tab.edit")).icon(Icon::Pencil).small()).clicked() {
                    acts.push(Act::Open(folder(), Tab::Edit));
                }
                ui.spacer();
                runner_menu(ui, l, true, acts);
            });
        });
    });
    if (rect.size() - size).length() > 0.5 {
        ui.ctx.set(id, rect.size());
        ui.ctx.request_relayout();
    } else {
        ui.ctx.set(id, size); // read again next frame
    }
    let busy = matches!(remote, Remote::Found(r) if r.busy);
    let border = if busy { colors::BUSY.alpha(0.6) } else { widgets::outline(ui).fade(if card.hovered { 2.6 } else { 1.0 }) };
    ui.painter().stroke(rect, Corner::Radius(20.0), 1.0, border);
    ui.focus_ring(id, rect, Corner::Radius(20.0));
}

fn line(ui: &mut Ui) {
    let w = ui.available_width();
    let r = ui.allocate(vec2(w, 1.0));
    let c = ui.surface.separator_color();
    ui.painter().fill(r, 0.0, c);
}

/// Runners GitHub knows that have no folder here.
fn remote_only(app: &App, ui: &mut Ui, acts: &mut Acts) {
    let runners = app.remote_only();
    if runners.is_empty() {
        return;
    }
    ui.space(6.0);
    ui.card(|ui| {
        ui.spacing = 12.0;
        card_head(ui, &t("remote.title"), &t("remote.sub"), |_| {});
        for (scope, r) in runners {
            line(ui);
            ui.scope_id(Id::new(("remote runner", &scope.path, r.id)), |ui| {
                ui.horizontal(|ui| {
                    let (color, key) = if r.busy {
                        (colors::BUSY, "st.busy_short")
                    } else if r.status == "online" {
                        (colors::OK, "st.online")
                    } else {
                        (colors::MUTED, "st.offline")
                    };
                    Fill::new().min(260.0).show(ui, |ui| {
                        ui.spacing = 7.0;
                        ui.horizontal(|ui| {
                            dot(ui, color);
                            ui.strong(&r.name);
                            pill(ui, &t(key), color);
                        });
                        ui.horizontal(|ui| {
                            ui.spacing = 14.0;
                            scope_link(ui, Some(scope), 12.5, acts);
                            ui.caption(&format!("ID {} · {}", r.id, r.os));
                        });
                        chips(ui, r);
                    });
                    if ui.add(Button::new(&t("col.labels")).icon(Icon::Pencil).small()).clicked() {
                        acts.push(Act::Dialog(Dialog::RemoteLabels(scope.clone(), r.id)));
                    }
                    if ui.add(Button::new(&t("act.remove")).icon(Icon::Trash).small().tinted(STOP_TINT)).clicked() {
                        acts.push(Act::RemoteDelete(scope.clone(), r.id, r.name.clone()));
                    }
                });
            });
        }
    });
}

// ---------------------------------------------------------------- detail

/// Returns the tab that was clicked.
fn detail(app: &App, st: &mut State, ui: &mut Ui, l: &LocalRunner, acts: &mut Acts) -> Option<Tab> {
    let mut tab = TABS.iter().position(|x| *x == app.tab).unwrap_or(0);
    ui.with_max_width(PAGE_WIDTH, |ui| {
        ui.space(24.0);
        ui.scope_id(ui.make_id(("head", &l.folder)), |ui| detail_head(app, ui, l, acts));
        ui.space(6.0);
        let labels = [t("tab.overview"), t("tab.logs"), t("tab.edit"), t("tab.env")];
        ui.add(Segmented::new(&mut tab, &labels.each_ref().map(String::as_str)).fit());

        let body = Rect { min: ui.next_pos() + vec2(0.0, 4.0), max: ui.available().max };
        let folder = l.folder.clone();
        ui.in_rect((&folder, app.tab as u8), body, |ui| match app.tab {
            Tab::Logs => st.logs.show(app, ui, l),
            tab => ScrollArea::new().insets(10.0, 24.0).show(ui, |ui| {
                ui.spacing = 14.0;
                match tab {
                    Tab::Edit => {
                        let form = st.edit.get_or_insert_with(|| EditForm::new(app, l));
                        form.show(app, ui, l, acts);
                    }
                    Tab::Env => {
                        let form = st.env.get_or_insert_with(|| EnvForm::new(app, l, acts));
                        form.show(ui, l, acts);
                    }
                    _ => overview(app, ui, l, acts),
                }
            }),
        });
    });
    (TABS[tab] != app.tab).then_some(TABS[tab])
}

fn detail_head(app: &App, ui: &mut Ui, l: &LocalRunner, acts: &mut Acts) {
    let wide = ui.available_width() >= 960.0; // a long name, the pills and the buttons on one line
    ui.horizontal(|ui| {
        let back = ui.add(Button::icon_only(Icon::ChevronLeft));
        ui.ctx.access_label(back.id, t("act.back"));
        if back.on_hover_text(ui, &t("act.back")).clicked() {
            acts.push(Act::Back);
        }
        let (color, status) = status_of(app, l);
        dot(ui, color);
        let title = |ui: &mut Ui, room: f32| {
            let c = ui.surface.text_color();
            ui.styled_text(display_name(l), TextStyle::new(22.0).weight(Weight::Bold).truncate(room), c);
        };
        let pills = |ui: &mut Ui| {
            pill(ui, &status, color);
            mode_pill(ui, &l.mode);
        };
        if wide {
            title(ui, 420.0);
            pills(ui);
            ui.spacer();
        } else {
            Fill::new().min(120.0).show(ui, |ui| {
                ui.spacing = 5.0;
                title(ui, ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing = 6.0;
                    pills(ui)
                });
            });
        }
        ui.horizontal(|ui| {
            ui.spacing = 8.0;
            start_stop(app, ui, l, false, acts);
            if l.configured && l.running && !app.busy.contains_key(&l.folder) && ui.button(&t("act.restart")).clicked() {
                acts.push(Act::Restart(l.folder.clone()));
            }
            runner_menu(ui, l, false, acts);
        });
    });
}

/// One line of a list of facts: its name, and what `f` draws beside it.
fn fact(ui: &mut Ui, name: &str, f: impl FnOnce(&mut Ui)) {
    let (at, w) = (ui.next_pos(), ui.available_width());
    let key = (w * 0.36).min(160.0);
    let bottom = ui.available().max.y.max(at.y);
    let left = Rect { min: at, max: vec2(at.x + key - 12.0, bottom) };
    let right = Rect { min: vec2(at.x + key, at.y), max: vec2(at.x + w, bottom) };
    let (_, a) = ui.in_rect_sized((name, "name"), left, |ui| ui.secondary(name));
    let (_, b) = ui.in_rect_sized((name, "value"), right, |ui| {
        ui.spacing = 4.0;
        f(ui)
    });
    ui.allocate(vec2(w, a.y.max(b.y)));
}

fn fact_text(ui: &mut Ui, name: &str, value: &str) {
    fact(ui, name, |ui| { ui.label(if value.is_empty() { "—" } else { value }); });
}

fn overview(app: &App, ui: &mut Ui, l: &LocalRunner, acts: &mut Acts) {
    let columns = if ui.available_width() >= 820.0 { 2 } else { 1 };
    if columns == 2 {
        ui.grid(2, 14.0, |ui, i| overview_card(app, ui, l, i, acts));
    } else {
        (0..2).for_each(|i| overview_card(app, ui, l, i, acts));
    }
}

fn overview_card(app: &App, ui: &mut Ui, l: &LocalRunner, i: usize, acts: &mut Acts) {
    let remote = app.remote_for(l);
    ui.card(|ui| {
        ui.spacing = 11.0;
        if i == 0 {
            card_head(ui, &t("ov.runner"), "", |ui| {
                if let Some(url) = github_url(l) {
                    if ui.add(Button::new(&t("act.on_github")).icon(Icon::Link).small()).clicked() {
                        acts.push(Act::Url(url));
                    }
                }
            });
            line(ui);
            fact_text(ui, &t("col.name"), &l.name);
            fact_text(ui, &t("ov.id"), &if l.agent_id == 0 { String::new() } else { l.agent_id.to_string() });
            let org = l.scope.as_ref().is_some_and(|s| s.kind == "org");
            fact(ui, &t(if org { "scope.org" } else { "scope.repo" }), |ui| scope_link(ui, l.scope.as_ref(), 14.0, acts));
            fact(ui, &t("ov.gh_status"), |ui| match remote {
                Remote::Unknown => { ui.secondary(&t("ov.loading")); }
                Remote::Missing => { ui.styled_text(&t("ov.not_found"), TextStyle::new(14.0), ink(ui, colors::ERR)); }
                Remote::Found(r) => {
                    let mut s = t(if r.status == "online" { "st.online" } else { "st.offline" });
                    if r.busy {
                        s = format!("{s} · {}", t("st.busy"));
                    }
                    ui.label(&s);
                }
            });
            if let Remote::Found(r) = remote {
                if !r.group.is_empty() {
                    fact_text(ui, &t("ov.group"), &r.group);
                }
            }
            fact(ui, &t("col.labels"), |ui| remote_chips(ui, remote));
            let mut version = l.version.clone();
            if l.disable_update {
                version = format!("{version} ({})", t("ov.no_update"));
            }
            fact_text(ui, &t("ov.version"), &version);
            if l.ephemeral {
                fact_text(ui, &t("ov.ephemeral"), &t("ov.ephemeral_yes"));
            }
            return;
        }
        card_head(ui, &t("ov.this_pc"), "", |ui| {
            if ui.add(Button::new(&t("act.open_folder")).icon(Icon::Folder).small()).clicked() {
                acts.push(Act::Folder(l.folder.clone()));
            }
        });
        line(ui);
        fact(ui, &t("ov.folder"), |ui| { mono(ui, &l.dir); });
        fact(ui, &t("ov.work"), |ui| { mono(ui, if l.work.is_empty() { "_work" } else { &l.work }); });
        fact_text(ui, &t("ov.start_mode"), &mode_label(&l.mode));
        if let Some(s) = &l.service {
            fact(ui, &t("ov.service"), |ui| { mono(ui, &s.name); });
            let delayed = if s.delayed { format!(" ({})", t("ov.delayed")) } else { String::new() };
            fact_text(ui, &t("ov.service_state"), &format!("{} · {}: {}{delayed}", s.state, t("ov.start"), s.start));
            fact_text(ui, &t("ov.account"), &s.account);
        }
        if let Some(k) = &l.task {
            fact_text(ui, &t("ov.task"), &k.name);
            fact(ui, &t("ov.task_state"), |ui| {
                ui.label(&k.state);
                if !k.ours {
                    ui.caption(&t("ov.old_task"));
                }
            });
        }
        fact(ui, &t("ov.processes"), |ui| {
            for p in &l.processes {
                mono(ui, &format!("{}  PID {}", p.name, p.pid));
            }
            if l.processes.is_empty() {
                let in_service = l.mode == "service" && l.running;
                ui.secondary(&t(if in_service { "ov.in_service" } else { "ov.none" }));
            }
        });
    });
}

// ---------------------------------------------------------------- logs tab

const LOG_ROW: f32 = 18.0;
const LOG_POLL: f64 = 1.5;
const LOG_KINDS: [&str; 5] = ["job", "console", "runner", "worker", "other"];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Level {
    Plain,
    Error,
    Warn,
    Good,
    Info,
}

/// A line on screen: a part of `Logs::text`.
struct LogRow {
    start: usize,
    end: usize,
    level: Level,
}

struct Logs {
    folder: String,
    files: Vec<LogFile>,
    files_loaded: bool,
    file: Option<String>,
    text: String,
    size: u64,
    truncated: bool,
    error: Option<String>,
    filter: String,
    live: bool,
    wrap: bool,
    rows: Vec<LogRow>,
    /// The filter and the characters per row that `rows` were made with; `None` = make them again.
    laid_out: Option<(String, usize)>,
    /// Go to the end once the rows are there.
    jump: bool,
    files_task: Task<Vec<LogFile>>,
    tail_task: Task<Tail>,
    due: f64,
    tick: u32,
}

impl Default for Logs {
    fn default() -> Self {
        Logs {
            folder: String::new(),
            files: Vec::new(),
            files_loaded: false,
            file: None,
            text: String::new(),
            size: 0,
            truncated: false,
            error: None,
            filter: String::new(),
            live: true,
            wrap: true,
            rows: Vec::new(),
            laid_out: None,
            jump: true,
            files_task: Task::default(),
            tail_task: Task::default(),
            due: 0.0,
            tick: 0,
        }
    }
}

impl Logs {
    fn load_files(&mut self, demo: bool) {
        let folder = self.folder.clone();
        self.files_task = Task::spawn(move || if demo { Ok(demo_files()) } else { ops::logs_list(&folder) });
    }

    fn load_tail(&mut self, demo: bool) {
        let Some(file) = self.file.clone() else { return };
        let folder = self.folder.clone();
        self.tail_task =
            Task::spawn(move || if demo { Ok(demo_tail()) } else { ops::logs_tail(&folder, &file, 768 * 1024) });
    }

    fn open(&mut self, file: Option<String>, demo: bool) {
        self.file = file;
        self.set_text(String::new());
        self.size = 0;
        self.truncated = false;
        self.error = None;
        self.jump = true;
        self.tail_task = Task::default();
        self.load_tail(demo);
    }

    fn set_text(&mut self, text: String) {
        self.text = text;
        self.laid_out = None;
    }

    fn poll(&mut self, app: &App, ui: &mut Ui, folder: &str) {
        if self.folder != folder {
            let (live, wrap, filter) = (self.live, self.wrap, std::mem::take(&mut self.filter));
            *self = Logs { folder: folder.to_string(), live, wrap, filter, ..Default::default() };
        }
        let first = !self.files_loaded && !self.files_task.running();
        if first {
            self.load_files(app.demo);
        }
        if let Some(r) = self.files_task.poll() {
            self.files = r.unwrap_or_default();
            self.files_loaded = true;
            if !self.files.iter().any(|f| Some(&f.file) == self.file.as_ref()) {
                let of = |kind: &str| self.files.iter().find(|f| f.kind == kind);
                let pick = of("console").or(of("runner")).or(self.files.first()).map(|f| f.file.clone());
                self.open(pick, app.demo);
            }
        }
        match self.tail_task.poll() {
            Some(Ok(r)) => {
                self.error = None;
                self.size = r.size;
                self.truncated = r.truncated;
                let text = r.text.replace('\r', "").replace('\t', "    ");
                if text != self.text {
                    self.set_text(text);
                }
            }
            Some(Err(e)) => self.error = Some(e),
            None => {}
        }
        if self.live {
            if app.now >= self.due {
                self.due = app.now + LOG_POLL;
                self.tick += 1;
                if self.tick % 4 == 0 && !self.files_task.running() {
                    self.load_files(app.demo);
                }
                if !self.tail_task.running() {
                    self.load_tail(app.demo);
                }
            }
            ui.ctx.request_repaint_after(Duration::from_secs_f64((self.due - app.now).max(0.01)));
        }
    }

    fn show(&mut self, app: &App, ui: &mut Ui, l: &LocalRunner) {
        self.poll(app, ui, &l.folder);
        let all = ui.available();
        let all = Rect { min: all.min + vec2(0.0, 10.0), max: all.max - vec2(0.0, 24.0) };
        let side = if all.width() > 760.0 { 260.0 } else { 190.0 };
        let left = Rect { min: all.min, max: vec2(all.min.x + side, all.max.y) };
        let right = Rect { min: vec2(left.max.x + 14.0, all.min.y), max: all.max };
        // as `Ui::card` draws them
        let dark = ui.surface.darkness() > 0.5;
        let (fill, border) = (if dark { Color::gray(0.13).alpha(0.88) } else { Color::white(0.86) }, widgets::outline(ui));
        for r in [left, right] {
            let mut p = ui.painter();
            p.fill(r, Corner::Radius(20.0), fill);
            p.stroke(r, Corner::Radius(20.0), 1.0, border);
        }
        let pick = ui.in_rect("files", left.shrink(8.0), |ui| self.file_list(ui));
        if let Some(f) = pick {
            self.open(Some(f), app.demo);
            ui.ctx.request_repaint();
        }
        ui.in_rect("view", right.shrink2(vec2(14.0, 12.0)), |ui| self.view(ui));
    }

    /// Returns the file that was clicked.
    fn file_list(&self, ui: &mut Ui) -> Option<String> {
        let mut pick = None;
        ScrollArea::new().id("files").insets(4.0, 4.0).show(ui, |ui| {
            ui.spacing = 2.0;
            if self.files.is_empty() {
                ui.padded(vec2(10.0, 8.0), |ui| {
                    ui.caption(&t(if self.files_loaded { "logs.none" } else { "logs.loading" }));
                });
                return;
            }
            for kind in LOG_KINDS {
                let max = if kind == "worker" || kind == "runner" { 25 } else { 50 };
                let mut files = self.files.iter().filter(|f| f.kind == kind).take(max).peekable();
                if files.peek().is_none() {
                    continue;
                }
                ui.padded(vec2(10.0, 6.0), |ui| ui.caption(&t(&format!("logs.kind_{kind}"))));
                for f in files {
                    if self.file_row(ui, f) {
                        pick = Some(f.file.clone());
                    }
                }
            }
        });
        pick
    }

    fn file_row(&self, ui: &mut Ui, f: &LogFile) -> bool {
        let w = ui.available_width();
        let rect = ui.allocate(vec2(w, 46.0));
        let r = ui.interact(Id::new(("log file", &self.folder, &f.file)), rect, Sense::Click);
        clickable(ui, &r, &f.file);
        let open = self.file.as_ref() == Some(&f.file);
        let (c, muted) = (ui.surface.text_color(), ui.surface.secondary_color());
        let name = f.file.strip_prefix("pages/").unwrap_or(&f.file);
        let name = ui.layout_text(name, &TextStyle::new(12.0).mono().truncate(w - 20.0));
        let info = format!("{}   {}", fmt_time(f.modified), fmt_bytes(f.size));
        let info = ui.layout_text(&info, &TextStyle::new(11.5).truncate(w - 20.0));
        let hover = ui.surface.fill_color().fade(0.5);
        let mut p = ui.painter();
        if open {
            p.fill(rect, Corner::Radius(12.0), colors::ACCENT.alpha(0.16));
            p.stroke(rect, Corner::Radius(12.0), 1.0, colors::ACCENT.alpha(0.35));
        } else if r.hovered {
            p.fill(rect, Corner::Radius(12.0), hover);
        }
        p.text(rect.min + vec2(10.0, 6.0), &name, c);
        p.text(rect.min + vec2(10.0, 25.0), &info, muted);
        ui.focus_ring(r.id, rect, 12.0);
        // a long name is cut: all of it in the tooltip
        r.on_hover_text(ui, &f.file).clicked()
    }

    fn view(&mut self, ui: &mut Ui) {
        let mut to_end = false;
        ui.horizontal(|ui| {
            let c = ui.surface.text_color();
            Fill::new().min(120.0).show(ui, |ui| {
                let style = TextStyle::new(12.5).mono().truncate(ui.available_width());
                ui.styled_text(self.file.as_deref().unwrap_or(""), style, c);
            });
            if self.file.is_some() {
                let tail = if self.truncated { format!(" · {}", t("logs.tail")) } else { String::new() };
                ui.caption(&format!("{}{tail}", fmt_bytes(self.size)));
            }
            // text on screen cannot be selected, so there is a button for it
            if ui.add(Button::icon_only(Icon::Copy).small()).clicked() {
                ui.ctx.copy_text(self.shown_text());
            }
            let end = ui.add(Button::icon_only(Icon::ChevronDown).small());
            ui.ctx.access_label(end.id, t("logs.bottom"));
            to_end = end.on_hover_text(ui, &t("logs.bottom")).clicked();
        });
        ui.horizontal(|ui| {
            Fill::new().min(120.0).show(ui, |ui| {
                let w = ui.available_width();
                if ui.add(TextEdit::new(&mut self.filter).hint(&t("logs.filter")).search().width(w)).changed() {
                    self.jump = true;
                }
            });
            ui.checkbox(&mut self.live, &t("logs.live"));
            ui.checkbox(&mut self.wrap, &t("logs.wrap"));
        });
        line(ui);

        if let Some(e) = &self.error {
            ui.styled_text(e, TextStyle::new(12.5).mono(), ink(ui, colors::ERR));
            return;
        }
        ui.spacing = 0.0;
        ui.space(8.0);
        let style = TextStyle::new(12.0).mono();
        let char_width = (ui.layout_text("0000000000", &style).size.x / 10.0).max(1.0);
        let (w, h) = (ui.available_width() - 12.0, ui.available_height());
        // a huge line goes on in the next row also without wrapping
        let columns = if self.wrap { ((w / char_width) as usize).max(20) } else { 2000 };
        let offset = scroll_offset(ui, "log");
        let at_end = offset.y + h >= self.rows.len() as f32 * LOG_ROW - 30.0;
        let key = (self.filter.trim().to_lowercase(), columns);
        if self.laid_out.as_ref() != Some(&key) {
            self.rows = log_rows(&self.text, &key.0, columns);
            self.laid_out = Some(key);
            to_end |= self.jump || (at_end && self.live);
            self.jump = self.text.is_empty();
        }
        if to_end {
            set_scroll_offset(ui, "log", vec2(offset.x, 1.0e6));
            ui.ctx.request_repaint();
        }
        let area = if self.wrap {
            ScrollArea::new()
        } else {
            let longest = self.rows.iter().map(|r| r.end - r.start).max().unwrap_or(0) as f32;
            ScrollArea::both().content_width((longest * char_width + 12.0).max(w))
        };
        let find = self.filter.trim().to_ascii_lowercase();
        area.id("log").show_rows(ui, LOG_ROW, self.rows.len(), |ui, range| {
            for row in &self.rows[range] {
                let text = &self.text[row.start..row.end];
                let l = ui.layout_text(text, &style);
                let w = ui.available_width();
                let r = ui.allocate(vec2(w, LOG_ROW));
                let color = match row.level {
                    Level::Plain => ui.surface.text_color().fade(0.82),
                    Level::Info => ink(ui, colors::MUTED),
                    Level::Error => ink(ui, colors::ERR),
                    Level::Warn => ink(ui, colors::WARN),
                    Level::Good => ink(ui, colors::OK),
                };
                let mut p = ui.painter();
                for (a, b) in matches(text, &find) {
                    let (x, end) = (l.caret(a).0, l.caret(b).0);
                    let mark = Rect { min: vec2(r.min.x + x, r.min.y + 1.0), max: vec2(r.min.x + end, r.max.y - 1.0) };
                    p.fill(mark, 3.0, colors::ACCENT.alpha(0.4));
                }
                p.text(vec2(r.min.x, r.center().y - l.size.y * 0.5), &l, color);
            }
        });
    }

    /// What the filter leaves of the text, with its own line breaks.
    fn shown_text(&self) -> String {
        let find = self.filter.trim().to_lowercase();
        let lines = self.text.lines().filter(|l| find.is_empty() || l.to_lowercase().contains(&find));
        lines.collect::<Vec<_>>().join("\n")
    }
}

/// Cuts the last lines that contain `find` (lowercase) into rows of `columns` characters.
fn log_rows(text: &str, find: &str, columns: usize) -> Vec<LogRow> {
    const MAX_LINES: usize = 6000;
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut at = 0;
    for l in text.split('\n') {
        if find.is_empty() || l.to_lowercase().contains(find) {
            lines.push((at, l));
        }
        at += l.len() + 1;
    }
    // the empty rest after the last line break
    if lines.last().is_some_and(|(_, l)| l.is_empty()) {
        lines.pop();
    }
    let skip = lines.len().saturating_sub(MAX_LINES);
    let mut rows = Vec::new();
    for (at, l) in &lines[skip..] {
        let level = level_of(l);
        let mut start = 0;
        for (n, (i, _)) in l.char_indices().enumerate() {
            if n > 0 && n % columns == 0 {
                rows.push(LogRow { start: at + start, end: at + i, level });
                start = i;
            }
        }
        rows.push(LogRow { start: at + start, end: at + l.len(), level });
    }
    rows
}

fn level_of(line: &str) -> Level {
    let word = |s: &str, words: &[&str]| {
        s.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| words.contains(&w))
    };
    let lower = line.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| line.contains(w));
    if word(&lower, &["err", "error", "fatal"]) || lower.contains("exception") || lower.contains("failed") {
        Level::Error
    } else if word(&lower, &["warn", "warning"]) {
        Level::Warn
    } else if any(&["√", "Succeeded", "Listening for Jobs", "Connected to GitHub"]) {
        Level::Good
    } else if word(line, &["INFO", "VERB"]) {
        Level::Info
    } else {
        Level::Plain
    }
}

/// Where `find` (lowercase) is in `text`, as byte ranges. ASCII letters match in both cases.
fn matches(text: &str, find: &str) -> Vec<(usize, usize)> {
    if find.is_empty() {
        return Vec::new();
    }
    text.to_ascii_lowercase().match_indices(find).map(|(i, m)| (i, i + m.len())).collect()
}

fn demo_files() -> Vec<LogFile> {
    let file = |file: &str, kind: &str, size| LogFile { file: file.into(), kind: kind.into(), size, modified: 1_798_000_000 };
    vec![
        file("pages/5f0c_build_1.log", "job", 5_120),
        file("console.log", "console", 18_400),
        file("Runner_20261228-101500-utc.log", "runner", 230_000),
        file("Worker_20261228-101730-utc.log", "worker", 1_420_000),
        file("Worker_20261228-094210-utc.log", "worker", 980_000),
    ]
}

fn demo_tail() -> Tail {
    let mut text = String::from("√ Connected to GitHub\n\nCurrent runner version: '2.330.0'\n");
    for i in 0..30 {
        text += &format!("2026-12-28 10:{:02}:07Z: Listening for Jobs\n[2026-12-28 10:{i:02}:12Z INFO Terminal] WRITE LINE: Running job: build-and-test-the-whole-website-with-a-long-name-{i}\n", i);
        text += match i % 5 {
            2 => "[WARN JobDispatcher] The job takes longer than usual\n",
            4 => "[ERR  Runner] Job failed: exit code 1\n",
            _ => "Job build completed with result: Succeeded\n",
        };
    }
    Tail { size: text.len() as u64, text, truncated: false }
}

// ---------------------------------------------------------------- edit tab

/// Two fields side by side, or below each other when there is no room for it.
fn pair(ui: &mut Ui, mut f: impl FnMut(&mut Ui, usize)) {
    if ui.available_width() >= 560.0 {
        ui.grid(2, 16.0, |ui, i| {
            ui.spacing = 6.0;
            f(ui, i)
        });
    } else {
        for i in 0..2 {
            ui.scope(|ui| {
                ui.spacing = 6.0;
                f(ui, i)
            });
        }
    }
}

struct EditForm {
    /// Filled when GitHub's record is there.
    labels: Option<ChipEditor>,
    saving_labels: bool,
    name: String,
    work: String,
    no_update: bool,
    ephemeral: bool,
    svc_password: String,
    groups_task: Task<Vec<Group>>,
    groups: Option<Result<Vec<Group>, String>>,
    /// The runner group picked; `None` = the one it is in.
    group: Option<usize>,
    mode: ModeFields,
    start: bool,
}

impl EditForm {
    fn new(app: &App, l: &LocalRunner) -> Self {
        let org = l.scope.as_ref().filter(|s| s.kind == "org").map(|s| s.path.clone());
        let groups_task = match org {
            Some(_) if app.demo => Task::spawn(|| {
                let group = |id, name: &str| Group { id, name: name.into(), default: id == 1 };
                Ok(vec![group(1, "Default"), group(2, "Fast")])
            }),
            Some(org) => Task::spawn(move || ops::runner_groups(&org)),
            None => Task::default(),
        };
        let service = l.service.as_ref().map_or_else(ServiceOpts::default, |s| {
            let kind = account_kind(&s.account);
            let user = if kind == "user" { s.account.clone() } else { String::new() };
            ServiceOpts { account: kind.into(), user, password: String::new(), delayed: s.delayed }
        });
        EditForm {
            labels: None,
            saving_labels: false,
            name: l.name.clone(),
            work: if l.work.is_empty() { "_work".into() } else { l.work.clone() },
            no_update: l.disable_update,
            ephemeral: l.ephemeral,
            svc_password: String::new(),
            groups_task,
            groups: None,
            group: None,
            mode: ModeFields::new(&l.mode, &service, &app.info.user),
            start: l.running,
        }
    }

    fn show(&mut self, app: &App, ui: &mut Ui, l: &LocalRunner, acts: &mut Acts) {
        if !l.configured {
            ui.card(|ui| {
                ui.space(12.0);
                ui.horizontal_centered(|ui| ui.subheading(&t("edit.unregistered")));
                ui.horizontal_centered(|ui| {
                    if ui.add(Button::new(&t("act.register_now")).icon(Icon::Plus).prominent()).clicked() {
                        acts.push(Act::Dialog(Dialog::Register(l.folder.clone())));
                    }
                });
                ui.space(12.0);
            });
            return;
        }
        let remote = app.remote_for(l);
        let found = match remote {
            Remote::Found(r) => Some(r),
            _ => None,
        };
        if let (None, Some(r)) = (&self.labels, found) {
            self.labels = Some(ChipEditor::new(labels_of(r, true), labels_of(r, false)));
        }

        ui.card(|ui| self.labels_card(ui, l, remote, acts));
        ui.card(|ui| self.registration_card(ui, l, remote, acts));
        if let Some(org) = l.scope.as_ref().filter(|s| s.kind == "org") {
            ui.card(|ui| self.group_card(ui, &org.path, found, acts));
        }
        ui.card(|ui| {
            card_head(ui, &t("ov.start_mode"), &tf("edit.mode_current", &[("mode", &mode_label(&l.mode))]), |_| {});
            self.mode.show(ui);
            ui.space(2.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.start, &t("edit.start_after"));
                ui.spacer();
                let idle = !app.busy.contains_key(&l.folder);
                let apply = ui.add_enabled(idle, |ui| ui.prominent_button(&t("edit.apply_mode")));
                if apply.clicked() && idle {
                    let svc = self.mode.service();
                    self.mode.forget_password();
                    acts.push(Act::SetMode(l.folder.clone(), self.mode.mode().into(), svc, self.start));
                }
            });
        });
        let (_, rect) = ui.scope(|ui| {
            ui.card(|ui| {
                card_head(ui, &t("edit.delete_title"), &t("edit.delete_sub"), |ui| {
                    if ui.add(Button::new(&t("act.delete_dots")).icon(Icon::Trash).tinted(STOP_TINT)).clicked() {
                        acts.push(Act::Dialog(Dialog::Delete(l.folder.clone())));
                    }
                });
            });
        });
        ui.painter().stroke(rect, Corner::Radius(20.0), 1.0, colors::ERR.alpha(0.3));
    }

    fn labels_card(&mut self, ui: &mut Ui, l: &LocalRunner, remote: Remote, acts: &mut Acts) {
        let ready = matches!(remote, Remote::Found(_)) && !self.saving_labels;
        let mut save = false;
        card_head(ui, &t("col.labels"), &t("edit.labels_sub"), |ui| {
            let b = ui.add_enabled(ready, |ui| ui.add(Button::new(&t("edit.save_labels")).prominent().small()));
            save = b.clicked() && ready;
        });
        if let Some(ed) = &mut self.labels {
            ed.show(ui);
            if let (true, Remote::Found(r), Some(scope)) = (save, remote, &l.scope) {
                self.saving_labels = true;
                acts.push(Act::SaveLabels(scope.clone(), r.id, ed.get()));
            }
        }
        match remote {
            Remote::Unknown => { ui.caption(&t("edit.labels_waiting")); }
            Remote::Missing => { ui.caption(&t("edit.labels_not_registered")); }
            Remote::Found(_) => {}
        }
    }

    fn registration_card(&mut self, ui: &mut Ui, l: &LocalRunner, remote: Remote, acts: &mut Acts) {
        card_head(ui, &t("edit.reg_title"), &t("edit.reg_sub"), |_| {});
        pair(ui, |ui, i| {
            if i == 0 {
                if field(ui, &t("col.name"), |ui| text(ui, &mut self.name, "")) {
                    self.name = self.name.chars().take(64).collect();
                }
            } else {
                field(ui, &t("ov.work"), |ui| {
                    text(ui, &mut self.work, "_work");
                    ui.caption(&t("edit.work_hint"));
                });
            }
        });
        pair(ui, |ui, i| {
            if i == 0 {
                check(ui, &mut self.no_update, &t("opt.no_update"), &t("opt.no_update_hint"));
            } else {
                check(ui, &mut self.ephemeral, &t("opt.ephemeral"), &t("opt.ephemeral_hint"));
            }
        });
        if let Some(s) = l.service.as_ref().filter(|s| account_kind(&s.account) == "user") {
            field(ui, &tf("edit.svc_password", &[("account", &s.account)]), |ui| {
                ui.add(TextEdit::new(&mut self.svc_password).password().width(360.0));
                ui.caption(&t("edit.svc_password_hint"));
            });
        }
        ui.space(2.0);
        // until GitHub answers its labels and group are unknown, and would be lost
        let ready = !matches!(remote, Remote::Unknown);
        let go = ui.add_enabled(ready, |ui| ui.prominent_button(&t("edit.reregister")));
        if go.clicked() && ready {
            let r = if let Remote::Found(r) = remote { Some(r) } else { None };
            let labels = self.labels.as_mut().map(|e| e.get()).unwrap_or_default();
            let reg = Registration {
                name: self.name.trim().into(),
                labels,
                work: self.work.trim().into(),
                group: r.map(|r| r.group.clone()).unwrap_or_default(),
                no_default_labels: r.is_some_and(|r| !r.labels.iter().any(|x| x.name == "self-hosted")),
                replace: true,
                disable_update: self.no_update,
                ephemeral: self.ephemeral,
            };
            let service = ServiceOpts { password: self.svc_password.clone(), ..Default::default() };
            acts.push(Act::Reregister(l.folder.clone(), Box::new(EditOpts { reg, service })));
        }
    }

    fn group_card(&mut self, ui: &mut Ui, org: &str, r: Option<&RemoteRunner>, acts: &mut Acts) {
        if let Some(g) = self.groups_task.poll() {
            self.groups = Some(g);
        }
        let ready = r.is_some() && self.group.is_some();
        let mut go = false;
        card_head(ui, &t("ov.group"), "", |ui| {
            let b = ui.add_enabled(ready, |ui| ui.add(Button::new(&t("edit.move")).prominent().small()));
            go = b.clicked() && ready;
        });
        match &self.groups {
            None => { ui.secondary(&t("edit.groups_loading")); }
            Some(Err(e)) => { ui.styled_text(e, TextStyle::new(13.0), ink(ui, colors::ERR)); }
            Some(Ok(groups)) => {
                let default = t("edit.group_default");
                let names: Vec<String> = groups
                    .iter()
                    .map(|g| if g.default { format!("{} ({default})", g.name) } else { g.name.clone() })
                    .collect();
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                let current = r.and_then(|r| groups.iter().position(|g| g.name == r.group)).unwrap_or(0);
                let mut i = self.group.unwrap_or(current);
                let width = 360f32.min(ui.available_width());
                if ComboBox::new(&mut i, &names).width(width).show(ui) {
                    self.group = (i != current).then_some(i);
                    ui.ctx.request_repaint();
                }
                if let (true, Some(r), Some(g)) = (go, r, groups.get(i)) {
                    acts.push(Act::MoveGroup(org.to_string(), g.id, r.id));
                }
            }
        }
    }
}

// ---------------------------------------------------------------- .env tab

struct EnvRow {
    /// Stays with the row when others are removed.
    id: u64,
    name: String,
    value: String,
}

struct EnvForm {
    rows: Vec<EnvRow>,
    next: u64,
    /// Put the caret into this row's name.
    focus: Option<u64>,
}

impl EnvForm {
    fn new(app: &App, l: &LocalRunner, acts: &mut Acts) -> Self {
        let vars = if app.demo {
            Ok(vec![
                ("LANG".to_string(), "en_US.UTF-8".to_string()),
                ("RUNNER_TOOL_CACHE".to_string(), "D:\\toolcache".to_string()),
            ])
        } else {
            ops::env_read(&l.folder)
        };
        let vars = vars.unwrap_or_else(|e| {
            acts.push(Act::Error(e));
            Vec::new()
        });
        let mut f = EnvForm { rows: Vec::new(), next: 0, focus: None };
        for (name, value) in vars {
            f.add(name, value);
        }
        if f.rows.is_empty() {
            f.add(String::new(), String::new());
        }
        f
    }

    fn add(&mut self, name: String, value: String) -> u64 {
        self.next += 1;
        self.rows.push(EnvRow { id: self.next, name, value });
        self.next
    }

    fn vars(&self) -> Vec<(String, String)> {
        self.rows.iter().map(|r| (r.name.trim().to_string(), r.value.clone())).filter(|(n, _)| !n.is_empty()).collect()
    }

    fn show(&mut self, ui: &mut Ui, l: &LocalRunner, acts: &mut Acts) {
        ui.card(|ui| {
            let sep = if l.dir.contains('\\') { '\\' } else { '/' };
            let path = format!("{}{sep}.env", l.dir);
            card_head(ui, &t("env.title"), &tf("env.sub", &[("path", &path)]), |_| {});
            ui.space(2.0);
            let mut remove = None;
            for r in &mut self.rows {
                ui.scope_id(Id::new(("env row", &l.folder, r.id)), |ui| {
                    ui.spacing = 8.0;
                    let width = ui.available_width() - 36.0 - 2.0 * 8.0;
                    let style = TextStyle::new(13.0).mono();
                    ui.horizontal(|ui| {
                        let name = ui.add(TextEdit::new(&mut r.name).hint("NAME").style(style).width(width * 0.36));
                        if self.focus == Some(r.id) {
                            self.focus = None;
                            ui.ctx.set_focus(Some(name.id));
                            ui.ctx.request_repaint();
                        }
                        ui.add(TextEdit::new(&mut r.value).hint(&t("env.value")).style(style).width(width * 0.64));
                        let x = ui.add(Button::icon_only(Icon::Trash));
                        ui.ctx.access_label(x.id, t("act.remove"));
                        if x.on_hover_text(ui, &t("act.remove")).clicked() {
                            remove = Some(r.id);
                        }
                    });
                });
            }
            if let Some(id) = remove {
                self.rows.retain(|r| r.id != id);
                ui.ctx.request_repaint();
            }
            ui.scope_id(ui.make_id("foot"), |ui| {
                ui.horizontal(|ui| {
                    if ui.add(Button::new(&t("env.add")).icon(Icon::Plus).small()).clicked() {
                        self.focus = Some(self.add(String::new(), String::new()));
                    }
                    ui.spacer();
                    let mut save = |restart| acts.push(Act::SaveEnv(l.folder.clone(), self.vars(), restart));
                    let label = t("common.save");
                    let only = Button::new(&label);
                    if ui.add(if l.running { only } else { only.prominent() }).clicked() {
                        save(false);
                    }
                    if l.running && ui.prominent_button(&t("env.save_restart")).clicked() {
                        save(true);
                    }
                });
                line(ui);
                ui.caption(&t("env.examples_html"));
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::input::Event;
    use rust_glass::{Context, FrameInfo};

    #[test]
    fn groups_by_scope() {
        let app = App::demo();
        let g = by_scope(&app.local);
        let names: Vec<_> = g.iter().map(|(k, v)| (k.as_str(), v.len())).collect();
        assert_eq!(names, [("", 1), ("octo-org", 2), ("octo/website", 2)]);
    }

    #[test]
    fn folding_toggles() {
        let mut app = App::demo();
        apply(&mut app, Act::FoldGroup("octo/website".into()));
        apply(&mut app, Act::FoldRunner("runner-1".into()));
        assert_eq!((app.cfg.folded_groups.len(), app.cfg.folded_runners.len()), (1, 1));
        apply(&mut app, Act::FoldGroup("octo/website".into()));
        assert!(app.cfg.folded_groups.is_empty());
    }

    #[test]
    fn stopping_a_working_runner_asks() {
        let mut app = App::demo();
        apply(&mut app, Act::Stop("runner-1".into()));
        assert!(app.confirm.is_some() && app.busy.is_empty());
    }

    fn frame(app: &mut App, ctx: &mut Context, time: &mut f64, events: &[Event]) {
        *time += 0.016;
        ctx.begin_frame(vec2(1320.0, 860.0), 1.0, *time, events);
        rust_glass::App::update(app, ctx, &FrameInfo::default());
        ctx.end_frame();
    }

    fn click(app: &mut App, ctx: &mut Context, time: &mut f64, at: Vec2) {
        for e in [Event::PointerMoved(at), Event::PointerDown, Event::PointerUp] {
            frame(app, ctx, time, &[e]);
            frame(app, ctx, time, &[]);
        }
    }

    /// The middle of the widgets a screen reader finds under this name.
    fn find(ctx: &Context, name: &str) -> Vec<Vec2> {
        ctx.access_nodes().iter().filter(|n| n.label == name).map(|n| n.rect.center()).collect()
    }

    #[test]
    fn clicks_reach_the_card_and_what_is_on_it() {
        let (mut ctx, mut app, mut time) = (Context::new(), App::demo(), 0.0);
        ctx.set_accessibility(true);
        (0..5).for_each(|_| frame(&mut app, &mut ctx, &mut time, &[]));
        // the first card is that of the unregistered runner-5
        let fold = find(&ctx, &t("list.fold"))[1];
        click(&mut app, &mut ctx, &mut time, fold);
        assert_eq!(app.cfg.folded_runners, ["runner-3"]);
        assert_eq!(app.detail, None);
        click(&mut app, &mut ctx, &mut time, fold);
        assert!(app.cfg.folded_runners.is_empty());

        let group = find(&ctx, "octo/website")[0];
        click(&mut app, &mut ctx, &mut time, group);
        assert_eq!(app.cfg.folded_groups, ["octo/website"]);

        let menu = find(&ctx, &t("act.more"))[1];
        click(&mut app, &mut ctx, &mut time, menu);
        (0..60).for_each(|_| frame(&mut app, &mut ctx, &mut time, &[]));
        assert_eq!(app.detail, None);
        let env = find(&ctx, &t("tab.env"))[0];
        click(&mut app, &mut ctx, &mut time, env);
        assert!(app.detail.as_deref() == Some("runner-3") && app.tab == Tab::Env);

        app.detail = None;
        (0..60).for_each(|_| frame(&mut app, &mut ctx, &mut time, &[]));
        let card = find(&ctx, "pc-gone")[0];
        click(&mut app, &mut ctx, &mut time, card);
        assert!(app.detail.as_deref() == Some("runner-4") && app.tab == Tab::Overview);
    }

    #[test]
    fn log_rows_wrap_and_filter() {
        let text = "abcdef\nüüüü\n\nERROR x\n";
        let show = |find: &str, columns| -> Vec<&str> {
            log_rows(text, find, columns).iter().map(|r| &text[r.start..r.end]).collect()
        };
        assert_eq!(show("", 3), ["abc", "def", "üüü", "ü", "", "ERR", "OR ", "x"]);
        assert_eq!(show("error", 100), ["ERROR x"]);
        assert!(log_rows("", "", 10).is_empty());
        assert_eq!(matches("Error, error", "error"), [(0, 5), (7, 12)]);
    }

    #[test]
    fn log_levels() {
        assert_eq!(level_of("[ERR  Runner] x"), Level::Error);
        assert_eq!(level_of("Job failed"), Level::Error);
        assert_eq!(level_of("terror"), Level::Plain);
        assert_eq!(level_of("##[warning]x"), Level::Warn);
        assert_eq!(level_of("√ Connected to GitHub"), Level::Good);
        assert_eq!(level_of("[INFO x]"), Level::Info);
    }
}
