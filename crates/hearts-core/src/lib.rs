//! # hearts-core
//!
//! A deterministic, dependency-light Hearts rules engine.
//!
//! * [`Card`], [`CardSet`], [`Seat`], [`PassDirection`] — the vocabulary.
//! * [`Rules`] — rule options (classic Microsoft Hearts by default).
//! * [`Round`] — one hand: passing then thirteen tricks, with atomic validation.
//! * [`Game`] — rounds to the target score; event-sourced via [`GameRecord`]
//!   (save/restore/undo are replays of the action log).
//! * [`PlayerView`] — the information set of one seat. Players and AIs only ever
//!   receive views, which have no way to see other hands.
//! * [`Rng64`] — a portable deterministic RNG so seeds replay identically everywhere.

pub mod card;
pub mod cardset;
pub mod game;
pub mod rng;
pub mod round;
pub mod rules;
pub mod seat;
pub mod trick;
pub mod view;

pub use card::{Card, ParseCardError, Rank, Suit};
pub use cardset::CardSet;
pub use game::{Action, Event, Game, GameError, GameOutcome, GameRecord, RoundResult, deal_round};
pub use rng::Rng64;
pub use round::{Phase, PlayOutcome, Round, RoundScore, RuleError};
pub use rules::{MoonScoring, Rules};
pub use seat::{PassDirection, Seat};
pub use trick::Trick;
pub use view::PlayerView;

/// Application name and version, for UIs and save files.
pub const APP_NAME: &str = "MDHearts";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
