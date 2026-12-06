//! A single trick.

use crate::card::{Card, Suit};
use crate::cardset::CardSet;
use crate::seat::Seat;
use serde::{Deserialize, Serialize};

/// Up to four cards played in turn order starting from `leader`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Trick {
    leader: Seat,
    cards: [Option<Card>; 4],
    len: u8,
}

impl Trick {
    pub const fn new(leader: Seat) -> Trick {
        Trick {
            leader,
            cards: [None; 4],
            len: 0,
        }
    }

    pub const fn leader(&self) -> Seat {
        self.leader
    }

    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn is_complete(&self) -> bool {
        self.len == 4
    }

    /// The seat due to play next, or `None` when complete.
    pub const fn next_seat(&self) -> Option<Seat> {
        if self.is_complete() {
            None
        } else {
            Some(self.leader.offset(self.len as usize))
        }
    }

    pub fn lead_card(&self) -> Option<Card> {
        self.cards[0]
    }

    pub fn lead_suit(&self) -> Option<Suit> {
        self.cards[0].map(|c| c.suit)
    }

    /// Plays in order as `(seat, card)`.
    pub fn plays(&self) -> impl Iterator<Item = (Seat, Card)> + '_ {
        (0..self.len())
            .filter_map(move |i| self.cards[i].map(|c| (self.leader.offset(i), c)))
    }

    /// The card `seat` played to this trick, if any.
    pub fn card_of(&self, seat: Seat) -> Option<Card> {
        let i = self.leader.distance_to(seat);
        if i < self.len() { self.cards[i] } else { None }
    }

    pub fn cards(&self) -> CardSet {
        self.plays().map(|(_, c)| c).collect()
    }

    /// The seat currently winning (highest card of the lead suit), with that card.
    pub fn current_winner(&self) -> Option<(Seat, Card)> {
        let lead = self.lead_suit()?;
        self.plays()
            .filter(|(_, c)| c.suit == lead)
            .max_by_key(|(_, c)| c.rank)
    }

    /// The winner once the trick is complete.
    pub fn winner(&self) -> Option<Seat> {
        if self.is_complete() {
            self.current_winner().map(|(s, _)| s)
        } else {
            None
        }
    }

    /// Standard penalty points in the trick (hearts and queen of spades).
    pub fn penalty(&self) -> u8 {
        self.cards().penalty()
    }

    /// Adds a card for the seat due to play. Callers enforce the rules; this only checks
    /// that the trick is not already full.
    pub(crate) fn push(&mut self, card: Card) {
        debug_assert!(!self.is_complete());
        self.cards[self.len as usize] = Some(card);
        self.len += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(s: &str) -> Card {
        s.parse().unwrap()
    }

    #[test]
    fn winner_is_highest_of_lead_suit() {
        let mut t = Trick::new(Seat::East);
        for card in ["5C", "AH", "KC", "QS"] {
            t.push(c(card));
        }
        assert_eq!(t.winner(), Some(Seat::West));
        assert_eq!(t.penalty(), 14);
        assert_eq!(t.card_of(Seat::North), Some(c("QS")));
        assert_eq!(t.next_seat(), None);
    }
}
