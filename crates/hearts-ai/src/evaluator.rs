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
