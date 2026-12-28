//! Shared pieces of the UI: colors, small widgets, toasts, the confirm and the job log dialog.

use crate::app::App;
use crate::ui_texts::{lang, t};
use rust_glass::prelude::{
    modal, vec2, Button, Color, Context, Corner, Glass, Icon, Id, Order, Rect, Response, ScrollArea, Sense, Spinner, TextStyle,
    Ui, Weight,
};
use std::sync::mpsc::Receiver;
use std::time::Duration;

/// The colors of the old web UI.
pub mod colors {
    use rust_glass::Color;
    pub const ACCENT: Color = Color::hex(0xFF2D95);
    pub const ACCENT_2: Color = Color::hex(0xFF8A3D);
    pub const BG: Color = Color::hex(0x0F1115);
    pub const OK: Color = Color::hex(0x3DDC97);
    pub const WARN: Color = Color::hex(0xFFB547);
    pub const ERR: Color = Color::hex(0xFF5470);
    /// A runner working on a job.
    pub const BUSY: Color = Color::hex(0x6AA8FF);
    pub const MUTED: Color = Color::hex(0x8A90A0);
}

// ---------------------------------------------------------------- small pieces

/// The window's background: dark, with a pink and an orange glow for the glass to bend.
pub fn backdrop(ctx: &mut Context) {
    let s = ctx.screen;
    let whole = s.expand(64.0);
    let mut p = ctx.background();
    p.fill(whole, 0.0, colors::BG);
    let blob = |x: f32, y: f32, w: f32, h: f32| Rect::from_center_size(vec2(x, y), vec2(w, h));
    p.shadow(blob(s.max.x - 120.0, -20.0, 760.0, 240.0), Corner::Capsule, 260.0, colors::ACCENT.alpha(0.20));
    p.shadow(blob(60.0, 60.0, 420.0, 260.0), Corner::Capsule, 220.0, colors::ACCENT_2.alpha(0.22));
    p.shadow(blob(120.0, s.max.y, 420.0, 300.0), Corner::Capsule, 240.0, colors::ACCENT.alpha(0.16));
}

/// A status dot.
pub fn dot(ui: &mut Ui, color: Color) {
    let r = ui.allocate_fixed(vec2(9.0, 9.0));
    ui.painter().fill(r, Corner::Capsule, color);
}

/// A dot and a small text.
pub fn status_line(ui: &mut Ui, color: Color, text: &str) {
    ui.horizontal(|ui| {
        dot(ui, color);
        ui.caption(text);
    });
}

/// A small capsule with a text: a state ("Online") or a label.
pub fn pill(ui: &mut Ui, text: &str, color: Color) -> Response {
    let l = ui.layout_text(text, &TextStyle::new(12.0).weight(Weight::Semibold));
    let r = ui.allocate_response(l.size + vec2(18.0, 8.0), Sense::Hover);
    let mut p = ui.painter();
    p.fill(r.rect, Corner::Capsule, color.alpha(0.18));
    p.text_centered(r.rect, &l, color, 1.0);
    r
}

/// Paths, names and log lines.
pub fn mono(ui: &mut Ui, text: &str) -> Response {
    let c = ui.surface.text_color();
    ui.styled_text(text, TextStyle::new(12.5).mono(), c)
}

/// The head of a page: title, a line below it, and buttons at the end.
pub fn page_head(ui: &mut Ui, title: &str, sub: &str, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.heading(title);
        ui.spacer();
        actions(ui);
    });
    if !sub.is_empty() {
        ui.secondary(sub);
    }
}

/// A scroll area as tall as its content, but at most `max_height`. For long dialogs.
pub fn scroll_up_to<R>(ui: &mut Ui, id: &'static str, max_height: f32, f: impl FnOnce(&mut Ui) -> R) -> R {
    let key = ui.make_id((id, "content height"));
    let known: f32 = ui.ctx.get(key);
    let h = if known > 0.0 { known.min(max_height) } else { max_height };
    ScrollArea::new().id(id).height(h).show(ui, |ui| {
        let (out, rect) = ui.scope(f);
        if (rect.height() - known).abs() > 0.5 {
            ui.ctx.set(key, rect.height());
            ui.ctx.request_relayout();
        }
        out
    })
}

