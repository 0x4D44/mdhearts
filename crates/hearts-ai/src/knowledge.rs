//! What a seat can infer about the hidden hands from its [`PlayerView`].
//!
//! Everything here is derived from public play plus the seat's own private information
//! (its hand and the cards it passed), so it is fair to use in any bot.

use crate::sim::{HEARTS, PENALTY, QS, suit_mask};
use hearts_core::{Card, CardSet, Phase, PlayerView, Seat};

/// Constraints on the hidden hands, from one seat's point of view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Knowledge {
    pub me: Seat,
    /// Cards held by the other three seats together.
    pub unseen: CardSet,
    /// Cards each seat may hold (a superset of their real hand). For `me`, the hand.
    pub allowed: [CardSet; 4],
    /// Cards each seat is known to hold (cards `me` passed to them, still unplayed).
    pub fixed: [CardSet; 4],
    /// Number of cards each seat holds.
    pub sizes: [usize; 4],
    /// Bit `s` set when the seat is known to be void in suit `s`.
    pub voids: [u8; 4],
}

impl Knowledge {
    pub fn from_view(view: &PlayerView) -> Knowledge {
        let me = view.seat();
        let unseen = view.unseen();
        let sizes = view.hand_sizes();
        let mut allowed = [unseen; 4];
        allowed[me.index()] = view.hand();
        let mut fixed = [CardSet::EMPTY; 4];
        fixed[me.index()] = view.hand();
        let mut voids = [0u8; 4];
        if view.phase() != Phase::Passing {
            for s in Seat::ALL {
                if s != me {
                    fixed[s.index()] = view.known_cards_of(s);
                }
            }
            // Known cards belong to their holder only.
            let all_fixed = fixed.iter().fold(CardSet::EMPTY, |a, &b| a | b);
            for s in Seat::ALL {
                if s != me {
                    allowed[s.index()] = (allowed[s.index()] - all_fixed) | fixed[s.index()];
                }
            }
            let masks = inferred_masks(view);
            for s in Seat::ALL {
                if s == me {
                    continue;
                }
                let m = CardSet::from_bits(masks[s.index()]);
                allowed[s.index()] = allowed[s.index()] & m;
                for suit in 0..4 {
                    if masks[s.index()] & suit_mask(suit) == 0 {
                        voids[s.index()] |= 1 << suit;
                    }
                }
            }
        }
        Knowledge {
            me,
            unseen,
            allowed,
            fixed,
            sizes,
            voids,
        }
    }

    /// Opponents in seat order after `me`.
    pub fn opponents(&self) -> [Seat; 3] {
        [self.me.offset(1), self.me.offset(2), self.me.offset(3)]
    }
}

/// For each seat, a mask of cards it could still hold given its public plays: suits it
/// failed to follow are removed, and so are the non-heart suits once it led hearts
/// before they were broken (it had nothing else), and similarly for penalty discards on
/// the first trick when that is only legal with a hand of penalty cards.
pub fn inferred_masks(view: &PlayerView) -> [u64; 4] {
    let mut masks = [u64::MAX; 4];
    let rules = view.rules();
    let mut broken = false;
    let tricks = view
        .completed_tricks()
        .iter()
        .chain(std::iter::once(view.current_trick()));
    for (ti, t) in tricks.enumerate() {
        let Some(lead) = t.lead_suit() else { continue };
        for (i, (seat, c)) in t.plays().enumerate() {
            let m = &mut masks[seat.index()];
            if i == 0 {
                if c.is_heart() && !broken {
                    *m &= HEARTS;
                }
            } else if c.suit != lead {
                *m &= !suit_mask(lead.index());
                if ti == 0 && !rules.points_on_first_trick && c.penalty() > 0 {
                    // Only legal when holding nothing but penalty cards; hearts before the queen.
                    *m &= if c == Card::QUEEN_OF_SPADES {
                        QS
                    } else {
                        PENALTY
                    };
                }
            }
            if c.is_heart() || (rules.queen_breaks_hearts && c == Card::QUEEN_OF_SPADES) {
                broken = true;
            }
        }
    }
    masks
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Game, Rng64, Rules};

    /// The real hands always satisfy the inferred constraints.
    #[test]
    fn real_hands_are_consistent() {
        for seed in 0..60u64 {
            let mut g = Game::new(Rules::default(), seed);
            let mut rng = Rng64::new(seed ^ 99);
            let mut steps = 0;
            while !g.is_over() && steps < 400 {
                steps += 1;
                let seat = g.awaiting()[0];
                let v = g.view(seat);
                if v.is_my_turn() {
                    for viewer in Seat::ALL {
                        let k = Knowledge::from_view(&g.view(viewer));
                        for s in Seat::ALL {
                            let real = g.round().hand(s);
                            assert!(real.is_subset(k.allowed[s.index()]), "seed {seed}");
                            assert!(k.fixed[s.index()].is_subset(real));
                            assert_eq!(k.sizes[s.index()], real.len());
                        }
                    }
                    let legal = v.legal_plays().to_vec();
                    let c = *rng.choose(&legal).unwrap();
                    g.apply(Action::Play { seat, card: c }).unwrap();
                } else {
                    let mut h = v.hand().to_vec();
                    rng.shuffle(&mut h);
                    g.apply(Action::Pass {
                        seat,
                        cards: [h[0], h[1], h[2]],
                    })
                    .unwrap();
                }
            }
        }
    }
}
