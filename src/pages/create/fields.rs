//! Form pieces of the runner dialogs: labeled fields, the scope picker, the label editor and the
//! start mode with its service options.

use crate::gh::Scope;
use crate::ops::{self, Suggestions};
use crate::runners::ServiceOpts;
use crate::task::Task;
use crate::ui_texts::{t, tf};
use crate::widgets::{self, colors};
use rust_glass::accessibility::Role;
use rust_glass::input::Key;
use rust_glass::prelude::{
    vec2, Button, ComboBox, Corner, Icon, Id, MenuButton, MenuItem, Rect, Sense, Spinner, TextEdit, TextStyle, Ui, Weight,
};

const RADIUS: Corner = Corner::Radius(16.0);

/// A label above whatever `f` draws. Takes one place in the layout, whatever is inside.
pub fn field<R>(ui: &mut Ui, label: &str, f: impl FnOnce(&mut Ui) -> R) -> R {
    let w = ui.available_width();
    ui.vertical(w, |ui| {
        ui.spacing = 6.0;
        let c = ui.surface.secondary_color();
        ui.styled_text(label, TextStyle::new(12.5).weight(Weight::Semibold), c);
        f(ui)
    })
}

/// A one line field as wide as its column.
pub fn text(ui: &mut Ui, value: &mut String, hint: &str) -> bool {
    let w = ui.available_width();
    ui.add(TextEdit::new(value).hint(hint).width(w)).changed()
}

/// A checkbox with an optional explanation below it.
pub fn check(ui: &mut Ui, on: &mut bool, label: &str, hint: &str) -> bool {
    let w = ui.available_width();
    ui.vertical(w, |ui| {
        ui.spacing = 1.0;
        let changed = ui.checkbox(on, label).changed();
        if !hint.is_empty() {
            let at = ui.next_pos();
            let c = ui.surface.secondary_color();
            let size = ui.ctx.theme.caption_size;
            let l = ui.layout_text(hint, &TextStyle::new(size).wrap(w - 31.0));
            ui.allocate(vec2(w, l.size.y));
            ui.painter().text(at + vec2(31.0, 0.0), &l, c);
        }
        changed
    })
}

/// Like `ComboBox`, for long lists: its menu scrolls, and has a search field when there is much
/// to choose from. `busy` is shown as a last row that cannot be chosen.
fn pick_list(ui: &mut Ui, selected: usize, options: &[String], width: f32, query: &mut String, busy: Option<&str>) -> Option<usize> {
    let label = options.get(selected).map_or("", String::as_str);
    let mut pick = None;
    let r = MenuButton::new(label).chevron().min_width(width).menu_width(width).show(ui, |ui| {
        let long = options.len() > 10;
        if long {
            let w = ui.available_width();
            ui.add(TextEdit::new(query).search().width(w));
        }
        let q = query.trim().to_lowercase();
        widgets::scroll_up_to(ui, "options", 300.0, |ui| {
            ui.spacing = 0.0;
            for (i, o) in options.iter().enumerate() {
                // the last one leads to typing it by hand, so it always stays
                if long && i + 1 < options.len() && !o.to_lowercase().contains(&q) {
                    continue;
                }
                let id = ui.make_id(("option", o));
                if ui.scope_id(id, |ui| ui.add(MenuItem::new(o).checked(i == selected)).clicked()).0 {
                    pick = Some(i);
                }
            }
        });
        if let Some(b) = busy {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(12.0));
                ui.caption(b);
            });
        }
    });
    if pick.is_some() {
        ui.ctx.set_popup(r.id, false);
        query.clear();
    }
    pick
}

// ---------------------------------------------------------------- repository / organization

#[derive(Default, Clone, PartialEq, Debug)]
enum Pick {
    /// The first of the list; follows it while it loads.
    #[default]
    First,
    Item(String),
    /// Typed by hand.
    Other,
}

/// Picks a repository or an organization from everything the app and gh know, or a typed one.
#[derive(Default)]
pub struct ScopeFields {
    org: bool,
    pick: Pick,
    path: String,
    query: String,
    /// "Other" was just chosen: the path gets the keyboard focus after this many frames, once the
    /// closed menu has given it back.
    focus_path: u8,
}

/// "https://github.com/owner/repo/" -> "owner/repo"
fn clean_path(v: &str) -> String {
    let v = v.trim();
    let v = v.strip_prefix("https://github.com/").unwrap_or(v);
    v.trim_end_matches('/').to_string()
}

