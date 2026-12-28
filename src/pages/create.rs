//! The dialogs that open from several pages: create, register and delete a runner,
//! and the labels of a runner that exists only on GitHub.

pub mod fields;

use crate::app::{same_scope, App, Remote};
use crate::gh::Scope;
use crate::ops::{self, Packages, Suggestions};
use crate::runners::{self, CreateOpts, DeleteOpts, LocalRunner, Registration, ServiceOpts};
use crate::ui_texts::{t, tf};
use crate::widgets::{self, colors};
use fields::{check, field, text, ChipEditor, ModeFields, ScopeFields};
use rust_glass::prelude::{vec2, Button, Collapsing, Context, Icon, Id, Spinner, TextEdit, TextStyle, Ui, Weight};

#[derive(Clone, PartialEq)]
pub enum Dialog {
    Create,
    /// The folder of an unregistered runner.
    Register(String),
    /// The folder of the runner.
    Delete(String),
    RemoteLabels(Scope, u64),
}

/// The dialogs' own state between frames.
#[derive(Default)]
pub struct State {
    /// The last one opened; it stays set while it animates out.
    dialog: Option<Dialog>,
    open: bool,
    /// Counts the opened dialogs, so each starts with fresh widgets.
    serial: u64,
    title: String,

    scope: ScopeFields,
    name: String,
    /// The name was typed by hand, so it no longer follows the scope.
    name_touched: bool,
    folder: String,
    /// The folder can be edited.
    expert: bool,
    labels: ChipEditor,
    mode: ModeFields,
    reg: Registration,
    start: bool,

    /// The runner to delete.
    runner: LocalRunner,
    del: DeleteOpts,
    /// The labels are on their way to GitHub.
    saving: bool,

    /// Kept for the next dialog. `None` until loaded.
    suggest: Option<Suggestions>,
    suggest_loading: bool,
    /// The newest local runner package, if any.
    package: Option<runners::Package>,
    /// All of them and GitHub's latest. `None` while loading.
    packages: Option<Packages>,
    /// The package file whose deletion is being confirmed.
    deleting: Option<String>,
    /// Goes on when the dialog is closed.
    download: Option<Download>,
}

/// A running download of a runner package.
struct Download {
    rx: std::sync::mpsc::Receiver<String>,
    /// The last progress line.
    line: String,
}

// ---------------------------------------------------------------- names

fn slug(v: &str) -> String {
    let mut out = String::new();
    for c in v.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c) {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches(['-', '.']).to_string()
}

/// `stem`, or `stem-2`, `stem-3`, … until it is not in `taken` (compared without case).
fn unique<'a>(stem: String, taken: impl Iterator<Item = &'a str>) -> String {
    let taken: Vec<String> = taken.map(str::to_lowercase).collect();
    let free = |n: &String| !taken.contains(&n.to_lowercase());
    if free(&stem) {
        return stem;
    }
    (2..).map(|n| format!("{stem}-{n}")).find(free).unwrap_or(stem)
}

fn first_58(s: &str) -> String {
    s.chars().take(58).collect()
}

/// <repo>-<computer>[-n]; for an organization <org>-<computer>[-n].
fn suggest_name(path: &str, computer: &str, local: &[LocalRunner]) -> String {
    let base = slug(path.rsplit('/').next().unwrap_or(""));
    let base = if base.is_empty() { "runner" } else { &base };
    unique(first_58(&format!("{base}-{computer}")), local.iter().map(|l| l.name.as_str()))
}

/// From the name, unique below the runner root.
fn suggest_folder(name: &str, local: &[LocalRunner]) -> String {
    let stem = first_58(&slug(name));
    let stem = if stem.is_empty() { "runner".to_string() } else { stem };
    unique(stem, local.iter().map(|l| l.folder.as_str()))
}

// ---------------------------------------------------------------- open