/// A modal dialog with a title and a close button. Call it every frame, also while closed. Draw
/// long content inside `scroll_up_to`.
pub fn dialog(ctx: &mut Context, id: Id, open: &mut bool, width: f32, title: &str, f: impl FnOnce(&mut Ui)) {
    let mut close = false;
    let width = width.min(ctx.screen.width() - 40.0);
    modal(ctx, id, open, width, |ui| {
        ui.horizontal(|ui| {
            ui.subheading(title);
            ui.spacer();
            let x = ui.add(Button::icon_only(Icon::Close).small());
            ui.ctx.access_label(x.id, t("common.close"));
            close = x.clicked();
        });
        f(ui);
    });
    if close {
        *open = false;
    }
}

// ---------------------------------------------------------------- formats

pub fn fmt_bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

fn day_month() -> &'static str {
    if lang() == "de" { "%d.%m." } else { "%d/%m" }
}

/// Seconds since 1970 as local day, month and time; "" for 0.
pub fn fmt_time(unix: u64) -> String {
    match chrono::DateTime::from_timestamp(unix as i64, 0) {
        Some(d) if unix > 0 => d.with_timezone(&chrono::Local).format(&format!("{}, %H:%M:%S", day_month())).to_string(),
        _ => String::new(),
    }
}

/// GitHub's 2026-01-31T10:00:00Z as local date and time; "" when it is none.
pub fn fmt_iso(iso: &str) -> String {
    let f = if lang() == "de" { "%d.%m.%Y, %H:%M" } else { "%d/%m/%Y, %H:%M" };
    chrono::DateTime::parse_from_rfc3339(iso).map(|d| d.with_timezone(&chrono::Local).format(f).to_string()).unwrap_or_default()
}

// ---------------------------------------------------------------- confirm

type Yes = Box<dyn FnOnce(&mut App)>;

/// The question on screen; see `App::confirm`.
pub struct Confirm {
    title: String,
    text: String,
    ok_label: String,
    danger: bool,
    open: bool,
    yes: Option<Yes>,
}

impl Confirm {
    pub(crate) fn new(title: String, text: String, ok_label: String, danger: bool, yes: Yes) -> Self {
        Confirm { title, text, ok_label, danger, open: true, yes: Some(yes) }
    }
}

pub(crate) fn show_confirm(app: &mut App, ctx: &mut Context, id: Id) {
    // taken out meanwhile, so `yes` can ask the next question
    let Some(mut c) = app.confirm.take() else { return };
    let (mut yes, mut no) = (false, false);
    modal(ctx, id, &mut c.open, 460.0, |ui| {
        ui.subheading(&c.title);
        ui.secondary(&c.text);
        ui.space(6.0);
        ui.horizontal_right(|ui| {
            no = ui.button(&t("common.cancel")).clicked();
            let ok = Button::new(&c.ok_label);
            yes = ui.add(if c.danger { ok.tinted(colors::ERR) } else { ok.prominent() }).clicked();
        });
    });
    if yes || no {
        c.open = false;
        ctx.request_repaint();
    }
    let run = if yes { c.yes.take() } else { None };
    // kept while closed, so it can animate out
    app.confirm = Some(c);
    if let Some(f) = run {
        f(app);
    }
}

// ---------------------------------------------------------------- job log

/// The log of a long job; see `App::run_op`.
pub struct OpLog {
    title: String,
    lines: Vec<String>,
    rx: Receiver<String>,
    result: Option<Result<String, String>>,
    open: bool,
}

impl OpLog {
    pub(crate) fn new(title: String, rx: Receiver<String>) -> Self {
        OpLog { title, lines: Vec::new(), rx, result: None, open: true }
    }

    pub(crate) fn poll(&mut self) {
        self.lines.extend(self.rx.try_iter());
    }

    pub(crate) fn finish(&mut self, r: Result<String, String>) {
        self.poll();
        self.result = Some(r);
    }

    #[cfg(test)]
    pub(crate) fn lines(&self) -> &[String] {
        &self.lines
    }
}

