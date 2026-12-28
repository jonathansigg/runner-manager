//! Settings: folder, refresh, language, watched scopes, appearance, GitHub CLI, runner package, admin, about.

use super::vars::{card_head, field, kind_name, trash, ScopeInput};
use crate::app::same_scope;
use crate::config::AppConfig;
use crate::gh::Scope;
use crate::i18n;
use crate::ops::{self, Packages};
use crate::ui_texts::{t, tf, LANGS};
use crate::widgets::{self, colors};
use crate::App;
use rust_glass::prelude::{Button, ComboBox, Fill, Icon, ScrollArea, Spinner, TextEdit, TextStyle, Ui};

/// This page's own state between frames.
#[derive(Default)]
pub struct State {
    /// The settings being edited; `None` shows the saved ones.
    draft: Option<Draft>,
    new_scope: ScopeInput,
    /// `None` until they are loaded.
    packages: Option<Result<Packages, String>>,
    loading: bool,
    /// Counts the loads, so an answer from before a change is dropped.
    load_no: u64,
}

struct Draft {
    root: String,
    secs: String,
    scopes: Vec<Scope>,
}

enum Action {
    Save,
    OpenRoot,
    CheckGh,
    Admin,
    Download,
    DeletePackage(String),
}

pub fn show(app: &mut App, ui: &mut Ui) {
    if app.settings_ui.packages.is_none() && !app.settings_ui.loading {
        load_packages(app);
    }
    // taken out meanwhile; an action needs the whole app
    let mut st = std::mem::take(&mut app.settings_ui);
    let mut action = None;
    ScrollArea::new().insets(24.0, 24.0).content_width(1180.0).show(ui, |ui| {
        ui.spacing = 16.0;
        widgets::page_head(ui, &t("nav.settings"), &format!("Runner Manager {}", app.info.version), |_| {});
        ui.card(|ui| general(app, &mut st, ui, &mut action));
        super::look::card(app, ui);

        // administrator rights matter for Windows services only
        let cards = if cfg!(windows) { 2 } else { 1 };
        let columns = if ui.available_width() >= 760.0 { cards } else { 1 };
        // both cards as high as the higher one, measured in the frame before
        let key = ui.make_id("status cards");
        let known: [f32; 2] = ui.ctx.get(key);
        let mut heights = known;
        ui.grid(columns, 16.0, |ui, column| {
            for i in 0..cards {
                if columns == 1 || column == i {
                    ui.card(|ui| {
                        if i == 0 { gh(app, ui, &mut action) } else { admin(app, ui, &mut action) }
                        heights[i] = ui.used().height();
                        if columns == 2 {
                            ui.space((known[0].max(known[1]) - heights[i]).max(0.0));
                        }
                    });
                }
            }
        });
        if heights != known {
            ui.ctx.set(key, heights);
            ui.ctx.request_relayout();
        }

        ui.card(|ui| packages(&st, ui, &mut action));
        ui.card(|ui| {
            card_head(ui, &t("set.about"), &format!("Runner Manager v{} · GPL-3.0-or-later", app.info.version), |_| {});
            ui.secondary(&t("set.ai_disclaimer"));
        });
    });
    app.settings_ui = st;
    if let Some(a) = action {
        run(app, a);
        ui.ctx.request_repaint();
    }
}

fn run(app: &mut App, action: Action) {
    match action {
        Action::Save => save(app),
        Action::OpenRoot => {
            if let Err(e) = ops::open_folder("") {
                app.toast_err(e);
            }
        }
        Action::CheckGh => app.check_gh(),
        Action::Admin => {
            app.confirm(t("set.restart_admin_title"), t("set.restart_admin_text"), t("act.restart"), false, |app| {
                app.spawn(ops::restart_as_admin, |app, r| match r {
                    Ok(()) => app.quit = true,
                    Err(e) => app.toast_err(e),
                });
            });
        }
        Action::Download => app.run_op(t("op.download"), ops::download_package, |app, _| load_packages(app)),
        Action::DeletePackage(file) => {
            let text = tf("set.pkg_delete_text_html", &[("file", &file)]);
            app.confirm(t("set.pkg_delete_title"), text, t("act.delete"), true, move |app| {
                if let Err(e) = ops::delete_package(&file) {
                    app.toast_err(e);
                }
                load_packages(app);
            });
        }
    }
}