/// Opens a dialog. Its fields start fresh.
pub fn open(app: &mut App, dialog: Dialog) {
    let known = app.known_scopes();
    let old = std::mem::take(&mut app.create_ui);
    let mut s = State {
        open: true,
        serial: old.serial + 1,
        scope: ScopeFields::new(known.first()),
        start: true,
        suggest: old.suggest,
        suggest_loading: old.suggest_loading,
        download: old.download,
        ..Default::default()
    };
    s.reg.replace = true;
    match &dialog {
        Dialog::Create => {
            s.title = t("create.title");
            s.mode = ModeFields::new("logon", &ServiceOpts::default(), &app.info.user);
            s.reg.work = "_work".into();
        }
        Dialog::Register(folder) => {
            s.title = tf("register.title", &[("folder", folder)]);
            s.name = format!("{}-{folder}", app.info.computer);
            let work = app.runner(folder).map(|l| l.work.clone()).unwrap_or_default();
            s.reg.work = if work.is_empty() { "_work".into() } else { work };
        }
        Dialog::Delete(folder) => match app.runner(folder) {
            Some(l) => {
                s.title = tf("del.title", &[("name", &shown_name(l))]);
                s.runner = l.clone();
            }
            None => s.open = false,
        },
        Dialog::RemoteLabels(scope, id) => {
            let all = app.remote.iter().filter(|x| same_scope(&x.scope, scope)).flat_map(|x| &x.runners);
            match all.into_iter().find(|r| r.id == *id) {
                Some(r) => {
                    s.title = tf("labels.title", &[("name", &r.name)]);
                    let names = |custom| r.labels.iter().filter(|l| l.custom == custom).map(|l| l.name.clone()).collect();
                    s.labels = ChipEditor::new(names(true), names(false));
                }
                None => s.open = false,
            }
        }
    }
    let create = dialog == Dialog::Create;
    let picks_scope = create || matches!(dialog, Dialog::Register(_));
    s.dialog = Some(dialog);
    app.create_ui = s;
    if picks_scope {
        load_suggestions(app);
    }
    if create {
        load_packages(app);
    }
}

fn shown_name(l: &LocalRunner) -> &str {
    if l.name.is_empty() { &l.folder } else { &l.name }
}

fn load_suggestions(app: &mut App) {
    if app.demo {
        app.create_ui.suggest =
            Some(Suggestions { repos: (1..=30).map(|n| format!("octo/project-{n}")).collect(), orgs: vec!["octo-org".into()] });
    }
    if app.create_ui.suggest.is_some() || app.create_ui.suggest_loading {
        return;
    }
    app.create_ui.suggest_loading = true;
    app.spawn(ops::suggestions, |app, r| {
        let s = &mut app.create_ui;
        s.suggest_loading = false;
        s.suggest = Some(r.unwrap_or_default());
    });
}

fn load_packages(app: &mut App) {
    if app.demo {
        let p = runners::Package { file: format!("{}2.330.0{}", runners::PKG_PREFIX, runners::PKG_SUFFIX), version: "2.330.0".into(), size: 101_000_000 };
        app.create_ui.package = Some(p.clone());
        app.create_ui.packages = Some(Packages { local: vec![p], latest: Err("demo".into()) });
        return;
    }
    // the local ones are known at once, GitHub's latest is not
    app.create_ui.package = ops::create_defaults().packages.into_iter().next();
    app.create_ui.packages = None;
    app.spawn(ops::packages, |app, r| {
        app.create_ui.packages = Some(r.unwrap_or_else(|e| Packages { local: Vec::new(), latest: Err(e) }));
    });
}

// ---------------------------------------------------------------- show

