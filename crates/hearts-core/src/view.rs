//! What one player is allowed to know.
//!
//! A [`PlayerView`] is the information set of one seat: its own hand, everything played
//! in public, the cards it passed and received, scores and rules. It deliberately has no
//! accessor for another player's hand, so anything built on views (AIs, hints) is fair by
//! construction. Search-based AIs that need a complete position must invent the hidden
//! cards themselves and call [`PlayerView::world_with_hands`].

use crate::card::{Card, Suit};
use crate::cardset::CardSet;
use crate::round::{Phase, Round, RuleError, legal_from};
use crate::rules::Rules;
use crate::seat::{PassDirection, Seat};
use crate::trick::Trick;

/// The information available to one seat.
#[derive(Debug, Clone)]
pub struct PlayerView {
    seat: Seat,
    round: Round,
    round_index: u32,
    scores: [i32; 4],
}

impl PlayerView {
    pub(crate) fn new(seat: Seat, round: &Round, round_index: u32, scores: [i32; 4]) -> PlayerView {
        PlayerView {
            seat,
            round: round.clone(),
            round_index,
            scores,
        }
    }

    /// A view of a stand-alone round (scores zero, round index zero).
    pub fn of_round(seat: Seat, round: &Round) -> PlayerView {
        PlayerView::new(seat, round, 0, [0; 4])
    }

    pub fn seat(&self) -> Seat {
        self.seat
    }

    pub fn rules(&self) -> &Rules {
        self.round.rules()
    }

    pub fn phase(&self) -> Phase {
        self.round.phase()
    }

    pub fn direction(&self) -> PassDirection {
        self.round.direction()
    }

    /// Zero-based index of this round within the game.
    pub fn round_index(&self) -> u32 {
        self.round_index
    }

    /// Game scores before this round.
    pub fn scores(&self) -> [i32; 4] {
        self.scores
    }

    pub fn hand(&self) -> CardSet {
        self.round.hand(self.seat)
    }

    /// Legal plays for this seat (empty if it is not this seat's turn).
    pub fn legal_plays(&self) -> CardSet {
        self.round.legal_plays(self.seat)
    }

    pub fn to_play(&self) -> Option<Seat> {
        self.round.to_play()
    }

    pub fn is_my_turn(&self) -> bool {
        self.to_play() == Some(self.seat)
    }

    pub fn current_trick(&self) -> &Trick {
        self.round.current_trick()
    }

    pub fn completed_tricks(&self) -> &[Trick] {
        self.round.completed_tricks()
    }

    pub fn is_first_trick(&self) -> bool {
        self.round.is_first_trick()
    }

    pub fn hearts_broken(&self) -> bool {
        self.round.hearts_broken()
    }

    /// All cards played so far this round.
    pub fn played(&self) -> CardSet {
        self.round.played()
    }

    /// Cards won by `seat` (public: tricks are turned face up as they are won).
    pub fn taken(&self, seat: Seat) -> CardSet {
        self.round.taken(seat)
    }

    /// Penalty points taken so far this round by each seat.
    pub fn points_taken(&self) -> [i32; 4] {
        self.round.points_taken()
    }

    /// Number of cards each seat still holds.
    pub fn hand_sizes(&self) -> [usize; 4] {
        self.round.hand_sizes()
    }

    /// The cards this seat passed, once chosen.
    pub fn passed(&self) -> Option<[Card; 3]> {
        self.round.pass_of(self.seat)
    }

    /// The seat this seat passed to.
    pub fn passed_to(&self) -> Option<Seat> {
        self.direction().receiver(self.seat)
    }

    /// The cards this seat received, once passing has finished.
    pub fn received(&self) -> Option<[Card; 3]> {
        if self.round.phase() == Phase::Passing {
            return None;
        }
        let from = self.direction().sender(self.seat)?;
        self.round.pass_of(from)
    }

    /// Cards not in this hand and not yet played: the cards held by the other three.
    pub fn unseen(&self) -> CardSet {
        (CardSet::FULL - self.hand()) - self.played()
    }

    /// Cards this seat knows `other` still holds (cards it passed to them, not yet played).
    pub fn known_cards_of(&self, other: Seat) -> CardSet {
        if other == self.seat {
            return self.hand();
        }
        if self.round.phase() == Phase::Passing || self.passed_to() != Some(other) {
            return CardSet::EMPTY;
        }
        let passed: CardSet = self
            .passed()
            .map(|p| p.iter().collect())
            .unwrap_or_default();
        passed - self.played()
    }