// ---------------------------------------------------------------- general

fn general(app: &mut App, st: &mut State, ui: &mut Ui, action: &mut Option<Action>) {
    let d = st.draft.get_or_insert_with(|| Draft {
        root: app.cfg.root.clone(),
        secs: app.cfg.refresh_secs.to_string(),
        scopes: app.cfg.scopes.clone(),
    });
    ui.subheading(&t("set.general"));
    ui.spacing = 16.0;
    let columns = if ui.available_width() >= 560.0 { 2 } else { 1 };
    ui.grid(columns, 16.0, |ui, column| {
        ui.spacing = 16.0;
        if column == 0 {
            field(ui, &t("set.language"), "", |ui| {
                let mut lang = i18n::lang_index();
                let w = ui.available_width();
                if ComboBox::new(&mut lang, &LANGS.map(|(_, n)| n)).width(w).show(ui) {
                    app.set_language(LANGS[lang].0);
                    ui.ctx.request_relayout();
                }
            });
        }
        if column + 1 == columns {
            field(ui, &t("set.refresh"), "", |ui| {
                let w = ui.available_width();
                if ui.add(TextEdit::new(&mut d.secs).hint("5").width(w)).changed() {
                    d.secs.retain(|c| c.is_ascii_digit());
                    d.secs.truncate(3);
                }
            });
        }
    });
    field(ui, &t("set.root"), &t("set.root_hint"), |ui| {
        ui.horizontal(|ui| {
            Fill::new().min(160.0).show(ui, |ui| {
                let w = ui.available_width();
                ui.add(TextEdit::new(&mut d.root).style(TextStyle::new(13.0).mono()).width(w));
            });
            if ui.add(Button::new(&t("act.open")).icon(Icon::Folder)).clicked() {
                *action = Some(Action::OpenRoot);
            }
        });
    });
    field(ui, &t("set.watch"), &t("set.watch_hint"), |ui| {
        // in one scope, so the field below keeps its state when the list changes
        ui.scope(|ui| {
            if d.scopes.is_empty() {
                ui.secondary(&t("set.watch_none"));
            }
            let mut remove = None;
            for (i, s) in d.scopes.iter().enumerate() {
                let id = ui.make_id((&s.kind, &s.path));
                ui.horizontal(|ui| {
                    widgets::mono(ui, &s.path);
                    ui.caption(&kind_name(s));
                    ui.spacer();
                    if trash(ui, id, &t("act.remove")) {
                        remove = Some(i);
                    }
                });
                ui.separator();
            }
            if let Some(i) = remove {
                d.scopes.remove(i);
                ui.ctx.request_relayout();
            }
        });
        if st.new_scope.show(ui, Button::new(&t("act.add")).icon(Icon::Plus)).1 {
            match st.new_scope.take() {
                Ok(Some(s)) if !d.scopes.iter().any(|x| same_scope(x, &s)) => d.scopes.push(s),
                Ok(_) => {}
                Err(e) => app.toast_err(e),
            }
            ui.ctx.request_relayout();
        }
    });
    if ui.prominent_button(&t("common.save")).clicked() {
        *action = Some(Action::Save);
    }
}

fn save(app: &mut App) {
    let Some(d) = &app.settings_ui.draft else { return };
    let cfg = AppConfig {
        root: d.root.clone(),
        refresh_secs: d.secs.parse().unwrap_or(5),
        scopes: d.scopes.clone(),
        ..app.cfg.clone()
    };
    match app.save_config(cfg) {
        Ok(()) => {
            // the next frame shows what was saved, cleaned
            app.settings_ui.draft = None;
            app.toast(t("toast.settings_saved"));
            load_packages(app); // the folder may be another one
        }
        Err(e) => app.toast_err(e),
    }
}

// ---------------------------------------------------------------- GitHub CLI, administrator

/// gh's status text without the token, which gh itself shows only in part.
fn without_token(detail: &str) -> String {
    let line = |l: &str| match l.split_once("Token: ") {
        Some((before, after)) => {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            format!("{before}Token: ***{}", &after[end..])
        }
        None => l.to_string(),
    };
    detail.trim().lines().map(line).collect::<Vec<_>>().join("\n")
}