/// Called every frame, after the page.
pub fn show_dialogs(app: &mut App, ctx: &mut Context) {
    let Some(dialog) = app.create_ui.dialog.clone() else { return };
    let mut open = app.create_ui.open;
    let title = app.create_ui.title.clone();
    let id = Id::new(("runner dialog", app.create_ui.serial));
    let width = if dialog == Dialog::Create { 780.0 } else { 600.0 };
    widgets::dialog(ctx, id, &mut open, width, &title, |ui| {
        ui.spacing = 14.0;
        // room for the title, the buttons and a margin
        let height = (ui.ctx.screen.height() - 190.0).max(160.0);
        widgets::scroll_up_to(ui, "dialog body", height, |ui| {
            // room for focus rings and the scroll bar
            ui.padded(vec2(8.0, 3.0), |ui| {
                ui.spacing = 14.0;
                match &dialog {
                    Dialog::Create => create_body(app, ui),
                    Dialog::Register(_) => register_body(app, ui),
                    Dialog::Delete(_) => delete_body(app, ui),
                    Dialog::RemoteLabels(..) => app.create_ui.labels.show(ui),
                }
            });
        });
        foot(app, ui, &dialog);
    });
    // `foot` may have closed it as well
    app.create_ui.open &= open;
    if !app.create_ui.open {
        app.create_ui.mode.forget_password();
    }
}

/// Cancel, and the button that does it.
fn foot(app: &mut App, ui: &mut Ui, dialog: &Dialog) {
    ui.horizontal_right(|ui| {
        if ui.button(&t("common.cancel")).clicked() {
            app.create_ui.open = false;
            ui.ctx.request_repaint();
        }
        let (label, icon) = match dialog {
            Dialog::Create => (t("create.go"), Some(Icon::Plus)),
            Dialog::Register(_) => (t("act.register"), None),
            Dialog::Delete(_) => (t("act.delete"), Some(Icon::Trash)),
            Dialog::RemoteLabels(..) => (t("common.save"), None),
        };
        let mut b = Button::new(&label);
        if let Some(i) = icon {
            b = b.icon(i);
        }
        b = if matches!(dialog, Dialog::Delete(_)) { b.tinted(colors::ERR) } else { b.prominent() };
        if ui.add_enabled(!app.create_ui.saving, |ui| ui.add(b)).clicked() {
            match dialog {
                Dialog::Create => create(app),
                Dialog::Register(folder) => register(app, folder),
                Dialog::Delete(folder) => delete(app, folder),
                Dialog::RemoteLabels(scope, id) => save_labels(app, scope, *id),
            }
            ui.ctx.request_repaint();
        }
    });
}

// ---------------------------------------------------------------- create

fn create_body(app: &mut App, ui: &mut Ui) {
    let known = app.known_scopes();
    let s = &mut app.create_ui;
    s.scope.show(ui, &known, s.suggest.as_ref());

    // the name follows the scope until it is typed by hand, the folder follows the name
    if !s.name_touched {
        s.name = suggest_name(&s.scope.scope(&known, s.suggest.as_ref()).path, &app.info.computer, &app.local);
    }
    if !s.expert {
        s.folder = suggest_folder(&s.name, &app.local);
    }
    let root = app.cfg.root.trim_end_matches(std::path::is_separator);
    ui.grid(2, 14.0, |ui, i| {
        if i == 0 {
            field(ui, &t("create.name"), |ui| {
                if text(ui, &mut s.name, "") {
                    s.name = s.name.chars().take(64).collect();
                    s.name_touched = true;
                    ui.ctx.request_relayout();
                }
                ui.caption(&t("create.name_hint"));
            });
        } else {
            field(ui, &t("ov.folder"), |ui| {
                let w = ui.available_width();
                ui.add_enabled(s.expert, |ui| ui.add(TextEdit::new(&mut s.folder).width(w)));
                ui.caption(&format!("{root}{}{}", std::path::MAIN_SEPARATOR, s.folder));
            });
        }
    });
    if check(ui, &mut s.expert, &t("create.expert"), "") {
        ui.ctx.request_relayout();
    }

    field(ui, &t("col.labels"), |ui| {
        s.labels.show(ui);
        ui.caption(&t("create.labels_hint_html"));
    });
    field(ui, &t("ov.start_mode"), |ui| s.mode.show(ui));
    check(ui, &mut s.start, &t("create.start_now"), "");

    ui.scope(|ui| Collapsing::new(&t("create.advanced")).show(ui, |ui| advanced(&mut s.reg, ui)));
    ui.scope(|ui| {
        ui.spacing = 2.0;
        let note = match &app.create_ui.package {
            Some(p) => tf("create.pkg_local_html", &[("file", &p.file)]),
            None => t("create.pkg_download"),
        };
        Collapsing::new(&t("set.package")).show(ui, |ui| packages(app, ui));
        ui.caption(&note);
    });
}

