//! A compact set of cards backed by a 64-bit mask.

use crate::card::{Card, Suit};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

/// A set of cards (bit `i` = card with [`Card::index`] `i`). Iterates in index order:
/// clubs, diamonds, spades, hearts, each from Two to Ace.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CardSet(u64);

const FULL: u64 = (1u64 << 52) - 1;
const SUIT_MASK: u64 = (1u64 << 13) - 1;

impl CardSet {
    pub const EMPTY: CardSet = CardSet(0);
    pub const FULL: CardSet = CardSet(FULL);

    pub const fn from_bits(bits: u64) -> CardSet {
        CardSet(bits & FULL)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn single(card: Card) -> CardSet {
        CardSet(1u64 << card.index())
    }

    pub const fn suit(suit: Suit) -> CardSet {
        CardSet(SUIT_MASK << (suit.index() * 13))
    }

    pub const fn contains(self, card: Card) -> bool {
        self.0 & (1u64 << card.index()) != 0
    }

    pub fn insert(&mut self, card: Card) -> bool {
        let had = self.contains(card);
        self.0 |= 1u64 << card.index();
        !had
    }

    pub fn remove(&mut self, card: Card) -> bool {
        let had = self.contains(card);
        self.0 &= !(1u64 << card.index());
        had
    }

    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn union(self, other: CardSet) -> CardSet {
        CardSet(self.0 | other.0)
    }

    pub const fn intersection(self, other: CardSet) -> CardSet {
        CardSet(self.0 & other.0)
    }

    pub const fn difference(self, other: CardSet) -> CardSet {
        CardSet(self.0 & !other.0)
    }

    pub const fn complement(self) -> CardSet {
        CardSet(!self.0 & FULL)
    }

    pub const fn is_subset(self, other: CardSet) -> bool {
        self.0 & !other.0 == 0
    }

    /// Cards of one suit in this set.
    pub const fn of_suit(self, suit: Suit) -> CardSet {
        self.intersection(CardSet::suit(suit))
    }

    pub const fn count_suit(self, suit: Suit) -> usize {
        self.of_suit(suit).len()
    }

    pub const fn has_suit(self, suit: Suit) -> bool {
        !self.of_suit(suit).is_empty()
    }

    /// Hearts plus the queen of spades.
    pub const fn penalty_cards(self) -> CardSet {
        self.intersection(CardSet::suit(Suit::Hearts).union(CardSet::single(Card::QUEEN_OF_SPADES)))
    }

    /// Sum of standard penalty points (hearts 1, queen of spades 13).
    pub fn penalty(self) -> u8 {
        let hearts = self.count_suit(Suit::Hearts) as u8;
        hearts
            + if self.contains(Card::QUEEN_OF_SPADES) {
                13
            } else {
                0
            }
    }

    /// Lowest card by index order (lowest club first), if any.
    pub fn first(self) -> Option<Card> {
        (self.0 != 0).then(|| Card::from_index(self.0.trailing_zeros() as u8))
    }

    /// Highest card by index order, if any.
    pub fn last(self) -> Option<Card> {
        (self.0 != 0).then(|| Card::from_index(63 - self.0.leading_zeros() as u8))
    }

    /// Lowest-ranked card of `suit` in the set.
    pub fn lowest_of(self, suit: Suit) -> Option<Card> {
        self.of_suit(suit).first()
    }

    /// Highest-ranked card of `suit` in the set.
    pub fn highest_of(self, suit: Suit) -> Option<Card> {
        self.of_suit(suit).last()
    }

    pub fn iter(self) -> CardSetIter {
        CardSetIter(self.0)
    }

    /// The `n`th card in iteration order.
    pub fn nth(self, n: usize) -> Option<Card> {
        self.iter().nth(n)
    }

    pub fn to_vec(self) -> Vec<Card> {
        self.iter().collect()
    }
}

/// Iterator over a [`CardSet`].
#[derive(Debug, Clone)]
pub struct CardSetIter(u64);

impl Iterator for CardSetIter {
    type Item = Card;

