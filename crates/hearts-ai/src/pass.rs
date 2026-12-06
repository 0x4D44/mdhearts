//! Choosing three cards to pass.
//!
//! Each of the 286 possible triples is scored as the sum of per-card values plus a
//! bonus for every side suit it empties. Dangerous cards (an unguarded queen of spades,
//! the ace and king of spades, high hearts, high clubs and diamonds) are worth passing;
//! low spades that guard the queen are worth keeping. A hand strong enough to shoot the
//! moon instead passes its weakest side cards.

use crate::config::{PassConfig, PolicyConfig};
use crate::policy::{Ctx, moon_strength};
use crate::sim::{AS, KS, QS, SPADES, suit_mask, suit_of};
use hearts_core::{Card, PlayerView};

/// Value of passing card `c` from `hand` (higher = more eager to pass it).
fn card_value(hand: u64, c: u8, cfg: &PassConfig) -> f32 {
    let bit = 1u64 << c;
    let rank = (c % 13) as f32;
    let suit = suit_of(c);
    let low_spades = (hand & SPADES & !(QS | KS | AS)).count_ones() as usize;
    match suit {
        2 => {
            if bit == QS {
                if low_spades >= cfg.queen_guard {
                    1.0
                } else {
                    cfg.queen
                }
            } else if bit & (AS | KS) != 0 {
                let base = if low_spades >= cfg.queen_guard {
                    cfg.high_spade * 0.3
                } else {
                    cfg.high_spade
                };
                if hand & QS != 0 { base * 0.8 } else { base }
            } else {
                // Low spades protect against the queen: keep them.
                -1.0 - 0.1 * (10.0 - rank)
            }
        }
        3 => cfg.heart_rank * rank + if rank >= 9.0 { 1.0 } else { 0.0 },
        _ => {
            if c == 0 {
                // The two of clubs is a free, safe lead: keep it.
                -1.0
            } else {
                cfg.rank * rank * rank / 12.0
            }
        }
    }
}

/// Moon-hand passing: get rid of low cards in short side suits, keep hearts and control.
fn moon_value(hand: u64, c: u8) -> f32 {
    let suit = suit_of(c);
    let rank = (c % 13) as f32;
    let len = (hand & suit_mask(suit)).count_ones() as f32;
    if suit == 3 || (1u64 << c) & (QS | KS | AS) != 0 {
        return -20.0 + rank * 0.1;
    }
    (12.0 - rank) + (6.0 - len)
}

/// Picks three cards to pass.
pub fn choose_pass(
    view: &PlayerView,
    cfg: &PassConfig,
    policy: &PolicyConfig,
    allow_moon: bool,
) -> [Card; 3] {
    ranked_passes(view, cfg, policy, allow_moon, 1)[0].0
}

/// Moon strength of the hand before passing.
pub fn hand_moon_strength(view: &PlayerView) -> f32 {
    let hand = view.hand().bits();
    let ctx = Ctx {
        seat: view.seat().index(),
        hand,
        legal: hand,
        outstanding: view.unseen().bits(),
        trick: [0; 4],
        trick_len: 0,
        leader: 0,
        tricks_done: 0,
        hearts_broken: false,
        penalty: [0; 4],
        voids: [0; 4],
    };
    moon_strength(&ctx)
}

/// The `n` best-scoring triples (best first) with their heuristic scores.
pub fn ranked_passes(
    view: &PlayerView,
    cfg: &PassConfig,
    policy: &PolicyConfig,
    allow_moon: bool,
    n: usize,
) -> Vec<([Card; 3], f32)> {
    // Passing away three cards makes the hand weaker; require a clear margin.
    let moon = allow_moon && hand_moon_strength(view) >= policy.moon_attempt_strength + 1.0;
    ranked_with(view, cfg, moon, n)
}

/// The `n` best triples for a normal (`moon = false`) or moon-shooting hand.
pub fn ranked_with(
    view: &PlayerView,
    cfg: &PassConfig,
    moon: bool,
    n: usize,
) -> Vec<([Card; 3], f32)> {
    let hand = view.hand().bits();
    let cards: Vec<u8> = crate::sim::Bits(hand).collect();
    let values: Vec<f32> = cards
        .iter()
        .map(|&c| {
            if moon {
                moon_value(hand, c)
            } else {
                card_value(hand, c, cfg)
            }
        })
        .collect();
    let mut all: Vec<(f32, [usize; 3])> = Vec::with_capacity(286);
    for i in 0..cards.len() {
        for j in i + 1..cards.len() {
            for k in j + 1..cards.len() {
                let triple = [cards[i], cards[j], cards[k]];
                let mut s = values[i] + values[j] + values[k];
                let removed = triple.iter().fold(0u64, |a, &c| a | 1 << c);
                for suit in [0usize, 1] {
                    let held = hand & suit_mask(suit);
                    if held != 0 && held & !removed == 0 {
                        s += cfg.void_bonus;
                    }
                }
                all.push((s, [i, j, k]));
            }
        }
    }
    // Stable order: score descending, then enumeration order.
    all.sort_by(|a, b| b.0.total_cmp(&a.0));
    all.truncate(n.max(1));
    all.into_iter()
        .map(|(s, t)| (t.map(|i| Card::from_index(cards[i])), s))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Game, Rules, Seat};

    #[test]
    fn passes_three_distinct_held_cards() {
        for seed in 0..50 {
            let g = Game::new(Rules::default(), seed);
            for s in Seat::ALL {
                let v = g.view(s);
                let p = choose_pass(&v, &PassConfig::default(), &PolicyConfig::default(), true);
                assert!(p[0] != p[1] && p[1] != p[2] && p[0] != p[2]);
                assert!(p.iter().all(|c| v.hand().contains(*c)));
            }
        }
    }

    #[test]
    fn unguarded_queen_is_passed() {
        let hand: u64 = [
            "QS", "3S", "2D", "5D", "7D", "9D", "3C", "4C", "6C", "8C", "2H", "3H", "4H",
        ]
        .iter()
        .map(|c| 1u64 << c.parse::<Card>().unwrap().index())
        .fold(0, |a, b| a | b);
        let qs = Card::QUEEN_OF_SPADES.index();
        assert!(
            card_value(hand, qs, &PassConfig::default())
                > card_value(hand, 0, &PassConfig::default())
        );
    }
}
