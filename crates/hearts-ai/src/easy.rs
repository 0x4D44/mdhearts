//! Easy: a few sensible rules, no card counting, and the occasional random card.

use crate::config::EasyConfig;
use crate::sim::{Bits, HEARTS, QS, below_in_suit, high, low, suit_mask};
use crate::{Bot, Decision};
use hearts_core::{Card, PlayerView, Rng64};

/// Rule-based beginner bot.
#[derive(Debug, Clone)]
pub struct EasyBot {
    cfg: EasyConfig,
    rng: Rng64,
}

impl EasyBot {
    pub fn new(cfg: EasyConfig, seed: u64) -> EasyBot {
        EasyBot {
            cfg,
            rng: Rng64::new(seed),
        }
    }
}

/// The rule-based choice for a view.
pub fn easy_play(view: &PlayerView) -> (Card, &'static str) {
    let legal = view.legal_plays().bits();
    let trick = view.current_trick();
    let Some(lead) = trick.lead_suit() else {
        // Lead the lowest card, avoiding hearts when possible.
        let non_hearts = legal & !HEARTS;
        let pick = if non_hearts != 0 {
            lowest_rank(non_hearts)
        } else {
            low(legal)
        };
        return (Card::from_index(pick), "lead low");
    };
    let follow = legal & suit_mask(lead.index());
    if follow != 0 {
        let (_, win) = trick.current_winner().expect("trick has a lead");
        let under = follow & below_in_suit(win.index());
        if under != 0 {
            return (Card::from_index(high(under)), "duck under the winner");
        }
        if trick.len() == 3 && trick.penalty() == 0 {
            let pick = if follow & !QS != 0 {
                high(follow & !QS)
            } else {
                low(follow)
            };
            return (Card::from_index(pick), "win a clean trick high");
        }
        return (Card::from_index(low(follow)), "follow low");
    }
    if legal & QS != 0 {
        return (Card::QUEEN_OF_SPADES, "dump the queen");
    }
    if legal & HEARTS != 0 {
        return (Card::from_index(high(legal & HEARTS)), "dump a heart");
    }
    (Card::from_index(highest_rank(legal)), "dump a high card")
}

fn lowest_rank(bits: u64) -> u8 {
    Bits(bits).min_by_key(|c| (c % 13, *c)).expect("non-empty")
}

fn highest_rank(bits: u64) -> u8 {
    Bits(bits).max_by_key(|c| (c % 13, *c)).expect("non-empty")
}

impl Bot for EasyBot {
    fn name(&self) -> &str {
        "Easy"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        // The queen of spades first, then the highest ranks (hearts first on ties).
        let mut cards = view.hand().to_vec();
        cards.sort_by_key(|c| {
            let q = if *c == Card::QUEEN_OF_SPADES { 1 } else { 0 };
            std::cmp::Reverse((q, c.rank, c.is_heart()))
        });
        [cards[0], cards[1], cards[2]]
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        let legal = view.legal_plays().to_vec();
        if self.rng.unit_f64() < self.cfg.mistake_rate {
            let c = *self
                .rng
                .choose(&legal)
                .expect("bot asked to play with no legal cards");
            return Decision {
                card: c,
                ranked: Vec::new(),
                reason: Some("random".into()),
            };
        }
        let (card, why) = easy_play(view);
        Decision {
            card,
            ranked: Vec::new(),
            reason: Some(why.into()),
        }
    }
}