impl ScopeFields {
    /// Starts with `scope`, or the first suggested repository.
    pub fn new(scope: Option<&Scope>) -> Self {
        ScopeFields {
            org: scope.is_some_and(|s| s.kind == "org"),
            pick: scope.map_or(Pick::First, |s| Pick::Item(s.path.clone())),
            ..Default::default()
        }
    }

    fn items(&self, known: &[Scope], sg: Option<&Suggestions>) -> Vec<String> {
        let kind = if self.org { "org" } else { "repo" };
        let more = sg.map_or(&[][..], |s| if self.org { &s.orgs } else { &s.repos });
        let mut out: Vec<String> = Vec::new();
        for p in known.iter().filter(|s| s.kind == kind).map(|s| &s.path).chain(more) {
            if !out.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                out.push(p.clone());
            }
        }
        out
    }

    /// The place in `items`; `items.len()` stands for a typed one.
    fn index(&self, items: &[String]) -> usize {
        match &self.pick {
            Pick::First => 0,
            Pick::Item(p) => items.iter().position(|x| x.eq_ignore_ascii_case(p)).unwrap_or(items.len()),
            Pick::Other => items.len(),
        }
    }

    /// What is chosen; its path is empty while nothing is.
    pub fn scope(&self, known: &[Scope], sg: Option<&Suggestions>) -> Scope {
        let items = self.items(known, sg);
        let path = match (items.get(self.index(&items)), &self.pick) {
            (Some(p), _) => p.clone(),
            (None, Pick::Item(p)) => p.clone(),
            (None, _) => clean_path(&self.path),
        };
        if self.org { Scope::org(&path) } else { Scope::repo(&path) }
    }

    /// `sg` is `None` while the suggestions are loading.
    pub fn show(&mut self, ui: &mut Ui, known: &[Scope], sg: Option<&Suggestions>) {
        field(ui, &t("scope.register_for"), |ui| {
            let kinds = [t("scope.repo"), t("scope.org")];
            let w = ui.available_width();
            ui.horizontal(|ui| {
                ui.spacing = 8.0;
                let mut kind = self.org as usize;
                if ComboBox::new(&mut kind, &[&kinds[0], &kinds[1]]).width(170.0).show(ui) {
                    *self = ScopeFields { org: kind == 1, ..Default::default() };
                    ui.ctx.request_relayout();
                }
                let mut items = self.items(known, sg);
                let n = items.len();
                let mut at = self.index(&items);
                if let (true, Pick::Item(p)) = (at == n, &self.pick) {
                    // preset, but not in the list
                    self.path = p.clone();
                    self.pick = Pick::Other;
                    at = n;
                }
                items.push(t("vars.other"));
                let busy = sg.is_none().then(|| t("scope.loading"));
                if let Some(i) = pick_list(ui, at, &items, w - 178.0, &mut self.query, busy.as_deref()) {
                    self.pick = if i == n { Pick::Other } else { Pick::Item(items[i].clone()) };
                    self.focus_path = if i == n { 4 } else { 0 };
                    ui.ctx.request_relayout();
                }
            });
            let items = self.items(known, sg);
            if self.index(&items) == items.len() {
                let id = ui.make_id("typed path");
                ui.scope_id(id, |ui| {
                    let (w, hint) = (ui.available_width(), t(if self.org { "scope.org_ph" } else { "scope.repo_ph" }));
                    let r = ui.add(TextEdit::new(&mut self.path).hint(&hint).width(w));
                    if r.changed() {
                        self.pick = Pick::Other;
                    }
                    if self.focus_path > 0 {
                        self.focus_path -= 1;
                        if self.focus_path == 0 {
                            ui.ctx.set_focus(Some(r.id));
                        }
                        ui.ctx.request_repaint();
                    }
                });
            }
            ui.caption(&t("scope.admin_hint"));
        });
    }
}

// ---------------------------------------------------------------- labels

/// Labels as chips with a field to add more. Enter, a comma or a space adds what was typed, and
/// Backspace in the empty field removes the last one.
#[derive(Default)]
pub struct ChipEditor {
    items: Vec<String>,
    /// Shown, but not removable.
    locked: Vec<String>,
    input: String,
    focused: bool,
    height: f32,
}

impl ChipEditor {
    pub fn new(items: Vec<String>, locked: Vec<String>) -> Self {
        ChipEditor { items, locked, ..Default::default() }
    }

