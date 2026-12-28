//! The app's state, the refresh loop, and the frame: sidebar, page, dialogs, toasts.

use crate::config::{self, AppConfig};
use crate::gh::{GhStatus, Scope};
use crate::look::{Look, Mode, MODES};
use crate::ops::{self, AppInfo, ScopeRunners};
use crate::runners::{LocalRunner, Progress, RemoteRunner};
use crate::task::Task;
use crate::ui_texts::{pick_lang, t, LANGS};
use crate::widgets::{self, colors, Confirm, OpLog, Toast, ToastKind};
use crate::wallpaper::{self, Backdrop, Source};
use crate::{i18n, pages, sys, task};
use rust_glass::context::HostCommand;
use rust_glass::input::Key;
use rust_glass::prelude::{
    nav_list, region, vec2, ComboBox, Context, FrameInfo, Icon, Id, Panel, Rect, Segmented, Sense, Spinner, TextStyle, Ui, Weight,
};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Page {
    #[default]
    Runners,
    Vars,
    Look,
    Settings,
}
const PAGES: [Page; 4] = [Page::Runners, Page::Vars, Page::Look, Page::Settings];
/// So many clicks on the version show or hide the page "Appearance" ...
const LAB_CLICKS: u32 = 7;
/// ... with at most this many seconds between two of them.
const LAB_PAUSE: f64 = 1.5;
/// How strongly the background color covers an image of the user.
const IMAGE_VEIL: f32 = 0.42;

/// The tabs of a runner's detail view.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Tab {
    #[default]
    Overview,
    Logs,
    Edit,
    Env,
}

/// GitHub's record for a local runner.
#[derive(Clone, Copy)]
pub enum Remote<'a> {
    /// Not loaded yet, or its scope could not be read.
    Unknown,
    /// Not registered on GitHub (any more).
    Missing,
    Found(&'a RemoteRunner),
}

type Job = Box<dyn FnMut(&mut App) -> bool>;

#[derive(Default)]
pub struct App {
    pub page: Page,
    /// Folder of the runner whose detail view is open; `None` shows the list.
    pub detail: Option<String>,
    pub tab: Tab,

    pub info: AppInfo,
    /// The saved settings. Change them through `save_config`.
    pub cfg: AppConfig,
    /// `None` while it is being checked.
    pub gh: Option<GhStatus>,
    pub local: Vec<LocalRunner>,
    pub local_loaded: bool,
    pub remote: Vec<ScopeRunners>,
    pub remote_loaded: bool,
    /// Runner folder -> label of its running quick action ("Starting …").
    pub busy: HashMap<String, String>,

    // state of the page modules; each belongs to its file
    pub runners_ui: pages::runners::State,
    pub create_ui: pages::create::State,
    pub vars_ui: pages::vars::State,
    pub look_ui: pages::look::State,
    pub settings_ui: pages::settings::State,

    /// How the app looks right now. Change it through `set_look`.
    pub look: Look,
    backdrop: Backdrop,
    /// When a changed look is written to the settings.
    look_due: Option<f64>,
    /// The system's appearance, for `Mode::Auto`; `None` where it is unknown.
    system_dark: Option<bool>,
    system_due: f64,

    /// Clicks on the version so far, and when the last one was.
    lab_clicks: (u32, f64),

    /// Closes the window after this frame.
    pub quit: bool,
    /// Seconds since the start, as of this frame.
    pub now: f64,

    pub(crate) toasts: Vec<Toast>,
    pub(crate) op: Option<OpLog>,
    pub(crate) confirm: Option<Confirm>,
    jobs: Vec<Job>,
    local_task: Task<Vec<LocalRunner>>,
    remote_task: Task<Vec<ScopeRunners>>,
    local_due: f64,
    remote_due: f64,
    /// Shows made-up data and never calls the backend (screenshots, tests).
    pub(crate) demo: bool,
}

pub fn same_scope(a: &Scope, b: &Scope) -> bool {
    a.kind == b.kind && a.path.eq_ignore_ascii_case(&b.path)
}

