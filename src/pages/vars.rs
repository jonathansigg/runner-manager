//! Actions variables and secrets of a repository or organization.

use crate::app::same_scope;
use crate::gh::Scope;
use crate::i18n::trf;
use crate::ops::{self, VarsData};
use crate::ui_texts::{t, tf};
use crate::widgets::{self, colors};
use crate::App;
use rust_glass::prelude::{
    vec2, Button, ComboBox, Fill, Icon, Id, Rect, Response, ScrollArea, Spinner, TextEdit, TextStyle, Ui, Weight,
};

/// This page's own state between frames.
#[derive(Default)]
pub struct State {
    /// The repository or organization shown.
    scope: Option<Scope>,
    /// `None` until it is loaded.
    data: Option<VarsData>,
    loading: bool,
    /// Counts the loads, so the answer for a scope the user has left is dropped.
    load_no: u64,
    /// The fields for a scope that is not in the list.
    other: ScopeInput,
    other_open: bool,
    focus_other: bool,
    form: Form,
    form_open: bool,
    saving: bool,
}

/// Shows this scope next time the page opens (used by the runner menu).
pub fn open(app: &mut App, scope: Scope) {
    let st = &mut app.vars_ui;
    st.scope = Some(scope);
    st.data = None;
    st.loading = false;
    st.load_no += 1;
}

/// The dialog for a variable or a secret. It stays filled while it animates out.
#[derive(Default, Clone)]
struct Form {
    secret: bool,
    /// The name it has on GitHub; "" for a new one.
    old: String,
    name: String,
    value: String,
    /// "" in a repository.
    visibility: String,
    visibilities: Vec<&'static str>,
}

enum Action {
    Reload,
    Pick(Scope),
    OnGithub,
    Edit(Form),
    Delete { secret: bool, name: String },
}

/// What a row of either list shows.
struct Row<'a> {
    name: &'a str,
    /// `None` for secrets.
    value: Option<&'a str>,
    visibility: &'a str,
    updated: &'a str,
}

// ---------------------------------------------------------------- shared with the settings

/// A form field: label, widgets, and a hint below ("" for none).
pub(super) fn field<R>(ui: &mut Ui, label: &str, hint: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    let (out, _) = ui.scope(|ui| {
        ui.spacing = 6.0;
        let c = ui.surface.secondary_color();
        ui.styled_text(label, TextStyle::new(12.5).weight(Weight::Semibold), c);
        let out = f(ui);
        if !hint.is_empty() {
            ui.caption(hint);
        }
        out
    });
    out
}

/// A repository or organization typed by hand.
#[derive(Default)]
pub(super) struct ScopeInput {
    org: bool,
    path: String,
}

impl ScopeInput {
    /// Kind, path and a button in a row. Returns the path's field and whether the button was clicked.
    pub(super) fn show(&mut self, ui: &mut Ui, button: Button) -> (Response, bool) {
        let kinds = [t("scope.repo"), t("scope.org")];
        let hint = t(if self.org { "scope.org_ph" } else { "scope.repo_ph" });
        ui.horizontal(|ui| {
            let mut kind = self.org as usize;
            if ComboBox::new(&mut kind, &[&kinds[0], &kinds[1]]).width(160.0).show(ui) {
                self.org = kind == 1;
            }
            let path = Fill::new().min(160.0).max(420.0).show(ui, |ui| {
                let w = ui.available_width();
                ui.add(TextEdit::new(&mut self.path).hint(&hint).width(w))
            });
            (path, ui.add(button).clicked())
        })
    }

    /// The scope typed, and clears the field; `Ok(None)` while it is empty.
    pub(super) fn take(&mut self) -> Result<Option<Scope>, String> {
        let p = self.path.trim();
        let p = p.strip_prefix("https://github.com/").unwrap_or(p);
        let scope = if self.org { Scope::org(p) } else { Scope::repo(p) };
        if scope.path.is_empty() {
            return Ok(None);
        }
        if !scope.valid() {
            return Err(trf("create.bad_scope", &[("path", &scope.path)]));
        }
        self.path.clear();
        Ok(Some(scope))
    }
}

