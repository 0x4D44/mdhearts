//! The card table: felt, hands, trick, name plates, prompts and card interaction.
//! Drawing only reads state; clicks become [`Command`]s.

use crate::anim::{Step, StepKind, ease_in_out, ease_out};
use crate::app::{Command, HeartsApp};
use crate::draw::{self, GOLD, HINT};
use crate::layout::{Layout, Placed};
use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Painter, Pos2, Sense, Stroke, pos2, vec2,
};
use hearts_core::{Card, CardSet, PassDirection, Phase, Seat};
use hearts_game::{HumanTurn, card_label};

/// Order in which the deal goes round the table.
const DEAL_ORDER: [Seat; 4] = [Seat::West, Seat::North, Seat::East, Seat::South];

pub fn seat_name(seat: Seat) -> &'static str {
    match seat {
        Seat::South => "You",
        s => s.name(),
    }
}

/// How many of a seat's cards have been dealt at deal progress `p`.
fn dealt(p: f32, seat: Seat) -> usize {
    let k = DEAL_ORDER.iter().position(|s| *s == seat).unwrap_or(0);
    let n = ((p * 52.0) as usize).min(52);
    ((n + 3 - k) / 4).min(13)
}

pub fn table(app: &mut HeartsApp, ui: &mut egui::Ui) {
    egui::CentralPanel::no_frame().show(ui, |ui| {
        let rect = ui.max_rect();
        let response = ui.interact(rect, ui.scope_id().with("table"), Sense::click());
        let painter = ui.painter_at(rect);
        draw::felt(&painter, rect);
        let layout = Layout::new(rect);
        app.ui.layout = Some(layout);
        let step = app.timeline.current().cloned();
        let ctx = ui.ctx().clone();
        let back = app.textures.back(&ctx, app.settings.card_back);
        let now = app.now;
        let deal_p = match &step {
            Some(Step {
                kind: StepKind::Deal,
                ..
            }) => Some(step.as_ref().map_or(1.0, |s| s.progress(now))),
            _ => None,
        };
        let round_over = matches!(
            step,
            Some(Step {
                kind: StepKind::RoundOver { .. },
                ..
            })
        );

        if !round_over {
            draw_opponents(app, &painter, &layout, back, deal_p);
            draw_plates(app, &painter, &layout);
            draw_center(app, ui, &painter, &layout);
            draw_trick(app, &painter, &layout, step.as_ref());
            draw_deal_flight(&painter, &layout, back, deal_p);
            draw_exchange(app, &painter, &layout, back, step.as_ref());
            hand(app, ui, &painter, &layout, &response, deal_p);
            prompt(app, &painter, &layout);
        }
        if let Some((text, _)) = &app.toast {
            draw::pill(
                &painter,
                pos2(
                    rect.center().x,
                    layout.center.y - layout.trick_card.y * 1.05,
                ),
                Align2::CENTER_CENTER,
                text,
                15.0,
                Color32::WHITE,
                Color32::from_black_alpha(190),
            );
        }
    });
}

fn draw_opponents(
    app: &HeartsApp,
    painter: &Painter,
    layout: &Layout,
    back: egui::TextureId,
    deal_p: Option<f32>,
) {
    for seat in [Seat::West, Seat::North, Seat::East] {
        let mut n = app.scene.counts[seat.index()];
        if let Some(p) = deal_p {
            n = n.min(dealt(p, seat));
        }
        let cards = layout.opponent_hand(seat, n);
        for p in &cards {
            draw::shadow(painter, p, 0.6);
            draw::card(painter, back, p, Color32::WHITE);
        }
    }
}

