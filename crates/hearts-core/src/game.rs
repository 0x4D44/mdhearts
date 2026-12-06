//! A whole game: rounds until someone reaches the target score.
//!
//! Games are event-sourced: a [`GameRecord`] (rules + seed + action list) replays to the
//! exact same [`Game`]. That gives save/restore, undo (replay a prefix) and replays for
//! free, with deals derived from `(seed, round index)` so they never depend on play.

use crate::card::Card;
use crate::rng::{Rng64, mix_seed};
use crate::round::{PlayOutcome, Round, RoundScore, RuleError};
use crate::rules::Rules;
use crate::seat::{PassDirection, Seat};
use crate::trick::Trick;
use crate::view::PlayerView;
use serde::{Deserialize, Serialize};

/// A player action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Pass { seat: Seat, cards: [Card; 3] },
    Play { seat: Seat, card: Card },
}

impl Action {
    pub fn seat(&self) -> Seat {
        match *self {
            Action::Pass { seat, .. } | Action::Play { seat, .. } => seat,
        }
    }
}

/// What applying an action did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A pass was recorded; `exchanged` is true when it was the last one and cards moved.
    Passed { seat: Seat, exchanged: bool },
    Played {
        seat: Seat,
        card: Card,
        outcome: PlayOutcome,
    },
    /// The round finished and was scored; a new round has been dealt unless the game ended.
    RoundScored(Box<RoundResult>),
}

/// Why an action could not be applied to a game.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GameError {
    #[error(transparent)]
    Rule(#[from] RuleError),
    #[error("the game is over")]
    GameOver,
    #[error("unsupported record format {0}")]
    UnsupportedFormat(u32),
    #[error("record action {index} is invalid: {source}")]
    BadRecord {
        index: usize,
        source: Box<GameError>,
    },
    #[error("could not parse record: {0}")]
    Parse(String),
}

/// The summary of a finished round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundResult {
    pub round_index: u32,
    pub direction: PassDirection,
    pub score: RoundScore,
    /// Game totals after this round.
    pub totals: [i32; 4],
    /// The thirteen tricks, for history views.
    pub tricks: Vec<Trick>,
}

/// The end of a game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameOutcome {
    pub scores: [i32; 4],
    /// Everyone tied on the lowest score (usually one player).
    pub winners: Vec<Seat>,
}

/// A replayable game record: the save-file format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameRecord {
    pub format: u32,
    pub rules: Rules,
    pub seed: u64,
    pub actions: Vec<Action>,
}

impl GameRecord {
    pub const FORMAT: u32 = 1;

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("records always serialize")
    }

    pub fn from_json(s: &str) -> Result<GameRecord, GameError> {
        serde_json::from_str(s).map_err(|e| GameError::Parse(e.to_string()))
    }
}

/// A full game of Hearts.
#[derive(Debug, Clone)]
pub struct Game {
    rules: Rules,
    seed: u64,
    round_index: u32,
    scores: [i32; 4],
    round: Round,
    results: Vec<RoundResult>,
    outcome: Option<GameOutcome>,
    actions: Vec<Action>,
}

impl Game {
    pub fn new(rules: Rules, seed: u64) -> Game {
        Game {
            rules,
            seed,
            round_index: 0,
            scores: [0; 4],
            round: deal_round(&rules, seed, 0),
            results: Vec::new(),
            outcome: None,
            actions: Vec::new(),
        }
    }

    /// Replays a record, validating every action.
    pub fn from_record(record: &GameRecord) -> Result<Game, GameError> {
        if record.format != GameRecord::FORMAT {
            return Err(GameError::UnsupportedFormat(record.format));
        }
        let mut g = Game::new(record.rules, record.seed);
        for (index, &a) in record.actions.iter().enumerate() {
            g.apply(a).map_err(|e| GameError::BadRecord {
                index,
                source: Box::new(e),
            })?;
        }
        Ok(g)
    }

    pub fn record(&self) -> GameRecord {
        GameRecord {
            format: GameRecord::FORMAT,
            rules: self.rules,
            seed: self.seed,
            actions: self.actions.clone(),
        }
    }

    /// The game as it was after the first `n` actions (for undo).
    pub fn replay_prefix(&self, n: usize) -> Game {
        let mut rec = self.record();
        rec.actions.truncate(n);
        Game::from_record(&rec).expect("a prefix of a valid game is valid")
    }

