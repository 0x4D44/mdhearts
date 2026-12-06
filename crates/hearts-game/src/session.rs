//! A game session: one human seat (normally South) against three bots.
//!
//! The session never runs bots on its own. A UI asks for the next [`BotJob`], runs it
//! wherever it likes (inline, a thread, a web worker), and hands the [`BotReply`] back with
//! [`Session::apply_reply`]. Every applied action returns the engine's events so the UI can
//! animate one step at a time. Undo and restart are prefix replays of the game record.

use crate::history::{self, ScoreSheet, TrickRecord};
use crate::jobs::{BotJob, BotReply, Purpose, Ticket, safe_pass, safe_play};
use crate::settings::Settings;
use crate::stats::GameSummary;
use hearts_ai::Difficulty;
use hearts_core::rng::mix_seed;
use hearts_core::{
    Action, Card, Event, Game, GameError, GameOutcome, GameRecord, Phase, PlayerView, Rules, Seat,
};
use serde::{Deserialize, Serialize};

/// How to start a session.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionConfig {
    pub rules: Rules,
    pub seed: u64,
    pub difficulty: Difficulty,
    pub hint_difficulty: Difficulty,
    /// The human seat, or `None` for an all-bot demo game.
    pub human: Option<Seat>,
}

impl Default for SessionConfig {
    fn default() -> Self {
        SessionConfig {
            rules: Rules::default(),
            seed: 1,
            difficulty: Difficulty::Normal,
            hint_difficulty: Difficulty::Expert,
            human: Some(Seat::South),
        }
    }
}

impl SessionConfig {
    /// A new game using the player's settings (difficulty and rules come from settings,
    /// never from a hidden default).
    pub fn from_settings(settings: &Settings, seed: u64) -> SessionConfig {
        SessionConfig {
            rules: settings.rules,
            seed,
            difficulty: settings.difficulty,
            hint_difficulty: settings.hint_difficulty,
            human: Some(Seat::South),
        }
    }
}

/// The save-file format for a game in progress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedGame {
    pub format: u32,
    pub record: GameRecord,
    pub human: Option<Seat>,
    pub difficulty: Difficulty,
    #[serde(default = "default_hint")]
    pub hint_difficulty: Difficulty,
    /// Whether the finished game was already counted in lifetime stats.
    #[serde(default)]
    pub stats_recorded: bool,
}

fn default_hint() -> Difficulty {
    Difficulty::Expert
}

impl SavedGame {
    pub const FORMAT: u32 = 1;

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("saved games always serialize")
    }

    pub fn from_json(s: &str) -> Result<SavedGame, SessionError> {
        serde_json::from_str(s).map_err(|e| SessionError::Game(GameError::Parse(e.to_string())))
    }
}

/// Why a session operation was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("there is no human player in this session")]
    NoHuman,
    #[error("it is not your turn")]
    NotYourTurn,
    #[error("that reply is for an earlier position")]
    Stale,
    #[error("that reply is a hint, not a move")]
    NotAMove,
    #[error("unsupported save format {0}")]
    UnsupportedFormat(u32),
    #[error(transparent)]
    Game(#[from] GameError),
}

/// Advice for the human: the suggested card(s) and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hint {
    /// One card to play, or three cards to pass.
    pub cards: Vec<Card>,
    pub reason: String,
}

/// What the human may do right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HumanTurn {
    Pass,
    Play,
}

/// A game in progress with seat assignments, undo, hints and history.
#[derive(Debug, Clone)]
pub struct Session {
    game: Game,
    human: Option<Seat>,
    difficulty: Difficulty,
    hint_difficulty: Difficulty,
    generation: u64,
    stats_recorded: bool,
}

impl Session {
    pub fn new(config: SessionConfig) -> Session {
        Session {
            game: Game::new(config.rules, config.seed),
            human: config.human,
            difficulty: config.difficulty,
            hint_difficulty: config.hint_difficulty,
            generation: 0,
            stats_recorded: false,
        }
    }

    /// Rebuilds a session from a save, validating every recorded action.
    pub fn restore(saved: &SavedGame) -> Result<Session, SessionError> {
        if saved.format != SavedGame::FORMAT {
            return Err(SessionError::UnsupportedFormat(saved.format));
        }
        Ok(Session {
            game: Game::from_record(&saved.record)?,
            human: saved.human,
            difficulty: saved.difficulty,
            hint_difficulty: saved.hint_difficulty,
            generation: 0,
            stats_recorded: saved.stats_recorded,
        })
    }

