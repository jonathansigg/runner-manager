//! Actions variables and secrets of a repository or organization.

use crate::ui_texts::t;
use crate::widgets;
use crate::App;
use rust_glass::prelude::{ScrollArea, Ui};

/// This page's own state between frames.
#[derive(Default)]
pub struct State {}

pub fn show(_app: &mut App, ui: &mut Ui) {
    ScrollArea::new().insets(24.0, 24.0).show(ui, |ui| {
        widgets::page_head(ui, &t("nav.vars"), "", |_| {});
        ui.card(|ui| ui.secondary("TODO: vars"));
    });
}
