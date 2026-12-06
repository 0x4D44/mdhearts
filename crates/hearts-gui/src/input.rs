//! Keyboard play.

use crate::app::{Command, HeartsApp};
use crate::layout::Layout;
use crate::table::hand_positions;
use eframe::egui::{self, Key, Modifiers};
use hearts_game::HumanTurn;

pub fn keyboard(app: &mut HeartsApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    if ctx.egui_wants_keyboard_input() {
        return;
    }
    let pressed = |key: Key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
    let command_z = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z));

    if pressed(Key::Escape) {
        if app.ui.confirm_new_game {
            app.ui.confirm_new_game = false;
        } else if app.ui.game_over_open {
            app.ui.game_over_open = false;
        } else {
            app.ui.tab = None;
        }
    }
    if pressed(Key::F2) {
        app.send(Command::NewGame { confirmed: false });
    }
    if command_z || pressed(Key::U) {
        app.send(Command::Undo);
    }
    if pressed(Key::H) {
        app.send(Command::Hint);
    }
    if app.timeline.is_blocked() {
        if pressed(Key::Enter) || pressed(Key::Space) {
            app.send(Command::Continue);
        }
        return;
    }
    let turn = if app.table_ready() {
        app.human_turn()
    } else {
        None
    };
    let Some(turn) = turn else { return };
    let n = app.scene.hand.len();
    if n == 0 {
        return;
    }
    if pressed(Key::ArrowRight) {
        app.ui.focus = Some(app.ui.focus.map_or(0, |f| (f + 1) % n));
    }
    if pressed(Key::ArrowLeft) {
        app.ui.focus = Some(app.ui.focus.map_or(n - 1, |f| (f + n - 1) % n));
    }
    if turn == HumanTurn::Pass && pressed(Key::P) {
        app.send(Command::ConfirmPass);
    }
    let activate = pressed(Key::Enter) || pressed(Key::Space) || pressed(Key::ArrowUp);
    if activate && let Some(f) = app.ui.focus.filter(|f| *f < n) {
        let card = app.scene.hand[f];
        match turn {
            HumanTurn::Play => {
                let layout = app
                    .ui
                    .layout
                    .unwrap_or_else(|| Layout::new(ctx.content_rect()));
                let from = hand_positions(app, &layout)
                    .get(f)
                    .map_or([0.0, 0.0], |(_, p)| [p.center.x, p.center.y]);
                app.send(Command::Play { card, from });
            }
            HumanTurn::Pass => app.send(Command::TogglePass(card)),
        }
    }
}