fn draw_plates(app: &HeartsApp, painter: &Painter, layout: &Layout) {
    let to_act = if app.timeline.is_idle() {
        app.session.game().awaiting()
    } else {
        Vec::new()
    };
    let thinking = app.thinking_seat();
    for seat in Seat::ALL {
        let mut at = layout.plate(seat);
        let mut align = Align2::CENTER_CENTER;
        if seat == Seat::South {
            at = pos2(layout.rect.left() + 14.0, at.y);
            align = Align2::LEFT_CENTER;
        }
        let total = app.scene.totals[seat.index()];
        let taken = app.scene.taken[seat.index()];
        let mut text = format!("{}  {}", seat_name(seat), total);
        if taken != 0 && app.scene.phase != Phase::Complete {
            text.push_str(&format!("  (+{taken})"));
        }
        let active = to_act.contains(&seat) && app.scene.phase == Phase::Playing;
        let bg = if active {
            Color32::from_rgba_unmultiplied(255, 205, 70, 230)
        } else {
            Color32::from_black_alpha(150)
        };
        let fg = if active {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        let r = draw::pill(painter, at, align, &text, 15.0, fg, bg);
        if thinking == Some(seat) {
            let dots = ((app.now * 3.0) as usize % 3) + 1;
            painter.text(
                r.right_center() + vec2(6.0, 0.0),
                Align2::LEFT_CENTER,
                ".".repeat(dots),
                FontId::proportional(20.0),
                Color32::WHITE,
            );
        }
    }
}

fn draw_center(app: &mut HeartsApp, ui: &mut egui::Ui, painter: &Painter, layout: &Layout) {
    let scene = app.scene.clone();
    let c = layout.center;
    if scene.phase == Phase::Passing && scene.direction != PassDirection::Hold {
        let target = scene.direction.receiver(Seat::South).unwrap_or(Seat::South);
        let dir = (layout.hand_anchor(target) - c).normalized();
        let len = layout.trick_card.x * 0.9;
        let col = Color32::from_rgba_unmultiplied(255, 255, 255, 210);
        draw::arrow(painter, c - dir * len * 0.5, c + dir * len * 0.5, 6.0, col);
        painter.text(
            c + vec2(0.0, -layout.trick_card.y * 0.55),
            Align2::CENTER_CENTER,
            format!("Pass {}", scene.direction.name().to_lowercase()),
            FontId::proportional(22.0),
            Color32::WHITE,
        );
        if app.human_turn() == Some(HumanTurn::Pass) {
            let n = app.ui.selection.len();
            let label = format!("Pass to {} ({n}/3)", seat_name(target));
            let rect = egui::Rect::from_center_size(
                c + vec2(0.0, layout.trick_card.y * 0.55),
                vec2(190.0, 38.0),
            );
            let button =
                egui::Button::new(egui::RichText::new(label).size(17.0).strong()).fill(if n == 3 {
                    Color32::from_rgb(214, 160, 30)
                } else {
                    Color32::from_rgb(60, 70, 64)
                });
            if ui
                .put(
                    rect,
                    button.sense(if n == 3 {
                        Sense::click()
                    } else {
                        Sense::hover()
                    }),
                )
                .clicked()
            {
                app.send(Command::ConfirmPass);
            }
        }
    } else if scene.trick.is_empty()
        && scene.phase == Phase::Playing
        && scene.counts.iter().all(|n| *n == 13)
    {
        let text = if scene.direction == PassDirection::Hold {
            "Hold round: no passing"
        } else {
            ""
        };
        if !text.is_empty() {
            painter.text(
                c,
                Align2::CENTER_CENTER,
                text,
                FontId::proportional(20.0),
                Color32::from_white_alpha(200),
            );
        }
    }
    if scene.hearts_broken && scene.phase == Phase::Playing {
        draw::pill(
            painter,
            layout.rect.right_top() + vec2(-12.0, 12.0),
            Align2::RIGHT_TOP,
            "♥ broken",
            14.0,
            Color32::from_rgb(255, 150, 150),
            Color32::from_black_alpha(130),
        );
    }
}

fn draw_trick(app: &HeartsApp, painter: &Painter, layout: &Layout, step: Option<&Step>) {
    let now = app.now;
    let (collect, hold_winner) = match step.map(|s| (&s.kind, s.progress(now))) {
        Some((StepKind::Collect { winner }, p)) => (Some((*winner, ease_in_out(p))), Some(*winner)),
        Some((StepKind::Hold { winner }, _)) => (None, Some(*winner)),
        _ => (None, None),
    };
    for (seat, card) in &app.scene.trick {
        let mut p = layout.trick_slot(*seat);
        let mut tint = Color32::WHITE;
        if let Some((winner, t)) = collect {
            let mut dest = layout.at_hand(winner);
            dest.size = layout.small * 0.8;
            p = p.lerp(&dest, t);
            tint = Color32::from_white_alpha((255.0 * (1.0 - t * 0.6)) as u8);
        }
        draw::shadow(painter, &p, 1.0);
        draw::card(painter, app.textures.card(*card), &p, tint);
        if collect.is_none() && hold_winner.is_some_and(|w| w == *seat) {
            draw::glow(painter, &p, GOLD, 1.0);
        }
    }
    if let Some(Step {
        kind: StepKind::Fly { seat, card, from },
        ..
    }) = step
    {
        let t = ease_out(step.map_or(1.0, |s| s.progress(now)));
        let mut start = layout.at_hand(*seat);
        if let Some([x, y]) = from {
            start.center = pos2(*x, *y);
            start.size = layout.card;
            start.angle = 0.0;
        } else if *seat != Seat::South {
            start.angle = 0.0;
        }
        let p = start.lerp(&layout.trick_slot(*seat), t);
        draw::shadow(painter, &p, 1.0);
        draw::card(painter, app.textures.card(*card), &p, Color32::WHITE);
    }
}

fn draw_deal_flight(
    painter: &Painter,
    layout: &Layout,
    back: egui::TextureId,
    deal_p: Option<f32>,
) {
    let Some(p) = deal_p else { return };
    let x = p * 52.0;
    let i = x as usize;
    if i >= 52 {
        return;
    }
    let frac = ease_out(x - i as f32);
    let seat = DEAL_ORDER[i % 4];
    let start = Placed {
        center: layout.center,
        size: layout.small,
        angle: 0.0,
    };
    let mut end = layout.at_hand(seat);
    end.size = layout.small;
    let f = start.lerp(&end, frac);
    draw::shadow(painter, &f, 0.7);
    draw::card(painter, back, &f, Color32::WHITE);
    // The undealt pile.
    let pile = Placed {
        center: layout.center,
        size: layout.small,
        angle: 0.0,
    };
    if i < 51 {
        draw::shadow(painter, &pile, 0.8);
        draw::card(painter, back, &pile, Color32::WHITE);
    }
}

fn draw_exchange(
    app: &HeartsApp,
    painter: &Painter,
    layout: &Layout,
    back: egui::TextureId,
    step: Option<&Step>,
) {
    let Some(Step {
        kind:
            StepKind::Exchange {
                passed,
                received,
                to,
                from,
            },
        ..
    }) = step
    else {
        return;
    };
    let p = step.map_or(1.0, |s| s.progress(app.now));
    let home = layout.at_hand(Seat::South);
    if p < 0.5 {
        let t = ease_in_out(p * 2.0);
        for (i, card) in passed.iter().enumerate() {
            let mut start = home;
            start.center.x += (i as f32 - 1.0) * layout.card.x * 0.5;
            start.center.y -= layout.raise;
            let mut dest = layout.at_hand(*to);
            dest.size = layout.small;
            let f = start.lerp(&dest, t);
            let tex = if t < 0.5 {
                app.textures.card(*card)
            } else {
                back
            };
            draw::shadow(painter, &f, 0.8);
            draw::card(painter, tex, &f, Color32::WHITE);
        }
    } else {
        let t = ease_in_out(p * 2.0 - 1.0);
        for (i, card) in received.iter().enumerate() {
            let mut start = layout.at_hand(*from);
            start.size = layout.small;
            let mut dest = home;
            dest.center.x += (i as f32 - 1.0) * layout.card.x * 0.5;
            dest.center.y -= layout.raise;
            let f = start.lerp(&dest, t);
            let tex = if t > 0.5 {
                app.textures.card(*card)
            } else {
                back
            };
            draw::shadow(painter, &f, 0.8);
            draw::card(painter, tex, &f, Color32::WHITE);
        }
    }
}

/// Positions of the cards currently drawn in the human's hand.
pub fn hand_positions(app: &HeartsApp, layout: &Layout) -> Vec<(Card, Placed)> {
    let cards = &app.scene.hand;
    layout
        .south_hand(cards.len())
        .into_iter()
        .zip(cards.iter())
        .map(|(p, c)| (*c, p))
        .collect()
}

fn hand(
    app: &mut HeartsApp,
    ui: &mut egui::Ui,
    painter: &Painter,
    layout: &Layout,
    response: &egui::Response,
    deal_p: Option<f32>,
) {
    let turn = if app.table_ready() {
        app.human_turn()
    } else {
        None
    };
    let view = app.session.view();
    let legal: CardSet = match (&view, turn) {
        (Some(v), Some(HumanTurn::Play)) => v.legal_plays(),
        _ => CardSet::FULL,
    };
    let passed: Vec<Card> = match &view {
        Some(v) if v.phase() == Phase::Passing => {
            v.passed().map(|p| p.to_vec()).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let received: Vec<Card> = match &view {
        Some(v) if v.completed_tricks().is_empty() && app.timeline.is_idle() => {
            v.received().map(|r| r.to_vec()).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let hint_cards: Vec<Card> = app
        .hint
        .as_ref()
        .map(|h| h.cards.clone())
        .unwrap_or_default();
    let mut positions = hand_positions(app, layout);
    if let Some(p) = deal_p {
        positions.truncate(dealt(p, Seat::South));
    }
    let pointer = ui.input(|i| i.pointer.hover_pos());
    let interactive = |c: &Card| match turn {
        Some(HumanTurn::Play) => legal.contains(*c),
        Some(HumanTurn::Pass) => true,
        None => false,
    };
    let hovered = pointer.and_then(|pos| {
        positions
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (_, p))| {
                let mut r = p.rect();
                r.min.y -= layout.raise;
                r.contains(pos)
            })
            .map(|(i, _)| i)
    });
    let hovered = hovered.filter(|i| response.hovered() && interactive(&positions[*i].0));
    if hovered.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    for (i, (card, p)) in positions.iter_mut().enumerate() {
        let selected = app.ui.selection.contains(card) || passed.contains(card);
        let mut lift = 0.0;
        if selected {
            lift = 1.0;
        } else if hovered == Some(i) || app.ui.focus == Some(i) && turn.is_some() {
            lift = 0.55;
        } else if received.contains(card) || hint_cards.contains(card) {
            lift = 0.3;
        }
        p.center.y -= lift * layout.raise;
        let dim =
            turn == Some(HumanTurn::Play) && app.settings.highlight_legal && !legal.contains(*card);
        let tint = if dim || !passed.is_empty() && passed.contains(card) {
            Color32::from_gray(140)
        } else {
            Color32::WHITE
        };
        draw::shadow(painter, p, 1.0);
        draw::card(painter, app.textures.card(*card), p, tint);
        if hint_cards.contains(card) {
            let pulse = 0.6 + 0.4 * ((app.now * 4.0).sin() as f32).abs();
            draw::glow(painter, p, HINT, pulse);
        } else if selected && passed.is_empty() {
            draw::outline(painter, p, 1.0, Stroke::new(3.0, GOLD));
        } else if received.contains(card) {
            draw::outline(
                painter,
                p,
                1.0,
                Stroke::new(2.5, Color32::from_rgb(120, 230, 140)),
            );
        }
        if app.ui.focus == Some(i) && turn.is_some() {
            draw::outline(painter, p, 3.0, Stroke::new(2.0, Color32::WHITE));
        }
    }
    if response.clicked()
        && let Some(i) = hovered
    {
        let (card, p) = positions[i];
        match turn {
            Some(HumanTurn::Play) => app.send(Command::Play {
                card,
                from: [p.center.x, p.center.y],
            }),
            Some(HumanTurn::Pass) => app.send(Command::TogglePass(card)),
            None => {}
        }
    }
}

fn prompt(app: &HeartsApp, painter: &Painter, layout: &Layout) {
    let at = layout.plate(Seat::South);
    let view = app.session.view();
    let text = if app.session.is_over() {
        "Game over".to_string()
    } else if !app.timeline.is_idle() {
        String::new()
    } else {
        match app.human_turn() {
            Some(HumanTurn::Pass) => {
                let to = app
                    .scene
                    .direction
                    .receiver(Seat::South)
                    .map_or("", seat_name);
                format!("Choose three cards to pass to {to}")
            }
            Some(HumanTurn::Play) => match &view {
                Some(v) if v.current_trick().is_empty() && v.is_first_trick() => {
                    "Lead the 2♣".to_string()
                }
                Some(v) if v.current_trick().is_empty() => "Your lead".to_string(),
                Some(v) => {
                    let lead = v.current_trick().lead_suit().expect("trick started");
                    if v.hand().has_suit(lead) {
                        format!(
                            "Your turn: follow {}",
                            hearts_game::explain::suit_name(lead)
                        )
                    } else {
                        "Your turn: you may discard".to_string()
                    }
                }
                None => String::new(),
            },
            None => match (app.scene.phase, app.thinking_seat()) {
                (Phase::Passing, _) => "Waiting for the others to pass…".to_string(),
                (_, Some(seat)) => format!("{} is thinking…", seat_name(seat)),
                _ => String::new(),
            },
        }
    };
    let mut y = at.y;
    if !text.is_empty() {
        let r = draw::pill(
            painter,
            pos2(at.x, y),
            Align2::CENTER_CENTER,
            &text,
            16.0,
            Color32::WHITE,
            Color32::from_black_alpha(170),
        );
        y = r.top() - 8.0;
    }
    if app.hint_pending() {
        draw::pill(
            painter,
            pos2(at.x, y),
            Align2::CENTER_BOTTOM,
            "Thinking about a hint…",
            15.0,
            HINT,
            Color32::from_black_alpha(170),
        );
    } else if let Some(h) = &app.hint {
        let width = (layout.rect.width() * 0.7).min(640.0);
        let text = if h.reason.is_empty() {
            let cards: Vec<String> = h.cards.iter().map(|c| card_label(*c)).collect();
            format!("Hint: {}", cards.join(" "))
        } else {
            format!("Hint: {}", h.reason)
        };
        let galley = painter.layout(text, FontId::proportional(15.0), Color32::WHITE, width);
        let pad = vec2(12.0, 7.0);
        let rect = Align2::CENTER_BOTTOM.anchor_size(Pos2::new(at.x, y), galley.size() + pad * 2.0);
        painter.rect_filled(rect, 10.0, Color32::from_rgba_unmultiplied(10, 50, 70, 225));
        painter.rect_stroke(rect, 10.0, Stroke::new(1.5, HINT), egui::StrokeKind::Inside);
        painter.galley(rect.min + pad, galley, Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deal_reaches_thirteen_each() {
        for seat in Seat::ALL {
            assert_eq!(dealt(0.0, seat), 0);
            assert_eq!(dealt(1.0, seat), 13);
        }
        assert_eq!(dealt(1.0 / 52.0, Seat::West), 1);
        assert_eq!(dealt(1.0 / 52.0, Seat::South), 0);
    }
}
