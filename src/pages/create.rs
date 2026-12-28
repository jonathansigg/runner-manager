//! The dialogs that open from several places: new runner, register a folder, delete a runner,
//! and the labels of a runner that exists only on GitHub.

use crate::gh::Scope;
use crate::widgets;
use crate::App;
use rust_glass::prelude::{Context, Id, Ui};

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
}

/// Opens a dialog. Its fields start fresh.
pub fn open(app: &mut App, dialog: Dialog) {
    app.create_ui = State { dialog: Some(dialog), open: true };
}

/// Called every frame, after the page.
pub fn show_dialogs(app: &mut App, ctx: &mut Context) {
    let Some(dialog) = app.create_ui.dialog.clone() else { return };
    let mut open = app.create_ui.open;
    let title = match &dialog {
        Dialog::Create => "TODO: create",
        Dialog::Register(_) => "TODO: register",
        Dialog::Delete(_) => "TODO: delete",
        Dialog::RemoteLabels(..) => "TODO: remote labels",
    };
    widgets::dialog(ctx, Id::new("runner dialog"), &mut open, 640.0, title, |ui| body(app, ui, &dialog));
    // `body` may have closed it as well
    app.create_ui.open &= open;
}

fn body(_app: &mut App, ui: &mut Ui, _dialog: &Dialog) {
    ui.secondary("TODO");
}
