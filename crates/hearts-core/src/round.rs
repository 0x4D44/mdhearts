//! One round (hand) of Hearts: passing, then thirteen tricks.
//!
//! [`Round`] is the full-information state. Players and AIs must only ever be given a
//! [`crate::PlayerView`], which hides the other hands. Every mutating method validates
//! completely before changing anything, so a rejected action leaves the round untouched.

use crate::card::{Card, Suit};
use crate::cardset::CardSet;
use crate::rng::Rng64;
use crate::rules::{MoonScoring, Rules};
use crate::seat::{PassDirection, Seat};
use crate::trick::Trick;
use serde::{Deserialize, Serialize};

/// Where a round is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Phase {
    /// Players are choosing cards to pass.
    Passing,
    /// Tricks are being played.
    Playing,
    /// All thirteen tricks have been played.
    Complete,
}

/// Why an action was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    #[error("it is not the passing phase")]
    NotPassing,
    #[error("there is no passing this round")]
    HoldRound,
    #[error("{0} has already passed")]
    AlreadyPassed(Seat),
    #[error("passed cards must be three different cards")]
    DuplicatePassCard,
    #[error("{seat} does not hold {card}")]
    CardNotInHand { seat: Seat, card: Card },
    #[error("tricks are not being played")]
    NotPlaying,
    #[error("it is {expected}'s turn, not {actual}'s")]
    NotYourTurn { expected: Seat, actual: Seat },
    #[error("{card} is not a legal play: {reason}")]
    IllegalPlay { card: Card, reason: &'static str },
    #[error("invalid deal: {0}")]
    InvalidDeal(&'static str),
}

/// What happened after a successful play.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayOutcome {
    /// The card was added to the current trick.
    Played,
    /// The card completed a trick.
    TrickWon { winner: Seat, points: u8 },
    /// The card completed the final trick of the round.
    RoundComplete { winner: Seat, points: u8 },
}

/// The scoring result of a completed round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundScore {
    /// Penalty points actually taken in tricks (hearts and queen; jack of diamonds if enabled).
    pub taken: [i32; 4],
    /// Points added to each player's game score after applying moon rules.
    pub awarded: [i32; 4],
    /// The player who shot the moon, if anyone did.
    pub moon: Option<Seat>,
}

/// Full state of one round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    rules: Rules,
    direction: PassDirection,
    phase: Phase,
    hands: [CardSet; 4],
    /// Cards each seat chose to pass (kept after resolution for the record).
    passes: [Option<[Card; 3]>; 4],
    trick: Trick,
    tricks: Vec<Trick>,
    taken: [CardSet; 4],
    played: CardSet,
    hearts_broken: bool,
}

impl Round {
    /// Deals a fresh round from `rng`.
    pub fn deal(rules: Rules, direction: PassDirection, rng: &mut Rng64) -> Round {
        let mut deck: Vec<Card> = Card::all().collect();
        rng.shuffle(&mut deck);
        let mut hands = [CardSet::EMPTY; 4];
        for (i, card) in deck.into_iter().enumerate() {
            hands[i % 4].insert(card);
        }
        Round::from_hands(rules, direction, hands).expect("a shuffled deck is always a valid deal")
    }

    /// Starts a round from explicit hands (13 distinct cards each, covering the deck).
    pub fn from_hands(
        rules: Rules,
        direction: PassDirection,
        hands: [CardSet; 4],
    ) -> Result<Round, RuleError> {
        let mut all = CardSet::EMPTY;
        for h in hands {
            if h.len() != 13 {
                return Err(RuleError::InvalidDeal("each hand must have 13 cards"));
            }
            if !all.intersection(h).is_empty() {
                return Err(RuleError::InvalidDeal("a card appears in two hands"));
            }
            all |= h;
        }
        let direction = if rules.passing {
            direction
        } else {
            PassDirection::Hold
        };
        let mut round = Round {
            rules,
            direction,
            phase: Phase::Passing,
            hands,
            passes: [None; 4],
            trick: Trick::new(Seat::North),
            tricks: Vec::new(),
            taken: [CardSet::EMPTY; 4],
            played: CardSet::EMPTY,
            hearts_broken: false,
        };
        if direction == PassDirection::Hold {
            round.start_play();
        }
        Ok(round)
    }

