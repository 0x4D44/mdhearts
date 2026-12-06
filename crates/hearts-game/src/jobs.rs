//! Bot work packaged as self-contained, serializable jobs.
//!
//! A [`BotJob`] carries the game record, the seat to decide for, the difficulty and a seed.
//! [`BotJob::run`] rebuilds the seat's [`PlayerView`] and asks a fresh bot, so a job can run
//! anywhere: inline, on a native thread, or in a web worker (as JSON). Each job carries a
//! [`Ticket`] so the session can reject replies that arrive after an undo or a new game.

use crate::explain::{explain_pass, explain_play};
use hearts_ai::{Difficulty, make_bot};
use hearts_core::{Action, Card, CardSet, Game, GameRecord, Phase, PlayerView, Seat, Suit};
use serde::{Deserialize, Serialize};

/// Identifies the game state a job was created for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Ticket {
    /// Bumped by undo, restart and new game.
    pub generation: u64,
    /// Number of actions applied when the job was created.
    pub action_count: usize,
}

/// What a job is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Purpose {
    /// A computer player's move, to be applied to the game.
    Move,
    /// Advice for the human; never applied automatically.
    Hint,
}

/// One bot decision to compute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotJob {
    pub ticket: Ticket,
    pub purpose: Purpose,
    pub seat: Seat,
    pub difficulty: Difficulty,
    pub seed: u64,
    pub record: GameRecord,
}

/// The result of a [`BotJob`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotReply {
    pub ticket: Ticket,
    pub purpose: Purpose,
    pub seat: Seat,
    pub action: Action,
    /// A human-readable explanation (always present for hints).
    pub reason: Option<String>,
    /// True when the bot misbehaved and a safe fallback move was substituted.
    pub fallback: bool,
}

/// Why a job could not run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JobError {
    #[error("invalid game record: {0}")]
    Record(String),
    #[error("{0} has nothing to decide")]
    NothingToDecide(Seat),
}

impl BotJob {
    /// Computes the decision. Deterministic for a given job.
    pub fn run(&self) -> Result<BotReply, JobError> {
        let game = Game::from_record(&self.record).map_err(|e| JobError::Record(e.to_string()))?;
        if !game.awaiting().contains(&self.seat) {
            return Err(JobError::NothingToDecide(self.seat));
        }
        let view = game.view(self.seat);
        let mut bot = make_bot(self.difficulty, self.seed);
        let explain = self.purpose == Purpose::Hint;
        let (action, reason, fallback) = match view.phase() {
            Phase::Passing => {
                let chosen = bot.choose_pass(&view);
                let valid = is_valid_pass(&view, chosen);
                let cards = if valid { chosen } else { safe_pass(&view) };
                let mut sorted = cards;
                sorted.sort();
                let reason = explain.then(|| explain_pass(&view, &sorted));
                (
                    Action::Pass {
                        seat: self.seat,
                        cards,
                    },
                    reason,
                    !valid,
                )
            }
            _ => {
                let decision = bot.decide_play(&view);
                let valid = view.legal_plays().contains(decision.card);
                let card = if valid {
                    decision.card
                } else {
                    safe_play(&view)
                };
                let reason = if !explain {
                    decision.reason
                } else if valid {
                    decision.reason.or_else(|| Some(explain_play(&view, card)))
                } else {
                    Some(explain_play(&view, card))
                };
                (
                    Action::Play {
                        seat: self.seat,
                        card,
                    },
                    reason,
                    !valid,
                )
            }
        };
        Ok(BotReply {
            ticket: self.ticket,
            purpose: self.purpose,
            seat: self.seat,
            action,
            reason,
            fallback,
        })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("jobs always serialize")
    }

    pub fn from_json(s: &str) -> Result<BotJob, String> {
        serde_json::from_str(s).map_err(|e| e.to_string())
    }
}

impl BotReply {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("replies always serialize")
    }

    pub fn from_json(s: &str) -> Result<BotReply, String> {
        serde_json::from_str(s).map_err(|e| e.to_string())
    }
}