fn gh(app: &App, ui: &mut Ui, action: &mut Option<Action>) {
    card_head(ui, "GitHub CLI", "", |ui| {
        ui.add_enabled(app.gh.is_some(), |ui| {
            if ui.add(Button::new(&t("act.check")).small()).clicked() {
                *action = Some(Action::CheckGh);
            }
        });
    });
    match &app.gh {
        None => {
            ui.add(Spinner::new().size(16.0));
        }
        Some(g) if g.signed_in => {
            widgets::pill(ui, &tf("gh.signed_in_as", &[("login", &g.login)]), colors::OK);
            if !g.detail.trim().is_empty() {
                let c = ui.surface.secondary_color();
                ui.styled_text(&without_token(&g.detail), TextStyle::new(12.0).mono(), c);
            }
        }
        Some(g) => {
            let (state, help) = if g.installed {
                ("gh.not_signed_in", "gh.not_signed_in_html")
            } else {
                ("gh.not_installed", "gh.missing_html")
            };
            widgets::pill(ui, &t(state), colors::ERR);
            ui.secondary(&t(help));
        }
    }
}

fn admin(app: &App, ui: &mut Ui, action: &mut Option<Action>) {
    card_head(ui, &t("set.admin"), "", |_| {});
    if app.info.admin {
        widgets::pill(ui, &t("set.is_admin"), colors::OK);
        ui.secondary(&t("set.is_admin_hint"));
    } else {
        widgets::pill(ui, &t("set.normal_user"), colors::MUTED);
        ui.secondary(&t("set.admin_hint"));
        if ui.button(&t("set.restart_admin")).clicked() {
            *action = Some(Action::Admin);
        }
    }
}

// ---------------------------------------------------------------- runner package

/// Lists the packages again. What is shown stays until the answer is there.
fn load_packages(app: &mut App) {
    let st = &mut app.settings_ui;
    st.load_no += 1;
    st.loading = true;
    let no = st.load_no;
    #[cfg(any(test, debug_assertions))]
    if app.demo {
        app.settings_ui.packages = Some(Ok(demo_packages()));
        app.settings_ui.loading = false;
        return;
    }
    app.spawn(ops::packages, move |app, r| {
        let st = &mut app.settings_ui;
        if st.load_no == no {
            st.loading = false;
            st.packages = Some(r);
        }
    });
}

fn packages(st: &State, ui: &mut Ui, action: &mut Option<Action>) {
    card_head(ui, &t("set.package"), &t("set.package_sub"), |ui| {
        if ui.add(Button::new(&t("set.download_latest")).icon(Icon::Download).small()).clicked() {
            *action = Some(Action::Download);
        }
    });
    let p = match &st.packages {
        None => {
            ui.add(Spinner::new().size(16.0));
            return;
        }
        Some(Err(e)) => {
            ui.secondary(e);
            return;
        }
        Some(Ok(p)) => p,
    };
    ui.horizontal(|ui| {
        ui.label(&format!("{}:", t("set.latest")));
        match &p.latest {
            Ok(l) => {
                ui.strong(&l.version);
                // the newest one is first
                if p.local.first().is_some_and(|x| x.version == l.version) {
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
    ui.spacing = 8.0;
    for x in &p.local {
        ui.separator();
        let id = ui.make_id(&x.file);
        ui.horizontal(|ui| {
            widgets::mono(ui, &x.file);
            ui.caption(&widgets::fmt_bytes(x.size));
            ui.spacer();
            if trash(ui, id, &t("act.delete")) {
                *action = Some(Action::DeletePackage(x.file.clone()));
            }
        });
    }
}

#[cfg(any(test, debug_assertions))]
fn demo_packages() -> Packages {
    use crate::runners::{Latest, Package, PKG_PREFIX, PKG_SUFFIX};
    let package = |v: &str| Package {
        file: format!("{PKG_PREFIX}{v}{PKG_SUFFIX}"),
        version: v.into(),
        size: 98_000_000,
    };
    Packages {
        local: vec![package("2.330.0"), package("2.329.0")],
        latest: Ok(Latest { version: "2.331.0".into(), url: String::new(), size: 99_000_000 }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_the_token() {
        let s = "github.com\n  - Token: gho_abc123 (x)\n  - Token scopes: 'repo'\n  - Token: gho_***\n";
        assert_eq!(without_token(s), "github.com\n  - Token: *** (x)\n  - Token scopes: 'repo'\n  - Token: ***");
    }
}
