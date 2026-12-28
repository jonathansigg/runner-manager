//! The pages. Each file owns its `State` (a field of `App`) and draws with
//! `show(app, ui)`. A page draws its own dialogs in `show`, with `widgets::dialog(ui.ctx, ..)`;
//! those that open from several places are in create.rs.

pub mod create;
pub mod look;
pub mod runners;
pub mod settings;
pub mod vars;

use crate::app::{App, Page};
use rust_glass::Ui;

pub fn show(app: &mut App, ui: &mut Ui) {
    match app.page {
        Page::Runners => runners::show(app, ui),
        Page::Vars => vars::show(app, ui),
        Page::Look => look::show(app, ui),
        Page::Settings => settings::show(app, ui),
    }
}
