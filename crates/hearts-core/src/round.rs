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
#[path = "round_tests.rs"]
mod tests;
