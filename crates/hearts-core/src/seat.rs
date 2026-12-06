//! Seats around the table and passing directions.

use serde::{Deserialize, Serialize};
use std::fmt;

/// A seat at the table, in clockwise play order North → East → South → West.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Seat {
    North = 0,
    East = 1,
    South = 2,
    West = 3,
}

impl Seat {
    pub const ALL: [Seat; 4] = [Seat::North, Seat::East, Seat::South, Seat::West];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn from_index(i: usize) -> Seat {
        Seat::ALL[i & 3]
    }

    /// The next seat clockwise (the player to this seat's left).
    pub const fn next(self) -> Seat {
        self.offset(1)
    }

    /// The seat `n` places clockwise from this one.
    pub const fn offset(self, n: usize) -> Seat {
        Seat::from_index(self.index() + n)
    }

    /// Clockwise distance from `self` to `other` (0..4).
    pub const fn distance_to(self, other: Seat) -> usize {
        (other.index() + 4 - self.index()) % 4
    }

    pub const fn name(self) -> &'static str {
        match self {
            Seat::North => "North",
            Seat::East => "East",
            Seat::South => "South",
            Seat::West => "West",
        }
    }
}

impl fmt::Display for Seat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Which way cards are passed at the start of a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PassDirection {
    Left,
    Right,
    Across,
    Hold,
}

impl PassDirection {
    /// The standard four-round cycle: left, right, across, hold.
    pub const fn for_round(round_index: u32) -> PassDirection {
        match round_index % 4 {
            0 => PassDirection::Left,
            1 => PassDirection::Right,
            2 => PassDirection::Across,
            _ => PassDirection::Hold,
        }
    }

    /// Clockwise seat offset to the receiver, or `None` for a hold round.
    pub const fn offset(self) -> Option<usize> {
        match self {
            PassDirection::Left => Some(1),
            PassDirection::Across => Some(2),
            PassDirection::Right => Some(3),
            PassDirection::Hold => None,
        }
    }

    /// The seat that receives `from`'s passed cards.
    pub const fn receiver(self, from: Seat) -> Option<Seat> {
        match self.offset() {
            Some(o) => Some(from.offset(o)),
            None => None,
        }
    }

    /// The seat whose passed cards `to` receives.
    pub const fn sender(self, to: Seat) -> Option<Seat> {
        match self.offset() {
            Some(o) => Some(to.offset(4 - o)),
            None => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            PassDirection::Left => "Left",
            PassDirection::Right => "Right",
            PassDirection::Across => "Across",
            PassDirection::Hold => "Hold",
        }
    }
}

impl fmt::Display for PassDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation() {
        assert_eq!(Seat::West.next(), Seat::North);
        assert_eq!(Seat::North.distance_to(Seat::West), 3);
        for d in [
            PassDirection::Left,
            PassDirection::Right,
            PassDirection::Across,
        ] {
            for s in Seat::ALL {
                let r = d.receiver(s).unwrap();
                assert_eq!(d.sender(r), Some(s));
            }
        }
        assert_eq!(PassDirection::Left.receiver(Seat::North), Some(Seat::East));
        assert_eq!(PassDirection::Right.receiver(Seat::North), Some(Seat::West));
        assert_eq!(PassDirection::Hold.receiver(Seat::North), None);
        assert_eq!(PassDirection::for_round(7), PassDirection::Hold);
    }
}