impl App {
    pub fn new() -> App {
        let cfg = config::load();
        let lang = if LANGS.iter().any(|(c, _)| *c == cfg.lang) {
            cfg.lang.clone()
        } else {
            pick_lang(&sys_locale::get_locale().unwrap_or_default()).to_string()
        };
        i18n::set_lang(&lang);
        let look = cfg.look.clone().unwrap_or_default();
        App { info: ops::app_info(), cfg, look, ..Default::default() }
    }

    // ------------------------------------------------------------ background work

    /// Runs `work` on a worker thread and then `done` on the UI thread with its result. `done`
    /// must cope with the user having gone elsewhere meanwhile.
    pub fn spawn<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&mut App, Result<T, String>) + 'static,
    ) {
        let mut task = Task::spawn(work);
        let mut done = Some(done);
        self.jobs.push(Box::new(move |app| match task.poll() {
            Some(r) => {
                if let Some(f) = done.take() {
                    f(app, r);
                }
                true
            }
            None => false,
        }));
    }

    /// `spawn` for things that only need a message: a toast with `ok` or with the error, then
    /// `done` when it worked.
    pub fn spawn_toast(
        &mut self,
        ok: String,
        work: impl FnOnce() -> Result<(), String> + Send + 'static,
        done: impl FnOnce(&mut App) + 'static,
    ) {
        self.spawn(work, move |app, r| match r {
            Ok(()) => {
                app.toast(ok);
                done(app);
            }
            Err(e) => app.toast_err(e),
        });
    }

    /// Start, stop or restart: the runner shows `label` until it ended, then a toast.
    /// `app.quick(folder, t("busy.starting"), |f| ops::runner_start(f))`
    pub fn quick(&mut self, folder: &str, label: String, work: impl FnOnce(&str) -> Result<String, String> + Send + 'static) {
        self.busy.insert(folder.to_string(), label);
        let (f, folder) = (folder.to_string(), folder.to_string());
        self.spawn(move || work(&f), move |app, r| {
            app.busy.remove(&folder);
            app.toast_result(r);
            app.refresh_local();
            app.remote_due = app.remote_due.min(app.now + 2.5);
        });
    }

    /// A long job with a log window that stays open until the user closes it. `done` runs when it
    /// ended, with whether it worked; the lists are refreshed by themselves.
    /// `app.run_op(tf("op.create", ..), move |log| ops::create_runner(&opts, log), |app, ok| ..)`
    pub fn run_op(
        &mut self,
        title: String,
        work: impl FnOnce(Progress) -> Result<String, String> + Send + 'static,
        done: impl FnOnce(&mut App, bool) + 'static,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.op = Some(OpLog::new(title, rx));
        let work = move || {
            work(&|line: &str| {
                let _ = tx.send(line.to_string());
                task::wake();
            })
        };
        self.spawn(work, move |app, r| {
            let ok = r.is_ok();
            if let Some(op) = &mut app.op {
                op.finish(r);
            }
            app.refresh_all();
            done(app, ok);
        });
    }

    // ------------------------------------------------------------ messages

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast::new(text.into(), ToastKind::Ok));
    }

    pub fn toast_err(&mut self, text: impl Into<String>) {
        self.toasts.push(Toast::new(text.into(), ToastKind::Err));
    }

    pub fn toast_result(&mut self, r: Result<String, String>) {
        match r {
            Ok(s) => self.toast(s),
            Err(e) => self.toast_err(e),
        }
    }

    /// Asks before `yes` runs. `ok_label` is on the button that does it.
    pub fn confirm(&mut self, title: String, text: String, ok_label: String, danger: bool, yes: impl FnOnce(&mut App) + 'static) {
        self.confirm = Some(Confirm::new(title, text, ok_label, danger, Box::new(yes)));
    }

    // ------------------------------------------------------------ data

    pub fn refresh_local(&mut self) {
        self.local_due = self.now;
    }

    pub fn refresh_remote(&mut self) {
        self.remote_due = self.now;
    }

    pub fn refresh_all(&mut self) {
        self.refresh_local();
        self.refresh_remote();
    }

    /// Checks gh's sign-in again.
    pub fn check_gh(&mut self) {
        self.gh = None;
        self.spawn(ops::gh_status, |app, r| {
            let st = r.unwrap_or_default();
            if st.signed_in {
                app.refresh_remote();
            }
            app.gh = Some(st);
        });
    }

    /// Checks, saves and applies the settings.
    pub fn save_config(&mut self, cfg: AppConfig) -> Result<(), String> {
        self.cfg = ops::save_config(cfg)?;
        self.refresh_all();
        Ok(())
    }

    pub fn set_language(&mut self, code: &str) {
        i18n::set_lang(code);
        self.cfg.lang = code.to_string();
        if !self.demo {
            if let Err(e) = config::save(&self.cfg) {
                self.toast_err(e);
            }
        }
    }

    // ------------------------------------------------------------ look

    /// Shows `look` from the next frame on. It is saved once it stayed the same for a moment.
    pub fn set_look(&mut self, look: Look) {
        if self.look != look {
            self.look = look;
            self.look_due = Some(self.now + 0.6);
        }
    }

    fn save_look(&mut self) {
        if self.look_due.take().is_none() {
            return;
        }
        // defaults are not written, so a later version can change them
        self.cfg.look = (self.look != Look::default()).then(|| self.look.clone());
        if !self.demo {
            if let Err(e) = config::save(&self.cfg) {
                self.toast_err(e);
            }
        }
    }

    /// Shows the hidden page "Appearance" in the sidebar, or hides it again. This is kept.
    fn toggle_lab(&mut self) {
        self.cfg.show_lab = !self.cfg.show_lab;
        if self.cfg.show_lab {
            self.go(Page::Look);
        } else if self.page == Page::Look {
            self.go(Page::Settings);
        }
        self.toast(t(if self.cfg.show_lab { "look.lab_on" } else { "look.lab_off" }));
        if !self.demo {
            if let Err(e) = config::save(&self.cfg) {
                self.toast_err(e);
            }
        }
    }

    pub fn dark(&self) -> bool {
        self.look.dark(self.system_dark.unwrap_or(true))
    }

    /// Makes an image file the wallpaper. Nothing changes when it cannot be read.
    pub fn use_image(&mut self, path: &str) {
        let path = path.trim().trim_matches('"').to_string();
        let file = path.clone();
        self.spawn(move || wallpaper::load(Path::new(&file)), move |app, r| match r {
            Ok(p) => {
                app.backdrop.wanted = Some(Source::File(path.clone()));
                app.backdrop.ready = Some(p);
                app.backdrop.broken = None;
                app.set_look(Look { wallpaper: wallpaper::IMAGE.into(), wallpaper_image: path, ..app.look.clone() });
            }
            Err(e) => app.toast_err(e),
        });
    }

    /// Draws the wallpaper, and loads it when it is another one than before.
    fn draw_wallpaper(&mut self, ctx: &mut Context) {
        let dark = ctx.theme.dark;
        let mut want = self.look.source(dark);
        if matches!(&want, Source::File(f) if self.backdrop.broken.as_ref() == Some(f)) {
            want = Look::default().source(dark);
        }
        if self.backdrop.wanted.as_ref() != Some(&want) {
            self.backdrop.wanted = Some(want.clone());
            match &want {
                // at the start there is nothing to show meanwhile; pictures of the demo must not
                // depend on when a thread ends
                Source::Drawn { name, dark } if self.demo || !self.backdrop.has_picture() => {
                    self.backdrop.ready = Some(wallpaper::render(name, *dark));
                }
                _ => {
                    let source = want.clone();
                    let work = move || match &source {
                        Source::Drawn { name, dark } => Ok(wallpaper::render(name, *dark)),
                        Source::File(f) => wallpaper::load(Path::new(f)),
                    };
                    self.spawn(work, move |app, r| {
                        if app.backdrop.wanted.as_ref() != Some(&want) {
                            return; // another one was chosen meanwhile
                        }
                        match (r, want) {
                            (Ok(p), _) => app.backdrop.ready = Some(p),
                            (Err(e), Source::File(f)) => {
                                app.toast_err(e);
                                app.backdrop.broken = Some(f);
                            }
                            (Err(e), _) => app.toast_err(e),
                        }
                    });
                }
            }
        }
        let veil = if matches!(self.backdrop.wanted, Some(Source::File(_))) { IMAGE_VEIL } else { 0.0 };
        self.backdrop.draw(ctx, veil);
    }

    // ------------------------------------------------------------ navigation

    pub fn go(&mut self, page: Page) {
        self.page = page;
        self.detail = None;
    }

    pub fn open_detail(&mut self, folder: &str, tab: Tab) {
        self.page = Page::Runners;
        self.detail = Some(folder.to_string());
        self.tab = tab;
    }

    pub fn runner(&self, folder: &str) -> Option<&LocalRunner> {
        self.local.iter().find(|l| l.folder == folder)
    }

    /// Every repository/organization the app knows: of local runners, watched, and answered.
    pub fn known_scopes(&self) -> Vec<Scope> {
        let mut out: Vec<Scope> = Vec::new();
        let all = self.local.iter().filter_map(|l| l.scope.as_ref());
        for s in all.chain(&self.cfg.scopes).chain(self.remote.iter().map(|r| &r.scope)) {
            if !s.path.is_empty() && !out.iter().any(|x| same_scope(x, s)) {
                out.push(s.clone());
            }
        }
        out
    }

    pub fn remote_for(&self, l: &LocalRunner) -> Remote<'_> {
        let Some(scope) = &l.scope else { return Remote::Unknown };
        let Some(sr) = self.remote.iter().find(|x| same_scope(&x.scope, scope) && x.error.is_none()) else {
            return Remote::Unknown;
        };
        let by_id = sr.runners.iter().find(|r| r.id == l.agent_id);
        by_id.or_else(|| sr.runners.iter().find(|r| r.name == l.name)).map_or(Remote::Missing, Remote::Found)
    }

    /// Runners GitHub knows that have no folder here.
    pub fn remote_only(&self) -> Vec<(&Scope, &RemoteRunner)> {
        let mut out = Vec::new();
        for sr in &self.remote {
            for r in &sr.runners {
                let is_local = |l: &LocalRunner| {
                    l.scope.as_ref().is_some_and(|s| same_scope(s, &sr.scope)) && (l.agent_id == r.id || l.name == r.name)
                };
                if !self.local.iter().any(is_local) {
                    out.push((&sr.scope, r));
                }
            }
        }
        out
    }

    // ------------------------------------------------------------ frame

    fn poll(&mut self, ctx: &mut Context) {
        self.now = ctx.time;
        for mut job in std::mem::take(&mut self.jobs) {
            if !job(self) {
                self.jobs.push(job);
            }
        }
        if let Some(op) = &mut self.op {
            op.poll();
        }
        match self.look_due {
            Some(due) if self.now >= due => self.save_look(),
            Some(due) => ctx.request_repaint_after(Duration::from_secs_f64((due - self.now).max(0.01))),
            None => {}
        }
        if self.demo {
            return;
        }
        if self.look.appearance == Mode::Auto && self.now >= self.system_due {
            self.system_due = self.now + 2.0;
            self.system_dark = sys::prefers_dark().or(self.system_dark);
        }

        let secs = self.cfg.refresh_secs.max(2) as f64;
        match self.local_task.poll() {
            Some(Ok(l)) => {
                self.local = l;
                if !self.local_loaded {
                    // the first question to GitHub needs the scopes of the local runners
                    self.local_loaded = true;
                    self.refresh_remote();
                }
                if self.detail.as_ref().is_some_and(|d| self.runner(d).is_none()) {
                    self.detail = None;
                }
            }
            Some(Err(e)) => self.toast_err(e),
            None => {}
        }
        if let Some(Ok(r)) = self.remote_task.poll() {
            self.remote = r;
            self.remote_loaded = true;
        }
        if self.now >= self.local_due && !self.local_task.running() {
            self.local_due = self.now + secs;
            self.local_task = Task::spawn(ops::list_local);
        }
        if self.local_loaded && self.now >= self.remote_due && !self.remote_task.running() {
            self.remote_due = self.now + (secs * 3.0).max(15.0);
            let scopes = self.known_scopes();
            self.remote_task = Task::spawn(move || ops::list_remote(scopes));
        }
        // a due list whose task still runs is started in the frame that takes the result
        let mut wait = f64::MAX;
        if !self.local_task.running() || self.local_due > self.now {
            wait = wait.min(self.local_due - self.now);
        }
        if self.local_loaded && (!self.remote_task.running() || self.remote_due > self.now) {
            wait = wait.min(self.remote_due - self.now);
        }
        if wait < f64::MAX {
            ctx.request_repaint_after(Duration::from_secs_f64(wait.max(0.01)));
        }
    }

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.strong("Runner Manager");
        ui.caption("GitHub Actions");
        ui.space(10.0);

        ui.bottom(|ui| self.sidebar_foot(ui));

        let pages: Vec<Page> = PAGES.into_iter().filter(|p| *p != Page::Look || self.cfg.show_lab).collect();
        let labels: Vec<(Icon, String)> = pages
            .iter()
            .map(|p| match p {
                Page::Runners => (Icon::Layers, t("nav.runners")),
                Page::Vars => (Icon::Sliders, t("nav.vars")),
                Page::Look => (Icon::Palette, t("nav.look")),
                Page::Settings => (Icon::Gear, t("nav.settings")),
            })
            .collect();
        let items: Vec<(Icon, &str)> = labels.iter().map(|(i, s)| (*i, s.as_str())).collect();
        let mut i = pages.iter().position(|p| *p == self.page).unwrap_or(0);
        ui.spacing = 2.0; // as nav_list sets it, so `first` is its first row
        let first = Rect::from_min_size(ui.next_pos(), vec2(ui.available_width(), 38.0));
        if nav_list(ui, &mut i, &items) {
            self.go(pages[i]);
        } else if self.detail.is_some() && ui.ctx.input.pressed && ui.ctx.input.pointer.is_some_and(|p| first.contains(p)) {
            // "Runners" again leads from a runner's detail back to the list
            self.detail = None;
            ui.ctx.request_relayout();
        }
        // the number of local runners at the end of the first row
        let n = ui.layout_text(&self.local.len().to_string(), &TextStyle::new(12.0).weight(Weight::Semibold));
        let c = ui.surface.secondary_color();
        let at = vec2(first.max.x - 14.0 - n.size.x, first.center().y - n.size.y * 0.5);
        ui.painter().text(at, &n, c);
    }

    fn sidebar_foot(&mut self, ui: &mut Ui) {
        ui.spacing = 8.0;
        match &self.gh {
            None => {
                ui.horizontal(|ui| {
                    ui.add(Spinner::new().size(12.0));
                    ui.caption("GitHub …");
                });
            }
            Some(g) if g.signed_in => widgets::status_line(ui, colors::OK, &g.login),
            Some(g) => widgets::status_line(ui, colors::ERR, &t(if g.installed { "gh.not_signed_in" } else { "gh.not_installed" })),
        }
        if self.info.admin {
            widgets::status_line(ui, colors::OK, &t("set.admin"));
        } else if cfg!(windows) {
            widgets::status_line(ui, colors::MUTED, &t("set.normal_user"));
        }
        let w = ui.available_width();
        if let Some(mode) = mode_choice(ui, self.look.appearance, w) {
            self.set_look(Look { appearance: mode, ..self.look.clone() });
        }
        let mut lang = i18n::lang_index();
        let names = LANGS.map(|(_, n)| n);
        if ComboBox::new(&mut lang, &names).width(w).show(ui) {
            self.set_language(LANGS[lang].0);
            ui.ctx.request_relayout();
        }
        // no hint that it can be clicked
        let version = ui.caption(&format!("v{}", self.info.version));
        if ui.interact(Id::new("version"), version.rect, Sense::Click).clicked() {
            let (n, last) = self.lab_clicks;
            let n = if self.now - last <= LAB_PAUSE { n + 1 } else { 1 };
            self.lab_clicks = (n % LAB_CLICKS, self.now);
            if n == LAB_CLICKS {
                self.toggle_lab();
                ui.ctx.request_repaint();
            }
        }
    }
}