pub(crate) fn show_op(app: &mut App, ctx: &mut Context, id: Id) {
    let Some(op) = &mut app.op else { return };
    let mut open = op.open;
    let mut close = false;
    let width = 720f32.min(ctx.screen.width() - 40.0);
    let height = (ctx.screen.height() - 260.0).clamp(140.0, 340.0);
    modal(ctx, id, &mut open, width, |ui| {
        ui.subheading(&op.title);
        ui.horizontal(|ui| match &op.result {
            None => {
                ui.add(Spinner::new().size(16.0));
                ui.label(&t("op.running"));
            }
            Some(Ok(msg)) => {
                dot(ui, colors::OK);
                ui.label(&if msg.is_empty() { t("op.done") } else { msg.clone() });
            }
            Some(Err(_)) => {
                dot(ui, colors::ERR);
                ui.label(&t("op.failed"));
            }
        });
        // the newest lines stay in view
        let n = op.lines.len() + op.result.is_some() as usize;
        let seen_id = id.with("lines seen");
        if ui.ctx.get::<usize>(seen_id) != n {
            ui.ctx.set(seen_id, n);
            rust_glass::widgets::scroll::set_scroll_offset(ui, "op log", vec2(0.0, 1.0e6));
        }
        ScrollArea::new().id("op log").height(height).show(ui, |ui| {
            ui.spacing = 3.0;
            for l in &op.lines {
                mono(ui, l);
            }
            let style = TextStyle::new(12.5).mono();
            match &op.result {
                Some(Ok(m)) => {
                    ui.styled_text(&format!("✓ {m}"), style, colors::OK);
                }
                Some(Err(e)) => {
                    ui.styled_text(&format!("✗ {e}"), style, colors::ERR);
                }
                None => {}
            }
        });
        ui.horizontal_right(|ui| {
            ui.add_enabled(op.result.is_some(), |ui| {
                close = ui.prominent_button(&t("common.close")).clicked();
            });
        });
    });
    // Escape closes it only once the job ended
    op.open = op.result.is_none() || (open && !close);
    if close {
        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------- toasts

#[derive(Clone, Copy, PartialEq)]
pub enum ToastKind {
    Ok,
    Err,
}

pub struct Toast {
    text: String,
    kind: ToastKind,
    /// Set in the first frame that shows it.
    until: Option<f64>,
    id: Id,
}

impl Toast {
    pub(crate) fn new(text: String, kind: ToastKind) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Toast { text, kind, until: None, id: Id::new(("toast", n)) }
    }
}

/// Bottom right, newest at the bottom. Errors stay longer and wrap; a click removes one.
/// (rust-glass has toasts of its own, but they are one line and gone after 2.6 seconds.)
pub(crate) fn show_toasts(app: &mut App, ctx: &mut Context) {
    let now = ctx.time;
    let screen = ctx.screen;
    let mut bottom = screen.max.y - 20.0;
    let mut next = f64::MAX;
    app.toasts.retain(|t| t.until.is_none_or(|u| u > now));
    let mut clicked = None;
    for t in app.toasts.iter_mut().rev() {
        let secs = if t.kind == ToastKind::Err { 12.0 } else { 4.5 };
        let until = *t.until.get_or_insert(now + secs);
        next = next.min(until - now);
        let style = TextStyle::new(13.5).weight(Weight::Medium).wrap(320.0);
        let l = ctx.text.layout(&t.text, &style);
        let size = l.size + vec2(52.0, 24.0);
        let r = Rect { min: vec2(screen.max.x - 20.0 - size.x, bottom - size.y), max: vec2(screen.max.x - 20.0, bottom) };
        bottom -= size.y + 10.0;
        let layer = ctx.layer(t.id, Order::Toast);
        if ctx.interact(t.id.with("close"), r, Rect::EVERYTHING, layer, Sense::Click).clicked() {
            clicked = Some(t.id);
        }
        let mut g = Glass::new(r, Corner::Radius(18.0), ctx.theme.thick);
        let c = ctx.prepare_glass(t.id, &mut g, false).surface().text_color();
        let color = if t.kind == ToastKind::Err { colors::ERR } else { colors::OK };
        let mut p = ctx.painter(layer, Rect::EVERYTHING);
        p.glass(&g);
        p.fill(Rect::from_center_size(vec2(r.min.x + 20.0, r.min.y + 21.0), vec2(9.0, 9.0)), Corner::Capsule, color);
        p.text(vec2(r.min.x + 34.0, r.min.y + 12.0), &l, c);
    }
    if let Some(id) = clicked {
        app.toasts.retain(|t| t.id != id);
        ctx.request_repaint();
    } else if next < f64::MAX {
        ctx.request_repaint_after(Duration::from_secs_f64(next.max(0.01)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(fmt_bytes(12), "12 B");
        assert_eq!(fmt_bytes(1536), "1.5 KB");
        assert_eq!(fmt_bytes(5 * 1_048_576), "5.0 MB");
        assert_eq!(fmt_time(0), "");
        assert_eq!(fmt_iso("x"), "");
        assert!(fmt_iso("2026-01-15T12:00:00Z").contains("2026"));
    }
}
