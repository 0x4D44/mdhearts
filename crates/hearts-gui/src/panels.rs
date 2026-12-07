//! The top bar and the side panel (history, scores, stats, settings, help).

use crate::app::{Command, HeartsApp, Tab};
use crate::table::seat_name;
use eframe::egui::{self, Color32, RichText, vec2};
use hearts_core::{Card, MoonScoring, Seat};
use hearts_game::{AnimationSpeed, CardBack, Difficulty, Settings, TrickRecord};

/// Score-sheet column order: you first, then clockwise.
const COLUMNS: [Seat; 4] = [Seat::South, Seat::West, Seat::North, Seat::East];

pub fn top_bar(app: &mut HeartsApp, ui: &mut egui::Ui) {
    egui::Panel::top("top_bar").show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("♥ MDHearts")
                    .strong()
                    .size(17.0)
                    .color(Color32::from_rgb(255, 120, 120)),
            );
            ui.separator();
            if ui
                .button("New game")
                .on_hover_text("Start a new game (F2)")
                .clicked()
            {
                app.send(Command::NewGame { confirmed: false });
            }
            let undo = ui.add_enabled(app.session.can_undo(), egui::Button::new("Undo"));
            if undo
                .on_hover_text("Take back your last decision (Ctrl+Z)")
                .clicked()
            {
                app.send(Command::Undo);
            }
            let can_hint = app.human_turn().is_some() && !app.hint_pending();
            if ui
                .add_enabled(can_hint, egui::Button::new("Hint"))
                .on_hover_text("Ask for advice (H)")
                .clicked()
            {
                app.send(Command::Hint);
            }
            let restart = ui.add_enabled(
                app.session.can_restart_round(),
                egui::Button::new("Restart round"),
            );
            if restart
                .on_hover_text("Replay this deal from the start; earlier scores are kept")
                .clicked()
            {
                app.send(Command::RestartRound);
            }
            ui.separator();
            for (tab, label) in [
                (Tab::History, "History"),
                (Tab::Scores, "Scores"),
                (Tab::Stats, "Stats"),
                (Tab::Settings, "Settings"),
                (Tab::Help, "Help"),
            ] {
                let on = app.ui.tab == Some(tab);
                if ui.selectable_label(on, label).clicked() {
                    app.ui.tab = if on { None } else { Some(tab) };
                }
            }
            ui.separator();
            let round = app.session.game().round_index() + 1;
            ui.label(
                RichText::new(format!(
                    "{} · Round {round} · to {}",
                    app.session.difficulty().name(),
                    app.session.rules().target_score
                ))
                .color(Color32::from_gray(170)),
            );
        });
    });
}

pub fn side_panel(app: &mut HeartsApp, ui: &mut egui::Ui) {
    let Some(tab) = app.ui.tab else { return };
    let width = (ui.available_width() * 0.34).clamp(240.0, 380.0);
    egui::Panel::right("side_panel")
        .resizable(false)
        .default_size(width)
        .show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(match tab {
                    Tab::History => "Trick history",
                    Tab::Scores => "Score sheet",
                    Tab::Stats => "Statistics",
                    Tab::Settings => "Settings",
                    Tab::Help => "How to play",
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("🗙").on_hover_text("Close (Esc)").clicked() {
                        app.ui.tab = None;
                    }
                });
            });
            ui.separator();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| match tab {
                    Tab::History => history(app, ui),
                    Tab::Scores => scores(app, ui),
                    Tab::Stats => stats(app, ui),
                    Tab::Settings => settings(app, ui),
                    Tab::Help => help(ui),
                });
        });
}

fn mini_card(app: &HeartsApp, ui: &mut egui::Ui, card: Card, width: f32) -> egui::Response {
    let size = vec2(width, width / crate::assets::CARD_ASPECT);
    ui.add(egui::Image::new((app.textures.card(card), size)))
}

fn trick_row(app: &HeartsApp, ui: &mut egui::Ui, t: &TrickRecord, width: f32) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{:>2}", t.number))
                .monospace()
                .color(Color32::from_gray(160)),
        );
        for (seat, card) in &t.plays {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                let r = mini_card(app, ui, *card, width);
                if *seat == t.winner {
                    ui.painter().rect_stroke(
                        r.rect.expand(1.5),
                        3.0,
                        egui::Stroke::new(2.0, crate::draw::GOLD),
                        egui::StrokeKind::Outside,
                    );
                }
                ui.label(RichText::new(seat_short(*seat)).small());
            });
        }
        ui.vertical(|ui| {
            ui.label(RichText::new(seat_name(t.winner)).strong());
            let pts = if t.points == 0 {
                "clean".to_string()
            } else {
                format!("{:+} pts", t.points)
            };
            ui.label(RichText::new(pts).small());
        });
    });
}

fn seat_short(seat: Seat) -> &'static str {
    match seat {
        Seat::South => "You",
        Seat::West => "W",
        Seat::North => "N",
        Seat::East => "E",
    }
}