fn advanced(reg: &mut Registration, ui: &mut Ui) {
    ui.spacing = 10.0;
    ui.grid(2, 14.0, |ui, i| {
        if i == 0 {
            field(ui, &t("ov.work"), |ui| text(ui, &mut reg.work, "_work"));
        } else {
            field(ui, &t("create.group"), |ui| text(ui, &mut reg.group, "Default"));
        }
    });
    check(ui, &mut reg.replace, &t("opt.replace"), &t("opt.replace_hint"));
    check(ui, &mut reg.no_default_labels, &t("opt.no_default_labels"), &t("opt.no_default_labels_hint"));
    check(ui, &mut reg.disable_update, &t("opt.no_update"), "");
    check(ui, &mut reg.ephemeral, &t("opt.ephemeral"), &t("opt.ephemeral_hint"));
}

/// The local runner packages, with GitHub's latest to download.
fn packages(app: &mut App, ui: &mut Ui) {
    ui.spacing = 8.0;
    ui.caption(&t("set.package_sub"));
    let Some(p) = app.create_ui.packages.clone() else {
        ui.add(Spinner::new().size(14.0));
        return;
    };
    ui.horizontal(|ui| {
        ui.label(&format!("{}:", t("set.latest")));
        match &p.latest {
            Ok(l) => {
                ui.strong(&l.version);
                if p.local.iter().any(|x| x.version == l.version) {
                    widgets::pill(ui, &t("set.present"), colors::OK);
                } else {
                    widgets::pill(ui, &t("set.not_downloaded"), colors::WARN);
                }
            }
            Err(e) => {
                ui.secondary(e);
            }
        }
    });
    if p.local.is_empty() {
        ui.secondary(&t("set.no_package"));
    }
    for x in &p.local {
        ui.horizontal(|ui| {
            widgets::mono(ui, &x.file);
            ui.caption(&widgets::fmt_bytes(x.size));
            ui.spacer();
            if app.create_ui.deleting.as_deref() != Some(&x.file) {
                let b = ui.add(Button::icon_only(Icon::Trash).small());
                ui.ctx.access_label(b.id, t("act.delete"));
                if b.clicked() {
                    app.create_ui.deleting = Some(x.file.clone());
                    ui.ctx.request_relayout();
                }
            }
        });
        if app.create_ui.deleting.as_deref() == Some(&x.file) {
            let id = ui.make_id(("delete", &x.file));
            ui.scope_id(id, |ui| confirm_delete(app, ui, &x.file));
        }
    }
    if let Some(d) = &mut app.create_ui.download {
        d.line = d.rx.try_iter().last().unwrap_or(std::mem::take(&mut d.line));
        ui.horizontal(|ui| {
            ui.add(Spinner::new().size(14.0));
            ui.secondary(if d.line.is_empty() { "…" } else { &d.line });
        });
    } else if ui.add(Button::new(&t("set.download_latest")).icon(Icon::Download).small()).clicked() {
        download(app);
        ui.ctx.request_relayout();
    }
}

/// Asks in place: a second modal would lose Escape to the dialog.
fn confirm_delete(app: &mut App, ui: &mut Ui, file: &str) {
    ui.spacing = 8.0;
    ui.styled_text(&tf("set.pkg_delete_text_html", &[("file", &file)]), TextStyle::new(13.5), widgets::ink(ui, colors::WARN));
    ui.horizontal(|ui| {
        let no = ui.add(Button::new(&t("common.cancel")).small()).clicked();
        let yes = ui.add(Button::new(&t("act.delete")).small().tinted(colors::ERR)).clicked();
        if yes {
            if let Err(e) = ops::delete_package(file) {
                app.toast_err(e);
            }
            load_packages(app);
        }
        if yes || no {
            app.create_ui.deleting = None;
            ui.ctx.request_relayout();
        }
    });
}