    fn commit(&mut self) {
        let typed = std::mem::take(&mut self.input);
        for x in typed.split(|c: char| c == ',' || c.is_whitespace()).filter(|x| !x.is_empty()) {
            // GitHub compares labels without case
            if !self.items.iter().chain(&self.locked).any(|l| l.to_lowercase() == x.to_lowercase()) {
                self.items.push(x.to_string());
            }
        }
    }

    /// The labels, including what is still in the field.
    pub fn get(&mut self) -> Vec<String> {
        self.commit();
        self.items.clone()
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let w = ui.available_width();
        let id = ui.make_id("chip editor");
        ui.scope_id(id, |ui| {
            let r = Rect::from_min_size(ui.next_pos(), vec2(w, self.height.max(40.0)));
            let edit = ui.make_id("new label");
            let fill = ui.surface.fill_color();
            ui.painter().fill(r, RADIUS, fill);
            // a click beside the chips goes to the field
            let clicked = ui.interact(id.with("box"), r, Sense::Click).clicked();

            let mut remove = None;
            let ((), used) = ui.scope(|ui| {
                ui.padded(vec2(9.0, 2.0), |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing = 6.0;
                        for l in &self.locked {
                            chip(ui, l, true);
                        }
                        for (i, l) in self.items.iter().enumerate() {
                            if chip(ui, l, false) {
                                remove = Some(i);
                            }
                        }
                        // its own id, so it keeps the focus when the number of chips changes
                        ui.scope_id(edit, |ui| self.field(ui, clicked));
                    });
                });
            });
            if (used.height() - self.height).abs() > 0.5 {
                self.height = used.height();
                ui.ctx.request_relayout();
            }
            if self.focused {
                let c = ui.ctx.theme.accent.alpha(0.55);
                ui.painter().stroke(r, RADIUS, 2.0, c);
            }
            if let Some(i) = remove {
                self.items.remove(i);
                ui.ctx.request_relayout();
            }
        });
    }

    fn field(&mut self, ui: &mut Ui, focus: bool) {
        let n = self.items.len();
        if self.focused {
            if self.input.trim().is_empty() {
                if self.input.is_empty() && ui.ctx.input.take_key(Key::Backspace) {
                    self.items.pop();
                }
            } else if ui.ctx.input.take_key(Key::Enter) {
                self.commit();
            }
        }
        let hint = if self.items.is_empty() { t("labels.placeholder") } else { t("labels.new") };
        let r = ui.add(TextEdit::new(&mut self.input).frameless().hint(&hint).width(190.0).style(TextStyle::new(13.5)));
        if focus {
            ui.ctx.set_focus(Some(r.id));
            ui.ctx.request_repaint();
        }
        let left = self.focused && !r.focused;
        self.focused = r.focused;
        if left || self.input.contains(|c: char| c == ',' || c.is_whitespace()) {
            self.commit();
        }
        if self.items.len() != n {
            ui.ctx.request_relayout();
        }
    }
}

/// One label. Returns `true` when its cross was clicked.
fn chip(ui: &mut Ui, label: &str, locked: bool) -> bool {
    let style = TextStyle::new(12.0).mono();
    let l = ui.layout_text(label, &style.truncate(260.0));
    let cross = if locked { 0.0 } else { 18.0 };
    let r = ui.allocate_response(vec2(l.size.x + 20.0 + cross, 26.0), Sense::Hover);
    let c = ui.surface.text_color();
    let (fill, c) =
        if locked { (ui.surface.strong_fill_color(), c.alpha(0.7)) } else { (colors::ACCENT.alpha(0.24), c) };
    let mut p = ui.painter();
    p.fill(r.rect, Corner::Capsule, fill);
    p.text(vec2(r.rect.min.x + 10.0, r.rect.center().y - l.size.y * 0.5), &l, c);
    if locked {
        r.on_hover_text(ui, &t("labels.default_fixed"));
        return false;
    }
    let at = Rect::from_center_size(vec2(r.rect.max.x - 14.0, r.rect.center().y), vec2(22.0, 24.0));
    let x = ui.interact(r.id.with("remove"), at, Sense::Click);
    ui.focusable(x.id);
    if let Some(n) = ui.access(x.id, Role::Button, at) {
        n.label(tf("labels.remove", &[("name", &label)]));
    }
    ui.painter().icon(at.center(), 12.0, Icon::Close, c.alpha(if x.hovered() { 1.0 } else { 0.65 }));
    ui.focus_ring(x.id, at, Corner::Capsule);
    x.clicked()
}

// ---------------------------------------------------------------- start mode

