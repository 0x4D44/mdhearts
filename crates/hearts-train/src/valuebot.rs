//! Experiment (b): the value head as a leaf evaluator inside determinized search.
//!
//! Like [`crate::pimc`], but each rollout is truncated after `depth` further tricks
//! (0 = just finish the current trick) and the rest of the round is scored by the value
//! network from the searching seat's own information set at the leaf. With `depth = 13`
//! it degenerates into plain PIMC; comparing the two isolates the value net's
//! contribution.

use crate::heuristic::{self, Ctx};
use crate::pimc::sample_world;
use hearts_ai::{Bot, Decision};
use hearts_core::{Card, PlayerView, Rng64, Round, Seat};
use hearts_nn::Model;
use std::sync::Arc;

/// PIMC with value-network leaves.
#[derive(Debug, Clone)]
pub struct ValueBot {
    model: Arc<Model>,
    rng: Rng64,
    worlds: usize,
    depth: usize,
    /// Use the policy head for passing (otherwise the rule-based pass).
    nn_pass: bool,
}

impl ValueBot {
    pub fn new(model: Arc<Model>, seed: u64, worlds: usize, depth: usize) -> ValueBot {
        ValueBot {
            model,
            rng: Rng64::new(seed),
            worlds,
            depth,
            nn_pass: true,
        }
    }
}

/// Rolls out with the rule-based policy until `tricks` more tricks have completed (the
/// current one counts as the first) or the round ends.
fn rollout_tricks(round: &mut Round, tricks: usize) {
    let target = round.completed_tricks().len() + tricks;
    while let Some(seat) = round.to_play() {
        if round.completed_tricks().len() >= target && round.current_trick().is_empty() {
            break;
        }
        let c = heuristic::choose_play(&Ctx::from_round(round, seat));
        round.play(seat, c).expect("legal");
    }
}

/// Leaf value (own points minus the opponents' mean) for `me`.
fn leaf(model: &Model, round: &Round, me: Seat) -> f32 {
    if round.is_complete() {
        return crate::pimc::relative_points(round, me);
    }
    let v = model.values(&PlayerView::of_round(me, round));
    let others: f32 = Seat::ALL
        .iter()
        .filter(|&&s| s != me)
        .map(|s| v[s.index()])
        .sum();
    v[me.index()] - others / 3.0
}

impl Bot for ValueBot {
    fn name(&self) -> &str {
        "NN-Value-PIMC"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        if self.nn_pass {
            self.model.choose_pass(view)
        } else {
            heuristic::choose_pass(view.hand())
        }
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        let legal = view.legal_plays().to_vec();
        if legal.len() == 1 {
            return Decision::simple(legal[0]);
        }
        let mut totals = vec![0.0f32; legal.len()];
        for _ in 0..self.worlds {
            let hands = sample_world(view, &mut self.rng);
            let base = view.world_with_hands(hands).expect("consistent world");
            for (i, &c) in legal.iter().enumerate() {
                let mut r = base.clone();
                r.play(view.seat(), c).expect("legal");
                rollout_tricks(&mut r, self.depth + 1);
                totals[i] += leaf(&self.model, &r, view.seat());
            }
        }
        let mut ranked: Vec<(Card, f32)> = legal
            .into_iter()
            .zip(totals)
            .map(|(c, t)| (c, -t / self.worlds as f32))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        Decision {
            card: ranked[0].0,
            ranked,
            reason: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Game, Rules};
    use hearts_nn::{NUM_FEATURES, Network};

    #[test]
    fn truncated_rollouts_stop_at_trick_boundaries() {
        let mut g = Game::new(
            Rules {
                passing: false,
                ..Rules::default()
            },
            8,
        );
        let seat = g.awaiting()[0];
        let c = g.view(seat).legal_plays().first().unwrap();
        g.apply(Action::Play { seat, card: c }).unwrap();
        let mut r = g.round().clone();
        rollout_tricks(&mut r, 1);
        assert_eq!(r.completed_tricks().len(), 1);
        assert!(r.current_trick().is_empty());
        rollout_tricks(&mut r, 2);
        assert_eq!(r.completed_tricks().len(), 3);
        rollout_tricks(&mut r, 20);
        assert!(r.is_complete());
    }

    #[test]
    fn value_bot_plays_legally() {
        let model = Arc::new(Model::new(Network::random(NUM_FEATURES, &[16], 1)));
        let mut bot = ValueBot::new(model, 2, 3, 0);
        let mut g = Game::new(Rules::default(), 5);
        for _ in 0..30 {
            let seat = g.awaiting()[0];
            let v = g.view(seat);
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
}