    pub fn to_saved(&self) -> SavedGame {
        SavedGame {
            format: SavedGame::FORMAT,
            record: self.game.record(),
            human: self.human,
            difficulty: self.difficulty,
            hint_difficulty: self.hint_difficulty,
            stats_recorded: self.stats_recorded,
        }
    }

    pub fn game(&self) -> &Game {
        &self.game
    }

    pub fn rules(&self) -> &Rules {
        self.game.rules()
    }

    pub fn human(&self) -> Option<Seat> {
        self.human
    }

    pub fn difficulty(&self) -> Difficulty {
        self.difficulty
    }

    /// Changes the opponents' strength; takes effect from their next decision.
    pub fn set_difficulty(&mut self, difficulty: Difficulty) {
        self.difficulty = difficulty;
    }

    pub fn hint_difficulty(&self) -> Difficulty {
        self.hint_difficulty
    }

    pub fn set_hint_difficulty(&mut self, difficulty: Difficulty) {
        self.hint_difficulty = difficulty;
    }

    /// Identifies the current position; replies for other tickets are stale.
    pub fn ticket(&self) -> Ticket {
        Ticket {
            generation: self.generation,
            action_count: self.game.actions().len(),
        }
    }

    /// The human's information set (the only view a UI should render from).
    pub fn view(&self) -> Option<PlayerView> {
        self.human.map(|s| self.game.view(s))
    }

    pub fn is_over(&self) -> bool {
        self.game.is_over()
    }

    pub fn outcome(&self) -> Option<&GameOutcome> {
        self.game.outcome()
    }

    /// What the human must do now, if anything.
    pub fn human_turn(&self) -> Option<HumanTurn> {
        let human = self.human?;
        if !self.game.awaiting().contains(&human) {
            return None;
        }
        Some(match self.game.round().phase() {
            Phase::Passing => HumanTurn::Pass,
            _ => HumanTurn::Play,
        })
    }

    /// The next computer seat that must act, if any.
    pub fn bot_to_act(&self) -> Option<Seat> {
        self.game
            .awaiting()
            .into_iter()
            .find(|&s| Some(s) != self.human)
    }

    /// The next bot decision to compute, if a bot must act.
    pub fn bot_job(&self) -> Option<BotJob> {
        let seat = self.bot_to_act()?;
        Some(self.job(seat, Purpose::Move, self.difficulty))
    }

    /// A hint request for the human, if the human must act.
    pub fn hint_job(&self) -> Option<BotJob> {
        self.human_turn()?;
        let seat = self.human?;
        Some(self.job(seat, Purpose::Hint, self.hint_difficulty))
    }

    fn job(&self, seat: Seat, purpose: Purpose, difficulty: Difficulty) -> BotJob {
        let ticket = self.ticket();
        let salt = match purpose {
            Purpose::Move => 0x6d6f_7665,
            Purpose::Hint => 0x6869_6e74,
        };
        let step = ((ticket.action_count as u64) << 2) | seat.index() as u64;
        BotJob {
            ticket,
            purpose,
            seat,
            difficulty,
            seed: mix_seed(self.game.seed() ^ salt, step),
            record: self.game.record(),
        }
    }

    /// Applies a computed bot move. Rejects stale replies and hints.
    pub fn apply_reply(&mut self, reply: &BotReply) -> Result<Vec<Event>, SessionError> {
        if reply.purpose != Purpose::Move {
            return Err(SessionError::NotAMove);
        }
        if reply.ticket != self.ticket() {
            return Err(SessionError::Stale);
        }
        if Some(reply.action.seat()) == self.human {
            return Err(SessionError::NotYourTurn);
        }
        Ok(self.game.apply(reply.action)?)
    }

    /// Turns a hint reply into advice, or `None` if the position has changed since.
    pub fn accept_hint(&self, reply: &BotReply) -> Option<Hint> {
        if reply.purpose != Purpose::Hint
            || reply.ticket != self.ticket()
            || Some(reply.seat) != self.human
        {
            return None;
        }
        let cards = match reply.action {
            Action::Pass { cards, .. } => cards.to_vec(),
            Action::Play { card, .. } => vec![card],
        };
        Some(Hint {
            cards,
            reason: reply.reason.clone().unwrap_or_default(),
        })
    }