    fn next(&mut self) -> Option<Card> {
        if self.0 == 0 {
            return None;
        }
        let i = self.0.trailing_zeros();
        self.0 &= self.0 - 1;
        Some(Card::from_index(i as u8))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.0.count_ones() as usize;
        (n, Some(n))
    }
}

impl DoubleEndedIterator for CardSetIter {
    fn next_back(&mut self) -> Option<Card> {
        if self.0 == 0 {
            return None;
        }
        let i = 63 - self.0.leading_zeros();
        self.0 &= !(1u64 << i);
        Some(Card::from_index(i as u8))
    }
}

impl ExactSizeIterator for CardSetIter {}

impl IntoIterator for CardSet {
    type Item = Card;
    type IntoIter = CardSetIter;
    fn into_iter(self) -> CardSetIter {
        self.iter()
    }
}

impl FromIterator<Card> for CardSet {
    fn from_iter<I: IntoIterator<Item = Card>>(iter: I) -> Self {
        let mut s = CardSet::EMPTY;
        for c in iter {
            s.insert(c);
        }
        s
    }
}

impl<'a> FromIterator<&'a Card> for CardSet {
    fn from_iter<I: IntoIterator<Item = &'a Card>>(iter: I) -> Self {
        iter.into_iter().copied().collect()
    }
}

impl std::ops::BitOr for CardSet {
    type Output = CardSet;
    fn bitor(self, rhs: CardSet) -> CardSet {
        self.union(rhs)
    }
}

impl std::ops::BitAnd for CardSet {
    type Output = CardSet;
    fn bitand(self, rhs: CardSet) -> CardSet {
        self.intersection(rhs)
    }
}

impl std::ops::Sub for CardSet {
    type Output = CardSet;
    fn sub(self, rhs: CardSet) -> CardSet {
        self.difference(rhs)
    }
}

impl std::ops::BitOrAssign for CardSet {
    fn bitor_assign(&mut self, rhs: CardSet) {
        self.0 |= rhs.0;
    }
}

impl fmt::Debug for CardSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{")?;
        for (i, c) in self.iter().enumerate() {
            if i > 0 {
                write!(f, " ")?;
            }
            write!(f, "{c}")?;
        }
        write!(f, "}}")
    }
}

impl fmt::Display for CardSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl Serialize for CardSet {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for CardSet {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let cards = Vec::<Card>::deserialize(d)?;
        let set: CardSet = cards.iter().collect();
        if set.len() != cards.len() {
            return Err(serde::de::Error::custom("duplicate card in card set"));
        }
        Ok(set)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::Rank;

    #[test]
    fn basic_ops() {
        let mut s = CardSet::EMPTY;
        assert!(s.insert(Card::QUEEN_OF_SPADES));
        assert!(!s.insert(Card::QUEEN_OF_SPADES));
        s.insert(Card::new(Rank::Ace, Suit::Hearts));
        assert_eq!(s.len(), 2);
        assert_eq!(s.penalty(), 14);
        assert_eq!(s.of_suit(Suit::Hearts).len(), 1);
        assert!(s.remove(Card::QUEEN_OF_SPADES));
        assert!(!s.contains(Card::QUEEN_OF_SPADES));
        assert_eq!(CardSet::FULL.len(), 52);
        assert_eq!(CardSet::FULL.penalty(), 26);
        assert_eq!(CardSet::FULL.complement(), CardSet::EMPTY);
    }

    #[test]
    fn ordering_and_extremes() {
        let s: CardSet = ["2C", "KD", "AS", "3H"]
            .iter()
            .map(|x| x.parse::<Card>().unwrap())
            .collect();
        assert_eq!(s.first().unwrap().to_string(), "2C");
        assert_eq!(s.last().unwrap().to_string(), "3H");
        assert_eq!(s.highest_of(Suit::Spades).unwrap().to_string(), "AS");
        assert_eq!(s.iter().rev().next().unwrap().to_string(), "3H");
    }

    #[test]
    fn serde_rejects_duplicates() {
        let ok: CardSet = serde_json::from_str("[\"2C\",\"QS\"]").unwrap();
        assert_eq!(ok.len(), 2);
        assert!(serde_json::from_str::<CardSet>("[\"2C\",\"2C\"]").is_err());
    }
}