    pub fn rules(&self) -> &Rules {
        &self.rules
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn round_index(&self) -> u32 {
        self.round_index
    }

    /// The current round (full information: do not show other hands to players).
    pub fn round(&self) -> &Round {
        &self.round
    }

    /// Game scores (excluding the round in progress).
    pub fn scores(&self) -> [i32; 4] {
        self.scores
    }

    pub fn results(&self) -> &[RoundResult] {
        &self.results
    }

    pub fn outcome(&self) -> Option<&GameOutcome> {
        self.outcome.as_ref()
    }

    pub fn is_over(&self) -> bool {
        self.outcome.is_some()
    }

    pub fn actions(&self) -> &[Action] {
        &self.actions
    }

    /// The information set for `seat`.
    pub fn view(&self, seat: Seat) -> PlayerView {
        PlayerView::new(seat, &self.round, self.round_index, self.scores)
    }

    /// Seats that must act now: the passers still to choose, or the single seat to play.
    pub fn awaiting(&self) -> Vec<Seat> {
        if self.is_over() {
            return Vec::new();
        }
        match self.round.to_play() {
            Some(s) => vec![s],
            None => self.round.awaiting_pass(),
        }
    }

    /// Applies an action. Invalid actions change nothing.
    pub fn apply(&mut self, action: Action) -> Result<Vec<Event>, GameError> {
        if self.is_over() {
            return Err(GameError::GameOver);
        }
        let mut events = Vec::new();
        match action {
            Action::Pass { seat, cards } => {
                self.round.submit_pass(seat, cards)?;
                events.push(Event::Passed {
                    seat,
                    exchanged: self.round.phase() != crate::round::Phase::Passing,
                });
            }
            Action::Play { seat, card } => {
                let outcome = self.round.play(seat, card)?;
                events.push(Event::Played {
                    seat,
                    card,
                    outcome,
                });
            }
        }
        self.actions.push(action);
        if self.round.is_complete() {
            events.push(Event::RoundScored(Box::new(self.finish_round())));
        }
        Ok(events)
    }

    fn finish_round(&mut self) -> RoundResult {
        let score = self.round.score();
        for s in Seat::ALL {
            self.scores[s.index()] += score.awarded[s.index()];
        }
        let result = RoundResult {
            round_index: self.round_index,
            direction: self.round.direction(),
            score,
            totals: self.scores,
            tricks: self.round.completed_tricks().to_vec(),
        };
        self.results.push(result.clone());
        if self.scores.iter().any(|&s| s >= self.rules.target_score) {
            let low = *self.scores.iter().min().expect("four scores");
            self.outcome = Some(GameOutcome {
                scores: self.scores,
                winners: Seat::ALL
                    .into_iter()
                    .filter(|s| self.scores[s.index()] == low)
                    .collect(),
            });
        } else {
            self.round_index += 1;
            self.round = deal_round(&self.rules, self.seed, self.round_index);
        }
        result
    }
}

/// Deals round `index` of a game deterministically from the game seed.
pub fn deal_round(rules: &Rules, seed: u64, index: u32) -> Round {
    let mut rng = Rng64::new(mix_seed(seed, index as u64));
    Round::deal(*rules, PassDirection::for_round(index), &mut rng)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays a whole game with a trivial policy: pass the three highest, play the lowest.
    fn autoplay(g: &mut Game, max_actions: usize) {
        for _ in 0..max_actions {
            let Some(&seat) = g.awaiting().first() else {
                return;
            };
            let action = if g.round().to_play().is_some() {
                Action::Play {
                    seat,
                    card: g.round().legal_plays(seat).first().unwrap(),
                }
            } else {
                let v = g.round().hand(seat).to_vec();
                Action::Pass {
                    seat,
                    cards: [v[12], v[11], v[10]],
                }
            };
            g.apply(action).unwrap();
        }
    }

    #[test]
    fn plays_to_completion_and_replays_identically() {
        let mut g = Game::new(Rules::default(), 2024);
        autoplay(&mut g, 100_000);
        let out = g.outcome().expect("game finishes").clone();
        assert!(out.scores.iter().any(|&s| s >= 100));
        assert!(!out.winners.is_empty());
        let json = g.record().to_json();
        let back = Game::from_record(&GameRecord::from_json(&json).unwrap()).unwrap();
        assert_eq!(back.scores(), g.scores());
        assert_eq!(back.results(), g.results());
        assert_eq!(back.outcome(), g.outcome());
    }

    #[test]
    fn undo_by_prefix_replay() {
        let mut g = Game::new(Rules::default(), 9);
        autoplay(&mut g, 30);
        let earlier = g.replay_prefix(10);
        assert_eq!(earlier.actions().len(), 10);
        let mut again = earlier.clone();
        for &a in &g.actions()[10..] {
            again.apply(a).unwrap();
        }
        assert_eq!(again.round(), g.round());
    }

    #[test]
    fn invalid_record_is_rejected_not_panicking() {
        let mut rec = Game::new(Rules::default(), 1).record();
        rec.actions.push(Action::Play {
            seat: Seat::North,
            card: Card::QUEEN_OF_SPADES,
        });
        assert!(matches!(
            Game::from_record(&rec),
            Err(GameError::BadRecord { index: 0, .. })
        ));
        assert!(GameRecord::from_json("{not json").is_err());
        rec.format = 99;
        assert!(matches!(
            Game::from_record(&rec),
            Err(GameError::UnsupportedFormat(99))
        ));
    }

    #[test]
    fn ties_share_the_win() {
        let mut g = Game::new(
            Rules {
                target_score: 1,
                ..Rules::default()
            },
            3,
        );
        autoplay(&mut g, 100_000);
        let out = g.outcome().unwrap();
        let low = out.scores.iter().min().unwrap();
        let expected: Vec<Seat> = Seat::ALL
            .into_iter()
            .filter(|s| out.scores[s.index()] == *low)
            .collect();
        assert_eq!(out.winners, expected);
    }

    #[test]
    fn deals_depend_only_on_seed_and_round() {
        let a = deal_round(&Rules::default(), 5, 3);
        let b = deal_round(&Rules::default(), 5, 3);
        assert_eq!(a, b);
        assert_ne!(
            deal_round(&Rules::default(), 5, 4).hand(Seat::North),
            a.hand(Seat::North)
        );
        assert_eq!(a.direction(), PassDirection::Hold);
    }
}
