//! Cards, suits and ranks.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;

/// A card suit. The discriminant is the suit index used by [`Card::index`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Suit {
    Clubs = 0,
    Diamonds = 1,
    Spades = 2,
    Hearts = 3,
}

impl Suit {
    pub const ALL: [Suit; 4] = [Suit::Clubs, Suit::Diamonds, Suit::Spades, Suit::Hearts];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn from_index(i: usize) -> Suit {
        Suit::ALL[i & 3]
    }

    pub const fn symbol(self) -> char {
        match self {
            Suit::Clubs => '♣',
            Suit::Diamonds => '♦',
            Suit::Spades => '♠',
            Suit::Hearts => '♥',
        }
    }

    pub const fn letter(self) -> char {
        match self {
            Suit::Clubs => 'C',
            Suit::Diamonds => 'D',
            Suit::Spades => 'S',
            Suit::Hearts => 'H',
        }
    }

    pub const fn is_red(self) -> bool {
        matches!(self, Suit::Diamonds | Suit::Hearts)
    }
}

/// A card rank, Two (low) through Ace (high).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Rank {
    Two = 2,
    Three = 3,
    Four = 4,
    Five = 5,
    Six = 6,
    Seven = 7,
    Eight = 8,
    Nine = 9,
    Ten = 10,
    Jack = 11,
    Queen = 12,
    King = 13,
    Ace = 14,
}

impl Rank {
    pub const ALL: [Rank; 13] = [
        Rank::Two,
        Rank::Three,
        Rank::Four,
        Rank::Five,
        Rank::Six,
        Rank::Seven,
        Rank::Eight,
        Rank::Nine,
        Rank::Ten,
        Rank::Jack,
        Rank::Queen,
        Rank::King,
        Rank::Ace,
    ];

    /// The numeric value, 2..=14.
    pub const fn value(self) -> u8 {
        self as u8
    }

    /// Zero-based index, 0 (Two) ..= 12 (Ace).
    pub const fn index(self) -> usize {
        self as usize - 2
    }

    pub const fn from_index(i: usize) -> Rank {
        Rank::ALL[i % 13]
    }

    pub const fn letter(self) -> char {
        match self {
            Rank::Two => '2',
            Rank::Three => '3',
            Rank::Four => '4',
            Rank::Five => '5',
            Rank::Six => '6',
            Rank::Seven => '7',
            Rank::Eight => '8',
            Rank::Nine => '9',
            Rank::Ten => 'T',
            Rank::Jack => 'J',
            Rank::Queen => 'Q',
            Rank::King => 'K',
            Rank::Ace => 'A',
        }
    }
}

/// A playing card.
///
/// Cards order by suit (clubs, diamonds, spades, hearts) then rank, which is the
/// order used for sorting hands. Serialized as a short string such as `"QS"` or `"TH"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Card {
    pub suit: Suit,
    pub rank: Rank,
}

impl Card {
    pub const TWO_OF_CLUBS: Card = Card::new(Rank::Two, Suit::Clubs);
    pub const QUEEN_OF_SPADES: Card = Card::new(Rank::Queen, Suit::Spades);
    pub const JACK_OF_DIAMONDS: Card = Card::new(Rank::Jack, Suit::Diamonds);

    pub const fn new(rank: Rank, suit: Suit) -> Card {
        Card { suit, rank }
    }

    /// Dense index 0..52: `suit * 13 + rank_index`.
    pub const fn index(self) -> u8 {
        (self.suit.index() * 13 + self.rank.index()) as u8
    }

    pub const fn from_index(i: u8) -> Card {
        let i = i as usize % 52;
        Card::new(Rank::from_index(i % 13), Suit::from_index(i / 13))
    }

    pub const fn is_heart(self) -> bool {
        matches!(self.suit, Suit::Hearts)
    }

    pub const fn is_queen_of_spades(self) -> bool {
        matches!(self.suit, Suit::Spades) && matches!(self.rank, Rank::Queen)
    }

    /// Penalty points under the standard rules: 1 per heart, 13 for the queen of spades.
    /// (The optional jack-of-diamonds bonus is handled by [`crate::Rules`].)
    pub const fn penalty(self) -> u8 {
        if self.is_heart() {
            1
        } else if self.is_queen_of_spades() {
            13
        } else {
            0
        }
    }

    /// All 52 cards in index order.
    pub fn all() -> impl Iterator<Item = Card> {
        (0u8..52).map(Card::from_index)
    }
}

impl fmt::Display for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.rank.letter(), self.suit.letter())
    }
}

/// Error returned when parsing a card string fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid card {0:?} (expected e.g. \"QS\", \"TH\", \"10D\", \"2C\")")]
pub struct ParseCardError(pub String);

impl FromStr for Card {
    type Err = ParseCardError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseCardError(s.to_string());
        let t = s.trim().to_ascii_uppercase();
        if t.len() < 2 {
            return Err(err());
        }
        let (r, su) = t.split_at(t.len() - 1);
        let suit = match su {
            "C" => Suit::Clubs,
            "D" => Suit::Diamonds,
            "S" => Suit::Spades,
            "H" => Suit::Hearts,
            _ => return Err(err()),
        };
        let rank = match r {
            "2" => Rank::Two,
            "3" => Rank::Three,
            "4" => Rank::Four,
            "5" => Rank::Five,
            "6" => Rank::Six,
            "7" => Rank::Seven,
            "8" => Rank::Eight,
            "9" => Rank::Nine,
            "T" | "10" => Rank::Ten,
            "J" => Rank::Jack,
            "Q" => Rank::Queen,
            "K" => Rank::King,
            "A" => Rank::Ace,
            _ => return Err(err()),
        };
        Ok(Card::new(rank, suit))
    }
}

impl Serialize for Card {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Card {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_roundtrip_covers_deck() {
        let mut seen = [false; 52];
        for i in 0..52u8 {
            let c = Card::from_index(i);
            assert_eq!(c.index(), i);
            seen[i as usize] = true;
        }
        assert!(seen.iter().all(|&b| b));
    }

    #[test]
    fn parse_and_display() {
        for c in Card::all() {
            let s = c.to_string();
            assert_eq!(s.parse::<Card>().unwrap(), c);
        }
        assert_eq!(
            "10h".parse::<Card>().unwrap(),
            Card::new(Rank::Ten, Suit::Hearts)
        );
        assert!("1H".parse::<Card>().is_err());
        assert!("QX".parse::<Card>().is_err());
        assert!("".parse::<Card>().is_err());
    }

    #[test]
    fn penalties() {
        let total: u32 = Card::all().map(|c| c.penalty() as u32).sum();
        assert_eq!(total, 26);
        assert_eq!(Card::QUEEN_OF_SPADES.penalty(), 13);
    }

    #[test]
    fn serde_as_string() {
        let json = serde_json::to_string(&Card::QUEEN_OF_SPADES).unwrap();
        assert_eq!(json, "\"QS\"");
        let back: Card = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Card::QUEEN_OF_SPADES);
    }
}
