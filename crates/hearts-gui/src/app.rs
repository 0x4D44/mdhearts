//! The application: owns the session, settings, stats, storage, bot thinker, animation
//! timeline and sound, and turns UI commands into session calls.
//!
//! Frame structure (see `eframe::App`):
//! * `logic` — runs first every frame: executes queued UI commands, collects bot results,
//!   advances the animation timeline, applies the next bot move when the table is idle,
//!   starts bot jobs, saves. This is the only place game state changes.
//! * `ui` — draws the current state and queues [`Command`]s from clicks and keys.

use crate::anim::{Scene, StepKind, Timeline};
use crate::assets::Textures;
use crate::platform;
use crate::sound::{Sfx, Sound};
use crate::thinker::{Outcome, Thinker};
use eframe::egui;
use hearts_core::{Card, Event, PlayOutcome, Seat};
use hearts_game::storage::{self, Storage};
use hearts_game::{
    BotReply, Hint, HumanTurn, LifetimeStats, Purpose, Session, SessionConfig, SessionError,
    Settings, Ticket,
};

/// Something the player asked for, executed at the start of the next frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    NewGame { confirmed: bool },
    RestartRound,
    Undo,
    Hint,
    Play { card: Card, from: [f32; 2] },
    TogglePass(Card),
    ConfirmPass,
    Continue,
    ApplySettings(Box<Settings>),
    ResetStats,
}

/// Side-panel tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    History,
    Scores,
    Stats,
    Settings,
    Help,
}

/// Transient UI state (not saved).
#[derive(Debug, Default)]
pub struct UiState {
    pub selection: Vec<Card>,
    /// Keyboard focus index into the displayed hand.
    pub focus: Option<usize>,
    pub tab: Option<Tab>,
    /// Round shown in the history tab (`None` = current).
    pub history_round: Option<u32>,
    pub confirm_new_game: bool,
    pub confirm_reset_stats: bool,
    pub game_over_open: bool,
    /// The table geometry from the last frame (for keyboard play).
    pub layout: Option<crate::layout::Layout>,
}

pub struct HeartsApp {
    pub settings: Settings,
    pub stats: LifetimeStats,
    storage: Box<dyn Storage>,
    pub session: Session,
    thinker: Thinker,
    /// Ticket of the bot move being computed.
    pending_move: Option<Ticket>,
    /// A computed bot move waiting for the table to finish animating.
    ready_move: Option<BotReply>,
    pending_hint: Option<Ticket>,
    pub hint: Option<Hint>,
    pub timeline: Timeline,
    pub scene: Scene,
    sound: Sound,
    pub textures: Textures,
    pub ui: UiState,
    commands: Vec<Command>,
    pub now: f64,
    last_real: Option<f64>,
    /// Whether the finished game has been handled (stats, sound, dialog).
    game_over_handled: bool,
    /// A short message shown on the table, with the time it was posted.
    pub toast: Option<(String, f64)>,
}