    /// Suits `other` is known to be void in, from failing to follow suit.
    pub fn known_voids(&self, other: Seat) -> [bool; 4] {
        let mut void = [false; 4];
        let tricks = self
            .completed_tricks()
            .iter()
            .chain(std::iter::once(self.current_trick()));
        for t in tricks {
            if let Some(lead) = t.lead_suit()
                && let Some(c) = t.card_of(other)
                && c.suit != lead
            {
                void[lead.index()] = true;
            }
        }
        // Everything of a suit already played or visible in our own hand: nobody else has it.
        let gone = self.played() | self.hand();
        for s in Suit::ALL {
            if CardSet::suit(s).is_subset(gone) {
                void[s.index()] = true;
            }
        }
        void
    }

    /// Legal plays `other` would have now if their hand were `hand` (useful in search).
    pub fn legal_plays_for(&self, hand: CardSet) -> CardSet {
        legal_from(
            hand,
            self.current_trick(),
            self.is_first_trick(),
            self.hearts_broken(),
            self.rules(),
        )
    }

    /// Builds a complete position by assigning hidden cards to the other seats.
    ///
    /// `hands[self.seat()]` is ignored (the real hand is used). The other hands must have
    /// the right sizes, be disjoint, and together equal [`PlayerView::unseen`]; cards
    /// this seat passed that are still unplayed must stay with the receiver.
    pub fn world_with_hands(&self, hands: [CardSet; 4]) -> Result<Round, RuleError> {
        let sizes = self.hand_sizes();
        let mut all = CardSet::EMPTY;
        let mut full = hands;
        full[self.seat.index()] = self.hand();
        for s in Seat::ALL {
            if s == self.seat {
                continue;
            }
            let h = full[s.index()];
            if h.len() != sizes[s.index()] {
                return Err(RuleError::InvalidDeal("hidden hand has the wrong size"));
            }
            if !(all & h).is_empty() {
                return Err(RuleError::InvalidDeal("a card appears in two hands"));
            }
            if !self.known_cards_of(s).is_subset(h) {
                return Err(RuleError::InvalidDeal(
                    "a passed card was moved away from its receiver",
                ));
            }
            all |= h;
        }
        if all != self.unseen() {
            return Err(RuleError::InvalidDeal(
                "hidden hands must cover exactly the unseen cards",
            ));
        }
        let mut passes = [None; 4];
        passes[self.seat.index()] = self.passed();
        Ok(Round::from_parts(
            *self.rules(),
            self.direction(),
            self.phase(),
            full,
            passes,
            *self.current_trick(),
            self.completed_tricks().to_vec(),
            Seat::ALL.map(|s| self.taken(s)),
            self.played(),
            self.hearts_broken(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{Action, Game};

    #[test]
    fn view_hides_other_hands_and_tracks_passes() {
        let mut g = Game::new(Rules::default(), 77);
        let picks: Vec<[Card; 3]> = Seat::ALL
            .iter()
            .map(|&s| {
                let v = g.round().hand(s).to_vec();
                [v[10], v[11], v[12]]
            })
            .collect();
        for s in Seat::ALL {
            g.apply(Action::Pass {
                seat: s,
                cards: picks[s.index()],
            })
            .unwrap();
        }
        let v = g.view(Seat::South);
        let to = v.passed_to().unwrap();
        assert_eq!(v.known_cards_of(to).len(), 3);
        assert_eq!(v.unseen().len(), 39);
        let from = v.direction().sender(Seat::South).unwrap();
        assert_eq!(v.received(), Some(picks[from.index()]));
        // world_with_hands accepts the true hands and rejects an inconsistent swap.
        let truth = Seat::ALL.map(|s| g.round().hand(s));
        let world = v.world_with_hands(truth).unwrap();
        for s in Seat::ALL {
            assert_eq!(world.hand(s), g.round().hand(s));
            // Other seats' pass choices are private and must not leak into the world.
            assert_eq!(world.pass_of(s).is_some(), s == Seat::South);
        }
        assert_eq!(world.to_play(), g.round().to_play());
        let mut bad = truth;
        let x = bad[to.index()].first().unwrap();
        bad[to.index()].remove(x);
        let other = Seat::ALL
            .into_iter()
            .find(|&s| s != to && s != Seat::South)
            .unwrap();
        let y = bad[other.index()].first().unwrap();
        bad[other.index()].remove(y);
        bad[other.index()].insert(x);
        bad[to.index()].insert(y);
        // Either it moved a known passed card (rejected) or it is a legal alternative world.
        let known = v.known_cards_of(to);
        assert_eq!(v.world_with_hands(bad).is_err(), known.contains(x));
    }
}