#[cfg(windows)]
const MODES: [&str; 3] = ["manual", "logon", "service"];
/// Linux has no system-wide service.
#[cfg(not(windows))]
const MODES: [&str; 2] = ["manual", "logon"];
const ACCOUNTS: [&str; 3] = ["network", "system", "user"];

/// "LocalSystem" and the like to "network", "system" or "user"; "" for none.
pub fn account_kind(account: &str) -> &'static str {
    let a = account.to_lowercase();
    match a.as_str() {
        "" => "",
        "localsystem" => "system",
        _ if a.contains("networkservice") || a.contains("network service") => "network",
        _ => "user",
    }
}

/// How a runner starts, with the options of a Windows service.
#[derive(Default)]
pub struct ModeFields {
    mode: usize,
    account: usize,
    user: String,
    password: String,
    delayed: bool,
    test: Task<String>,
    tested: Option<Result<String, String>>,
}

impl ModeFields {
    /// `user` is preset for a service under a user account.
    pub fn new(mode: &str, service: &ServiceOpts, user: &str) -> Self {
        let at = |list: &[&str], x: &str| list.iter().position(|m| *m == x).unwrap_or(0);
        ModeFields {
            mode: at(&MODES, mode),
            account: at(&ACCOUNTS, &service.account),
            user: if service.user.is_empty() { user.to_string() } else { service.user.clone() },
            password: service.password.clone(),
            delayed: service.delayed,
            ..Default::default()
        }
    }

    pub fn mode(&self) -> &'static str {
        MODES[self.mode]
    }

    pub fn service(&self) -> ServiceOpts {
        ServiceOpts {
            account: ACCOUNTS[self.account].into(),
            user: self.user.clone(),
            password: self.password.clone(),
            delayed: self.delayed,
        }
    }

    pub fn forget_password(&mut self) {
        self.password.clear();
        self.test = Task::default();
        self.tested = None;
    }

    pub fn show(&mut self, ui: &mut Ui) {
        if let Some(r) = self.test.poll() {
            self.tested = Some(r);
        }
        let texts = MODES.map(|m| (t(&format!("mode.{m}")), t(&format!("mode.{m}_desc"))));
        if cards(ui, &mut self.mode, &texts) {
            ui.ctx.request_relayout();
        }
        if self.mode() == "service" {
            ui.space(4.0);
            let id = ui.make_id("service options");
            ui.scope_id(id, |ui| self.service_options(ui));
        }
    }

    fn service_options(&mut self, ui: &mut Ui) {
        ui.spacing = 10.0;
        let names = ACCOUNTS.map(|a| t(&format!("svc.{a}")));
        ui.grid(2, 14.0, |ui, i| {
            if i == 0 {
                field(ui, &t("svc.account"), |ui| {
                    let w = ui.available_width();
                    let options = names.each_ref().map(String::as_str);
                    if ComboBox::new(&mut self.account, &options).width(w).show(ui) {
                        ui.ctx.request_relayout();
                    }
                });
            } else {
                // level with the combo box beside it
                ui.space(26.0);
                check(ui, &mut self.delayed, &t("svc.delayed"), "");
            }
        });
        if ACCOUNTS[self.account] == "user" {
            let id = ui.make_id("service user");
            ui.scope_id(id, |ui| self.user_fields(ui));
        }
        ui.caption(&t("svc.hint"));
    }

    fn user_fields(&mut self, ui: &mut Ui) {
        ui.spacing = 10.0;
        let mut changed = false;
        ui.grid(2, 14.0, |ui, i| {
            if i == 0 {
                changed |= field(ui, &t("svc.username"), |ui| text(ui, &mut self.user, "PC\\name / name@domain"));
            } else {
                changed |= field(ui, &t("svc.password"), |ui| {
                    let w = ui.available_width();
                    ui.add(TextEdit::new(&mut self.password).password().width(w)).changed()
                });
            }
        });
        if changed {
            // the answer was for something else
            self.test = Task::default();
            self.tested = None;
        }
        let running = self.test.running();
        let button = ui.add_enabled(!running, |ui| ui.add(Button::new(&t("svc.test_logon")).icon(Icon::Check).small()));
        if button.clicked() {
            let (user, password) = (self.user.clone(), self.password.clone());
            self.tested = None;
            self.test = Task::spawn(move || ops::test_logon(&user, &password));
        }
        if running {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(12.0));
                ui.caption(&t("svc.testing"));
            });
        }
        if let Some(r) = &self.tested {
            let (s, c) = match r {
                Ok(s) => (s, colors::OK),
                Err(s) => (s, colors::ERR),
            };
            ui.styled_text(s, TextStyle::new(13.0), widgets::ink(ui, c));
        }
    }
}