/// Downloads the newest package. The progress shows in the dialog, the end as a message.
fn download(app: &mut App) {
    let (tx, rx) = std::sync::mpsc::channel();
    app.create_ui.download = Some(Download { rx, line: String::new() });
    let work = move || {
        ops::download_package(&|line: &str| {
            let _ = tx.send(line.to_string());
            crate::task::wake();
        })
    };
    app.spawn(work, |app, r| {
        app.create_ui.download = None;
        match r {
            Ok(_) => app.toast(format!("{}: {}", t("op.download"), t("op.done"))),
            Err(e) => app.toast_err(e),
        }
        load_packages(app);
    });
}

fn create(app: &mut App) {
    let Some(scope) = chosen_scope(app) else { return };
    let s = &mut app.create_ui;
    let trimmed = |v: &str| v.trim().to_string();
    let opts = CreateOpts {
        scope: Some(scope),
        folder: trimmed(&s.folder),
        reg: Registration {
            name: trimmed(&s.name),
            labels: s.labels.get(),
            work: trimmed(&s.reg.work),
            group: trimmed(&s.reg.group),
            ..s.reg.clone()
        },
        mode: s.mode.mode().into(),
        service: s.mode.service(),
        start: s.start,
    };
    s.open = false;
    let title = tf("op.create", &[("name", &opts.reg.name)]);
    app.run_op(title, move |log| ops::create_runner(&opts, log), |_, _| {});
}

/// The scope of the dialog, or a message that it is missing.
fn chosen_scope(app: &mut App) -> Option<Scope> {
    let scope = app.create_ui.scope.scope(&app.known_scopes(), app.create_ui.suggest.as_ref());
    if scope.path.is_empty() {
        app.toast_err(t("create.need_scope"));
        return None;
    }
    Some(scope)
}

// ---------------------------------------------------------------- register

fn register_body(app: &mut App, ui: &mut Ui) {
    let known = app.known_scopes();
    let s = &mut app.create_ui;
    s.scope.show(ui, &known, s.suggest.as_ref());
    field(ui, &t("create.name"), |ui| text(ui, &mut s.name, ""));
    field(ui, &t("col.labels"), |ui| s.labels.show(ui));
    check(ui, &mut s.reg.replace, &t("opt.replace"), "");
}

fn register(app: &mut App, folder: &str) {
    let Some(scope) = chosen_scope(app) else { return };
    let s = &mut app.create_ui;
    let reg = Registration { name: s.name.trim().to_string(), labels: s.labels.get(), ..s.reg.clone() };
    s.open = false;
    let folder = folder.to_string();
    let title = tf("op.register", &[("folder", &folder)]);
    app.run_op(title, move |log| ops::register_existing(&folder, &scope, &reg, log), |_, _| {});
}

// ---------------------------------------------------------------- delete

fn delete_body(app: &mut App, ui: &mut Ui) {
    let l = &app.create_ui.runner;
    let busy = matches!(app.remote_for(l), Remote::Found(r) if r.busy);
    let what = match l.mode.as_str() {
        "service" => t("del.what_service"),
        "logon" => t("del.what_task"),
        _ => String::new(),
    };
    let about = tf("del.text_html", &[("what", &what), ("dir", &l.dir)]);
    if busy {
        let id = ui.make_id("busy");
        ui.scope_id(id, |ui| {
            ui.styled_text(&t("del.busy"), TextStyle::new(14.0).weight(Weight::Semibold), widgets::ink(ui, colors::WARN))
        });
    }
    ui.scope(|ui| ui.label(&about));
    let d = &mut app.create_ui.del;
    check(ui, &mut d.keep_folder, &t("del.keep"), &t("del.keep_hint"));
    check(ui, &mut d.force, &t("del.force"), &t("del.force_hint"));
}