impl std::fmt::Debug for HeartsApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeartsApp")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl HeartsApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> HeartsApp {
        crate::style::apply(&cc.egui_ctx);
        let storage = platform::open_storage();
        let settings = storage::load_settings(storage.as_ref());
        let stats = storage::load_stats(storage.as_ref());
        let restored = storage::load_session(storage.as_ref());
        let fresh = restored.is_none();
        let session = restored.unwrap_or_else(|| {
            Session::new(SessionConfig::from_settings(
                &settings,
                platform::fresh_seed(),
            ))
        });
        let mut app = HeartsApp {
            textures: Textures::load(&cc.egui_ctx),
            thinker: Thinker::new(&cc.egui_ctx),
            timeline: Timeline::new(settings.animation_speed.factor()),
            sound: Sound::new(settings.sound, settings.volume),
            scene: Scene::default(),
            settings,
            stats,
            storage,
            session,
            pending_move: None,
            ready_move: None,
            pending_hint: None,
            hint: None,
            ui: UiState::default(),
            commands: Vec::new(),
            now: 0.0,
            last_real: None,
            game_over_handled: false,
            toast: None,
        };
        // A restored game continues with the player's current difficulty.
        app.session.set_difficulty(app.settings.difficulty);
        app.session
            .set_hint_difficulty(app.settings.hint_difficulty);
        app.sync_scene();
        if fresh {
            app.timeline.push(StepKind::Deal);
            app.save_game();
        }
        app
    }

    /// Queues a command for the next frame.
    pub fn send(&mut self, cmd: Command) {
        self.commands.push(cmd);
    }

    pub fn human_turn(&self) -> Option<HumanTurn> {
        self.session.human_turn()
    }

    /// True while a bot move or hint is being computed.
    pub fn thinking_seat(&self) -> Option<Seat> {
        if self.pending_move.is_some() || (self.ready_move.is_some() && !self.timeline.is_idle()) {
            self.session.bot_to_act()
        } else {
            None
        }
    }

    pub fn hint_pending(&self) -> bool {
        self.pending_hint.is_some()
    }

    /// Whether the human can act on the table right now (nothing animating).
    pub fn table_ready(&self) -> bool {
        self.timeline.is_idle()
    }

    fn sync_scene(&mut self) {
        if let Some(view) = self.session.view() {
            self.scene = Scene::from_view(&view);
        }
    }

    fn save_game(&mut self) {
        if let Err(e) = storage::save_session(self.storage.as_mut(), &self.session) {
            log::warn!("could not save game: {e}");
        }
    }

    fn save_settings(&mut self) {
        if let Err(e) = storage::save_settings(self.storage.as_mut(), &self.settings) {
            log::warn!("could not save settings: {e}");
        }
    }

    fn save_stats(&mut self) {
        if let Err(e) = storage::save_stats(self.storage.as_mut(), &self.stats) {
            log::warn!("could not save stats: {e}");
        }
    }

    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), self.now));
    }

    fn play(&mut self, sfx: Sfx) {
        self.sound.play(sfx, self.now);
    }

    /// Drops everything tied to the previous position (after undo, restart or new game).
    fn reset_transient(&mut self) {
        self.pending_move = None;
        self.ready_move = None;
        self.pending_hint = None;
        self.hint = None;
        self.timeline.clear();
        self.ui.selection.clear();
        self.ui.focus = None;
        self.ui.history_round = None;
        self.ui.game_over_open = false;
        self.game_over_handled = false;
        self.sync_scene();
    }

    /// Turns engine events into animation steps.
    fn animate(&mut self, events: Vec<Event>, from: Option<[f32; 2]>) {
        for event in events {
            match event {
                Event::Passed {
                    exchanged: true, ..
                } => {
                    if let Some(view) = self.session.view()
                        && let (Some(passed), Some(received), Some(to)) =
                            (view.passed(), view.received(), view.passed_to())
                    {
                        let from = view.direction().sender(Seat::South).unwrap_or(to);
                        self.timeline.push(StepKind::Exchange {
                            passed,
                            received,
                            to,
                            from,
                        });
                    }
                }
                Event::Passed { .. } => {}
                Event::Played {
                    seat,
                    card,
                    outcome,
                } => {
                    if seat != Seat::South {
                        self.timeline.push(StepKind::Pause);
                    }
                    let from = if seat == Seat::South { from } else { None };
                    self.timeline.push(StepKind::Fly { seat, card, from });
                    match outcome {
                        PlayOutcome::TrickWon { winner, .. }
                        | PlayOutcome::RoundComplete { winner, .. } => {
                            self.timeline.push(StepKind::Hold { winner });
                            self.timeline.push(StepKind::Collect { winner });
                        }
                        PlayOutcome::Played => {}
                    }
                }
                Event::RoundScored(result) => {
                    self.timeline.push(StepKind::RoundOver { result });
                }
            }
        }
    }

    fn execute(&mut self, cmd: Command) {
        match cmd {
            Command::NewGame { confirmed } => {
                let in_progress = !self.session.is_over() && self.session.can_undo();
                if in_progress && !confirmed {
                    self.ui.confirm_new_game = true;
                    return;
                }
                self.ui.confirm_new_game = false;
                let config = SessionConfig::from_settings(&self.settings, platform::fresh_seed());
                self.session = Session::new(config);
                self.reset_transient();
                self.timeline.push(StepKind::Deal);
                self.save_game();
            }
            Command::RestartRound => {
                if self.session.restart_round() {
                    self.reset_transient();
                    self.timeline.push(StepKind::Deal);
                    self.save_game();
                    self.toast("Round restarted");
                }
            }
            Command::Undo => {
                if self.session.undo() {
                    self.reset_transient();
                    self.save_game();
                    self.toast("Move undone");
                } else {
                    self.play(Sfx::Invalid);
                }
            }
            Command::Hint => {
                log::debug!(
                    "hint requested: pending={:?} have={} turn={:?}",
                    self.pending_hint,
                    self.hint.is_some(),
                    self.human_turn()
                );
                if self.pending_hint.is_none()
                    && self.hint.is_none()
                    && let Some(job) = self.session.hint_job()
                {
                    self.pending_hint = Some(job.ticket);
                    self.thinker.submit(job);
                }
            }
            Command::Play { card, from } => {
                if !self.table_ready() || self.human_turn() != Some(HumanTurn::Play) {
                    return;
                }
                match self.session.play(card) {
                    Ok(events) => {
                        self.hint = None;
                        self.ui.focus = None;
                        self.animate(events, Some(from));
                        self.save_game();
                    }
                    Err(SessionError::Game(e)) => {
                        self.play(Sfx::Invalid);
                        let text = e.to_string();
                        let reason = text.split(": ").nth(1).unwrap_or(&text);
                        self.toast(format!("Can't play that: {reason}"));
                    }
                    Err(e) => self.toast(e.to_string()),
                }
            }
            Command::TogglePass(card) => {
                if self.human_turn() != Some(HumanTurn::Pass) {
                    return;
                }
                if let Some(i) = self.ui.selection.iter().position(|c| *c == card) {
                    self.ui.selection.remove(i);
                } else if self.ui.selection.len() < 3 {
                    self.ui.selection.push(card);
                } else {
                    self.play(Sfx::Invalid);
                    self.toast("You can pass only three cards");
                }
            }
            Command::ConfirmPass => {
                if self.human_turn() != Some(HumanTurn::Pass) || self.ui.selection.len() != 3 {
                    return;
                }
                let s = &self.ui.selection;
                match self.session.pass([s[0], s[1], s[2]]) {
                    Ok(events) => {
                        self.ui.selection.clear();
                        self.hint = None;
                        self.ui.focus = None;
                        self.animate(events, None);
                        self.save_game();
                    }
                    Err(e) => self.toast(e.to_string()),
                }
            }
            Command::Continue => {
                if self.timeline.dismiss().is_some() {
                    self.sync_scene();
                    if !self.session.is_over() {
                        self.timeline.push(StepKind::Deal);
                    }
                }
            }
            Command::ApplySettings(new) => {
                let new = new.sanitized();
                self.settings = new;
                self.session.set_difficulty(new.difficulty);
                self.session.set_hint_difficulty(new.hint_difficulty);
                self.timeline.speed = new.animation_speed.factor();
                self.sound.enabled = new.sound;
                self.sound.volume = new.volume;
                self.save_settings();
                self.save_game();
            }
            Command::ResetStats => {
                self.stats = LifetimeStats::default();
                self.ui.confirm_reset_stats = false;
                self.save_stats();
                self.toast("Statistics reset");
            }
        }
    }

    fn poll_thinker(&mut self) {
        for outcome in self.thinker.poll() {
            log::debug!("outcome {outcome:?}");
            match outcome {
                Outcome::Reply(reply) => match reply.purpose {
                    Purpose::Move if self.pending_move == Some(reply.ticket) => {
                        self.pending_move = None;
                        if reply.fallback {
                            log::warn!(
                                "{} returned an illegal move; a safe move was used",
                                reply.seat
                            );
                        }
                        self.ready_move = Some(reply);
                    }
                    Purpose::Hint if self.pending_hint == Some(reply.ticket) => {
                        self.pending_hint = None;
                        self.hint = self.session.accept_hint(&reply);
                        if self.hint.is_some() {
                            self.play(Sfx::Hint);
                        }
                    }
                    _ => {} // stale
                },
                Outcome::Failed {
                    ticket,
                    purpose,
                    error,
                } => {
                    log::warn!("bot job failed: {error}");
                    if purpose == Purpose::Move && self.pending_move == Some(ticket) {
                        self.pending_move = None;
                        self.ready_move = self.session.fallback_reply();
                        self.toast("A computer player had a problem; it played a safe card");
                    } else if purpose == Purpose::Hint && self.pending_hint == Some(ticket) {
                        self.pending_hint = None;
                        self.toast("No hint available right now");
                    }
                }
            }
        }
    }

    fn apply_ready_move(&mut self) {
        let Some(reply) = self.ready_move.take() else {
            return;
        };
        match self.session.apply_reply(&reply) {
            Ok(events) => {
                self.animate(events, None);
                self.save_game();
                // The human's position changed: an old hint no longer applies.
                if self.human_turn().is_some() {
                    self.hint = None;
                }
            }
            Err(e) => log::debug!("dropped bot reply: {e}"),
        }
    }

    fn request_bot_move(&mut self) {
        if self.pending_move.is_some() || self.ready_move.is_some() {
            return;
        }
        if let Some(job) = self.session.bot_job() {
            self.pending_move = Some(job.ticket);
            self.thinker.submit(job);
        }
    }

    fn handle_game_over(&mut self) {
        if self.game_over_handled || !self.session.is_over() || !self.timeline.is_idle() {
            return;
        }
        self.game_over_handled = true;
        self.ui.game_over_open = true;
        if let Some(summary) = self.session.take_finished_summary() {
            self.stats.record(&summary);
            self.save_stats();
            self.save_game();
            self.play(if summary.human_won() {
                Sfx::Win
            } else {
                Sfx::Lose
            });
        }
    }
}