    /// A safe move for the bot due to act, used if its computation failed.
    pub fn fallback_reply(&self) -> Option<BotReply> {
        let seat = self.bot_to_act()?;
        let view = self.game.view(seat);
        let action = match view.phase() {
            Phase::Passing => Action::Pass {
                seat,
                cards: safe_pass(&view),
            },
            _ => Action::Play {
                seat,
                card: safe_play(&view),
            },
        };
        Some(BotReply {
            ticket: self.ticket(),
            purpose: Purpose::Move,
            seat,
            action,
            reason: None,
            fallback: true,
        })
    }

    /// Computes and applies one bot move synchronously (tests, tools, simple front ends).
    pub fn step_bot(&mut self) -> Option<Vec<Event>> {
        let job = self.bot_job()?;
        let reply = job.run().ok().or_else(|| self.fallback_reply())?;
        self.apply_reply(&reply).ok()
    }

    /// Steps bots until no bot needs to act (the human must act, or the game is over).
    /// During passing every bot passes, even though the human may pass first.
    pub fn run_bots_until_human(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        while let Some(e) = self.step_bot() {
            events.extend(e);
        }
        events
    }

    /// The human plays a card.
    pub fn play(&mut self, card: Card) -> Result<Vec<Event>, SessionError> {
        let seat = self.human.ok_or(SessionError::NoHuman)?;
        if self.human_turn() != Some(HumanTurn::Play) {
            return Err(SessionError::NotYourTurn);
        }
        Ok(self.game.apply(Action::Play { seat, card })?)
    }

    /// The human passes three cards.
    pub fn pass(&mut self, cards: [Card; 3]) -> Result<Vec<Event>, SessionError> {
        let seat = self.human.ok_or(SessionError::NoHuman)?;
        if self.human_turn() != Some(HumanTurn::Pass) {
            return Err(SessionError::NotYourTurn);
        }
        Ok(self.game.apply(Action::Pass { seat, cards })?)
    }

    /// Index of the action the human would undo to, if any.
    fn undo_target(&self) -> Option<usize> {
        let human = self.human?;
        if self.game.is_over() {
            return None;
        }
        self.game.actions().iter().rposition(|a| a.seat() == human)
    }

    pub fn can_undo(&self) -> bool {
        self.undo_target().is_some()
    }

    /// Rewinds to just before the human's previous decision. Pending bot replies become
    /// stale. Not available once the game is over (results are final).
    pub fn undo(&mut self) -> bool {
        let Some(n) = self.undo_target() else {
            return false;
        };
        self.game = self.game.replay_prefix(n);
        self.generation += 1;
        true
    }

    /// Number of actions before the current round started.
    fn round_start(&self) -> usize {
        self.game
            .results()
            .iter()
            .map(|r| r.direction.offset().map_or(0, |_| 4) + 52)
            .sum()
    }

    pub fn can_restart_round(&self) -> bool {
        !self.game.is_over() && self.game.actions().len() > self.round_start()
    }

    /// Replays the current deal from its start. Game scores from earlier rounds are kept.
    pub fn restart_round(&mut self) -> bool {
        if !self.can_restart_round() {
            return false;
        }
        self.game = self.game.replay_prefix(self.round_start());
        self.generation += 1;
        true
    }

    pub fn score_sheet(&self) -> ScoreSheet {
        ScoreSheet::of(&self.game)
    }

    /// Completed tricks of a round (current or finished).
    pub fn tricks_of_round(&self, round_index: u32) -> Vec<TrickRecord> {
        history::tricks_of_round(&self.game, round_index)
    }

    pub fn last_trick(&self) -> Option<TrickRecord> {
        history::last_trick(&self.game)
    }

    /// The finished game's summary, returned only once per game so stats are never
    /// counted twice (the flag is saved with the game).
    pub fn take_finished_summary(&mut self) -> Option<GameSummary> {
        if self.stats_recorded {
            return None;
        }
        let human = self.human?;
        let outcome = self.game.outcome()?;
        let summary = GameSummary::new(human, self.difficulty, outcome, self.game.results());
        self.stats_recorded = true;
        Some(summary)
    }
}