pub(super) fn kind_name(s: &Scope) -> String {
    t(if s.kind == "org" { "scope.org" } else { "scope.repo" })
}

/// The title of a card, a line beside it, and buttons at the end.
pub(super) fn card_head(ui: &mut Ui, title: &str, sub: &str, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.subheading(title);
        if !sub.is_empty() {
            // the subtitle gives way to the buttons, not the other way round
            Fill::new().min(120.0).show(ui, |ui| ui.caption(sub));
        } else {
            ui.spacer();
        }
        actions(ui);
    });
}

/// A round delete button; `label` says what it does.
pub(super) fn trash(ui: &mut Ui, id: Id, label: &str) -> bool {
    let r = ui.add(Button::icon_only(Icon::Trash).small().id(id));
    ui.ctx.access_label(id, label.to_string());
    r.on_hover_text(ui, label).clicked()
}

// ---------------------------------------------------------------- loading

/// Loads the lists of the scope. What is shown stays until the answer is there.
fn load(app: &mut App) {
    let st = &mut app.vars_ui;
    let Some(scope) = st.scope.clone() else { return };
    st.load_no += 1;
    st.loading = true;
    let no = st.load_no;
    #[cfg(any(test, debug_assertions))]
    if app.demo {
        app.vars_ui.data = Some(demo_data(&scope));
        app.vars_ui.loading = false;
        return;
    }
    app.spawn(
        move || ops::vars_list(&scope),
        move |app, r| {
            let st = &mut app.vars_ui;
            if st.load_no == no {
                st.loading = false;
                st.data = Some(r.unwrap_or_else(|e| VarsData { variables: Err(e.clone()), secrets: Err(e) }));
            }
        },
    );
}

// ---------------------------------------------------------------- page

pub fn show(app: &mut App, ui: &mut Ui) {
    let scopes = app.known_scopes();
    // not while the user types another one, the lists may arrive just then
    if app.vars_ui.scope.is_none() && app.vars_ui.other.path.is_empty() {
        app.vars_ui.scope = scopes.first().cloned();
    }
    if app.vars_ui.data.is_none() && !app.vars_ui.loading {
        load(app);
    }

    // taken out meanwhile; an action needs the whole app
    let mut st = std::mem::take(&mut app.vars_ui);
    let mut action = None;
    ScrollArea::new().insets(24.0, 24.0).content_width(1180.0).show(ui, |ui| {
        ui.spacing = 16.0;
        widgets::page_head(ui, &t("nav.vars"), &t("vars.sub_html"), |ui| {
            ui.add_enabled(st.scope.is_some(), |ui| {
                if ui.add(Button::new(&t("act.on_github")).icon(Icon::Link)).clicked() {
                    action = Some(Action::OnGithub);
                }
                if ui.button(&t("act.reload")).clicked() {
                    action = Some(Action::Reload);
                }
            });
        });
        ui.card(|ui| match scope_picker(ui, &mut st, &scopes) {
            Ok(Some(s)) => action = Some(Action::Pick(s)),
            Ok(None) => {}
            Err(e) => app.toast_err(e),
        });
        match (&st.scope, &st.data) {
            (None, _) => {
                ui.card(|ui| ui.horizontal_centered(|ui| ui.secondary(&t("vars.choose"))));
            }
            (_, None) => {
                ui.card(|ui| {
                    ui.horizontal_centered(|ui| {
                        ui.add(Spinner::new().size(16.0));
                        ui.secondary(&t("logs.loading"));
                    })
                });
            }
            (Some(scope), Some(d)) => {
                let org = scope.kind == "org";
                let vars = d.variables.as_ref().map(|l| {
                    let rows = l.iter().map(|v| Row {
                        name: &v.name,
                        value: Some(&v.value),
                        visibility: &v.visibility,
                        updated: &v.updated,
                    });
                    rows.collect::<Vec<_>>()
                });
                ui.card(|ui| list(ui, false, org, vars, &mut action));
                let secrets = d.secrets.as_ref().map(|l| {
                    let rows =
                        l.iter().map(|s| Row { name: &s.name, value: None, visibility: &s.visibility, updated: &s.updated });
                    rows.collect::<Vec<_>>()
                });
                ui.card(|ui| list(ui, true, org, secrets, &mut action));
            }
        }
    });
    let save = dialog(ui, &mut st);
    app.vars_ui = st;

    if save {
        self::save(app);
    }
    if let Some(a) = action {
        run(app, a);
        ui.ctx.request_repaint();
    }
}

