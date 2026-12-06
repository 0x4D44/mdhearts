//! # hearts-game
//!
//! The session layer between the rules engine and a user interface. It has no platform
//! dependencies and compiles to `wasm32-unknown-unknown`.
//!
//! * [`Session`] — one human seat (South) and three bots, stepped one action at a time.
//!   Bot decisions are packaged as serializable [`BotJob`]s so a UI can run them on a
//!   thread or in a web worker and apply the [`BotReply`] when its animation is done.
//! * Undo to the human's previous decision and restart of the current deal, both by
//!   replaying a prefix of the [`hearts_core::GameRecord`].
//! * Hints from a strong bot evaluating the human's own [`hearts_core::PlayerView`].
//! * Trick history, last trick and the running [`ScoreSheet`] (with moon markers).
//! * [`LifetimeStats`], [`Settings`] and save/restore through a [`Storage`] trait.

pub mod explain;
pub mod history;
pub mod jobs;
pub mod session;
pub mod settings;
pub mod stats;
pub mod storage;

#[cfg(test)]
mod tests;

pub use explain::{card_label, cards_label};
pub use history::{ScoreRow, ScoreSheet, TrickRecord};
pub use jobs::{BotJob, BotReply, JobError, Purpose, Ticket};
pub use session::{Hint, HumanTurn, SavedGame, Session, SessionConfig, SessionError};
pub use settings::{AnimationSpeed, CardBack, Settings};
pub use stats::{GameSummary, LevelStats, LifetimeStats};
pub use storage::{MemoryStorage, Storage, StorageError};

pub use hearts_ai::Difficulty;
