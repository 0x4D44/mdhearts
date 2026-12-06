//! A compact, copyable, full-information round state for search and rollouts.
//!
//! [`Sim`] mirrors the rules of [`hearts_core::Round`] (and is tested against it) but
//! uses plain bitmasks and no heap allocation, so copying and playing are cheap. It is
//! only ever built from a *determinized* world (a `Round` produced by
//! [`hearts_core::PlayerView::world_with_hands`]), never from the real game state.

use hearts_core::{Card, CardSet, MoonScoring, Round, Rules, Seat};

/// Bits of one suit (suit index 0..4: clubs, diamonds, spades, hearts).
pub const fn suit_mask(suit: usize) -> u64 {
    0x1FFF << (13 * suit)
}

pub const CLUBS: u64 = suit_mask(0);
pub const DIAMONDS: u64 = suit_mask(1);
pub const SPADES: u64 = suit_mask(2);
pub const HEARTS: u64 = suit_mask(3);
pub const QS: u64 = 1 << Card::QUEEN_OF_SPADES.index();
pub const KS: u64 = QS << 1;
pub const AS: u64 = QS << 2;
pub const JD: u64 = 1 << Card::JACK_OF_DIAMONDS.index();
pub const TWO_CLUBS: u64 = 1;
pub const PENALTY: u64 = HEARTS | QS;

/// Suit index of a card index.
#[inline]
pub const fn suit_of(c: u8) -> usize {
    (c / 13) as usize
}

/// Highest card (by index) in a non-empty mask.
#[inline]
pub const fn high(bits: u64) -> u8 {
    63 - bits.leading_zeros() as u8
}

/// Lowest card (by index) in a non-empty mask.
#[inline]
pub const fn low(bits: u64) -> u8 {
    bits.trailing_zeros() as u8
}

/// Bits strictly below card `c` within its suit.
#[inline]
pub const fn below_in_suit(c: u8) -> u64 {
    ((1u64 << c) - 1) & suit_mask(suit_of(c))
}

/// Bits strictly above card `c` within its suit.
#[inline]
pub const fn above_in_suit(c: u8) -> u64 {
    !((1u64 << (c + 1)) - 1) & suit_mask(suit_of(c))
}

/// Penalty points of a set of cards (hearts 1, queen of spades 13).
#[inline]
pub const fn penalty_of(bits: u64) -> u8 {
    (bits & HEARTS).count_ones() as u8 + if bits & QS != 0 { 13 } else { 0 }
}

pub fn card(c: u8) -> Card {
    Card::from_index(c)
}

/// Rule flags needed during play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SimRules {
    pub queen_breaks_hearts: bool,
    pub points_on_first_trick: bool,
    pub jack_of_diamonds: bool,
    pub moon: MoonScoring,
}

impl From<&Rules> for SimRules {
    fn from(r: &Rules) -> Self {
        SimRules {
            queen_breaks_hearts: r.queen_breaks_hearts,
            points_on_first_trick: r.points_on_first_trick,
            jack_of_diamonds: r.jack_of_diamonds,
            moon: r.moon,
        }
    }
}

/// Full-information playing-phase state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sim {
    pub hands: [u64; 4],
    /// Card indices of the current trick in play order.
    pub trick: [u8; 4],
    pub trick_len: u8,
    pub leader: u8,
    pub tricks_done: u8,
    /// Standard penalty points (hearts + queen) taken by each seat.
    pub penalty: [u8; 4],
    /// Seat that took the jack of diamonds (4 = nobody yet).
    pub jd_taker: u8,
    pub hearts_broken: bool,
    /// Publicly known voids: bit `s` of `voids[seat]` means `seat` is void in suit `s`.
    pub voids: [u8; 4],
    pub rules: SimRules,
}

impl Sim {
    /// Builds a simulator from a (determinized) round in the playing phase.
    pub fn from_round(round: &Round) -> Sim {
        let mut penalty = [0u8; 4];
        let mut jd_taker = 4u8;
        for s in Seat::ALL {
            let t = round.taken(s);
            penalty[s.index()] = t.penalty();
            if t.contains(Card::JACK_OF_DIAMONDS) {
                jd_taker = s.index() as u8;
            }
        }
        let cur = round.current_trick();
        let mut trick = [0u8; 4];
        let mut len = 0u8;
        for (_, c) in cur.plays() {
            trick[len as usize] = c.index();
            len += 1;
        }
        let mut voids = [0u8; 4];
        for t in round.completed_tricks().iter().chain(std::iter::once(cur)) {
            if let Some(lead) = t.lead_suit() {
                for (s, c) in t.plays() {
                    if c.suit != lead {
                        voids[s.index()] |= 1 << lead.index();
                    }
                }
            }
        }
        Sim {
            hands: Seat::ALL.map(|s| round.hand(s).bits()),
            trick,
            trick_len: len,
            leader: cur.leader().index() as u8,
            tricks_done: round.completed_tricks().len() as u8,
            penalty,
            jd_taker,
            hearts_broken: round.hearts_broken(),
            voids,
            rules: SimRules::from(round.rules()),
        }
    }