/// The list of scopes and, for others, the fields to type one. Returns the one to show.
fn scope_picker(ui: &mut Ui, st: &mut State, scopes: &[Scope]) -> Result<Option<Scope>, String> {
    let mut all = scopes.to_vec();
    if let Some(cur) = &st.scope {
        if !all.iter().any(|s| same_scope(s, cur)) {
            all.push(cur.clone());
        }
    }
    let mut names: Vec<String> = all.iter().map(|s| format!("{}: {}", kind_name(s), s.path)).collect();
    names.push(t("vars.other"));
    let names: Vec<&str> = names.iter().map(|s| &**s).collect();

    let mut picked = Ok(None);
    if !all.is_empty() {
        let shown = st.scope.as_ref().filter(|_| !st.other_open);
        let mut i = shown.and_then(|c| all.iter().position(|s| same_scope(s, c))).unwrap_or(all.len());
        field(ui, &t("col.scope"), "", |ui| {
            // a column, so a long name ends in an ellipsis
            ui.vertical(420.0, |ui| {
                let w = ui.available_width();
                if ComboBox::new(&mut i, &names).width(w).show(ui) {
                    st.other_open = i == all.len();
                    st.focus_other = st.other_open;
                    if let Some(s) = all.get(i) {
                        picked = Ok(Some(s.clone()));
                    }
                    ui.ctx.request_relayout();
                }
            });
        });
    }
    if st.other_open || all.is_empty() {
        field(ui, &t("vars.other_label"), "", |ui| {
            let (path, go) = st.other.show(ui, Button::new(&t("act.load")));
            if std::mem::take(&mut st.focus_other) {
                ui.ctx.set_focus(Some(path.id));
            }
            if go {
                picked = st.other.take();
                st.other_open &= !matches!(picked, Ok(Some(_)));
            }
        });
    }
    picked
}

fn run(app: &mut App, action: Action) {
    let Some(scope) = app.vars_ui.scope.clone() else {
        if let Action::Pick(s) = action {
            app.vars_ui.scope = Some(s);
            load(app);
        }
        return;
    };
    match action {
        Action::Reload => {
            app.vars_ui.data = None;
            load(app);
        }
        Action::Pick(s) => {
            app.vars_ui.scope = Some(s);
            app.vars_ui.data = None;
            load(app);
        }
        Action::OnGithub => {
            let base = if scope.kind == "org" { "organizations/" } else { "" };
            if let Err(e) = ops::open_url(&format!("https://github.com/{base}{}/settings/secrets/actions", scope.path)) {
                app.toast_err(e);
            }
        }
        Action::Edit(form) => {
            app.vars_ui.form = form;
            app.vars_ui.form_open = true;
            app.vars_ui.saving = false;
        }
        Action::Delete { secret, name } => {
            let (title, text) = if secret {
                ("vars.del_secret_title", tf("vars.del_secret_text_html", &[("name", &name), ("scope", &scope.path)]))
            } else {
                ("vars.del_var_title", tf("vars.del_var_text_html", &[("name", &name), ("scope", &scope.path)]))
            };
            app.confirm(t(title), text, t("act.delete"), true, move |app| {
                let ok = t(if secret { "toast.secret_deleted" } else { "toast.var_deleted" });
                let work = move || if secret { ops::secret_delete(&scope, &name) } else { ops::var_delete(&scope, &name) };
                app.spawn_toast(ok, work, load);
            });
        }
    }
}