fn delete(app: &mut App, folder: &str) {
    let s = &mut app.create_ui;
    s.open = false;
    let opts = s.del.clone();
    let title = tf("op.delete", &[("name", &shown_name(&s.runner))]);
    if app.detail.as_deref() == Some(folder) {
        app.detail = None;
    }
    let folder = folder.to_string();
    app.run_op(title, move |log| ops::delete_runner(&folder, &opts, log), |_, _| {});
}

// ---------------------------------------------------------------- labels of a remote runner

fn save_labels(app: &mut App, scope: &Scope, id: u64) {
    let s = &mut app.create_ui;
    let (scope, labels, serial) = (scope.clone(), s.labels.get(), s.serial);
    s.saving = true;
    app.spawn(move || ops::set_labels(&scope, id, &labels), move |app, r| {
        let mine = app.create_ui.serial == serial;
        if mine {
            app.create_ui.saving = false;
        }
        match r {
            Ok(()) => {
                if mine {
                    app.create_ui.open = false;
                }
                app.toast(t("toast.labels_saved"));
                app.refresh_remote();
            }
            // the dialog stays open for another try
            Err(e) => app.toast_err(e),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(app: &mut App, ctx: &mut Context, time: &mut f64) {
        for _ in 0..30 {
            *time += 0.016;
            ctx.begin_frame(vec2(1100.0, 760.0), 1.0, *time, &[]);
            show_dialogs(app, ctx);
            ctx.end_frame();
        }
    }

    #[test]
    fn suggests_names_and_folders() {
        let l = |name: &str, folder: &str| LocalRunner { name: name.into(), folder: folder.into(), ..Default::default() };
        let local = [l("web-site-PC", "web-site-pc"), l("WEB-SITE-pc-2", "x")];
        assert_eq!(suggest_name("me/Web Site", "PC", &local), "web-site-PC-3");
        assert_eq!(suggest_name("", "PC", &local), "runner-PC");
        assert_eq!(suggest_folder("Web-Site-PC", &local), "web-site-pc-2");
        assert_eq!(suggest_folder("  ", &local), "runner");
        assert!(suggest_folder(&"a/ü".repeat(80), &local).len() <= 58);
    }

    #[test]
    fn name_and_folder_follow_until_edited() {
        let (mut app, mut ctx, mut time) = (App::demo(), Context::new(), 0.0);
        open(&mut app, Dialog::Create);
        frames(&mut app, &mut ctx, &mut time);
        assert_eq!((app.create_ui.name.as_str(), app.create_ui.folder.as_str()), ("website-PC", "website-pc"));
        app.create_ui.scope = ScopeFields::new(Some(&Scope::org("octo-org")));
        frames(&mut app, &mut ctx, &mut time);
        assert_eq!(app.create_ui.folder, "octo-org-pc");
        app.create_ui.name = "Mine".into();
        app.create_ui.name_touched = true;
        app.create_ui.scope = ScopeFields::new(Some(&Scope::repo("octo/website")));
        frames(&mut app, &mut ctx, &mut time);
        assert_eq!((app.create_ui.name.as_str(), app.create_ui.folder.as_str()), ("Mine", "mine"));
        app.create_ui.expert = true;
        app.create_ui.folder = "own".into();
        frames(&mut app, &mut ctx, &mut time);
        assert_eq!(app.create_ui.folder, "own");
    }

    #[test]
    fn opens_only_for_known_runners() {
        let (mut app, mut ctx, mut time) = (App::demo(), Context::new(), 0.0);
        for (d, ok) in [
            (Dialog::Register("runner-5".into()), true),
            (Dialog::Delete("runner-1".into()), true),
            (Dialog::Delete("nope".into()), false),
            (Dialog::RemoteLabels(Scope::org("octo-org"), 9), true),
            (Dialog::RemoteLabels(Scope::org("octo-org"), 99), false),
        ] {
            open(&mut app, d);
            assert_eq!(app.create_ui.open, ok);
            frames(&mut app, &mut ctx, &mut time);
        }
    }
}
