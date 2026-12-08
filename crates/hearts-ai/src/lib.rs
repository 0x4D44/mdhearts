//! # hearts-ai
//!
//! AI players for Hearts. Every bot implements [`Bot`] and receives only a
//! [`PlayerView`] — the information its seat legitimately has — so no bot can peek at
//! hidden hands. Bots are deterministic given their seed and use work budgets (not
//! wall-clock time), which keeps them reproducible and WebAssembly-friendly.
//!
//! This file defines the stable contract used by the game session, UI and tools.
//!
//! Levels (see `docs/ai.md` for the algorithms and benchmark results):
//! * **Easy** ([`EasyBot`]): a few simple rules and occasional random cards.
//! * **Medium** ([`NetworkBot`]): the shipped neural network's best move, no search.
//! * **Hard** ([`SearchBot`]): determinized Monte Carlo search over hidden hands
//!   sampled consistently with voids and passes, with policy rollouts.
//!
//! Not offered as levels, but used and benchmarked: [`HeuristicBot`] (card counting,
//! void inference, moon attempts and blocking; it is the rollout policy inside search)
//! and the larger-budget `SearchConfig::expert()`.
//!
//! Every bot is configured by a typed [`AiConfig`]; [`make_bot_with`] builds one.

pub mod arena;
pub mod config;
pub mod easy;
pub mod endgame;
pub mod evaluator;
pub mod inference;
pub mod knowledge;
pub mod moon;
pub mod net_rollout;
pub mod network;
pub mod normal;
pub mod pass;
pub mod policy;
pub mod sampler;
pub mod search;
pub mod search_pass;
pub mod sim;

pub use config::{
    AiConfig, EasyConfig, EvalConfig, HeuristicConfig, PassConfig, PolicyConfig, SearchConfig,
};
pub use easy::EasyBot;
pub use evaluator::Evaluator;
pub use network::NetworkBot;
pub use normal::HeuristicBot;
pub use search::SearchBot;

use hearts_core::{Card, PlayerView, Rng64};
use serde::{Deserialize, Serialize};

/// A Hearts-playing agent.
pub trait Bot: Send + std::fmt::Debug {
    /// Short display name, e.g. `"Medium"`.
    fn name(&self) -> &str;

    /// Chooses three cards to pass. Called only during a passing round.
    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3];

    /// Chooses a card to play. Must return a card from `view.legal_plays()`.
    fn choose_play(&mut self, view: &PlayerView) -> Card {
        self.decide_play(view).card
    }

    /// Chooses a card and explains the choice (used for hints and debugging).
    fn decide_play(&mut self, view: &PlayerView) -> Decision;
}

/// A play decision with optional per-card evaluations (higher = better for the bot).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub card: Card,
    /// Candidate cards with scores, best first. May be empty if the bot does not rank.
    pub ranked: Vec<(Card, f32)>,
    /// A short human-readable reason, if the bot can give one.
    pub reason: Option<String>,
}

impl Decision {
    pub fn simple(card: Card) -> Decision {
        Decision {
            card,
            ranked: Vec::new(),
            reason: None,
        }
    }
}

/// Player-facing difficulty levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Difficulty {
    Easy,
    /// Saved games and settings from before the three-level change used `Normal`.
    #[default]
    #[serde(alias = "Normal")]
    Medium,
    /// Saved games and settings from before the three-level change used `Expert`.
    #[serde(alias = "Expert")]
    Hard,
}

impl Difficulty {
    pub const ALL: [Difficulty; 3] = [Difficulty::Easy, Difficulty::Medium, Difficulty::Hard];

    pub fn name(self) -> &'static str {
        match self {
            Difficulty::Easy => "Easy",
            Difficulty::Medium => "Medium",
            Difficulty::Hard => "Hard",
        }
    }
}

/// Creates a bot for a difficulty level with its default configuration.
pub fn make_bot(difficulty: Difficulty, seed: u64) -> Box<dyn Bot> {
    make_bot_with(&AiConfig::for_difficulty(difficulty), seed)
}

/// Creates a bot from an explicit configuration. Bots are deterministic given the seed.
pub fn make_bot_with(config: &AiConfig, seed: u64) -> Box<dyn Bot> {
    match config {
        AiConfig::Random => Box::new(RandomBot::new(seed)),
        AiConfig::Network => Box::new(NetworkBot::shipped()),
        AiConfig::Easy(c) => Box::new(EasyBot::new(c.clone(), seed)),
        AiConfig::Heuristic(c) => Box::new(HeuristicBot::new(c.clone())),
        AiConfig::Search(c) => {
            let bot = SearchBot::new(c.clone(), seed, config.name());
            if c.prior_weight > 0.0 {
                Box::new(bot.with_evaluator(Box::new(evaluator::NnEvaluator::shipped())))
            } else {
                Box::new(bot)
            }
        }
    }
}

/// Plays uniformly random legal cards and passes three random cards. A baseline only.
#[derive(Debug, Clone)]
pub struct RandomBot {
    rng: Rng64,
}

impl RandomBot {
    pub fn new(seed: u64) -> RandomBot {
        RandomBot {
            rng: Rng64::new(seed),
        }
    }
}

impl Bot for RandomBot {
    fn name(&self) -> &str {
        "Random"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        let mut cards = view.hand().to_vec();
        self.rng.shuffle(&mut cards);
        [cards[0], cards[1], cards[2]]
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        let legal = view.legal_plays().to_vec();
        Decision::simple(
            *self
                .rng
                .choose(&legal)
                .expect("bot asked to play with no legal cards"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Game, Rules, Seat};

    #[test]
    fn random_bots_finish_a_game() {
        let mut g = Game::new(Rules::default(), 1);
        let mut bots: Vec<Box<dyn Bot>> = (0..4)
            .map(|i| make_bot_with(&AiConfig::Heuristic(Default::default()), i))
            .collect();
        while !g.is_over() {
            let seat = g.awaiting()[0];
            let v = g.view(seat);
            let bot = &mut bots[seat.index()];
            let a = if v.is_my_turn() {
                Action::Play {
                    seat,
                    card: bot.choose_play(&v),
                }
            } else {
                Action::Pass {
                    seat,
                    cards: bot.choose_pass(&v),
                }
            };
            g.apply(a).unwrap();
        }
    }

    /// v1 bug: the UI ran Normal for Easy and Hard. Every level must build its own bot.
    #[test]
    fn each_difficulty_builds_its_own_bot() {
        for d in Difficulty::ALL {
            assert_eq!(make_bot(d, 1).name(), d.name());
        }
    }

    /// Bots are deterministic given their seed and only ever choose legal cards.
    #[test]
    fn every_level_is_deterministic_and_legal() {
        let mut g = Game::new(Rules::default(), 5);
        for s in Seat::ALL {
            let cards =
                make_bot_with(&AiConfig::Heuristic(Default::default()), 0).choose_pass(&g.view(s));
            g.apply(Action::Pass { seat: s, cards }).unwrap();
        }
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        for d in Difficulty::ALL {
            let a = make_bot(d, 9).decide_play(&v).card;
            let b = make_bot(d, 9).decide_play(&v).card;
            assert_eq!(a, b, "{}", d.name());
            assert!(v.legal_plays().contains(a), "{}", d.name());
        }
    }
}