// ---------------------------------------------------------------- lists

fn visibility_name(v: &str) -> String {
    match v {
        "all" => t("vis.all"),
        "private" => t("vis.private"),
        "selected" => t("vis.selected"),
        _ => v.to_string(),
    }
}

/// The form for a new entry or, with `row`, for an existing one.
fn form(secret: bool, org: bool, row: Option<&Row>) -> Form {
    let old = row.map_or(String::new(), |r| r.name.to_string());
    let now = row.map_or("", |r| r.visibility);
    let mut visibilities = vec!["all", "private"];
    // A variable keeps its chosen repositories. gh cannot set a secret again without naming them,
    // so that one starts with the narrower of the other two.
    if now == "selected" && !secret {
        visibilities.push("selected");
    }
    let visibility = match now {
        _ if !org => "",
        "selected" if secret => "private",
        v if visibilities.contains(&v) => v,
        _ => "all",
    };
    Form {
        secret,
        name: old.clone(),
        old,
        value: row.and_then(|r| r.value).unwrap_or("").to_string(),
        visibility: visibility.to_string(),
        visibilities,
    }
}

fn list(ui: &mut Ui, secret: bool, org: bool, rows: Result<Vec<Row>, &String>, action: &mut Option<Action>) {
    let (title, sub, new, none) = if secret {
        ("vars.secrets", "vars.secrets_sub", "vars.new_secret", "vars.no_secrets")
    } else {
        ("vars.variables", "vars.variables_sub", "vars.new_variable", "vars.no_variables")
    };
    card_head(ui, &t(title), &t(sub), |ui| {
        if ui.add(Button::new(&t(new)).icon(Icon::Plus).small().prominent()).clicked() {
            *action = Some(Action::Edit(form(secret, org, None)));
        }
    });
    let rows = match rows {
        Err(e) => {
            ui.styled_text(e, TextStyle::new(13.0), widgets::ink(ui, colors::ERR));
            return;
        }
        Ok(rows) if rows.is_empty() => {
            ui.secondary(&t(none));
            return;
        }
        Ok(rows) => rows,
    };

    // the columns: name, value, visibility, changed, buttons; the last three have fixed widths
    let width = ui.available_width();
    let wide = width >= 640.0;
    let edit = t(if secret { "vars.set_again" } else { "tab.edit" });
    let edit_w = ui.layout_text(&edit, &TextStyle::new(12.0).weight(Weight::Semibold)).size.x + 43.0;
    let small = ui.ctx.theme.control_height * 0.8;
    let buttons_w = small + 8.0 + if wide { edit_w } else { small };
    let vis_w = if org && wide { 180.0 } else { 0.0 };
    let date_w = if width >= 480.0 { 150.0 } else { 0.0 };
    let rest = (width - buttons_w - vis_w - date_w).max(0.0);
    let name_w = if secret { rest } else { rest * 0.45 };
    let widths = [name_w, rest - name_w, vis_w, date_w, buttons_w];

    ui.spacing = 0.0;
    let columns = |r: Rect| {
        let mut x = r.min.x;
        widths.map(|w| {
            let c = Rect { min: vec2(x, r.min.y), max: vec2(x + (w - 14.0).max(0.0), r.max.y) };
            x += w;
            c
        })
    };
    let least = 120.0 + buttons_w;
    let muted = ui.surface.secondary_color();
    ui.space(10.0);
    let head = ui.allocate_min(vec2(width, 26.0), vec2(least, 26.0));
    let keys = ["col.name", "col.value", "col.visibility", "col.changed"];
    for (i, (key, r)) in keys.iter().zip(columns(head)).enumerate() {
        if r.width() > 0.0 {
            let style = TextStyle::new(11.5).weight(Weight::Semibold);
            ui.row_in_rect((title, "head", i), r, |ui| ui.styled_text(&t(key), style, muted));
        }
    }
    for row in &rows {
        ui.separator();
        let r = ui.allocate_min(vec2(width, 46.0), vec2(least, 46.0));
        let [name, value, vis, date, buttons] = columns(r);
        let c = ui.surface.text_color();
        let mono = TextStyle::new(12.5).mono();
        ui.row_in_rect((title, row.name, 0), name, |ui| {
            ui.styled_text(row.name, mono.weight(Weight::Semibold), c).on_hover_text(ui, row.name)
        });
        if let Some(v) = row.value {
            // one line, and not megabytes of text to lay out
            let line: String = v.chars().take(200).map(|c| if c.is_control() { ' ' } else { c }).collect();
            ui.row_in_rect((title, row.name, 1), value, |ui| {
                let r = ui.styled_text(&line, mono, muted);
                if !line.is_empty() {
                    r.on_hover_text(ui, &line);
                }
            });
        }
        if vis.width() > 0.0 {
            ui.row_in_rect((title, row.name, 2), vis, |ui| ui.caption(&visibility_name(row.visibility)));
        }
        if date.width() > 0.0 {
            ui.row_in_rect((title, row.name, 3), date, |ui| ui.caption(&widgets::fmt_iso(row.updated)));
        }
        let buttons = Rect { min: buttons.min, max: vec2(r.max.x, r.max.y) };
        ui.row_in_rect((title, row.name, 4), buttons, |ui| {
            ui.spacing = 8.0;
            let id = ui.make_id("edit");
            let b = if wide { Button::new(&edit).icon(Icon::Pencil) } else { Button::icon_only(Icon::Pencil) };
            let clicked = ui.add(b.small().id(id)).clicked();
            ui.ctx.access_label(id, format!("{edit}: {}", row.name));
            if clicked {
                *action = Some(Action::Edit(form(secret, org, Some(row))));
            }
            let id = ui.make_id("delete");
            if trash(ui, id, &t("act.delete")) {
                *action = Some(Action::Delete { secret, name: row.name.to_string() });
            }
        });
    }
}