/// Auto, light or dark. Returns the new choice.
pub fn mode_choice(ui: &mut Ui, mode: Mode, width: f32) -> Option<Mode> {
    let labels = [t("look.auto"), t("look.light"), t("look.dark")];
    let mut i = MODES.iter().position(|m| *m == mode).unwrap_or(0);
    ui.add(Segmented::new(&mut i, &[&labels[0], &labels[1], &labels[2]]).width(width));
    (MODES[i] != mode).then(|| {
        ui.ctx.request_repaint();
        MODES[i]
    })
}

impl rust_glass::App for App {
    /// Runs before `setup`, and before the window is told which theme to use.
    fn window_created(&mut self, window: &rust_glass::winit::window::Window) {
        self.system_dark = window.theme().map(|t| t == rust_glass::winit::window::Theme::Dark);
    }

    fn setup(&mut self, ctx: &mut Context) {
        task::set_waker(ctx);
        if !self.demo {
            self.check_gh();
        }
    }

    fn images_lost(&mut self, _: &mut Context) {
        self.backdrop.lost();
    }

    fn file_dropped(&mut self, ctx: &mut Context, path: &Path) {
        self.use_image(&path.to_string_lossy());
        ctx.request_repaint();
    }

    fn close_requested(&mut self, _: &mut Context) -> bool {
        self.save_look();
        true
    }

    fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
        self.poll(ctx);
        if ctx.input.modifiers.command && ctx.input.take_key(Key::Char('r')) {
            self.refresh_all();
            ctx.request_repaint();
        }
        if ctx.input.modifiers.command
            && ctx.input.modifiers.shift
            && ctx.input.key_once(Key::Char('l'))
            && ctx.input.take_key(Key::Char('l'))
        {
            self.toggle_lab();
            ctx.request_repaint();
        }

        let dark = self.dark();
        self.look.apply(&mut ctx.theme, dark);
        ctx.theme.accent = if dark { colors::ACCENT } else { colors::ACCENT_LIGHT };
        self.draw_wallpaper(ctx);
        let screen = ctx.screen;
        let side = Rect::from_min_size(vec2(14.0, 14.0), vec2(224.0, screen.height() - 28.0));
        let main = Rect { min: vec2(side.max.x + 24.0, 0.0), max: vec2(screen.max.x - 24.0, screen.max.y) };

        // the sidebar first, so the page already sees what was clicked
        Panel::new("sidebar", side).show(ctx, |ui| self.sidebar(ui));
        region(ctx, ("page", self.page as u8), main, |ui| pages::show(self, ui));

        pages::create::show_dialogs(self, ctx);
        widgets::show_op(self, ctx, Id::new("op"));
        widgets::show_confirm(self, ctx, Id::new("confirm"));
        widgets::show_toasts(self, ctx);

