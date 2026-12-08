//! A [`Bot`] driven by a `hearts-nn` model, plus the bot-spec parser used by the CLI.

use crate::arena::Factory;
use crate::heuristic::{FirstLegalBot, HeuristicBot};
use crate::pimc::PimcBot;
use crate::valuebot::ValueBot;
use hearts_ai::{Bot, Decision, Difficulty, Evaluator, RandomBot, SearchBot, SearchConfig};
use hearts_core::{Card, PlayerView, Rng64};
use hearts_nn::{Model, argmax_card, top3};
use std::sync::Arc;

/// How the network's policy is turned into a move.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Always the most probable card.
    Greedy,
    /// Sample from the policy with this temperature (for self-play exploration).
    Sample(f32),
}

/// Plays with the policy head and passes with the pass head.
#[derive(Debug, Clone)]
pub struct NnBot {
    model: Arc<Model>,
    mode: Mode,
    rng: Rng64,
}

impl NnBot {
    pub fn new(model: Arc<Model>, mode: Mode, seed: u64) -> NnBot {
        NnBot {
            model,
            mode,
            rng: Rng64::new(seed),
        }
    }
}

/// Samples a card index from `probs ^ (1 / temp)` restricted to `mask`.
pub fn sample_card(probs: &[f32; 52], mask: u64, temp: f32, rng: &mut Rng64) -> Card {
    let w: Vec<(usize, f64)> = (0..52)
        .filter(|i| mask >> i & 1 == 1)
        .map(|i| (i, (probs[i].max(1e-12) as f64).powf(1.0 / temp as f64)))
        .collect();
    let total: f64 = w.iter().map(|x| x.1).sum();
    let mut u = rng.unit_f64() * total;
    for &(i, p) in &w {
        if u < p {
            return Card::from_index(i as u8);
        }
        u -= p;
    }
    Card::from_index(w.last().expect("non-empty mask").0 as u8)
}

impl Bot for NnBot {
    fn name(&self) -> &str {
        "NN"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        top3(&self.model.pass_scores(view), view.hand().bits())
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        let p = self.model.policy(view);
        let mask = view.legal_plays().bits();
        let card = match self.mode {
            Mode::Greedy => argmax_card(&p, mask).expect("legal plays"),
            Mode::Sample(t) => sample_card(&p, mask, t, &mut self.rng),
        };
        let mut ranked: Vec<(Card, f32)> = view
            .legal_plays()
            .iter()
            .map(|c| (c, p[c.index() as usize]))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        Decision {
            card,
            ranked,
            reason: None,
        }
    }
}

/// Adapts a model to the `hearts-ai` [`Evaluator`] plug-in (policy prior and values).
#[derive(Debug, Clone)]
pub struct NnEvaluator(pub Arc<Model>);

impl Evaluator for NnEvaluator {
    fn policy(&self, view: &PlayerView) -> Option<Vec<(Card, f32)>> {
        let p = self.0.policy(view);
        Some(
            view.legal_plays()
                .iter()
                .map(|c| (c, p[c.index() as usize]))
                .collect(),
        )
    }

    fn value(&self, view: &PlayerView) -> Option<[f32; 4]> {
        Some(self.0.values(view))
    }
}

/// Loads a model file.
pub fn load_model(path: &str) -> Result<Model, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    Model::from_bytes(&bytes).map_err(|e| format!("{path}: {e}"))
}