/// Radio buttons as cards with a title and a description: side by side, or below each other when
/// it is narrow. Returns `true` when the choice changed.
fn cards(ui: &mut Ui, selected: &mut usize, texts: &[(String, String)]) -> bool {
    const GAP: f32 = 8.0;
    let pad = vec2(13.0, 11.0);
    let width = ui.available_width();
    let columns = if width < 480.0 { 1 } else { texts.len() };
    let w = (width - GAP * (columns - 1) as f32) / columns as f32;
    let laid: Vec<_> = texts
        .iter()
        .map(|(title, desc)| {
            let title = ui.layout_text(title, &TextStyle::new(13.5).weight(Weight::Semibold).wrap(w - 2.0 * pad.x));
            let desc = ui.layout_text(desc, &TextStyle::new(12.0).wrap(w - 2.0 * pad.x));
            (title, desc)
        })
        .collect();
    let h = laid.iter().map(|(a, b)| a.size.y + b.size.y).fold(0.0, f32::max) + 4.0 + 2.0 * pad.y;
    let rows = texts.len().div_ceil(columns) as f32;
    let all = ui.allocate(vec2(width, rows * h + (rows - 1.0) * GAP));
    let id: Id = ui.next_id();
    let before = *selected;
    for (i, (title, desc)) in laid.iter().enumerate() {
        let cell = vec2((i % columns) as f32 * (w + GAP), (i / columns) as f32 * (h + GAP));
        let rect = Rect::from_min_size(all.min + cell, vec2(w, h));
        let r = ui.interact(id.with(i), rect, Sense::Click);
        ui.focusable(r.id);
        if r.clicked() {
            *selected = i;
        }
        let on = *selected == i;
        if let Some(n) = ui.access(r.id, Role::RadioButton, rect) {
            n.label(texts[i].0.as_str()).toggled(on);
        }
        let s = ui.surface;
        let accent = ui.ctx.theme.accent;
        let mut p = ui.painter();
        if on {
            p.fill(rect, RADIUS, accent.alpha(0.20));
            p.stroke(rect, RADIUS, 1.5, accent.alpha(0.85));
        } else {
            p.fill(rect, RADIUS, s.fill_color().fade(if r.hovered() { 1.6 } else { 1.0 }));
        }
        p.text(rect.min + pad, title, s.text_color());
        p.text(rect.min + pad + vec2(0.0, title.size.y + 4.0), desc, s.secondary_color());
        ui.focus_ring(r.id, rect, RADIUS);
    }
    before != *selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_a_scope() {
        let known = [Scope::repo("a/b"), Scope::org("a")];
        let sg = Suggestions { repos: vec!["A/B".into(), "c/d".into()], orgs: vec!["x".into()] };
        let mut f = ScopeFields::new(None);
        assert_eq!(f.items(&known, Some(&sg)), ["a/b", "c/d"]);
        assert_eq!(f.scope(&known, None).path, "a/b");
        assert_eq!(f.scope(&[], None).path, "");
        // stays the first one while the list grows
        assert_eq!(f.scope(&[], Some(&sg)).path, "A/B");
        f.pick = Pick::Other;
        f.path = " https://github.com/me/tool/ ".into();
        assert_eq!(f.scope(&known, Some(&sg)), Scope::repo("me/tool"));
        assert_eq!(ScopeFields::new(Some(&known[1])).scope(&known, None), known[1]);
        // preset, but unknown
        assert_eq!(ScopeFields::new(Some(&Scope::repo("q/r"))).scope(&[], None).path, "q/r");
    }

    #[test]
    fn labels_are_unique() {
        let mut e = ChipEditor::new(vec!["gpu".into()], vec!["Windows".into()]);
        e.input = "GPU, big  windows,ssd".into();
        assert_eq!(e.get(), ["gpu", "big", "ssd"]);
        assert!(e.input.is_empty());
    }

    #[test]
    fn service_accounts() {
        assert_eq!(account_kind(""), "");
        assert_eq!(account_kind("LocalSystem"), "system");
        assert_eq!(account_kind("NT AUTHORITY\\NetworkService"), "network");
        assert_eq!(account_kind("PC\\me"), "user");
        assert_eq!(ModeFields::new("service", &ServiceOpts::default(), "PC\\me").service().account, "network");
    }
}