fn history(app: &mut HeartsApp, ui: &mut egui::Ui) {
    let game = app.session.game();
    let current = game.round_index();
    ui.label(RichText::new("Last trick").strong());
    match app.session.last_trick() {
        Some(t) => {
            ui.label(format!("Round {}, trick {}", t.round_index + 1, t.number));
            trick_row(app, ui, &t, 44.0);
        }
        None => {
            ui.label("No tricks played yet.");
        }
    }
    ui.separator();
    let mut shown = app.ui.history_round.unwrap_or(current).min(current);
    ui.horizontal(|ui| {
        ui.label("Round");
        egui::ComboBox::from_id_salt("history_round")
            .selected_text(format!("{}", shown + 1))
            .show_ui(ui, |ui| {
                for r in (0..=current).rev() {
                    let label = if r == current && !app.session.is_over() {
                        format!("{} (current)", r + 1)
                    } else {
                        format!("{}", r + 1)
                    };
                    ui.selectable_value(&mut shown, r, label);
                }
            });
    });
    app.ui.history_round = Some(shown);
    let tricks = app.session.tricks_of_round(shown);
    if tricks.is_empty() {
        ui.label("No completed tricks in this round yet.");
    }
    for t in tricks.iter().rev() {
        trick_row(app, ui, t, 34.0);
    }
}

fn scores(app: &HeartsApp, ui: &mut egui::Ui) {
    let sheet = app.session.score_sheet();
    egui::Grid::new("score_grid")
        .striped(true)
        .min_col_width(44.0)
        .show(ui, |ui| {
            ui.label(RichText::new("Rd").strong());
            for s in COLUMNS {
                ui.label(RichText::new(seat_name(s)).strong());
            }
            ui.end_row();
            for row in &sheet.rows {
                ui.label(format!("{} {}", row.round, arrow(row.direction)));
                for s in COLUMNS {
                    let pts = row.awarded[s.index()];
                    let mut text = RichText::new(format!("{pts}"));
                    if row.moon == Some(s) {
                        text = RichText::new(format!("{pts} 🌙"))
                            .color(crate::draw::GOLD)
                            .strong();
                    }
                    ui.label(text)
                        .on_hover_text(format!("Total {}", row.totals[s.index()]));
                }
                ui.end_row();
            }
            if let Some(live) = sheet.in_progress {
                ui.label(RichText::new("now").italics());
                for s in COLUMNS {
                    ui.label(
                        RichText::new(format!("({})", live[s.index()]))
                            .italics()
                            .color(Color32::from_gray(160)),
                    );
                }
                ui.end_row();
            }
            ui.label(RichText::new("Total").strong());
            let leaders = sheet.leaders();
            for s in COLUMNS {
                let mut t = RichText::new(format!("{}", sheet.totals[s.index()])).strong();
                if leaders.contains(&s) {
                    t = t.color(Color32::from_rgb(120, 230, 140));
                }
                ui.label(t);
            }
            ui.end_row();
        });
    ui.add_space(6.0);
    ui.label(
        RichText::new(format!(
            "Game ends at {} points. Lowest score wins. 🌙 = shot the moon.",
            sheet.target
        ))
        .small(),
    );
}

fn arrow(d: hearts_core::PassDirection) -> &'static str {
    match d {
        hearts_core::PassDirection::Left => "⬅",
        hearts_core::PassDirection::Right => "➡",
        hearts_core::PassDirection::Across => "⬆",
        hearts_core::PassDirection::Hold => "·",
    }
}

fn stats(app: &mut HeartsApp, ui: &mut egui::Ui) {
    let st = &app.stats;
    let pct = |v: Option<f64>| v.map_or("–".to_string(), |v| format!("{:.0}%", v * 100.0));
    let opt = |v: Option<i32>| v.map_or("–".to_string(), |v| v.to_string());
    egui::Grid::new("stats_grid")
        .num_columns(2)
        .striped(true)
        .show(ui, |ui| {
            let mut row = |k: &str, v: String| {
                ui.label(k);
                ui.label(RichText::new(v).strong());
                ui.end_row();
            };
            row("Games played", st.games_played.to_string());
            row("Games won", st.games_won.to_string());
            row("Win rate", pct(st.win_rate()));
            row(
                "Average score",
                st.average_score().map_or("–".into(), |a| format!("{a:.1}")),
            );
            row("Best score", opt(st.best_score));
            row("Worst score", opt(st.worst_score));
            row("Moons shot", st.moons_shot.to_string());
            row("Moons against you", st.moons_against.to_string());
            row("Rounds played", st.rounds_played.to_string());
            row("Current streak", st.current_streak.to_string());
            row("Longest streak", st.longest_streak.to_string());
        });
    ui.add_space(8.0);
    ui.label(RichText::new("By difficulty").strong());
    egui::Grid::new("level_grid").striped(true).show(ui, |ui| {
        for d in Difficulty::ALL {
            let l = st.level(d);
            ui.label(d.name());
            ui.label(format!("{} won of {}", l.wins, l.games));
            ui.end_row();
        }
    });
    ui.add_space(12.0);
    if app.ui.confirm_reset_stats {
        ui.label("Reset all statistics?");
        ui.horizontal(|ui| {
            if ui.button("Yes, reset").clicked() {
                app.send(Command::ResetStats);
            }
            if ui.button("Cancel").clicked() {
                app.ui.confirm_reset_stats = false;
            }
        });
    } else if ui.button("Reset statistics…").clicked() {
        app.ui.confirm_reset_stats = true;
    }
}

