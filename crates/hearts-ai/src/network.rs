//! Medium: plays the move the shipped neural network rates best, with no search.
//!
//! The network (`hearts-nn`) was distilled from the Hard search bot and fine-tuned by
//! self-play reinforcement learning (see `docs/nn.md`). It sees only the seat's
//! `PlayerView`, like every bot, and is deterministic.

use crate::{Bot, Decision};
use hearts_core::{Card, PlayerView};
use hearts_nn::Model;

#[derive(Debug, Clone, Copy)]
pub struct NetworkBot {
    model: &'static Model,
}

impl NetworkBot {
    /// A bot playing the network embedded in `hearts-nn`.
    pub fn shipped() -> NetworkBot {
        NetworkBot {
            model: Model::shipped(),
        }
    }
}

impl Bot for NetworkBot {
    fn name(&self) -> &str {
        "Medium"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        self.model.choose_pass(view)
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        let p = self.model.policy(view);
        let mut ranked: Vec<(Card, f32)> = view
            .legal_plays()
            .iter()
            .map(|c| (c, p[c.index() as usize]))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        Decision {
            card: self.model.best_play(view),
            ranked,
            reason: None,
        }
    }
}