    #[inline]
    pub fn to_play(&self) -> usize {
        ((self.leader + self.trick_len) & 3) as usize
    }

    #[inline]
    pub fn is_over(&self) -> bool {
        self.tricks_done >= 13
    }

    #[inline]
    pub fn lead_suit(&self) -> Option<usize> {
        (self.trick_len > 0).then(|| suit_of(self.trick[0]))
    }

    /// Cards still held by anyone.
    #[inline]
    pub fn remaining(&self) -> u64 {
        self.hands[0] | self.hands[1] | self.hands[2] | self.hands[3]
    }

    /// Penalty points sitting in the current trick.
    pub fn trick_penalty(&self) -> u8 {
        let mut bits = 0u64;
        for &c in &self.trick[..self.trick_len as usize] {
            bits |= 1 << c;
        }
        penalty_of(bits)
    }

    /// The seat currently winning the trick and its card (trick must be non-empty).
    pub fn current_winner(&self) -> (usize, u8) {
        let lead = suit_of(self.trick[0]);
        let mut best = 0usize;
        for i in 1..self.trick_len as usize {
            let c = self.trick[i];
            if suit_of(c) == lead && c > self.trick[best] {
                best = i;
            }
        }
        (((self.leader as usize) + best) & 3, self.trick[best])
    }

    /// Legal plays for the seat to move.
    #[inline]
    pub fn legal(&self) -> u64 {
        self.legal_for(self.hands[self.to_play()])
    }

    /// Legal plays for an arbitrary hand in the current trick context.
    pub fn legal_for(&self, hand: u64) -> u64 {
        if hand == 0 {
            return 0;
        }
        let first = self.tricks_done == 0;
        if self.trick_len == 0 {
            if first && hand & TWO_CLUBS != 0 {
                return TWO_CLUBS;
            }
            if !self.hearts_broken {
                let nh = hand & !HEARTS;
                if nh != 0 {
                    return nh;
                }
            }
            return hand;
        }
        let follow = hand & suit_mask(suit_of(self.trick[0]));
        if follow != 0 {
            return follow;
        }
        if first && !self.rules.points_on_first_trick {
            let safe = hand & !PENALTY;
            if safe != 0 {
                return safe;
            }
            let h = hand & HEARTS;
            if h != 0 {
                return h;
            }
        }
        hand
    }

    /// Plays card index `c` for the seat to move. The caller guarantees legality.
    /// Returns the trick winner when the card completes a trick.
    pub fn play(&mut self, c: u8) -> Option<usize> {
        let seat = self.to_play();
        let bit = 1u64 << c;
        debug_assert!(self.legal() & bit != 0, "illegal sim play");
        self.hands[seat] &= !bit;
        if bit & HEARTS != 0 || (self.rules.queen_breaks_hearts && bit == QS) {
            self.hearts_broken = true;
        }
        if self.trick_len > 0 {
            let lead = suit_of(self.trick[0]);
            if suit_of(c) != lead {
                self.voids[seat] |= 1 << lead;
            }
        }
        self.trick[self.trick_len as usize] = c;
        self.trick_len += 1;
        if self.trick_len < 4 {
            return None;
        }
        let (winner, _) = self.current_winner();
        let mut bits = 0u64;
        for &t in &self.trick {
            bits |= 1 << t;
        }
        self.penalty[winner] += penalty_of(bits);
        if bits & JD != 0 {
            self.jd_taker = winner as u8;
        }
        self.tricks_done += 1;
        self.leader = winner as u8;
        self.trick_len = 0;
        self.trick = [0; 4];
        Some(winner)
    }