// ---------------------------------------------------------------- dialog

/// Draws the dialog for a variable or a secret. Returns whether to save it.
fn dialog(ui: &mut Ui, st: &mut State) -> bool {
    let f = &mut st.form;
    let title = match (f.secret, f.old.is_empty()) {
        (false, true) => t("vars.new_variable"),
        (false, false) => tf("vars.edit_title", &[("name", &f.old)]),
        (true, true) => t("vars.new_secret"),
        (true, false) => tf("vars.secret_again_title", &[("name", &f.old)]),
    };
    let mut open = st.form_open;
    let (mut save, mut cancel) = (false, false);
    // the kinds have their own ids, so one never shows the caret or scroll position of the other
    widgets::dialog(ui.ctx, Id::new(("variable dialog", f.secret)), &mut open, 560.0, &title, |ui| {
        ui.spacing = 14.0;
        let mono = TextStyle::new(13.0).mono();
        let w = ui.available_width();
        let hint = if f.secret { String::new() } else { t("vars.name_hint_html") };
        field(ui, &t("col.name"), &hint, |ui| {
            // a secret cannot be renamed
            ui.add_enabled(!f.secret || f.old.is_empty(), |ui| {
                let hint = if f.secret { "" } else { "LOCAL_RUNNER" };
                ui.add(TextEdit::new(&mut f.name).hint(hint).style(mono).width(w));
            });
        });
        let hint = if f.secret { t("vars.secret_ph") } else { String::new() };
        field(ui, &t("col.value"), &hint, |ui| {
            ui.add(TextEdit::new(&mut f.value).rows(5).style(mono).width(w));
        });
        if !f.visibility.is_empty() {
            field(ui, &t("col.visibility"), "", |ui| {
                let names: Vec<String> = f.visibilities.iter().map(|v| visibility_name(v)).collect();
                let names: Vec<&str> = names.iter().map(|s| &**s).collect();
                let mut i = f.visibilities.iter().position(|v| *v == f.visibility).unwrap_or(0);
                if ComboBox::new(&mut i, &names).width(260.0).show(ui) {
                    f.visibility = f.visibilities[i].to_string();
                }
            });
        }
        ui.horizontal_right(|ui| {
            if st.saving {
                ui.add(Spinner::new().size(16.0));
            }
            cancel = ui.button(&t("common.cancel")).clicked();
            ui.add_enabled(!st.saving && !f.name.trim().is_empty(), |ui| {
                save = ui.prominent_button(&t("common.save")).clicked();
            });
        });
    });
    if cancel {
        open = false;
        ui.ctx.request_repaint();
    }
    if st.form_open && !open && f.secret {
        f.value.clear(); // no secret stays in memory for longer than needed
    }
    st.form_open = open;
    save
}