fn is_valid_pass(view: &PlayerView, cards: [Card; 3]) -> bool {
    let set: CardSet = cards.iter().collect();
    set.len() == 3 && set.is_subset(view.hand())
}

/// A sensible deterministic pass: the three most dangerous cards.
pub fn safe_pass(view: &PlayerView) -> [Card; 3] {
    let mut cards = view.hand().to_vec();
    cards.sort_by_key(|c| std::cmp::Reverse(danger(*c)));
    [cards[0], cards[1], cards[2]]
}

/// A sensible deterministic play: duck if possible, otherwise shed the highest card.
pub fn safe_play(view: &PlayerView) -> Card {
    let legal = view.legal_plays();
    let trick = view.current_trick();
    if let (Some(lead), Some((_, winning))) = (trick.lead_suit(), trick.current_winner()) {
        let follow = legal.of_suit(lead);
        if !follow.is_empty() {
            return follow
                .iter()
                .filter(|c| c.rank < winning.rank)
                .max()
                .unwrap_or_else(|| follow.first().expect("non-empty"));
        }
        return legal
            .iter()
            .max_by_key(|c| danger(*c))
            .expect("a legal card exists");
    }
    legal
        .iter()
        .min_by_key(|c| (c.rank, c.suit == Suit::Hearts))
        .expect("a legal card exists")
}

fn danger(card: Card) -> u32 {
    let base = card.rank as u32;
    if card.is_queen_of_spades() {
        100
    } else if card.suit == Suit::Spades && base > 12 {
        50 + base
    } else if card.is_heart() {
        base + 5
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::Rules;

    fn job_for(game: &Game, purpose: Purpose) -> BotJob {
        BotJob {
            ticket: Ticket {
                generation: 0,
                action_count: game.actions().len(),
            },
            purpose,
            seat: game.awaiting()[0],
            difficulty: Difficulty::Normal,
            seed: 5,
            record: game.record(),
        }
    }

    #[test]
    fn jobs_are_deterministic_and_legal() {
        let mut game = Game::new(Rules::default(), 12);
        for _ in 0..60 {
            let job = job_for(&game, Purpose::Move);
            let a = job.run().unwrap();
            let b = job.run().unwrap();
            assert_eq!(a, b);
            assert!(!a.fallback);
            game.apply(a.action).unwrap();
        }
    }

    #[test]
    fn hints_always_have_reasons_and_json_round_trips() {
        let game = Game::new(Rules::default(), 3);
        let job = job_for(&game, Purpose::Hint);
        let back = BotJob::from_json(&job.to_json()).unwrap();
        assert_eq!(back, job);
        let reply = back.run().unwrap();
        assert!(reply.reason.is_some());
        assert_eq!(BotReply::from_json(&reply.to_json()).unwrap(), reply);
    }

    #[test]
    fn rejects_seats_that_are_not_awaited() {
        let mut game = Game::new(
            Rules {
                passing: false,
                ..Rules::default()
            },
            3,
        );
        let mut job = job_for(&game, Purpose::Move);
        job.seat = job.seat.next();
        assert!(matches!(job.run(), Err(JobError::NothingToDecide(_))));
        job.record.actions.push(Action::Play {
            seat: Seat::North,
            card: Card::QUEEN_OF_SPADES,
        });
        assert!(matches!(job.run(), Err(JobError::Record(_))));
        let _ = game
            .apply(job_for(&game, Purpose::Move).run().unwrap().action)
            .unwrap();
    }

    #[test]
    fn safe_moves_are_legal() {
        let mut game = Game::new(Rules::default(), 99);
        while !game.is_over() {
            let seat = game.awaiting()[0];
            let view = game.view(seat);
            let action = if view.phase() == Phase::Passing {
                let cards = safe_pass(&view);
                assert!(is_valid_pass(&view, cards));
                Action::Pass { seat, cards }
            } else {
                let card = safe_play(&view);
                assert!(view.legal_plays().contains(card));
                Action::Play { seat, card }
            };
            game.apply(action).unwrap();
        }
    }
}