impl eframe::App for HeartsApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Animation clock: follows real time but advances at most 100 ms per frame, so a slow
        // first frame (texture upload) or a hidden tab does not skip animations.
        let real = ctx.input(|i| i.time);
        let dt = match self.last_real {
            Some(prev) => (real - prev).clamp(0.0, 0.1),
            None => 0.0,
        };
        self.last_real = Some(real);
        self.now += dt;
        if !self.sound.unlocked {
            self.sound.unlocked = ctx.input(|i| {
                i.pointer.any_pressed()
                    || i.events
                        .iter()
                        .any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
            });
        }
        let was_human_turn = self.human_turn().is_some() && self.timeline.is_idle();
        for cmd in std::mem::take(&mut self.commands) {
            self.execute(cmd);
        }
        self.poll_thinker();
        let mut cues = Vec::new();
        self.timeline.update(self.now, &mut self.scene, &mut cues);
        if self.timeline.is_idle() {
            self.apply_ready_move();
            self.timeline.update(self.now, &mut self.scene, &mut cues);
            if self.timeline.is_idle() {
                self.sync_scene();
            }
        }
        for sfx in cues {
            self.play(sfx);
        }
        self.request_bot_move();
        self.handle_game_over();
        if !was_human_turn
            && self.timeline.is_idle()
            && self.human_turn() == Some(HumanTurn::Play)
            && self
                .session
                .view()
                .is_some_and(|v| !v.completed_tricks().is_empty() || !v.current_trick().is_empty())
        {
            self.play(Sfx::YourTurn);
        }
        if let Some((_, at)) = &self.toast
            && self.now - at > 3.5
        {
            self.toast = None;
        }
        let busy = !self.timeline.is_idle() || self.thinker.is_busy() || self.ready_move.is_some();
        if busy || self.pending_move.is_some() || self.pending_hint.is_some() {
            ctx.request_repaint();
        } else if self.toast.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let had = self.commands.len();
        crate::panels::top_bar(self, ui);
        crate::panels::side_panel(self, ui);
        crate::table::table(self, ui);
        crate::overlays::show(self, ui);
        crate::input::keyboard(self, ui);
        if self.commands.len() > had {
            ui.ctx().request_repaint();
        }
    }

    #[cfg(target_arch = "wasm32")]
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(&mut *self)
    }
}
