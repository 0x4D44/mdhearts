//! Typed configuration for every bot. All structs deserialize with defaults for missing
//! fields, so a settings file only needs the knobs it changes.

use crate::Difficulty;
use serde::{Deserialize, Serialize};

/// Which bot to build and how it is tuned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AiConfig {
    /// Uniformly random legal cards (a baseline for benchmarks).
    Random,
    /// The shipped neural network, no search (the Medium level).
    Network,
    /// Simple rules (the Easy level).
    Easy(EasyConfig),
    /// One-trick heuristic with card counting ("Normal"; also the rollout policy in search).
    Heuristic(HeuristicConfig),
    /// Determinized Monte Carlo search (the Hard level; `SearchConfig::expert()` is a
    /// larger budget kept for benchmarks).
    Search(SearchConfig),
}

impl Default for AiConfig {
    fn default() -> Self {
        AiConfig::for_difficulty(Difficulty::Medium)
    }
}

impl AiConfig {
    /// The configuration used for a difficulty level.
    pub fn for_difficulty(d: Difficulty) -> AiConfig {
        match d {
            Difficulty::Easy => AiConfig::Easy(EasyConfig::default()),
            Difficulty::Medium => AiConfig::Network,
            Difficulty::Hard => AiConfig::Search(SearchConfig::hard()),
        }
    }

    /// Display name of the bot this config builds.
    pub fn name(&self) -> &'static str {
        match self {
            AiConfig::Random => "Random",
            AiConfig::Network => "Medium",
            AiConfig::Easy(_) => "Easy",
            AiConfig::Heuristic(_) => "Normal",
            AiConfig::Search(s) if *s == SearchConfig::expert() => "Expert",
            AiConfig::Search(s) if *s == SearchConfig::hard() => "Hard",
            AiConfig::Search(_) => "Search",
        }
    }
}

/// Easy: plays by a handful of simple rules with occasional mistakes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EasyConfig {
    /// Probability of playing a random legal card instead of the rule-based choice.
    pub mistake_rate: f64,
}

impl Default for EasyConfig {
    fn default() -> Self {
        EasyConfig { mistake_rate: 0.1 }
    }
}

/// Weights of the card-scoring policy, in units of expected penalty points.
///
/// The same policy drives the Normal bot and the rollouts of the search bots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicyConfig {
    /// Cost per expected penalty point taken in the current trick.
    pub point_cost: f32,
    /// Cost of winning a trick at all (taking the lead).
    pub win_cost: f32,
    /// Chance that a later player holding a higher card of the led suit overtakes.
    pub overtake: f32,
    /// Danger of keeping the queen of spades with few spades to guard it.
    pub queen_danger: f32,
    /// Danger of keeping the ace or king of spades while the queen is out.
    pub high_spade_danger: f32,
    /// Danger of keeping the highest heart (scaled by rank).
    pub heart_danger: f32,
    /// Danger of keeping the highest card of another suit (scaled by rank).
    pub high_card_danger: f32,
    /// Bonus for playing the last card of a non-heart suit (scaled by tricks left).
    pub void_bonus: f32,
    /// Bonus for leading a low spade to flush out the queen.
    pub flush_queen_bonus: f32,
    /// Extra cost per rank step when leading (prefers low leads).
    pub lead_rank_cost: f32,
    /// A seat holding every point so far with at least this many is a moon threat.
    pub moon_alarm_points: u8,
    /// Cost per point fed to a moon threat.
    pub moon_feed_cost: f32,
    /// Value of taking a point (or giving one to a third player) to stop a moon.
    pub moon_block_value: f32,
    /// Penalty for giving up the highest heart while a moon threat exists.
    pub moon_keep_heart: f32,
    /// Penalty for throwing away the highest heart (while lower hearts are out) on a
    /// trick the moon threat is winning: that heart is the stopper that can block later.
    pub moon_keep_stopper: f32,
    /// Hand-strength threshold (see `policy::moon_strength`) for attempting a moon.
    pub moon_attempt_strength: f32,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        PolicyConfig {
            // Tuned by coordinate search in self-play (2000 duplicate deals per step).
            point_cost: 1.25,
            win_cost: 0.18,
            overtake: 0.45,
            queen_danger: 5.0,
            high_spade_danger: 3.0,
            heart_danger: 1.05,
            high_card_danger: 1.04,
            void_bonus: 1.0,
            flush_queen_bonus: 2.5,
            lead_rank_cost: 0.05,
            moon_alarm_points: 8,
            moon_feed_cost: 3.0,
            moon_block_value: 4.0,
            moon_keep_heart: 0.0,
            moon_keep_stopper: 0.0,
            moon_attempt_strength: 10.7,
        }
    }
}

/// Card-passing heuristic weights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PassConfig {
    /// Value of passing the queen of spades (when not well guarded).
    pub queen: f32,
    /// Value of passing the ace/king of spades (when the queen is not held).
    pub high_spade: f32,
    /// Value per rank step of passing a heart.
    pub heart_rank: f32,
    /// Value per rank step of passing a high club or diamond.
    pub rank: f32,
    /// Bonus for emptying a suit (clubs or diamonds).
    pub void_bonus: f32,
    /// Spades (besides the queen) needed to keep the queen guarded.
    pub queen_guard: usize,
}

impl Default for PassConfig {
    fn default() -> Self {
        PassConfig {
            // Tuned by coordinate search in self-play (2000 duplicate deals per step).
            queen: 12.0,
            high_spade: 12.0,
            heart_rank: 0.36,
            rank: 0.3,
            void_bonus: 6.4,
            queen_guard: 3,
        }
    }
}