    /// Points each seat takes this round so far (before moon adjustment).
    pub fn taken_points(&self) -> [i32; 4] {
        let mut t = [0i32; 4];
        for (s, v) in t.iter_mut().enumerate() {
            *v = self.penalty[s] as i32;
            if self.rules.jack_of_diamonds && self.jd_taker as usize == s {
                *v -= 10;
            }
        }
        t
    }

    /// Final round awards with moon scoring applied (meaningful once the round is over).
    pub fn awards(&self) -> [i32; 4] {
        let mut awarded = self.taken_points();
        if let Some(shooter) = (0..4).find(|&s| self.penalty[s] == 26) {
            let jd = |s: usize| {
                if self.rules.jack_of_diamonds && self.jd_taker as usize == s {
                    -10
                } else {
                    0
                }
            };
            for (s, a) in awarded.iter_mut().enumerate() {
                *a = match self.rules.moon {
                    MoonScoring::AddToOthers => {
                        if s == shooter {
                            jd(s)
                        } else {
                            26 + jd(s)
                        }
                    }
                    MoonScoring::SubtractFromShooter => {
                        if s == shooter {
                            -26 + jd(s)
                        } else {
                            jd(s)
                        }
                    }
                };
            }
        }
        awarded
    }

    /// Seat that has taken every penalty point so far, if exactly one seat has any.
    pub fn sole_point_taker(&self) -> Option<usize> {
        let mut who = None;
        for (s, &p) in self.penalty.iter().enumerate() {
            if p > 0 {
                if who.is_some() {
                    return None;
                }
                who = Some(s);
            }
        }
        who
    }
}

/// Iterates the card indices of a mask, lowest first.
#[derive(Debug, Clone, Copy)]
pub struct Bits(pub u64);

impl Iterator for Bits {
    type Item = u8;
    #[inline]
    fn next(&mut self) -> Option<u8> {
        if self.0 == 0 {
            return None;
        }
        let c = self.0.trailing_zeros() as u8;
        self.0 &= self.0 - 1;
        Some(c)
    }
}

pub fn to_cardset(bits: u64) -> CardSet {
    CardSet::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{PassDirection, Rng64, Rules};

    fn random_round(seed: u64, rules: Rules) -> Round {
        let mut rng = Rng64::new(seed);
        Round::deal(rules, PassDirection::Hold, &mut rng)
    }

    /// The simulator agrees with the core engine on legal moves, winners and scores.
    #[test]
    fn matches_core_engine() {
        let variants = [
            Rules::default(),
            Rules {
                queen_breaks_hearts: true,
                jack_of_diamonds: true,
                ..Rules::default()
            },
            Rules {
                points_on_first_trick: true,
                moon: MoonScoring::SubtractFromShooter,
                ..Rules::default()
            },
        ];
        for (vi, rules) in variants.into_iter().enumerate() {
            for seed in 0..300u64 {
                let mut round = random_round(seed * 7 + vi as u64, rules);
                let mut rng = Rng64::new(seed);
                let mut sim = Sim::from_round(&round);
                // Bias toward capturing everything sometimes so moons happen.
                let shooter = (seed % 4) as usize;
                while !round.is_complete() {
                    let seat = round.to_play().unwrap();
                    assert_eq!(sim.to_play(), seat.index());
                    let legal = round.legal_plays(seat);
                    assert_eq!(sim.legal(), legal.bits(), "seed {seed}");
                    let cards = legal.to_vec();
                    let c = if seed % 3 == 0 && seat.index() == shooter {
                        *cards.last().unwrap()
                    } else if seed % 3 == 0 {
                        cards[0]
                    } else {
                        *rng.choose(&cards).unwrap()
                    };
                    round.play(seat, c).unwrap();
                    sim.play(c.index());
                    assert_eq!(sim, Sim::from_round(&round), "seed {seed}");
                }
                assert!(sim.is_over());
                let s = round.score();
                assert_eq!(sim.awards(), s.awarded, "seed {seed}");
                assert_eq!(sim.taken_points(), s.taken);
            }
        }
    }

    #[test]
    fn bit_helpers() {
        let qs = Card::QUEEN_OF_SPADES.index();
        assert_eq!(above_in_suit(qs), KS | AS);
        assert_eq!(below_in_suit(qs).count_ones(), 10);
        assert_eq!(penalty_of(HEARTS | QS), 26);
        assert_eq!(Bits(0b1011).collect::<Vec<_>>(), vec![0, 1, 3]);
        assert_eq!(high(SPADES), Card::from_index(38).index());
        assert_eq!(low(HEARTS), 39);
    }
}
