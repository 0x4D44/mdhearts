//! Dialogs over the table: round summary (with the moon celebration), game over and
//! the new-game confirmation.

use crate::anim::{StepKind, ease_out};
use crate::app::{Command, HeartsApp};
use crate::draw::{self, GOLD};
use crate::table::seat_name;
use eframe::egui::{self, Align2, Color32, FontId, LayerId, RichText, pos2, vec2};
use hearts_core::{RoundResult, Seat};

const ORDER: [Seat; 4] = [Seat::South, Seat::West, Seat::North, Seat::East];

pub fn show(app: &mut HeartsApp, ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    if let Some(step) = app.timeline.current()
        && let StepKind::RoundOver { result } = &step.kind
    {
        let result = result.clone();
        let elapsed = step.elapsed(app.now);
        if let Some(shooter) = result.score.moon {
            moon(&ctx, shooter, elapsed);
            ctx.request_repaint();
        }
        round_summary(app, &ctx, &result);
    } else if app.ui.game_over_open && app.session.is_over() {
        game_over(app, &ctx);
    }
    if app.ui.confirm_new_game {
        egui::Window::new("Start a new game?")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(&ctx, |ui| {
                ui.label("The game in progress will be abandoned.");
                ui.horizontal(|ui| {
                    if ui.button("New game").clicked() {
                        app.send(Command::NewGame { confirmed: true });
                    }
                    if ui.button("Keep playing").clicked() {
                        app.ui.confirm_new_game = false;
                    }
                });
            });
    }
}

fn score_table(ui: &mut egui::Ui, result: &RoundResult) {
    egui::Grid::new("round_grid")
        .striped(true)
        .min_col_width(70.0)
        .show(ui, |ui| {
            ui.label("");
            ui.label(RichText::new("This round").strong());
            ui.label(RichText::new("Total").strong());
            ui.end_row();
            let low = *result.totals.iter().min().expect("four totals");
            for s in ORDER {
                let mut name = RichText::new(seat_name(s));
                if result.totals[s.index()] == low {
                    name = name.color(Color32::from_rgb(120, 230, 140)).strong();
                }
                ui.label(name);
                let pts = result.score.awarded[s.index()];
                let mut cell = RichText::new(format!("{pts:+}"));
                if result.score.moon == Some(s) {
                    cell = RichText::new(format!("{pts:+} ☾")).color(GOLD).strong();
                }
                ui.label(cell);
                ui.label(RichText::new(result.totals[s.index()].to_string()).strong());
                ui.end_row();
            }
        });
}

fn round_summary(app: &mut HeartsApp, ctx: &egui::Context, result: &RoundResult) {
    let title = format!("Round {} complete", result.round_index + 1);
    let over = app.session.is_over()
        && app.session.game().results().len() == result.round_index as usize + 1;
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(
            Align2::CENTER_CENTER,
            vec2(
                0.0,
                if result.score.moon.is_some() {
                    130.0
                } else {
                    0.0
                },
            ),
        )
        .show(ctx, |ui| {
            if let Some(shooter) = result.score.moon {
                let who = if shooter == Seat::South {
                    "You shot the moon!".to_string()
                } else {
                    format!("{} shot the moon!", seat_name(shooter))
                };
                ui.label(RichText::new(who).size(20.0).color(GOLD).strong());
            }
            score_table(ui, result);
            ui.add_space(6.0);
            let label = if over { "See results" } else { "Next round" };
            let b = ui.add(
                egui::Button::new(RichText::new(label).strong().size(16.0))
                    .min_size(vec2(140.0, 32.0)),
            );
            if b.clicked() {
                app.send(Command::Continue);
            }
            ui.label(
                RichText::new("Press Enter to continue")
                    .small()
                    .color(Color32::from_gray(150)),
            );
        });
}