/// Normal: the scoring policy plus passing and game-score adjustments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HeuristicConfig {
    pub policy: PolicyConfig,
    pub pass: PassConfig,
    /// Extra weight on points taken once this seat is within 15 of the target.
    pub near_target_caution: f32,
    /// Allow deliberate moon attempts.
    pub attempt_moons: bool,
}

impl Default for HeuristicConfig {
    fn default() -> Self {
        HeuristicConfig {
            policy: PolicyConfig::default(),
            pass: PassConfig::default(),
            near_target_caution: 0.5,
            attempt_moons: true,
        }
    }
}

/// How finished rollouts are scored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EvalConfig {
    /// Weight of own points relative to the field average (1 = pure relative score).
    pub relative_weight: f32,
    /// Value (in points) of winning the game when the round ends it.
    pub game_win_value: f32,
}

impl Default for EvalConfig {
    fn default() -> Self {
        EvalConfig {
            relative_weight: 1.0,
            game_win_value: 20.0,
        }
    }
}

/// Determinized Monte Carlo search (PIMC).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// Sampled worlds per decision (the work budget).
    pub worlds: u32,
    /// Rollouts per candidate move per world.
    pub rollouts_per_world: u32,
    /// Solve exactly once the seat to move holds at most this many cards (0 = never).
    pub endgame_cards: u8,
    /// Node limit for one exact solve (falls back to a rollout beyond it).
    pub endgame_node_limit: u32,
    /// Also evaluate a moon-shooting plan for this seat when the hand looks strong.
    pub consider_moon: bool,
    /// Hand-strength threshold for considering the moon plan (lower = more often).
    pub moon_consider_strength: f32,
    /// Probability that a rollout player picks a random legal card.
    pub rollout_noise: f64,
    /// Softmax temperature (in points) of the opponent model used to weight sampled
    /// worlds by how well they explain the opponents' plays (0 = uniform weights).
    pub inference_temperature: f32,
    /// Uniform probability mixed into the opponent model so no world is ruled out.
    pub inference_floor: f32,
    /// Sampled deals for scoring candidate passes (0 = heuristic passing only).
    pub pass_worlds: u32,
    /// Candidate passes (best by heuristic) scored by simulation.
    pub pass_candidates: u32,
    /// Weight of a learned policy prior (see `Evaluator`) added to the search scores.
    /// Ignored when no evaluator is attached.
    pub prior_weight: f32,
    /// In rollouts (and inference), a seat holding every point so far, with at least
    /// this many, is assumed to be shooting (0 = only moon-strong sampled hands shoot).
    pub moon_threat_points: u8,
    /// Policy of the other seats in rollouts and in inference (`None` = `policy`), for
    /// example a more alert moon blocker than the Normal bot.
    pub opponent_policy: Option<PolicyConfig>,
    /// A moon plan must beat the best normal plan by this many points (per round) to be
    /// chosen; it offsets the optimism of rollouts and of taking the better of two plans.
    pub moon_plan_margin: f32,
    /// Rollout policy weights.
    pub policy: PolicyConfig,
    /// Passing heuristic.
    pub pass: PassConfig,
    pub eval: EvalConfig,
    /// Which policy plays the rollouts (heuristic by default; see `net_rollout`).
    pub rollout: crate::net_rollout::RolloutConfig,
}

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig::hard()
    }
}

impl SearchConfig {
    /// The Hard preset (about 50 ms per decision natively; see `docs/ai.md`). The
    /// shipped network plays out half the sampled worlds and the heuristic the other
    /// half, a mixed opponent model that holds up against both kinds of player.
    pub fn hard() -> SearchConfig {
        SearchConfig {
            worlds: 60,
            rollouts_per_world: 1,
            // The exact solver measured worse than policy rollouts against this field
            // (it assumes perfect opponents), so it is off by default.
            endgame_cards: 0,
            endgame_node_limit: 20_000,
            consider_moon: true,
            moon_consider_strength: 3.0,
            rollout_noise: 0.0,
            inference_temperature: 1.0,
            inference_floor: 0.1,
            pass_worlds: 100,
            pass_candidates: 20,
            prior_weight: 0.0,
            moon_threat_points: 0,
            opponent_policy: None,
            moon_plan_margin: 0.0,
            // Keep the top heart back against a moon threat (docs/ai.md, "Moon-play experiments").
            policy: PolicyConfig {
                moon_keep_stopper: 3.0,
                ..PolicyConfig::default()
            },
            pass: PassConfig::default(),
            eval: EvalConfig::default(),
            rollout: crate::net_rollout::RolloutConfig {
                policy: crate::net_rollout::RolloutPolicy::Network,
                net_share: 0.5,
                ..Default::default()
            },
        }
    }

    /// The Expert preset: a larger budget than Hard.
    pub fn expert() -> SearchConfig {
        SearchConfig {
            worlds: 120,
            pass_worlds: 300,
            pass_candidates: 24,
            ..SearchConfig::hard()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configs_round_trip_and_default_missing_fields() {
        for d in Difficulty::ALL {
            let c = AiConfig::for_difficulty(d);
            let json = serde_json::to_string(&c).unwrap();
            let back: AiConfig = serde_json::from_str(&json).unwrap();
            assert_eq!(back, c);
            assert_eq!(c.name(), d.name());
        }
        let c: AiConfig = serde_json::from_str(r#"{"kind":"search","worlds":7}"#).unwrap();
        let AiConfig::Search(s) = c else { panic!() };
        assert_eq!(s.worlds, 7);
        assert_eq!(s.policy, SearchConfig::hard().policy);
    }
}
