//! Plug-in point for learned models (for example from `hearts-nn`).
//!
//! The search bots work without a model. When an [`Evaluator`] is attached with
//! [`crate::SearchBot::with_evaluator`], its policy prior is blended into the root move
//! scores (weight `SearchConfig::prior_weight`). Implementations must be deterministic
//! and wasm-safe, like every bot.

use hearts_core::{Card, PlayerView};

/// A learned policy and/or value for a seat's information set.
pub trait Evaluator: Send + std::fmt::Debug {
    /// Probabilities for the legal plays of the seat to move (any order; missing cards
    /// count as zero). `None` if the model has no policy head.
    fn policy(&self, view: &PlayerView) -> Option<Vec<(Card, f32)>>;

    /// Expected round points for each seat (index = seat) from this position. `None` if
    /// the model has no value head.
    fn value(&self, view: &PlayerView) -> Option<[f32; 4]> {
        let _ = view;
        None
    }
}

/// Adapter for a `hearts-nn` model (the shipped one by default).
#[derive(Debug, Clone, Copy)]
pub struct NnEvaluator {
    model: &'static hearts_nn::Model,
}

impl NnEvaluator {
    /// The trained model embedded in `hearts-nn`.
    pub fn shipped() -> NnEvaluator {
        NnEvaluator {
            model: hearts_nn::Model::shipped(),
        }
    }
}

impl Evaluator for NnEvaluator {
    fn policy(&self, view: &PlayerView) -> Option<Vec<(Card, f32)>> {
        let p = self.model.policy(view);
        Some(
            view.legal_plays()
                .iter()
                .map(|c| (c, p[c.index() as usize]))
                .collect(),
        )
    }

    fn value(&self, view: &PlayerView) -> Option<[f32; 4]> {
        Some(self.model.values(view))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Game, Rules};

    #[test]
    fn shipped_model_gives_a_distribution_over_legal_cards() {
        let g = Game::new(
            Rules {
                passing: false,
                ..Rules::default()
            },
            3,
        );
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        let p = NnEvaluator::shipped().policy(&v).unwrap();
        assert_eq!(p.len(), v.legal_plays().len());
        let total: f32 = p.iter().map(|x| x.1).sum();
        assert!((total - 1.0).abs() < 1e-3);
    }
}