fn settings(app: &mut HeartsApp, ui: &mut egui::Ui) {
    let mut s: Settings = app.settings;
    ui.label(RichText::new("Opponents").strong());
    ui.horizontal_wrapped(|ui| {
        for d in Difficulty::ALL {
            ui.selectable_value(&mut s.difficulty, d, d.name());
        }
    });
    ui.label(RichText::new("Changes apply from the next move.").small());
    ui.add_space(4.0);
    ui.label(RichText::new("Hints from").strong());
    ui.horizontal_wrapped(|ui| {
        for d in Difficulty::ALL {
            ui.selectable_value(&mut s.hint_difficulty, d, d.name());
        }
    });
    ui.separator();
    ui.label(RichText::new("Rules (next new game)").strong());
    ui.horizontal(|ui| {
        ui.label("Play to");
        ui.add(
            egui::DragValue::new(&mut s.rules.target_score)
                .range(25..=500)
                .speed(1.0),
        );
        ui.label("points");
    });
    ui.checkbox(
        &mut s.rules.passing,
        "Pass cards (left, right, across, hold)",
    );
    ui.checkbox(
        &mut s.rules.points_on_first_trick,
        "Points allowed on the first trick",
    );
    ui.checkbox(
        &mut s.rules.queen_breaks_hearts,
        "Queen of spades breaks hearts",
    );
    ui.checkbox(&mut s.rules.jack_of_diamonds, "Jack of diamonds is −10");
    ui.horizontal(|ui| {
        ui.label("Moon:");
        ui.selectable_value(&mut s.rules.moon, MoonScoring::AddToOthers, "+26 to others");
        ui.selectable_value(
            &mut s.rules.moon,
            MoonScoring::SubtractFromShooter,
            "−26 to shooter",
        );
    });
    if s.rules != *app.session.rules() {
        ui.label(
            RichText::new("These rules apply when you start a new game.")
                .small()
                .color(crate::draw::GOLD),
        );
    }
    ui.separator();
    ui.label(RichText::new("Table").strong());
    ui.horizontal_wrapped(|ui| {
        ui.label("Animation");
        for a in AnimationSpeed::ALL {
            ui.selectable_value(&mut s.animation_speed, a, a.name());
        }
    });
    ui.checkbox(&mut s.highlight_legal, "Dim cards you can't play");
    ui.checkbox(&mut s.sound, "Sound effects");
    ui.add_enabled(
        s.sound,
        egui::Slider::new(&mut s.volume, 0.0..=1.0)
            .text("Volume")
            .show_value(false),
    );
    ui.add_space(4.0);
    ui.label(RichText::new("Card back").strong());
    let ctx = ui.ctx().clone();
    ui.horizontal_wrapped(|ui| {
        for back in CardBack::ALL {
            let tex = app.textures.back(&ctx, back);
            let selected = s.card_back == back;
            let img = egui::Image::new((tex, vec2(40.0, 40.0 / crate::assets::CARD_ASPECT)));
            let r = ui
                .add(egui::Button::image(img).selected(selected))
                .on_hover_text(back.name());
            if r.clicked() {
                s.card_back = back;
            }
        }
    });
    if s != app.settings {
        app.send(Command::ApplySettings(Box::new(s)));
    }
}

fn help(ui: &mut egui::Ui) {
    ui.label(RichText::new("Goal").strong());
    ui.label("Take as few points as possible. Each heart is 1 point and the queen of spades is 13. The game ends when someone reaches the target; the lowest score wins.");
    ui.label(RichText::new("Play").strong());
    ui.label("Before each hand pass three cards (left, right, across, then a hold hand). The 2♣ leads the first trick. Follow suit if you can; otherwise play anything. Hearts can't be led until they are broken. No points on the first trick.");
    ui.label(RichText::new("Shooting the moon").strong());
    ui.label(
        "Take all 13 hearts and the queen of spades and everyone else gets 26 points instead.",
    );
    ui.separator();
    ui.label(RichText::new("Keyboard").strong());
    egui::Grid::new("keys").num_columns(2).show(ui, |ui| {
        for (k, v) in [
            ("⬅ ➡", "Choose a card"),
            ("Enter / Space", "Play or select the card"),
            ("P", "Pass the selected cards"),
            ("H", "Hint"),
            ("Ctrl+Z / U", "Undo"),
            ("F2", "New game"),
            ("Enter", "Continue after a round"),
            ("Esc", "Close panel or dialog"),
        ] {
            ui.label(RichText::new(k).monospace());
            ui.label(v);
            ui.end_row();
        }
    });
    ui.separator();
    ui.label(format!(
        "{} {} · Rust + egui",
        hearts_core::APP_NAME,
        hearts_core::VERSION
    ));
    ui.label(
        RichText::new("Card art: CC0 (Andrew Tidey). Sounds are synthesized at runtime.").small(),
    );
}