        if self.quit {
            self.save_look();
            ctx.host_commands.push(HostCommand::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(app: &mut App, ctx: &mut Context, time: f64) {
        ctx.begin_frame(vec2(1320.0, 860.0), 1.0, time, &[]);
        rust_glass::App::update(app, ctx, &FrameInfo::default());
        ctx.end_frame();
    }

    /// Every page lays out without a GPU, and a job's result reaches the state.
    #[test]
    fn pages_lay_out_and_jobs_finish() {
        let mut ctx = Context::new();
        let mut app = App::demo();
        rust_glass::App::setup(&mut app, &mut ctx);
        let mut time = 0.0;
        for page in PAGES {
            app.go(page);
            for _ in 0..5 {
                time += 0.016;
                frame(&mut app, &mut ctx, time);
            }
        }
        app.run_op("x".into(), |log| { log("line"); Ok("fine".into()) }, |app, ok| app.quit = ok);
        for _ in 0..500 {
            time += 0.016;
            frame(&mut app, &mut ctx, time);
            if app.quit {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(app.quit);
        let op = app.op.as_ref().unwrap();
        assert_eq!(op.lines(), ["line"]);
    }

    #[test]
    fn seven_clicks_on_the_version_show_the_lab() {
        use rust_glass::input::Event;
        let mut ctx = Context::new();
        let mut app = App::demo();
        rust_glass::App::setup(&mut app, &mut ctx);
        let mut time = 0.0;
        let mut send = |app: &mut App, events: &[Event]| {
            time += 0.05;
            ctx.begin_frame(vec2(1320.0, 860.0), 1.0, time, events);
            rust_glass::App::update(app, &mut ctx, &FrameInfo::default());
            ctx.end_frame();
        };
        (0..10).for_each(|_| send(&mut app, &[]));
        // the last line of the sidebar
        let at = vec2(44.0, 821.0);
        for shown in [true, false] {
            for i in 0..7 {
                assert_eq!(app.cfg.show_lab, !shown, "click {i}");
                send(&mut app, &[Event::PointerMoved(at)]);
                send(&mut app, &[Event::PointerDown]);
                send(&mut app, &[Event::PointerUp]);
            }
            send(&mut app, &[]);
            assert_eq!(app.cfg.show_lab, shown);
            assert_eq!(app.page, if shown { Page::Look } else { Page::Settings });
        }
    }

    #[test]
    fn a_changed_look_shows_at_once_and_is_kept() {
        let mut ctx = Context::new();
        let mut app = App::demo();
        rust_glass::App::setup(&mut app, &mut ctx);
        frame(&mut app, &mut ctx, 0.1);
        app.set_look(Look { appearance: Mode::Light, glass_tint: 0.9, ..Look::default() });
        frame(&mut app, &mut ctx, 0.2);
        assert!(!ctx.theme.dark && ctx.theme.glass_tint == 0.9 && app.cfg.look.is_none());
        frame(&mut app, &mut ctx, 1.0);
        assert_eq!(app.cfg.look.as_ref(), Some(&app.look));
        // the defaults are not written
        app.set_look(Look::default());
        frame(&mut app, &mut ctx, 2.0);
        assert!(app.cfg.look.is_none());
    }

    #[test]
    fn matches_local_and_remote_runners() {
        let app = App::demo();
        assert!(matches!(app.remote_for(&app.local[0]), Remote::Found(r) if r.id == app.local[0].agent_id));
        assert!(app.local.iter().any(|l| matches!(app.remote_for(l), Remote::Missing)));
        assert_eq!(app.remote_only().len(), 1);
        assert_eq!(app.known_scopes().len(), 2);
    }
}

#[cfg(any(test, debug_assertions))]
impl App {
    /// Made-up runners in the usual states, no backend calls.
    pub(crate) fn demo() -> App {
        use crate::runners::Label;
        let (repo, org) = (Scope::repo("octo/website"), Scope::org("octo-org"));
        // what this system would show
        let (os, root, service) = if cfg!(windows) { ("Windows", "C:\\actions-runner\\", "service") } else { ("Linux", "/home/me/actions-runner/", "logon") };
        let local = |n: u64, name: &str, scope: &Scope, running: bool, mode: &str| LocalRunner {
            folder: format!("runner-{n}"),
            dir: format!("{root}runner-{n}"),
            configured: true,
            name: name.into(),
            agent_id: n,
            url: scope.url(),
            scope: Some(scope.clone()),
            work: "_work".into(),
            mode: mode.into(),
            running,
            version: "2.330.0".into(),
            ..Default::default()
        };
        let remote = |id: u64, name: &str, status: &str, busy: bool| RemoteRunner {
            id,
            name: name.into(),
            os: os.into(),
            status: status.into(),
            busy,
            labels: ["self-hosted", os, "X64", "gpu"]
                .iter()
                .map(|l| Label { name: l.to_string(), custom: *l == "gpu" })
                .collect(),
            group: "Default".into(),
            ephemeral: false,
        };
        App {
            demo: true,
            info: AppInfo { version: "0.0.0".into(), computer: "PC".into(), user: "PC\\me".into(), ..Default::default() },
            gh: Some(GhStatus { installed: true, signed_in: true, login: "octocat".into(), detail: String::new() }),
            local: vec![
                local(1, "pc-website", &repo, true, service),
                local(2, "pc-website-2", &repo, false, "manual"),
                local(3, "pc-org", &org, true, "logon"),
                local(4, "pc-gone", &org, false, "manual"),
                LocalRunner { folder: "runner-5".into(), mode: "manual".into(), ..Default::default() },
            ],
            local_loaded: true,
            remote: vec![
                ScopeRunners {
                    scope: repo.clone(),
                    runners: vec![remote(1, "pc-website", "online", true), remote(2, "pc-website-2", "offline", false)],
                    error: None,
                },
                ScopeRunners {
                    scope: org.clone(),
                    runners: vec![remote(3, "pc-org", "online", false), remote(9, "other-pc", "offline", false)],
                    error: None,
                },
            ],
            remote_loaded: true,
            ..Default::default()
        }
    }
}