/// Parses a bot spec into a factory.
///
/// * `random`, `first`, `heuristic`
/// * `pimc[:WORLDS]` (default 20)
/// * `nn:PATH` (greedy), `nn:PATH:TEMP` (sampling), `nn:shipped`
/// * `value:PATH[:WORLDS[:DEPTH]]` (PIMC with value-net leaves, see [`ValueBot`])
/// * `search[:WORLDS]` (the `hearts-ai` search bot, Hard settings, custom world budget)
/// * `prior:PATH:WEIGHT[:WORLDS]` (that search bot with this network as a policy prior)
/// * `ai:easy|medium|normal|hard|expert` (bots from `hearts-ai`)
/// * `netroll:WORLDS:NET_TRICKS[:opp]` (Hard with the shipped network playing the first
///   NET_TRICKS tricks of every rollout, for all seats or only the opponents)
/// * `json:{...}` (any `hearts-ai` bot from inline `AiConfig` JSON, e.g.
///   `json:{"kind":"search","moon_consider_strength":7}`)
pub fn parse_spec(spec: &str) -> Result<Box<Factory>, String> {
    if let Some(json) = spec.strip_prefix("json:") {
        let cfg: hearts_ai::AiConfig =
            serde_json::from_str(json).map_err(|e| format!("{spec}: {e}"))?;
        return Ok(Box::new(move |s| hearts_ai::make_bot_with(&cfg, s)));
    }
    let parts: Vec<&str> = spec.split(':').collect();
    match parts[0] {
        "random" => Ok(Box::new(|s| Box::new(RandomBot::new(s)) as Box<dyn Bot>)),
        "first" => Ok(Box::new(|_| Box::new(FirstLegalBot) as Box<dyn Bot>)),
        "heuristic" => Ok(Box::new(|_| Box::new(HeuristicBot) as Box<dyn Bot>)),
        "pimc" => {
            let w: usize = parts
                .get(1)
                .map_or(Ok(20), |x| x.parse())
                .map_err(|e| format!("{spec}: {e}"))?;
            Ok(Box::new(move |s| {
                Box::new(PimcBot::new(s, w)) as Box<dyn Bot>
            }))
        }
        "nn" => {
            let path = parts.get(1).ok_or("nn:PATH expected")?;
            let model = Arc::new(if *path == "shipped" {
                Model::shipped().clone()
            } else {
                load_model(path)?
            });
            let mode = match parts.get(2) {
                Some(t) => Mode::Sample(t.parse().map_err(|e| format!("{spec}: {e}"))?),
                None => Mode::Greedy,
            };
            Ok(Box::new(move |s| {
                Box::new(NnBot::new(model.clone(), mode, s)) as Box<dyn Bot>
            }))
        }
        "value" => {
            let path = parts.get(1).ok_or("value:PATH expected")?;
            let model = Arc::new(if *path == "shipped" {
                Model::shipped().clone()
            } else {
                load_model(path)?
            });
            let worlds: usize = parts
                .get(2)
                .map_or(Ok(20), |x| x.parse())
                .map_err(|e| format!("{spec}: {e}"))?;
            let depth: usize = parts
                .get(3)
                .map_or(Ok(0), |x| x.parse())
                .map_err(|e| format!("{spec}: {e}"))?;
            Ok(Box::new(move |s| {
                Box::new(ValueBot::new(model.clone(), s, worlds, depth)) as Box<dyn Bot>
            }))
        }
        "ai" => {
            // `normal` (the card-counting heuristic) and `expert` (the larger search budget)
            // are not player levels any more but stay available for benchmarks.
            let cfg = match parts.get(1).copied().unwrap_or("normal") {
                "easy" => hearts_ai::AiConfig::for_difficulty(Difficulty::Easy),
                "medium" => hearts_ai::AiConfig::for_difficulty(Difficulty::Medium),
                "normal" => hearts_ai::AiConfig::Heuristic(Default::default()),
                "hard" => hearts_ai::AiConfig::for_difficulty(Difficulty::Hard),
                "expert" => hearts_ai::AiConfig::Search(hearts_ai::SearchConfig::expert()),
                other => return Err(format!("unknown difficulty {other}")),
            };
            Ok(Box::new(move |s| hearts_ai::make_bot_with(&cfg, s)))
        }
        "netroll" => {
            use hearts_ai::net_rollout::{NetSeats, RolloutConfig, RolloutPolicy};
            let usage = || format!("{spec}: netroll:WORLDS:NET_TRICKS[:opp] expected");
            let worlds: u32 = parts
                .get(1)
                .ok_or_else(usage)?
                .parse()
                .map_err(|_| usage())?;
            let net_tricks: u8 = parts
                .get(2)
                .ok_or_else(usage)?
                .parse()
                .map_err(|_| usage())?;
            let net_seats = match parts.get(3).copied() {
                None | Some("all") => NetSeats::All,
                Some("opp") => NetSeats::Opponents,
                Some(_) => return Err(usage()),
            };
            let cfg = SearchConfig {
                worlds,
                rollout: RolloutConfig {
                    policy: RolloutPolicy::Network,
                    net_seats,
                    net_tricks,
                    ..RolloutConfig::default()
                },
                ..SearchConfig::hard()
            };
            Ok(Box::new(move |s| {
                Box::new(SearchBot::new(cfg.clone(), s, "NetRollout")) as Box<dyn Bot>
            }))
        }
        "search" => {
            let worlds: u32 = parts
                .get(1)
                .map_or(Ok(60), |x| x.parse())
                .map_err(|e| format!("{spec}: {e}"))?;
            let cfg = SearchConfig {
                worlds,
                ..SearchConfig::hard()
            };
            Ok(Box::new(move |s| {
                Box::new(SearchBot::new(cfg.clone(), s, "Search")) as Box<dyn Bot>
            }))
        }
        "prior" => {
            let path = parts.get(1).ok_or("prior:PATH:WEIGHT[:WORLDS] expected")?;
            let model = Arc::new(if *path == "shipped" {
                Model::shipped().clone()
            } else {
                load_model(path)?
            });
            let prior_weight: f32 = parts
                .get(2)
                .map_or(Ok(2.0), |x| x.parse())
                .map_err(|e| format!("{spec}: {e}"))?;
            let worlds: u32 = parts
                .get(3)
                .map_or(Ok(60), |x| x.parse())
                .map_err(|e| format!("{spec}: {e}"))?;
            let cfg = SearchConfig {
                worlds,
                prior_weight,
                ..SearchConfig::hard()
            };
            Ok(Box::new(move |s| {
                Box::new(
                    SearchBot::new(cfg.clone(), s, "Search+NN")
                        .with_evaluator(Box::new(NnEvaluator(model.clone()))),
                ) as Box<dyn Bot>
            }))
        }
        _ => Err(format!("unknown bot spec {spec}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sampling_stays_in_mask_and_follows_probs() {
        let mut p = [0.0; 52];
        p[3] = 0.9;
        p[5] = 0.1;
        p[7] = 0.5; // outside the mask
        let mut rng = Rng64::new(1);
        let mut n3 = 0;
        for _ in 0..1000 {
            let c = sample_card(&p, (1 << 3) | (1 << 5), 1.0, &mut rng);
            assert!(c.index() == 3 || c.index() == 5);
            n3 += (c.index() == 3) as u32;
        }
        assert!((850..950).contains(&n3), "{n3}");
    }

    #[test]
    fn specs_parse() {
        for s in [
            "random",
            "first",
            "heuristic",
            "pimc:3",
            "ai:normal",
            "search:5",
            "prior:shipped:1:5",
            r#"json:{"kind":"search","worlds":5}"#,
        ] {
            assert!(parse_spec(s).is_ok(), "{s}");
        }
        assert!(parse_spec("bogus").is_err());
        assert!(parse_spec("json:{nope").is_err());
        assert!(parse_spec("nn:/does/not/exist").is_err());
    }
}