fn game_over(app: &mut HeartsApp, ctx: &egui::Context) {
    let Some(outcome) = app.session.outcome().cloned() else {
        return;
    };
    let won = outcome.winners.contains(&Seat::South);
    let title = if won { "You win!" } else { "Game over" };
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .show(ctx, |ui| {
            let names: Vec<&str> = outcome.winners.iter().map(|s| seat_name(*s)).collect();
            let line = if won && outcome.winners.len() > 1 {
                format!(
                    "You tied for first with {}.",
                    names
                        .iter()
                        .filter(|n| **n != "You")
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else if won {
                "Congratulations — lowest score wins!".to_string()
            } else {
                format!("Winner: {}", names.join(", "))
            };
            ui.label(RichText::new(line).size(17.0));
            let mut order = ORDER;
            order.sort_by_key(|s| outcome.scores[s.index()]);
            egui::Grid::new("final_grid")
                .striped(true)
                .min_col_width(24.0)
                .show(ui, |ui| {
                    for (i, s) in order.iter().enumerate() {
                        ui.label(format!("{}.", i + 1));
                        ui.label(RichText::new(seat_name(*s)).strong());
                        ui.label(RichText::new(outcome.scores[s.index()].to_string()).strong());
                        ui.end_row();
                    }
                });
            ui.add_space(6.0);
            let st = &app.stats;
            ui.label(
                RichText::new(format!(
                    "Lifetime: {} won of {} games",
                    st.games_won, st.games_played
                ))
                .color(Color32::from_gray(170)),
            );
            ui.horizontal(|ui| {
                if ui.button(RichText::new("New game").strong()).clicked() {
                    app.send(Command::NewGame { confirmed: true });
                }
                if ui.button("Close").clicked() {
                    app.ui.game_over_open = false;
                }
            });
        });
}

/// The moon celebration: a glowing crescent rising with orbiting, twinkling stars.
fn moon(ctx: &egui::Context, shooter: Seat, elapsed: f64) {
    // Background layer: above the table, below the summary window.
    let painter = ctx.layer_painter(LayerId::background());
    let screen = ctx.content_rect();
    let t = elapsed as f32;
    let rise = ease_out((t / 1.2).min(1.0));
    let radius = screen.height().min(screen.width()) * 0.11;
    let center = pos2(
        screen.center().x,
        screen.top() + screen.height() * (0.55 - 0.32 * rise),
    );
    painter.rect_filled(screen, 0.0, Color32::from_black_alpha((110.0 * rise) as u8));
    for (i, a) in [0.10f32, 0.07, 0.04].into_iter().enumerate() {
        painter.circle_filled(
            center,
            radius * (1.25 + 0.25 * i as f32),
            Color32::from_rgba_unmultiplied(255, 230, 140, (a * 255.0 * rise) as u8),
        );
    }
    draw::crescent(
        &painter,
        center,
        radius,
        0.4,
        Color32::from_rgb(255, 236, 160),
    );
    for i in 0..14 {
        let fi = i as f32;
        let angle = fi * 0.449 + t * (0.4 + 0.05 * (i % 3) as f32);
        let dist = radius * (1.7 + 0.9 * ((fi * 1.7).sin() * 0.5 + 0.5)) * rise;
        let twinkle = 0.55 + 0.45 * (t * 5.0 + fi).sin();
        let p = center + vec2(angle.cos(), angle.sin()) * dist;
        draw::star(
            &painter,
            p,
            radius * 0.16 * twinkle,
            t + fi,
            Color32::from_rgba_unmultiplied(255, 225, 120, (230.0 * rise) as u8),
        );
    }
    let text = if shooter == Seat::South {
        "You shot the moon!".to_string()
    } else {
        format!("{} shot the moon!", seat_name(shooter))
    };
    painter.text(
        center + vec2(0.0, radius * 1.6),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(34.0),
        Color32::from_rgba_unmultiplied(255, 230, 140, (255.0 * rise) as u8),
    );
}