fn save(app: &mut App) {
    let Some(scope) = app.vars_ui.scope.clone() else { return };
    app.vars_ui.saving = true;
    let f = app.vars_ui.form.clone();
    let (secret, old, name) = (f.secret, f.old.clone(), f.name.trim().to_string());
    let shown = name.clone();
    let work = move || {
        if secret {
            ops::secret_set(&scope, &name, &f.value, &f.visibility)
        } else {
            ops::var_set(&scope, &old, &name, &f.value, &f.visibility)
        }
    };
    app.spawn(work, move |app, r| {
        // the user may have closed the dialog and opened another one
        let st = &mut app.vars_ui;
        let same = st.saving && st.form.secret == secret && st.form.name.trim() == shown;
        if same {
            st.saving = false;
        }
        match r {
            Ok(()) => {
                if same {
                    st.form_open = false;
                    st.form.value.clear();
                }
                app.toast(t(if secret { "toast.secret_saved" } else { "toast.var_saved" }));
                load(app);
            }
            Err(e) => app.toast_err(e),
        }
    });
}

// ---------------------------------------------------------------- demo

#[cfg(any(test, debug_assertions))]
fn demo_data(scope: &Scope) -> VarsData {
    use crate::vars::{Secret, Variable};
    let visibility = |v: &str| if scope.kind == "org" { v.to_string() } else { String::new() };
    let var = |name: &str, value: &str, v: &str| Variable {
        name: name.into(),
        value: value.into(),
        updated: "2026-01-31T10:00:00Z".into(),
        visibility: visibility(v),
    };
    let secret = |name: &str, v: &str| Secret { name: name.into(), updated: "2026-02-03T08:30:00Z".into(), visibility: visibility(v) };
    VarsData {
        variables: Ok(vec![
            var("LOCAL_RUNNER", "true", "all"),
            var("DEPLOY_TARGETS", "https://staging.example.com, https://www.example.com, https://eu.example.com", "selected"),
        ]),
        secrets: Ok(vec![secret("NPM_TOKEN", "private"), secret("SIGNING_KEY", "all")]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_scopes() {
        let take = |org, path: &str| ScopeInput { org, path: path.into() }.take();
        assert_eq!(take(false, " https://github.com/octo/site/ "), Ok(Some(Scope::repo("octo/site"))));
        assert_eq!(take(true, "octo-org"), Ok(Some(Scope::org("octo-org"))));
        assert_eq!(take(false, "  "), Ok(None));
        assert!(take(false, "octo").is_err());
    }

    #[test]
    fn editing_does_not_widen_the_visibility() {
        let row = Row { name: "A", value: Some("1"), visibility: "selected", updated: "" };
        assert_eq!(form(false, true, Some(&row)).visibility, "selected");
        assert_eq!(form(true, true, Some(&row)).visibility, "private");
        assert_eq!(form(false, true, None).visibility, "all");
        assert_eq!(form(false, false, Some(&row)).visibility, "");
    }
}