    /// Builds a mid-round position. Used to construct determinized worlds for search
    /// (see [`crate::PlayerView::world_with_hands`]) and for tests.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_parts(
        rules: Rules,
        direction: PassDirection,
        phase: Phase,
        hands: [CardSet; 4],
        passes: [Option<[Card; 3]>; 4],
        trick: Trick,
        tricks: Vec<Trick>,
        taken: [CardSet; 4],
        played: CardSet,
        hearts_broken: bool,
    ) -> Round {
        Round {
            rules,
            direction,
            phase,
            hands,
            passes,
            trick,
            tricks,
            taken,
            played,
            hearts_broken,
        }
    }

    fn start_play(&mut self) {
        self.phase = Phase::Playing;
        let leader = Seat::ALL
            .into_iter()
            .find(|s| self.hands[s.index()].contains(Card::TWO_OF_CLUBS))
            .unwrap_or(Seat::North);
        self.trick = Trick::new(leader);
    }

    pub fn rules(&self) -> &Rules {
        &self.rules
    }

    pub fn direction(&self) -> PassDirection {
        self.direction
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn is_complete(&self) -> bool {
        self.phase == Phase::Complete
    }

    /// A seat's current hand. Full information: never hand this to a player or AI
    /// for any seat but their own.
    pub fn hand(&self, seat: Seat) -> CardSet {
        self.hands[seat.index()]
    }

    pub fn hand_sizes(&self) -> [usize; 4] {
        self.hands.map(|h| h.len())
    }

    /// The three cards `seat` chose to pass, once submitted.
    pub fn pass_of(&self, seat: Seat) -> Option<[Card; 3]> {
        self.passes[seat.index()]
    }

    /// Seats that still need to choose cards to pass.
    pub fn awaiting_pass(&self) -> Vec<Seat> {
        if self.phase != Phase::Passing {
            return Vec::new();
        }
        Seat::ALL
            .into_iter()
            .filter(|s| self.passes[s.index()].is_none())
            .collect()
    }

    pub fn current_trick(&self) -> &Trick {
        &self.trick
    }

    /// Completed tricks in order.
    pub fn completed_tricks(&self) -> &[Trick] {
        &self.tricks
    }

    pub fn is_first_trick(&self) -> bool {
        self.tricks.is_empty()
    }

    /// All cards played so far this round (including the current trick).
    pub fn played(&self) -> CardSet {
        self.played
    }

    /// Cards won in tricks by `seat`.
    pub fn taken(&self, seat: Seat) -> CardSet {
        self.taken[seat.index()]
    }

    pub fn hearts_broken(&self) -> bool {
        self.hearts_broken
    }

    /// The seat due to play, during the playing phase.
    pub fn to_play(&self) -> Option<Seat> {
        if self.phase == Phase::Playing {
            self.trick.next_seat()
        } else {
            None
        }
    }

    /// Penalty points taken so far by each seat (respecting the jack-of-diamonds option).
    pub fn points_taken(&self) -> [i32; 4] {
        Seat::ALL.map(|s| self.points_in(self.taken[s.index()]))
    }

    fn points_in(&self, cards: CardSet) -> i32 {
        let mut p = cards.penalty() as i32;
        if self.rules.jack_of_diamonds && cards.contains(Card::JACK_OF_DIAMONDS) {
            p -= 10;
        }
        p
    }

    /// Legal cards for `seat` to play now (empty if it is not their turn).
    pub fn legal_plays(&self, seat: Seat) -> CardSet {
        if self.to_play() != Some(seat) {
            return CardSet::EMPTY;
        }
        legal_from(
            self.hands[seat.index()],
            &self.trick,
            self.is_first_trick(),
            self.hearts_broken,
            &self.rules,
        )
    }

    /// Submits `seat`'s three cards to pass. When the fourth seat submits, the cards are
    /// exchanged and play begins. Rejected submissions change nothing.
    pub fn submit_pass(&mut self, seat: Seat, cards: [Card; 3]) -> Result<(), RuleError> {
        if self.phase != Phase::Passing {
            return Err(RuleError::NotPassing);
        }
        if self.direction == PassDirection::Hold {
            return Err(RuleError::HoldRound);
        }
        if self.passes[seat.index()].is_some() {
            return Err(RuleError::AlreadyPassed(seat));
        }
        if cards[0] == cards[1] || cards[0] == cards[2] || cards[1] == cards[2] {
            return Err(RuleError::DuplicatePassCard);
        }
        for card in cards {
            if !self.hands[seat.index()].contains(card) {
                return Err(RuleError::CardNotInHand { seat, card });
            }
        }
        self.passes[seat.index()] = Some(cards);
        if self.passes.iter().all(Option::is_some) {
            self.resolve_passes();
        }
        Ok(())
    }

    fn resolve_passes(&mut self) {
        let mut hands = self.hands;
        for from in Seat::ALL {
            let cards = self.passes[from.index()].expect("all passes submitted");
            let to = self.direction.receiver(from).expect("not a hold round");
            for c in cards {
                hands[from.index()].remove(c);
                hands[to.index()].insert(c);
            }
        }
        self.hands = hands;
        self.start_play();
    }

    /// Plays `card` for `seat`. Rejected plays change nothing.
    pub fn play(&mut self, seat: Seat, card: Card) -> Result<PlayOutcome, RuleError> {
        let Some(expected) = self.to_play() else {
            return Err(RuleError::NotPlaying);
        };
        if expected != seat {
            return Err(RuleError::NotYourTurn {
                expected,
                actual: seat,
            });
        }
        let hand = self.hands[seat.index()];
        if !hand.contains(card) {
            return Err(RuleError::CardNotInHand { seat, card });
        }
        if !self.legal_plays(seat).contains(card) {
            return Err(RuleError::IllegalPlay {
                card,
                reason: illegal_reason(
                    hand,
                    &self.trick,
                    self.is_first_trick(),
                    self.hearts_broken,
                    card,
                ),
            });
        }
        // Validation complete; apply.
        self.hands[seat.index()].remove(card);
        self.played.insert(card);
        if card.is_heart() || (self.rules.queen_breaks_hearts && card.is_queen_of_spades()) {
            self.hearts_broken = true;
        }
        self.trick.push(card);
        if !self.trick.is_complete() {
            return Ok(PlayOutcome::Played);
        }
        let winner = self.trick.winner().expect("complete trick has a winner");
        let cards = self.trick.cards();
        let points = cards.penalty();
        self.taken[winner.index()] |= cards;
        self.tricks.push(self.trick);
        self.trick = Trick::new(winner);
        if self.tricks.len() == 13 {
            self.phase = Phase::Complete;
            Ok(PlayOutcome::RoundComplete { winner, points })
        } else {
            Ok(PlayOutcome::TrickWon { winner, points })
        }
    }

    /// Scores the round. Meaningful once complete; before that it scores the tricks so far.
    pub fn score(&self) -> RoundScore {
        let taken = self.points_taken();
        let moon = Seat::ALL
            .into_iter()
            .find(|s| self.taken[s.index()].penalty() == 26);
        let mut awarded = taken;
        if let Some(shooter) = moon {
            let jd = |s: Seat| {
                if self.rules.jack_of_diamonds
                    && self.taken[s.index()].contains(Card::JACK_OF_DIAMONDS)
                {
                    -10
                } else {
                    0
                }
            };
            for s in Seat::ALL {
                awarded[s.index()] = match self.rules.moon {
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
        RoundScore {
            taken,
            awarded,
            moon,
        }
    }
}

/// Legal plays for a hand in a given trick context.
pub(crate) fn legal_from(
    hand: CardSet,
    trick: &Trick,
    first_trick: bool,
    hearts_broken: bool,
    rules: &Rules,
) -> CardSet {
    if hand.is_empty() {
        return CardSet::EMPTY;
    }
    match trick.lead_suit() {
        None => {
            if first_trick && hand.contains(Card::TWO_OF_CLUBS) {
                return CardSet::single(Card::TWO_OF_CLUBS);
            }
            if !hearts_broken {
                let non_hearts = hand - CardSet::suit(Suit::Hearts);
                if !non_hearts.is_empty() {
                    return non_hearts;
                }
            }
            hand
        }
        Some(lead) => {
            let follow = hand.of_suit(lead);
            if !follow.is_empty() {
                return follow;
            }
            if first_trick && !rules.points_on_first_trick {
                let safe = hand - hand.penalty_cards();
                if !safe.is_empty() {
                    return safe;
                }
                // Only penalty cards left: prefer hearts over the queen (Windows rule),
                // unless the queen is all that remains.
                let hearts = hand.of_suit(Suit::Hearts);
                if !hearts.is_empty() {
                    return hearts;
                }
            }
            hand
        }
    }
}

fn illegal_reason(
    hand: CardSet,
    trick: &Trick,
    first_trick: bool,
    hearts_broken: bool,
    card: Card,
) -> &'static str {
    match trick.lead_suit() {
        None if first_trick && hand.contains(Card::TWO_OF_CLUBS) => {
            "the two of clubs must lead the first trick"
        }
        None if card.is_heart() && !hearts_broken => "hearts have not been broken",
        Some(lead) if card.suit != lead && hand.has_suit(lead) => "you must follow suit",
        Some(_) if first_trick => "penalty cards cannot be played on the first trick",
        _ => "not allowed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng64;

    fn cs(cards: &str) -> CardSet {
        cards
            .split_whitespace()
            .map(|c| c.parse::<Card>().unwrap())
            .collect()
    }

    /// Builds hands: seat N/E/S/W get the given cards, padded to 13 from the remaining deck
    /// in index order (deterministic).
    fn hands(spec: [&str; 4]) -> [CardSet; 4] {
        let mut h = spec.map(cs);
        let used = h.iter().fold(CardSet::EMPTY, |a, &b| a | b);
        let mut rest = CardSet::FULL - used;
        for hand in h.iter_mut() {
            while hand.len() < 13 {
                let c = rest.first().unwrap();
                rest.remove(c);
                hand.insert(c);
            }
        }
        h
    }

    fn playing(spec: [&str; 4]) -> Round {
        Round::from_hands(Rules::default(), PassDirection::Hold, hands(spec)).unwrap()
    }

    #[test]
    fn deal_is_valid_and_two_of_clubs_leads() {
        let mut rng = Rng64::new(9);
        let r = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
        assert_eq!(r.phase(), Phase::Playing);
        let leader = r.to_play().unwrap();
        assert!(r.hand(leader).contains(Card::TWO_OF_CLUBS));
        assert_eq!(r.legal_plays(leader), CardSet::single(Card::TWO_OF_CLUBS));
    }

    #[test]
    fn rejected_pass_changes_nothing() {
        let mut rng = Rng64::new(3);
        let mut r = Round::deal(Rules::default(), PassDirection::Left, &mut rng);
        let before = r.clone();
        let c = r.hand(Seat::North).first().unwrap();
        assert_eq!(
            r.submit_pass(Seat::North, [c, c, c]),
            Err(RuleError::DuplicatePassCard)
        );
        let foreign = r.hand(Seat::East).first().unwrap();
        let mine = r.hand(Seat::North).to_vec();
        assert!(matches!(
            r.submit_pass(Seat::North, [mine[0], mine[1], foreign]),
            Err(RuleError::CardNotInHand { .. })
        ));
        assert_eq!(r, before);
    }

    #[test]
    fn passes_resolve_in_each_direction() {
        for dir in [
            PassDirection::Left,
            PassDirection::Right,
            PassDirection::Across,
        ] {
            let mut rng = Rng64::new(11);
            let mut r = Round::deal(Rules::default(), dir, &mut rng);
            let picks: Vec<[Card; 3]> = Seat::ALL
                .iter()
                .map(|&s| {
                    let v = r.hand(s).to_vec();
                    [v[0], v[5], v[12]]
                })
                .collect();
            for s in Seat::ALL {
                r.submit_pass(s, picks[s.index()]).unwrap();
                if s != Seat::West {
                    assert_eq!(r.phase(), Phase::Passing);
                }
            }
            assert_eq!(r.phase(), Phase::Playing);
            for s in Seat::ALL {
                let to = dir.receiver(s).unwrap();
                for c in picks[s.index()] {
                    assert!(r.hand(to).contains(c));
                    assert!(!r.hand(s).contains(c));
                }
                assert_eq!(r.hand(s).len(), 13);
            }
        }
    }

    #[test]
    fn hold_round_skips_passing() {
        let r = playing(["", "", "", ""]);
        assert_eq!(r.phase(), Phase::Playing);
        let mut r2 = r.clone();
        assert_eq!(
            r2.submit_pass(Seat::North, [Card::TWO_OF_CLUBS; 3]),
            Err(RuleError::NotPassing)
        );
    }

    #[test]
    fn must_follow_suit_and_rejected_play_is_atomic() {
        // North holds 2C; East has clubs.
        let mut r = playing(["2C", "3C AH", "", ""]);
        r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
        let before = r.clone();
        let err = r.play(Seat::East, "AH".parse().unwrap()).unwrap_err();
        assert!(matches!(err, RuleError::IllegalPlay { .. }));
        assert_eq!(r, before);
        assert!(matches!(
            r.play(Seat::South, "3C".parse().unwrap()),
            Err(RuleError::NotYourTurn { .. })
        ));
    }

    #[test]
    fn no_points_on_first_trick_unless_forced() {
        // East has no clubs but holds a safe diamond: hearts and queen are illegal.
        let east = "2D 3D AH KH QH JH TH 9H 8H 7H 6H 5H QS";
        let r0 = playing(["2C", east, "", ""]);
        let mut r = r0.clone();
        r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
        assert_eq!(r.legal_plays(Seat::East), cs("2D 3D"));

        // East holds only hearts and the queen: hearts are allowed, the queen is not.
        let east = "AH KH QH JH TH 9H 8H 7H 6H 5H 4H 3H QS";
        let mut r = playing(["2C", east, "", ""]);
        r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
        assert_eq!(
            r.legal_plays(Seat::East),
            r.hand(Seat::East).of_suit(Suit::Hearts)
        );

        // With the rule relaxed, anything goes.
        let rules = Rules {
            points_on_first_trick: true,
            ..Rules::default()
        };
        let east = "2D 3D AH KH QH JH TH 9H 8H 7H 6H 5H QS";
        let mut r =
            Round::from_hands(rules, PassDirection::Hold, hands(["2C", east, "", ""])).unwrap();
        r.play(Seat::North, Card::TWO_OF_CLUBS).unwrap();
        assert_eq!(r.legal_plays(Seat::East).len(), 13);
    }

    #[test]
    fn hearts_cannot_lead_until_broken_unless_only_hearts() {
        let mut rng = Rng64::new(21);
        let mut r = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
        // Play the first trick by lowest legal cards (a dealt hand never has to break hearts
        // on the first trick unless it holds only penalty cards).
        for _ in 0..4 {
            let s = r.to_play().unwrap();
            let c = r.legal_plays(s).first().unwrap();
            r.play(s, c).unwrap();
        }
        let leader = r.to_play().unwrap();
        let legal = r.legal_plays(leader);
        if !r.hearts_broken() && r.hand(leader).iter().any(|c| !c.is_heart()) {
            assert!(legal.of_suit(Suit::Hearts).is_empty());
        }

        // A hand of only hearts may lead hearts before they are broken.
        let only_hearts = Round::from_parts(
            Rules::default(),
            PassDirection::Hold,
            Phase::Playing,
            [cs("AH KH"), cs("2C 3C"), cs("2D 3D"), cs("2S 3S")],
            [None; 4],
            Trick::new(Seat::North),
            vec![Trick::new(Seat::North); 11],
            [CardSet::EMPTY; 4],
            CardSet::EMPTY,
            false,
        );
        assert_eq!(only_hearts.legal_plays(Seat::North), cs("AH KH"));
    }

    #[test]
    fn queen_breaks_hearts_only_when_enabled() {
        let make = |qbh: bool| {
            let rules = Rules {
                queen_breaks_hearts: qbh,
                ..Rules::default()
            };
            let mut r = Round::from_parts(
                rules,
                PassDirection::Hold,
                Phase::Playing,
                [cs("2D"), cs("QS"), cs("3D"), cs("4D")],
                [None; 4],
                Trick::new(Seat::North),
                vec![Trick::new(Seat::North); 12],
                [CardSet::EMPTY; 4],
                CardSet::EMPTY,
                false,
            );
            r.play(Seat::North, "2D".parse().unwrap()).unwrap();
            r.play(Seat::East, Card::QUEEN_OF_SPADES).unwrap();
            r.hearts_broken()
        };
        assert!(!make(false));
        assert!(make(true));
    }

    fn play_out(r: &mut Round) {
        while let Some(s) = r.to_play() {
            let c = r.legal_plays(s).first().unwrap();
            r.play(s, c).unwrap();
        }
    }

    #[test]
    fn full_round_scores_26() {
        let mut rng = Rng64::new(5);
        let mut r = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
        play_out(&mut r);
        assert!(r.is_complete());
        let s = r.score();
        let total: i32 = s.taken.iter().sum();
        assert_eq!(total, 26);
        if s.moon.is_none() {
            assert_eq!(s.awarded, s.taken);
        }
        assert_eq!(r.completed_tricks().len(), 13);
    }

    fn moon_round(rules: Rules) -> Round {
        let mut taken = [CardSet::EMPTY; 4];
        taken[1] = CardSet::suit(Suit::Hearts) | CardSet::single(Card::QUEEN_OF_SPADES);
        taken[2] = CardSet::single(Card::JACK_OF_DIAMONDS);
        Round::from_parts(
            rules,
            PassDirection::Hold,
            Phase::Complete,
            [CardSet::EMPTY; 4],
            [None; 4],
            Trick::new(Seat::North),
            vec![],
            taken,
            CardSet::FULL,
            true,
        )
    }

    #[test]
    fn moon_scoring_variants() {
        let s = moon_round(Rules::default()).score();
        assert_eq!(s.moon, Some(Seat::East));
        assert_eq!(s.awarded, [26, 0, 26, 26]);
        let s = moon_round(Rules {
            moon: MoonScoring::SubtractFromShooter,
            ..Rules::default()
        })
        .score();
        assert_eq!(s.awarded, [0, -26, 0, 0]);
        let s = moon_round(Rules {
            jack_of_diamonds: true,
            ..Rules::default()
        })
        .score();
        assert_eq!(s.awarded, [26, 0, 16, 26]);
        assert_eq!(s.taken, [0, 26, -10, 0]);
    }
}
