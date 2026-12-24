#![cfg_attr(not(windows), allow(dead_code))]

use crate::bot::MoonState;
use crate::bot::{
    BotContext, BotDifficulty, DecisionLimit, PassPlanner, PlayPlanner, UnseenTracker,
};
use crate::debug::debug_enabled;
use hearts_core::game::match_state::MatchState;
use hearts_core::model::card::Card;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{PlayError, PlayOutcome, RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use std::sync::OnceLock;
use std::time::Duration;
use web_time::Instant;
#[cfg(windows)]
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
#[cfg(windows)]
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TimeoutFallback {
    #[default]
    HeuristicBest,
    FirstLegal,
    SkipAndLog,
}

impl TimeoutFallback {
    pub const fn label(self) -> &'static str {
        match self {
            TimeoutFallback::HeuristicBest => "heuristic_best",
            TimeoutFallback::FirstLegal => "first_legal",
            TimeoutFallback::SkipAndLog => "skip_and_log",
        }
    }

    pub fn from_env_value(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if let Ok(code) = trimmed.parse::<u8>() {
            return match code {
                0 => Some(TimeoutFallback::HeuristicBest),
                1 => Some(TimeoutFallback::FirstLegal),
                2 => Some(TimeoutFallback::SkipAndLog),
                _ => None,
            };
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "heuristic" | "heuristic_best" | "heuristicbest" | "best" => {
                Some(TimeoutFallback::HeuristicBest)
            }
            "first" | "first_legal" | "firstlegal" | "legal" => Some(TimeoutFallback::FirstLegal),
            "skip" | "skip_and_log" | "skipandlog" | "skip-log" => {
                Some(TimeoutFallback::SkipAndLog)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ThinkConfig {
    pub max_duration: Duration,
    pub fallback: TimeoutFallback,
}

impl Default for ThinkConfig {
    fn default() -> Self {
        Self {
            max_duration: Duration::from_secs(10),
            fallback: TimeoutFallback::default(),
        }
    }
}

impl ThinkConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(raw_ms) = std::env::var("MDH_THINK_LIMIT_MS")
            && let Ok(ms) = raw_ms.trim().parse::<u32>()
        {
            cfg.max_duration = if ms == 0 {
                Duration::ZERO
            } else {
                Duration::from_millis(ms as u64)
            };
        }
        if let Ok(raw_fallback) = std::env::var("MDH_THINK_FALLBACK")
            && let Some(fallback) = TimeoutFallback::from_env_value(&raw_fallback)
        {
            cfg.fallback = fallback;
        }
        cfg
    }

    pub fn limit_millis(&self) -> Option<u32> {
        if self.max_duration.is_zero() {
            None
        } else {
            Some(self.max_duration.as_millis().min(u32::MAX as u128) as u32)
        }
    }
}

fn test_force_autoplay_timeout() -> bool {
    std::env::var("MDH_TEST_FORCE_AUTOP_TIMEOUT")
        .map(|v| {
            let lower = v.trim().to_ascii_lowercase();
            matches!(lower.as_str(), "1" | "true" | "on")
        })
        .unwrap_or(false)
}

#[derive(Clone)]
pub struct BotSnapshot {
    round: RoundState,
    scores: ScoreBoard,
    passing_direction: PassingDirection,
    tracker: UnseenTracker,
}

impl BotSnapshot {
    pub fn capture(match_state: &MatchState, tracker: &UnseenTracker) -> Self {
        Self {
            round: match_state.round().clone(),
            scores: *match_state.scores(),
            passing_direction: match_state.passing_direction(),
            tracker: tracker.clone(),
        }
    }

    pub fn make_thread_local(mut self) -> Self {
        self.tracker = self.tracker.clone_with_fresh_cache();
        self
    }

    pub fn bot_context(&self, seat: PlayerPosition, difficulty: BotDifficulty) -> BotContext<'_> {
        let (scores, bias_delta) = biased_scores(&self.scores, seat);
        BotContext::new(
            seat,
            &self.round,
            scores,
            self.passing_direction,
            &self.tracker,
            difficulty,
        )
        .with_controller_bias_delta(bias_delta)
    }

    pub fn tracker(&self) -> &UnseenTracker {
        &self.tracker
    }
}

pub struct BotThinkRequest {
    pub seat: PlayerPosition,
    pub legal: Vec<Card>,
    pub enforce_two: bool,
    pub difficulty: BotDifficulty,
    pub snapshot: BotSnapshot,
    pub config: ThinkConfig,
}

#[derive(Debug)]
pub struct BotThinkResult {
    pub seat: PlayerPosition,
    pub chosen: Option<Card>,
    pub elapsed: Duration,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoplayOutcome {
    Played(PlayerPosition, Card),
    SkippedTimeout,
    NoLegal,
    NotExpected,
}

pub struct GameController {
    match_state: MatchState,
    last_trick: Option<TrickSummary>,
    bot_difficulty: BotDifficulty,
    unseen_tracker: UnseenTracker,
    think_config: ThinkConfig,
    trick_started_hearts_broken: bool,
    #[cfg(test)]
    force_autoplay_timeout: bool,
}

impl GameController {
    fn dbg(msg: &str) {
        if !debug_enabled() {
            return;
        }
        #[cfg(windows)]
        {
            let mut wide: Vec<u16> = msg.encode_utf16().collect();
            wide.push(0);
            unsafe {
                OutputDebugStringW(PCWSTR(wide.as_ptr()));
            }
        }
        #[cfg(not(windows))]
        {
            eprintln!("{msg}");
        }
    }
    pub fn new_with_seed(seed: Option<u64>, starting: PlayerPosition) -> Self {
        let match_state = if let Some(s) = seed {
            MatchState::with_seed(starting, s)
        } else {
            MatchState::new(starting)
        };
        let mut unseen_tracker = UnseenTracker::new();
        unseen_tracker.reset_for_round(match_state.round());
        let trick_started_hearts_broken = match_state.round().hearts_broken();
        let this = Self {
            match_state,
            last_trick: None,
            bot_difficulty: BotDifficulty::from_env(),
            unseen_tracker,
            think_config: ThinkConfig::from_env(),
            trick_started_hearts_broken,
            #[cfg(test)]
            force_autoplay_timeout: false,
        };
        Self::dbg(&format!(
            "mdhearts: AI weights {} | hard {} | moon {}",
            crate::bot::debug_weights_string(),
            crate::bot::search::debug_hard_weights_string(),
            debug_moon_config_string()
        ));
        this
    }

    pub fn new_with_seed_and_direction(
        seed: Option<u64>,
        starting: PlayerPosition,
        direction: PassingDirection,
    ) -> Self {
        let seed_val = seed.unwrap_or_else(rand::random);
        let match_state = MatchState::with_seed_round_direction(seed_val, 1, direction, starting);
        Self::new_from_match_state(match_state)
    }

    pub(crate) fn replay_tracker_for_round(
        unseen_tracker: &mut UnseenTracker,
        round: &RoundState,
        round_start_scores: &ScoreBoard,
    ) {
        let mut replay_totals = [0u8; 4];
        let mut replay_tricks_won = [0u8; 4];
        let mut replay_high_wins = [0u8; 4];
        let mut replay_cards_played = 0usize;
        // Interleave public `MoonState` updates per trick during tracker replay so
        // Rules 3/4/5/8 observe the exact same `MoonState` as live play.
        unseen_tracker.reset_for_round_with_hook(round, |tracker, trick, winner| {
            replay_cards_played += trick.plays().len();
            let penalties = trick.penalty_total();
            replay_totals[winner.index()] = replay_totals[winner.index()].saturating_add(penalties);
            replay_tricks_won[winner.index()] = replay_tricks_won[winner.index()].saturating_add(1);
            if trick
                .plays()
                .iter()
                .any(|p| p.position == winner && p.card.rank >= Rank::Ten)
            {
                replay_high_wins[winner.index()] =
                    replay_high_wins[winner.index()].saturating_add(1);
            }
            Self::update_moon_states_step(
                tracker,
                round_start_scores,
                replay_totals,
                replay_tricks_won,
                replay_high_wins,
                replay_cards_played,
                winner,
                penalties,
            );
        });
    }

    pub fn new_from_match_state(match_state: hearts_core::game::match_state::MatchState) -> Self {
        let mut unseen_tracker = UnseenTracker::new();
        let round_start_scores = *match_state.round_start_scores();
        Self::replay_tracker_for_round(
            &mut unseen_tracker,
            match_state.round(),
            &round_start_scores,
        );

        // Replay pass knowledge: in-progress submissions during Passing or
        // resolved passes during Playing.
        let dir = match_state.passing_direction();
        if dir.requires_selection() {
            match match_state.round().phase() {
                RoundPhase::Passing(ps) => {
                    for seat in PlayerPosition::LOOP {
                        if let Some(cards) = ps.submissions()[seat.index()] {
                            unseen_tracker.note_pass_selection(seat, dir.target(seat), cards);
                        }
                    }
                }
                RoundPhase::Playing => {
                    if let Some(passes) = match_state.round().resolved_passes() {
                        for seat in PlayerPosition::LOOP {
                            unseen_tracker.note_pass_selection(
                                seat,
                                dir.target(seat),
                                passes[seat.index()],
                            );
                        }
                    }
                }
            }
        }

        // Reconstruct `last_trick` from completed trick history.
        let last_trick = match_state.round().trick_history().last().and_then(|t| {
            t.winner().map(|winner| TrickSummary {
                winner,
                plays: t.plays().iter().map(|p| (p.position, p.card)).collect(),
            })
        });

        let trick_started_hearts_broken = {
            let round = match_state.round();
            if round.current_trick().plays().is_empty() {
                round.hearts_broken()
            } else {
                let history_has_penalty = round
                    .trick_history()
                    .iter()
                    .any(|t| t.plays().iter().any(|p| p.card.penalty_value() > 0));
                let two_of_clubs = Card::new(Rank::Two, Suit::Clubs);
                let starts_from_trick_one = round
                    .trick_history()
                    .first()
                    .is_some_and(|t| t.plays().first().is_some_and(|p| p.card == two_of_clubs))
                    || (round.trick_history().is_empty()
                        && round
                            .current_trick()
                            .plays()
                            .first()
                            .is_some_and(|p| p.card == two_of_clubs));
                history_has_penalty || (!starts_from_trick_one && round.hearts_broken())
            }
        };
        let this = Self {
            match_state,
            last_trick,
            bot_difficulty: BotDifficulty::from_env(),
            unseen_tracker,
            think_config: ThinkConfig::from_env(),
            trick_started_hearts_broken,
            #[cfg(test)]
            force_autoplay_timeout: false,
        };
        Self::dbg(&format!(
            "mdhearts: AI weights {} | hard {} | moon {}",
            crate::bot::debug_weights_string(),
            crate::bot::search::debug_hard_weights_string(),
            debug_moon_config_string()
        ));
        this
    }

    pub fn bot_context(&self, seat: PlayerPosition) -> BotContext<'_> {
        let (scores, bias_delta) = biased_scores(self.match_state.scores(), seat);
        BotContext::new(
            seat,
            self.match_state.round(),
            scores,
            self.match_state.passing_direction(),
            &self.unseen_tracker,
            self.bot_difficulty,
        )
        .with_controller_bias_delta(bias_delta)
    }

    pub fn set_bot_difficulty(&mut self, difficulty: BotDifficulty) {
        self.bot_difficulty = difficulty;
    }

    pub fn bot_difficulty(&self) -> BotDifficulty {
        self.bot_difficulty
    }

    pub fn think_config(&self) -> ThinkConfig {
        self.think_config
    }

    pub fn set_think_config(&mut self, config: ThinkConfig) {
        self.think_config = config;
    }

    pub fn prepare_bot_think(&self, seat: PlayerPosition) -> Option<BotThinkRequest> {
        if self.in_passing_phase() {
            return None;
        }
        if seat != self.expected_to_play() {
            return None;
        }
        let legal = self.legal_moves(seat);
        if legal.is_empty() {
            return None;
        }
        let enforce_two = {
            let round = self.match_state.round();
            round.is_first_trick() && round.current_trick().leader() == seat
        };
        crate::telemetry::hard::record_pre_decision(
            seat,
            &self.unseen_tracker,
            self.bot_difficulty,
        );
        let snapshot =
            BotSnapshot::capture(&self.match_state, &self.unseen_tracker).make_thread_local();
        Some(BotThinkRequest {
            seat,
            legal,
            enforce_two,
            difficulty: self.bot_difficulty,
            snapshot,
            config: self.think_config,
        })
    }

    pub fn apply_bot_move(
        &mut self,
        seat: PlayerPosition,
        card: Card,
    ) -> Result<(PlayerPosition, Card), PlayError> {
        let _ = self.play(seat, card)?;
        Ok((seat, card))
    }

    pub fn timeout_fallback_card(&self, seat: PlayerPosition) -> Option<Card> {
        if self.in_passing_phase() {
            return None;
        }
        if seat != self.expected_to_play() {
            return None;
        }
        let legal = self.legal_moves(seat);
        if legal.is_empty() {
            return None;
        }
        let enforce_two = {
            let round = self.match_state.round();
            round.is_first_trick() && round.current_trick().leader() == seat
        };
        if enforce_two {
            let two = Card::new(Rank::Two, Suit::Clubs);
            if let Some(card) = legal.iter().copied().find(|c| *c == two) {
                return Some(card);
            }
        }
        match self.think_config.fallback {
            TimeoutFallback::SkipAndLog => None,
            TimeoutFallback::FirstLegal => legal.first().copied(),
            TimeoutFallback::HeuristicBest => {
                let ctx = self.bot_context(seat);
                PlayPlanner::choose(&legal, &ctx).or_else(|| legal.first().copied())
            }
        }
    }

    pub fn match_over(&self) -> bool {
        self.match_state.match_winner().is_some()
    }

    pub fn match_winner(&self) -> Option<PlayerPosition> {
        self.match_state.match_winner()
    }

    #[cfg(test)]
    fn configure_for_test(&mut self) {
        self.bot_difficulty = BotDifficulty::NormalHeuristic;
        self.unseen_tracker
            .reset_for_round(self.match_state.round());
    }
    pub fn status_text(&self) -> String {
        let round = self.match_state.round();
        let passing = self.match_state.passing_direction().as_str();
        let leader = round.current_trick().leader();
        format!(
            "Round {} | Passing: {} | Leader: {}",
            self.match_state.round_number(),
            passing,
            leader
        )
    }

    pub fn legal_moves(&self, seat: PlayerPosition) -> Vec<Card> {
        self.match_state.round().legal_cards(seat)
    }

    pub fn play(&mut self, seat: PlayerPosition, card: Card) -> Result<PlayOutcome, PlayError> {
        // Snapshot trick before applying the play so we can reconstruct on completion.
        let (pre_plays, was_hearts_broken_before_play): (Vec<(PlayerPosition, Card)>, bool) = {
            let round = self.match_state.round();
            (
                round
                    .current_trick()
                    .plays()
                    .iter()
                    .map(|p| (p.position, p.card))
                    .collect(),
                round.hearts_broken(),
            )
        };
        if pre_plays.is_empty() {
            self.trick_started_hearts_broken = was_hearts_broken_before_play;
        }
        let out = {
            let round = self.match_state.round_mut();
            round.play_card(seat, card)
        };

        let out = {
            let value = out?;
            // Track card reveal
            self.unseen_tracker.note_card_played(seat, card);
            // If leading Hearts while hearts were unbroken, leader holds ONLY Hearts (3 voids!).
            if pre_plays.is_empty()
                && card.suit == Suit::Hearts
                && !self.trick_started_hearts_broken
            {
                for suit in [Suit::Clubs, Suit::Diamonds, Suit::Spades] {
                    self.unseen_tracker.note_void(seat, suit);
                }
            }
            // If this was a follow where suit was not followed, we can deduce a void.
            if let Some(lead_suit) = pre_plays.first().map(|p| p.1.suit)
                && card.suit != lead_suit
            {
                self.unseen_tracker.note_void(seat, lead_suit);
            }
            value
        };

        if let PlayOutcome::TrickCompleted { winner, penalties } = out {
            let mut plays = pre_plays;
            plays.push((seat, card));
            let hearts_broken = self.match_state.round().hearts_broken();
            self.unseen_tracker.note_trick_completion_with_pre_broken(
                &plays,
                winner,
                penalties,
                hearts_broken,
                self.trick_started_hearts_broken,
            );
            self.trick_started_hearts_broken = hearts_broken;
            self.last_trick = Some(TrickSummary { winner, plays });
            // Update public moon state inference for all seats.
            self.update_moon_states_after_trick(winner, penalties);
        }

        // Defer end-of-round auto-advance to the UI so we can finish
        // trick collect animations before dealing the next round.

        Ok(out)
    }

    fn update_moon_states_after_trick(&mut self, winner: PlayerPosition, penalties: u8) {
        let round = self.match_state.round();
        let scores = self.match_state.scores();
        let cards_played = 52usize.saturating_sub(self.unseen_tracker.unseen_count());
        let totals = round.penalty_totals();

        let mut tricks_won = [0u8; 4];
        let mut high_wins = [0u8; 4];
        for trick in round.trick_history() {
            if let Some(w) = trick.winner() {
                tricks_won[w.index()] = tricks_won[w.index()].saturating_add(1);
                if trick
                    .plays()
                    .iter()
                    .any(|p| p.position == w && p.card.rank >= Rank::Ten)
                {
                    high_wins[w.index()] = high_wins[w.index()].saturating_add(1);
                }
            }
        }

        Self::update_moon_states_step(
            &mut self.unseen_tracker,
            scores,
            totals,
            tricks_won,
            high_wins,
            cards_played,
            winner,
            penalties,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn update_moon_states_step(
        unseen_tracker: &mut UnseenTracker,
        scores: &ScoreBoard,
        totals: [u8; 4],
        tricks_won: [u8; 4],
        high_wins: [u8; 4],
        cards_played: usize,
        winner: PlayerPosition,
        penalties: u8,
    ) {
        // Strictly public moon inference: based ONLY on public trick history,
        // penalty totals, tricks won, and high cards publicly played — never `round.hand(...)`.
        let cfg = moon_cfg();

        for seat in PlayerPosition::LOOP.iter().copied() {
            let state = unseen_tracker.moon_state(seat);
            let my_total = totals[seat.index()];
            let others_penalties: u32 = PlayerPosition::LOOP
                .iter()
                .copied()
                .filter(|&p| p != seat)
                .map(|p| totals[p.index()] as u32)
                .sum();

            // 1. Any penalty taken by another seat makes shooting the moon impossible.
            if others_penalties > 0 {
                if state != MoonState::Inactive {
                    Self::dbg(&format!(
                        "mdhearts: moon ABORT for {:?} (others_penalties={}, my_total={})",
                        seat, others_penalties, my_total
                    ));
                    unseen_tracker.set_moon_state(seat, MoonState::Inactive);
                }
                continue;
            }

            // 2. Abort checks (must run BEFORE promotion so late stalls / lost clean control clear!).
            let near_end = cards_played >= cfg.abort_near_end_cards_played_min && my_total == 0;
            let lost_control_recent = cfg.abort_on_lost_control_clean
                && winner != seat
                && penalties == 0
                && my_total == 0;
            if near_end || lost_control_recent {
                if state != MoonState::Inactive {
                    Self::dbg(&format!(
                        "mdhearts: moon ABORT for {:?} (near_end={}, lost_control={}, my_total={})",
                        seat, near_end, lost_control_recent, my_total
                    ));
                    unseen_tracker.set_moon_state(seat, MoonState::Inactive);
                }
                continue;
            }

            let won = tricks_won[seat.index()];
            let high = high_wins[seat.index()];

            // 3. Strong public evidence of an active moon threat:
            //    - sole_penalties >= 8 -> Committed
            //    - sole_penalties >= 5 (or >= 4 with >= 3 tricks won) -> Considering
            //    - clean control ONLY after won >= 4 && high >= 3 && cards_played <= 28 -> Considering
            //      (NEVER Committed at 0 penalties!)
            if my_total >= 8 {
                if state != MoonState::Committed {
                    Self::dbg(&format!(
                        "mdhearts: moon {:?} -> Committed (seat={:?}, sole_penalties={})",
                        state, seat, my_total
                    ));
                    unseen_tracker.set_moon_state(seat, MoonState::Committed);
                }
            } else if my_total >= 5 || (my_total >= 4 && won >= 3) {
                if state == MoonState::Inactive {
                    Self::dbg(&format!(
                        "mdhearts: moon Inactive -> Considering (seat={:?}, sole_penalties={}, won={})",
                        seat, my_total, won
                    ));
                    unseen_tracker.set_moon_state(seat, MoonState::Considering);
                }
            } else if my_total == 0
                && seat == winner
                && penalties == 0
                && cards_played <= cfg.commit_cards_played_max
                && scores.score(seat) < cfg.commit_max_score
                && won >= cfg.commit_min_tricks_won
                && high >= 3
                && state == MoonState::Inactive
            {
                Self::dbg(&format!(
                    "mdhearts: moon Inactive -> Considering (seat={:?}, tricks_won={}, high_wins={})",
                    seat, won, high
                ));
                unseen_tracker.set_moon_state(seat, MoonState::Considering);
            }
        }
    }

    pub fn in_passing_phase(&self) -> bool {
        matches!(self.match_state.round().phase(), RoundPhase::Passing(_))
    }

    pub fn submit_pass(
        &mut self,
        seat: PlayerPosition,
        cards: [Card; 3],
    ) -> Result<(), hearts_core::model::passing::PassingError> {
        let target = self.match_state.round().passing_direction().target(seat);
        let result = self.match_state.round_mut().submit_pass(seat, cards);
        if result.is_ok() {
            self.unseen_tracker.note_pass_selection(seat, target, cards);
        }
        result
    }

    pub fn resolve_passes(&mut self) -> Result<(), hearts_core::model::passing::PassingError> {
        self.match_state.round_mut().resolve_passes()
    }

    pub fn standings(&self) -> [u32; 4] {
        *self.match_state.scores().standings()
    }

    pub fn round_number(&self) -> u32 {
        self.match_state.round_number()
    }

    pub fn penalties_this_round(&self) -> [u8; 4] {
        self.match_state.round_penalties()
    }

    pub fn tricks_won_this_round(&self) -> [u8; 4] {
        let mut counts = [0u8; 4];
        let round = self.match_state.round();
        for trick in round.trick_history() {
            if let Some(w) = trick.winner() {
                let idx = w.index();
                counts[idx] = counts[idx].saturating_add(1);
            }
        }
        counts
    }

    pub fn passing_direction(&self) -> hearts_core::model::passing::PassingDirection {
        self.match_state.passing_direction()
    }

    pub fn explain_candidates_for(&self, seat: PlayerPosition) -> Vec<(Card, i32)> {
        let legal = self.legal_moves(seat);
        match self.bot_difficulty {
            BotDifficulty::EasyLegacy => legal
                .iter()
                .enumerate()
                .map(|(idx, &card)| (card, (legal.len() - idx) as i32))
                .collect(),
            BotDifficulty::SearchLookahead | BotDifficulty::FutureHard => {
                let ctx = self.bot_context(seat);
                crate::bot::PlayPlannerHard::explain_candidates(&legal, &ctx)
            }
            _ => {
                let ctx = self.bot_context(seat);
                crate::bot::PlayPlanner::explain_candidates(&legal, &ctx)
            }
        }
    }

    // Test-only helpers
    #[cfg(test)]
    pub fn set_round_and_scores_for_test(
        &mut self,
        round: hearts_core::model::round::RoundState,
        scores: [u32; 4],
    ) {
        *self.match_state.round_mut() = round;
        self.match_state.scores_mut().set_totals(scores);
        let start_sb = *self.match_state.scores();
        self.match_state.set_round_start_scores(start_sb);
        self.trick_started_hearts_broken = self.match_state.round().hearts_broken();
        self.unseen_tracker
            .reset_for_round(self.match_state.round());
    }

    #[cfg(test)]
    pub fn moon_state_for_test(&self, seat: PlayerPosition) -> crate::bot::MoonState {
        self.unseen_tracker.moon_state(seat)
    }
}

fn biased_scores(base: &ScoreBoard, seat: PlayerPosition) -> (ScoreBoard, Option<i32>) {
    match mix_hint_bias_delta(seat) {
        Some(delta) => (base.with_bias(seat, delta), Some(delta)),
        None => (*base, None),
    }
}

fn mix_hint_bias_delta(seat: PlayerPosition) -> Option<i32> {
    let raw = std::env::var("MDH_SEARCH_MIX_HINT").ok()?;
    mix_hint_bias_delta_from_hint(raw.trim(), seat)
}

fn mix_hint_bias_delta_from_hint(raw: &str, seat: PlayerPosition) -> Option<i32> {
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw.splitn(3, ':');
    let mix = parts.next()?.trim().to_ascii_lowercase();
    if mix.is_empty() {
        return None;
    }

    let part_two = parts.next().map(|s| s.trim()).filter(|s| !s.is_empty());
    let part_three = parts.next().map(|s| s.trim()).filter(|s| !s.is_empty());

    let seat_hint = part_two.and_then(parse_hint_seat);

    let mut delta_hint = part_three.and_then(parse_bias_delta).or_else(|| {
        if seat_hint.is_none() {
            part_two.and_then(parse_bias_delta)
        } else {
            None
        }
    });

    if let Some(target) = seat_hint
        && target != seat
    {
        return None;
    }

    if delta_hint.is_none() {
        delta_hint = default_bias_for_mix(&mix);
    }

    delta_hint
}

fn parse_hint_seat(label: &str) -> Option<PlayerPosition> {
    match label.to_ascii_lowercase().as_str() {
        "" => None,
        "n" | "north" => Some(PlayerPosition::North),
        "e" | "east" => Some(PlayerPosition::East),
        "s" | "south" => Some(PlayerPosition::South),
        "w" | "west" => Some(PlayerPosition::West),
        _ => None,
    }
}

fn parse_bias_delta(raw: &str) -> Option<i32> {
    if raw.is_empty() {
        return None;
    }
    raw.parse::<i32>().ok()
}

fn default_bias_for_mix(mix: &str) -> Option<i32> {
    match mix {
        "shsh" => Some(8),
        _ => None,
    }
}

#[cfg(test)]
mod mix_hint_bias_tests {
    use super::{default_bias_for_mix, mix_hint_bias_delta_from_hint};
    use hearts_core::model::player::PlayerPosition;

    #[test]
    fn applies_default_for_shsh_all_seats() {
        assert_eq!(
            mix_hint_bias_delta_from_hint("shsh", PlayerPosition::East),
            default_bias_for_mix("shsh")
        );
        assert_eq!(
            mix_hint_bias_delta_from_hint("shsh", PlayerPosition::North),
            default_bias_for_mix("shsh")
        );
    }

    #[test]
    fn respects_seat_specific_hints() {
        assert_eq!(
            mix_hint_bias_delta_from_hint("shsh:e", PlayerPosition::East),
            default_bias_for_mix("shsh")
        );
        assert_eq!(
            mix_hint_bias_delta_from_hint("shsh:e", PlayerPosition::North),
            None
        );
    }

    #[test]
    fn parses_explicit_deltas_with_and_without_seats() {
        assert_eq!(
            mix_hint_bias_delta_from_hint("shsh::+12", PlayerPosition::South),
            Some(12)
        );
        assert_eq!(
            mix_hint_bias_delta_from_hint("snnh:+5", PlayerPosition::North),
            Some(5)
        );
        assert_eq!(
            mix_hint_bias_delta_from_hint("snnh:w:-3", PlayerPosition::West),
            Some(-3)
        );
    }

    #[test]
    fn ignores_unrecognized_mixes_without_explicit_delta() {
        assert_eq!(
            mix_hint_bias_delta_from_hint("unknown:e", PlayerPosition::East),
            None
        );
    }
}

// --- Moon tuning config ---
#[derive(Debug, Clone, Copy)]
struct MoonConfig {
    commit_cards_played_max: usize,
    commit_max_score: u32,
    commit_min_tricks_won: u8,
    abort_near_end_cards_played_min: usize,
    abort_on_lost_control_clean: bool,
}

fn parse_env_u32(key: &str) -> Option<u32> {
    std::env::var(key).ok().and_then(|s| s.parse::<u32>().ok())
}
fn parse_env_usize(key: &str) -> Option<usize> {
    std::env::var(key)
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
}
fn parse_env_u8(key: &str) -> Option<u8> {
    std::env::var(key).ok().and_then(|s| s.parse::<u8>().ok())
}
fn parse_env_bool(key: &str) -> Option<bool> {
    std::env::var(key).ok().map(|v| {
        let l = v.to_ascii_lowercase();
        l == "1" || l == "true" || l == "on"
    })
}

fn moon_cfg() -> MoonConfig {
    static CACHED: OnceLock<MoonConfig> = OnceLock::new();
    *CACHED.get_or_init(|| MoonConfig {
        commit_cards_played_max: parse_env_usize("MDH_MOON_COMMIT_MAX_CARDS").unwrap_or(28),
        commit_max_score: parse_env_u32("MDH_MOON_COMMIT_MAX_SCORE").unwrap_or(70),
        commit_min_tricks_won: parse_env_u8("MDH_MOON_COMMIT_MIN_TRICKS").unwrap_or(4),
        abort_near_end_cards_played_min: parse_env_usize("MDH_MOON_ABORT_NEAREND_CARDS")
            .unwrap_or(36),
        abort_on_lost_control_clean: parse_env_bool("MDH_MOON_ABORT_LOST_CONTROL").unwrap_or(true),
    })
}

fn debug_moon_config_string() -> String {
    let c = moon_cfg();
    format!(
        "commit_max_cards={} commit_max_score={} commit_min_tricks={} abort_nearend_cards={} abort_lost_control={}",
        c.commit_cards_played_max,
        c.commit_max_score,
        c.commit_min_tricks_won,
        c.abort_near_end_cards_played_min,
        c.abort_on_lost_control_clean,
    )
}

#[derive(Debug, Clone)]
pub struct TrickSummary {
    pub winner: PlayerPosition,
    pub plays: Vec<(PlayerPosition, Card)>,
}

impl GameController {
    pub fn expected_to_play(&self) -> PlayerPosition {
        let trick = self.match_state.round().current_trick();
        trick
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or(trick.leader())
    }

    pub fn take_last_trick_summary(&mut self) -> Option<TrickSummary> {
        self.last_trick.take()
    }

    pub fn last_trick(&self) -> Option<&TrickSummary> {
        self.last_trick.as_ref()
    }

    // Play a single AI move (if it's not stop_seat's turn). Returns the (seat, card) played.
    pub fn autoplay_one_with_status(&mut self, stop_seat: PlayerPosition) -> AutoplayOutcome {
        if self.in_passing_phase() {
            return AutoplayOutcome::NotExpected;
        }
        let seat = self.expected_to_play();
        if seat == stop_seat {
            return AutoplayOutcome::NotExpected;
        }
        let legal = self.legal_moves(seat);
        if legal.is_empty() {
            return AutoplayOutcome::NoLegal;
        }
        let enforce_two = {
            let round = self.match_state.round();
            round.is_first_trick() && round.current_trick().leader() == seat
        };

        crate::telemetry::hard::record_pre_decision(
            seat,
            &self.unseen_tracker,
            self.bot_difficulty,
        );
        let start = Instant::now();
        let think_limit_ms = self.think_config.limit_millis();
        let mut decision_limit = think_limit_ms.map(|ms| DecisionLimit {
            deadline: Some(start + Duration::from_millis(ms as u64)),
            cancel: None,
        });
        if self.should_force_autoplay_timeout() {
            let expired_deadline = Instant::now()
                .checked_sub(Duration::from_millis(1))
                .unwrap_or_else(Instant::now);
            decision_limit = Some(DecisionLimit {
                deadline: Some(expired_deadline),
                cancel: None,
            });
        }
        let mut last_bias_delta: Option<i32> = None;
        let mut ran_hard_planner = false;
        let mut card_to_play = if enforce_two {
            let two = Card::new(Rank::Two, Suit::Clubs);
            if legal.contains(&two) {
                Some(two)
            } else {
                legal.first().copied()
            }
        } else {
            match self.bot_difficulty {
                BotDifficulty::EasyLegacy => legal.first().copied(),
                BotDifficulty::SearchLookahead | BotDifficulty::FutureHard => {
                    let ctx = self.bot_context(seat);
                    let result = crate::bot::PlayPlannerHard::choose_with_limit(
                        &legal,
                        &ctx,
                        decision_limit.as_ref(),
                    );
                    last_bias_delta = ctx.controller_bias_delta;
                    ran_hard_planner = result.is_some();
                    result
                }
                _ => {
                    let ctx = self.bot_context(seat);
                    let result =
                        PlayPlanner::choose_with_limit(&legal, &ctx, decision_limit.as_ref());
                    last_bias_delta = ctx.controller_bias_delta;
                    result
                }
            }
        };

        let elapsed = start.elapsed();
        let timed_out = decision_limit
            .as_ref()
            .map(|limit| limit.expired())
            .unwrap_or(false);
        let mut fallback_label: Option<&'static str> = None;

        if card_to_play.is_none() && timed_out {
            fallback_label = Some(self.think_config.fallback.label());
            card_to_play = self.timeout_fallback_card(seat);
        }

        if card_to_play.is_none()
            && (!timed_out || fallback_label.is_none())
            && let Some(card) = legal.first().copied()
        {
            if fallback_label.is_none() {
                fallback_label = Some("first_legal");
            }
            card_to_play = Some(card);
        }

        if timed_out && fallback_label.is_none() {
            fallback_label = Some("planner_result");
        }

        let elapsed_ms = elapsed.as_millis().min(u32::MAX as u128) as u32;
        let search_stats = if ran_hard_planner {
            crate::bot::search::last_stats()
                .map(|stats| crate::telemetry::hard::SearchTelemetrySnapshot::from_stats(&stats))
        } else {
            None
        };

        crate::telemetry::hard::record_post_decision(
            seat,
            &self.unseen_tracker,
            self.bot_difficulty,
            crate::telemetry::PostDecisionData {
                think_limit_ms,
                elapsed_ms,
                timed_out,
                fallback: fallback_label,
                search_stats,
                controller_bias_delta: last_bias_delta,
            },
        );

        if let Some(card) = card_to_play {
            Self::dbg(&format!("mdhearts: AI {:?} plays {}", seat, card));
            match self.play(seat, card) {
                Ok(_) => AutoplayOutcome::Played(seat, card),
                Err(err) => {
                    Self::dbg(&format!(
                        "mdhearts: AI {:?} failed to play {}: {:?}",
                        seat, card, err
                    ));
                    AutoplayOutcome::NoLegal
                }
            }
        } else if timed_out {
            AutoplayOutcome::SkippedTimeout
        } else {
            AutoplayOutcome::NoLegal
        }
    }

    pub fn autoplay_one(&mut self, stop_seat: PlayerPosition) -> Option<(PlayerPosition, Card)> {
        match self.autoplay_one_with_status(stop_seat) {
            AutoplayOutcome::Played(seat, card) => Some((seat, card)),
            _ => None,
        }
    }
    pub fn hand(&self, seat: PlayerPosition) -> Vec<Card> {
        self.match_state
            .round()
            .hand(seat)
            .iter()
            .copied()
            .collect()
    }

    pub fn legal_moves_set(&self, seat: PlayerPosition) -> std::collections::HashSet<Card> {
        use std::collections::HashSet;
        self.legal_moves(seat).into_iter().collect::<HashSet<_>>()
    }

    pub fn trick_leader(&self) -> PlayerPosition {
        self.match_state.round().current_trick().leader()
    }

    pub fn trick_plays(&self) -> Vec<(PlayerPosition, Card)> {
        self.match_state
            .round()
            .current_trick()
            .plays()
            .iter()
            .map(|p| (p.position, p.card))
            .collect()
    }

    pub fn simple_pass_for(&self, seat: PlayerPosition) -> Option<[Card; 3]> {
        let hand = self.match_state.round().hand(seat);
        match self.bot_difficulty {
            BotDifficulty::EasyLegacy => {
                if hand.len() < 3 {
                    return None;
                }
                Some([hand.cards()[0], hand.cards()[1], hand.cards()[2]])
            }
            _ => {
                let ctx = self.bot_context(seat);
                PassPlanner::choose(hand, &ctx)
            }
        }
    }

    pub fn submit_auto_passes_for_others(
        &mut self,
        except: PlayerPosition,
    ) -> Result<(), hearts_core::model::passing::PassingError> {
        let already_submitted: [bool; 4] = match self.match_state.round().phase() {
            RoundPhase::Passing(ps) => std::array::from_fn(|i| ps.submissions()[i].is_some()),
            RoundPhase::Playing => {
                return Err(hearts_core::model::passing::PassingError::NotInPassingPhase);
            }
        };
        for seat in PlayerPosition::LOOP.iter().copied() {
            if seat == except || already_submitted[seat.index()] {
                continue;
            }
            if let Some(cards) = self.simple_pass_for(seat) {
                self.submit_pass(seat, cards)?;
            }
        }
        Ok(())
    }

    pub fn restart_round(&mut self) {
        let seed = self.match_state.seed();
        let round_num = self.match_state.round_number();
        let passing = self.match_state.passing_direction();
        let starting = self.match_state.round().starting_player();
        // If restarting after match-over, restore pre-round scores so `match_over()` clears
        // and the final round is genuinely replayable.
        let saved_scores = if self.match_state.match_winner().is_some() {
            *self.match_state.round_start_scores().standings()
        } else {
            *self.match_state.scores().standings()
        };
        self.match_state =
            MatchState::with_seed_round_direction(seed, round_num, passing, starting);
        self.match_state.scores_mut().set_totals(saved_scores);
        let start_sb = *self.match_state.scores();
        self.match_state.set_round_start_scores(start_sb);
        self.last_trick = None;
        self.trick_started_hearts_broken = self.match_state.round().hearts_broken();
        self.unseen_tracker
            .reset_for_round(self.match_state.round());
        crate::telemetry::hard::reset();
    }

    pub fn finish_round_if_ready(&mut self) -> Option<PlayerPosition> {
        if let Some(winner) = self.match_state.finished_winner() {
            self.last_trick = None;
            return Some(winner);
        }
        if !self.match_state.is_round_ready_for_scoring() {
            return None;
        }
        self.last_trick = None;
        if let Some(winner) = self.match_state.finish_round_and_start_next() {
            return Some(winner);
        }
        self.trick_started_hearts_broken = self.match_state.round().hearts_broken();
        self.unseen_tracker
            .reset_for_round(self.match_state.round());
        None
    }

    pub fn match_state(&self) -> &MatchState {
        &self.match_state
    }

    pub fn unseen_tracker(&self) -> &UnseenTracker {
        &self.unseen_tracker
    }

    pub fn is_round_ready_for_scoring(&self) -> bool {
        self.match_state.is_round_ready_for_scoring()
    }

    pub fn hearts_broken(&self) -> bool {
        self.match_state.round().hearts_broken()
    }

    pub fn seed(&self) -> u64 {
        self.match_state.seed()
    }

    #[cfg(test)]
    fn set_force_autoplay_timeout(&mut self, force: bool) {
        self.force_autoplay_timeout = force;
    }

    fn should_force_autoplay_timeout(&self) -> bool {
        #[cfg(test)]
        if self.force_autoplay_timeout {
            return true;
        }
        test_force_autoplay_timeout()
    }
}
#[cfg(test)]
mod tests {
    use super::{GameController, TimeoutFallback};
    use crate::bot::BotDifficulty;
    use hearts_core::model::card::Card;
    use hearts_core::model::passing::PassingDirection;
    use hearts_core::model::player::PlayerPosition;
    use hearts_core::model::rank::Rank;
    use hearts_core::model::suit::Suit;
    use std::time::Duration;

    #[test]
    fn easy_legacy_pass_returns_first_three() {
        let mut controller = GameController::new_with_seed(Some(42), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);

        let seat = PlayerPosition::East;
        let hand = controller.hand(seat);
        assert!(hand.len() >= 3);
        let expected = [hand[0], hand[1], hand[2]];
        let actual = controller.simple_pass_for(seat).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn easy_legacy_autoplay_uses_first_card() {
        let mut controller = GameController::new_with_seed(Some(123), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);

        if controller.in_passing_phase() {
            let south_pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller
                .submit_pass(PlayerPosition::South, south_pass)
                .unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }

        let seat = controller.expected_to_play();
        let legal = controller.legal_moves(seat);
        assert!(!legal.is_empty());

        let result = controller.autoplay_one(PlayerPosition::South).unwrap();
        assert_eq!(result.0, seat);
        assert_eq!(result.1, legal[0]);
    }

    #[test]
    fn search_autoplay_records_think_limit() {
        let mut controller = GameController::new_with_seed(Some(321), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::SearchLookahead);
        let mut config = controller.think_config();
        config.max_duration = Duration::from_millis(5);
        config.fallback = TimeoutFallback::FirstLegal;
        controller.set_think_config(config);

        if controller.in_passing_phase() {
            let south_pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller
                .submit_pass(PlayerPosition::South, south_pass)
                .unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }

        let (_, records) = crate::telemetry::hard::capture_for_test(|| {
            let _ = controller.autoplay_one(PlayerPosition::South);
        });
        assert!(!records.is_empty(), "expected telemetry record");
        let last = records.last().unwrap();
        assert_eq!(last.think_limit_ms, Some(5));
    }

    #[test]
    fn autoplay_timeout_records_fallback() {
        let mut controller = GameController::new_with_seed(Some(98765), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::SearchLookahead);
        let mut cfg = controller.think_config();
        cfg.max_duration = Duration::from_millis(5);
        cfg.fallback = TimeoutFallback::FirstLegal;
        controller.set_think_config(cfg);

        if controller.in_passing_phase() {
            let south_pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller
                .submit_pass(PlayerPosition::South, south_pass)
                .unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }

        let prep_stop = controller.expected_to_play().next();
        let prep_play = controller.autoplay_one(prep_stop);
        assert!(prep_play.is_some(), "setup autoplay should succeed");
        controller.set_force_autoplay_timeout(true);

        let seat_to_play = controller.expected_to_play();
        let stop_seat = seat_to_play.next();
        assert!(
            controller.should_force_autoplay_timeout(),
            "force timeout flag should be active"
        );
        let (result, records) =
            crate::telemetry::hard::capture_for_test(|| controller.autoplay_one(stop_seat));
        assert!(result.is_some(), "expected autoplay move");

        assert!(!records.is_empty(), "expected telemetry records");
        assert!(records.len() >= 2, "expected at least pre and post records");
        let last = records.last().unwrap();
        assert_eq!(last.timed_out, Some(true));
        assert_eq!(last.fallback.as_deref(), Some("first_legal"));
    }

    #[test]
    fn scripted_round_cautious_lead_after_passes() {
        let mut controller = GameController::new_with_seed(Some(31415), PlayerPosition::North);
        // Use EasyLegacy for speed; it avoids leading hearts implicitly because hearts are sorted last
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);

        if controller.in_passing_phase() {
            let south_pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller
                .submit_pass(PlayerPosition::South, south_pass)
                .unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }

        while !controller.in_passing_phase()
            && controller.expected_to_play() != PlayerPosition::South
        {
            if controller.autoplay_one(PlayerPosition::South).is_none() {
                break;
            }
        }

        assert_eq!(controller.expected_to_play(), PlayerPosition::South);
        let legal = controller.legal_moves(PlayerPosition::South);
        assert!(!legal.is_empty());
        let has_high_heart = legal
            .iter()
            .any(|card| card.suit == Suit::Hearts && card.rank >= Rank::Queen);

        if has_high_heart {
            let (_, played) = controller.autoplay_one(PlayerPosition::North).unwrap();
            assert_ne!(played.suit, Suit::Hearts);
        }

        while controller.autoplay_one(PlayerPosition::North).is_some() {
            if controller.in_passing_phase() {
                break;
            }
        }
    }
    #[test]
    fn first_ai_play_after_passes_is_two_of_clubs() {
        // Reduced from 1024 to 50 to avoid timeout during coverage
        for seed in 0u64..50 {
            let mut controller = GameController::new_with_seed(Some(seed), PlayerPosition::North);
            controller.set_bot_difficulty(BotDifficulty::EasyLegacy);
            if controller.passing_direction() == PassingDirection::Hold {
                continue;
            }
            let south_pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller
                .submit_pass(PlayerPosition::South, south_pass)
                .unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();

            let two = Card::new(Rank::Two, Suit::Clubs);
            let holder = PlayerPosition::LOOP
                .iter()
                .copied()
                .find(|seat| controller.hand(*seat).contains(&two))
                .expect("two of clubs dealt");
            assert_eq!(
                controller.trick_leader(),
                holder,
                "seed {} leader should hold 2C",
                seed
            );

            let mut first = None;
            loop {
                if controller.in_passing_phase() {
                    break;
                }
                let seat = controller.expected_to_play();
                if seat == PlayerPosition::South {
                    break;
                }
                match controller.autoplay_one(PlayerPosition::South) {
                    Some(play) => {
                        first.get_or_insert(play);
                    }
                    None => break,
                }
            }

            if holder == PlayerPosition::South {
                let legal = controller.legal_moves(PlayerPosition::South);
                assert_eq!(legal.len(), 1, "seed {} south legal count", seed);
                assert_eq!(
                    legal[0],
                    Card::new(Rank::Two, Suit::Clubs),
                    "seed {} south must hold 2C",
                    seed
                );
            } else if let Some((_, card)) = first {
                assert_eq!(
                    card,
                    Card::new(Rank::Two, Suit::Clubs),
                    "seed {} should lead with 2C",
                    seed
                );
            }
        }
    }

    #[test]
    fn moon_commit_then_abort_flow() {
        let mut controller = GameController::new_with_seed(Some(12345), PlayerPosition::South);
        controller.configure_for_test();

        // Hands setup
        let south = vec![
            // Hearts control
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            // Clubs for clean captures
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            // A low diamond to slough
            Card::new(Rank::Two, Suit::Diamonds),
        ];
        let east = vec![
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Diamonds), // later wins clean diamond trick
        ];
        let north = vec![
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
        ];
        let west = vec![
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Four, Suit::Diamonds),
        ];

        let round = {
            use hearts_core::model::hand::Hand;
            use hearts_core::model::round::{RoundPhase, RoundState};
            use hearts_core::model::trick::Trick;
            let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
            hands[PlayerPosition::South.index()] = Hand::with_cards(south);
            hands[PlayerPosition::East.index()] = Hand::with_cards(east);
            hands[PlayerPosition::North.index()] = Hand::with_cards(north);
            hands[PlayerPosition::West.index()] = Hand::with_cards(west);
            // Seed a completed trick to avoid first-trick (2C) restrictions
            let mut seed = Trick::new(PlayerPosition::South);
            seed.play(PlayerPosition::South, Card::new(Rank::Two, Suit::Clubs))
                .unwrap();
            seed.play(PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs))
                .unwrap();
            seed.play(PlayerPosition::North, Card::new(Rank::Four, Suit::Clubs))
                .unwrap();
            seed.play(PlayerPosition::East, Card::new(Rank::Five, Suit::Clubs))
                .unwrap();
            RoundState::from_hands_with_state(
                hands,
                PlayerPosition::South,
                PassingDirection::Hold,
                RoundPhase::Playing,
                Trick::new(PlayerPosition::South),
                vec![seed],
                false,
            )
        };
        controller.set_round_and_scores_for_test(round, [10, 20, 10, 15]);

        // Trick 1 (clubs): South AC wins clean -> only 1 clean trick, must stay Inactive!
        let mut t1 = vec![
            (PlayerPosition::South, Card::new(Rank::Ace, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Seven, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Six, Suit::Clubs)),
        ];
        for _ in 0..4 {
            let seat = controller.expected_to_play();
            let idx = t1
                .iter()
                .position(|(s, _)| *s == seat)
                .expect("seat to play present");
            let (_, card) = t1.remove(idx);
            let legal = controller.legal_moves(seat);
            assert!(legal.contains(&card), "illegal {:?} for {:?}", card, seat);
            controller.play(seat, card).expect("play ok");
        }

        assert_eq!(
            controller.moon_state_for_test(PlayerPosition::South),
            crate::bot::MoonState::Inactive,
            "1 clean trick must NOT mark South Considering or Committed"
        );

        // Trick 2: South KC wins clean -> 2 clean tricks must STILL stay Inactive (never Committed!).
        let mut t2 = vec![
            (PlayerPosition::South, Card::new(Rank::King, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Six, Suit::Clubs)),
            (
                PlayerPosition::North,
                Card::new(Rank::Three, Suit::Diamonds),
            ),
            (PlayerPosition::East, Card::new(Rank::Eight, Suit::Clubs)),
        ];
        for _ in 0..4 {
            let seat = controller.expected_to_play();
            let idx = t2
                .iter()
                .position(|(s, _)| *s == seat)
                .expect("seat to play present");
            let (_, card) = t2.remove(idx);
            let legal = controller.legal_moves(seat);
            assert!(legal.contains(&card), "illegal {:?} for {:?}", card, seat);
            controller.play(seat, card).expect("play ok");
        }

        assert_eq!(
            controller.moon_state_for_test(PlayerPosition::South),
            crate::bot::MoonState::Inactive,
            "2 clean tricks on Trick 2 must NEVER mark South Committed"
        );

        // Trick 3 (diamonds): East wins clean -> South remains Inactive.
        let mut t3 = vec![
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Diamonds)),
            (PlayerPosition::West, Card::new(Rank::Four, Suit::Diamonds)),
            (PlayerPosition::North, Card::new(Rank::Six, Suit::Diamonds)),
            (PlayerPosition::East, Card::new(Rank::Ace, Suit::Diamonds)),
        ];
        for _ in 0..4 {
            let seat = controller.expected_to_play();
            let idx = t3
                .iter()
                .position(|(s, _)| *s == seat)
                .expect("seat to play present");
            let (_, card) = t3.remove(idx);
            let legal = controller.legal_moves(seat);
            assert!(legal.contains(&card), "illegal {:?} for {:?}", card, seat);
            controller.play(seat, card).expect("play ok");
        }

        assert_eq!(
            controller.moon_state_for_test(PlayerPosition::South),
            crate::bot::MoonState::Inactive
        );
    }

    #[test]
    fn autoplay_does_not_leak_private_moon_hand_into_public_tracker() {
        use hearts_core::model::hand::Hand;
        use hearts_core::model::round::{RoundPhase, RoundState};
        use hearts_core::model::trick::Trick;

        let mut controller = GameController::new_with_seed(Some(42), PlayerPosition::North);
        controller.configure_for_test();

        // Give West a monster moon hand (determine_style == AggressiveMoon), 0 penalties played.
        let west_hand = vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
        ];
        let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        hands[PlayerPosition::West.index()] = Hand::with_cards(west_hand);
        hands[PlayerPosition::North.index()] = Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Spades),
        ]);
        hands[PlayerPosition::East.index()] = Hand::with_cards(vec![
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Spades),
        ]);
        hands[PlayerPosition::South.index()] = Hand::with_cards(vec![
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Spades),
        ]);

        let mut seed = Trick::new(PlayerPosition::North);
        seed.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
            .unwrap();
        seed.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
            .unwrap();
        seed.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
            .unwrap();
        seed.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
            .unwrap();

        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            Trick::new(PlayerPosition::West),
            vec![seed],
            false,
        );
        controller.set_round_and_scores_for_test(round, [10, 10, 10, 10]);

        // Verify West's private style IS AggressiveMoon, then let West autoplay one card.
        let ctx_west = controller.bot_context(PlayerPosition::West);
        assert_eq!(
            crate::bot::determine_style(&ctx_west),
            crate::bot::BotStyle::AggressiveMoon
        );
        let played = controller.autoplay_one(PlayerPosition::South);
        assert!(played.is_some());
        // Public tracker MUST NOT leak West's private moon commitment!
        assert_eq!(
            controller.moon_state_for_test(PlayerPosition::West),
            crate::bot::MoonState::Inactive,
            "autoplay must NEVER leak private hand moon intent into public tracker"
        );
    }

    #[test]
    fn restart_round_after_match_over_clears_match_over() {
        let mut controller = GameController::new_with_seed(Some(777), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);
        if controller.in_passing_phase() {
            let pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller.submit_pass(PlayerPosition::South, pass).unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }
        let round = controller.match_state().round().clone();
        controller.set_round_and_scores_for_test(round, [85, 90, 95, 40]);

        while !controller.is_round_ready_for_scoring() {
            let seat = controller.expected_to_play();
            assert!(controller.autoplay_one(seat.next()).is_some());
        }
        assert!(controller.finish_round_if_ready().is_some());
        assert!(controller.match_over());

        controller.restart_round();
        assert!(
            !controller.match_over(),
            "restart_round after match-over must restore pre-round scores and clear match_over"
        );
        assert_eq!(controller.standings(), [85, 90, 95, 40]);
    }

    #[test]
    fn new_from_match_state_reconstructs_last_trick_and_skips_submitted_passes() {
        let mut controller = GameController::new_with_seed(Some(4242), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);
        assert!(controller.in_passing_phase());

        // Submit North's pass, then restore into a fresh GameController via new_from_match_state.
        let north_pass = controller.simple_pass_for(PlayerPosition::North).unwrap();
        controller
            .submit_pass(PlayerPosition::North, north_pass)
            .unwrap();
        let restored_pass = GameController::new_from_match_state(controller.match_state().clone());
        let target = restored_pass
            .passing_direction()
            .target(PlayerPosition::North);
        assert_eq!(
            restored_pass
                .unseen_tracker()
                .known_passed_cards_to(PlayerPosition::North, target)
                .len(),
            3
        );
        // submit_auto_passes_for_others must skip North (already submitted) without error!
        let mut restored_pass = restored_pass;
        let south_pass = restored_pass
            .simple_pass_for(PlayerPosition::South)
            .unwrap();
        restored_pass
            .submit_pass(PlayerPosition::South, south_pass)
            .unwrap();
        restored_pass
            .submit_auto_passes_for_others(PlayerPosition::South)
            .unwrap();
        restored_pass.resolve_passes().unwrap();

        // Play 1 complete trick, then restore and verify `last_trick` is reconstructed.
        for _ in 0..4 {
            let seat = restored_pass.expected_to_play();
            assert!(restored_pass.autoplay_one(seat.next()).is_some());
        }
        let restored_play =
            GameController::new_from_match_state(restored_pass.match_state().clone());
        assert!(
            restored_play.last_trick().is_some(),
            "new_from_match_state must reconstruct last_trick from trick_history"
        );
    }

    #[test]
    fn restart_round_preserves_scores_and_clears_last_trick() {
        let mut controller = GameController::new_with_seed(Some(4242), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);
        if controller.in_passing_phase() {
            let pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller.submit_pass(PlayerPosition::South, pass).unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }
        let round = controller.match_state().round().clone();
        controller.set_round_and_scores_for_test(round, [12, 24, 36, 48]);

        // Play one complete trick so last_trick is populated.
        for _ in 0..4 {
            let seat = controller.expected_to_play();
            assert!(controller.autoplay_one(seat.next()).is_some());
        }
        assert!(controller.last_trick().is_some());

        controller.restart_round();
        assert_eq!(
            controller.standings(),
            [12, 24, 36, 48],
            "restart_round must preserve existing match scores"
        );
        assert!(
            controller.last_trick().is_none(),
            "restart_round must clear last_trick"
        );
    }

    #[test]
    fn finish_round_if_ready_clears_last_trick_and_is_idempotent() {
        let mut controller = GameController::new_with_seed(Some(777), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);
        if controller.in_passing_phase() {
            let pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller.submit_pass(PlayerPosition::South, pass).unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }
        let round = controller.match_state().round().clone();
        controller.set_round_and_scores_for_test(round, [85, 90, 95, 40]);

        while !controller.is_round_ready_for_scoring() {
            let seat = controller.expected_to_play();
            assert!(controller.autoplay_one(seat.next()).is_some());
        }
        assert!(controller.last_trick().is_some());

        let first = controller.finish_round_if_ready();
        assert!(first.is_some());
        assert!(controller.last_trick().is_none());
        let scores_after = controller.standings();

        let second = controller.finish_round_if_ready();
        assert_eq!(second, first);
        assert_eq!(controller.standings(), scores_after);
    }

    #[test]
    fn restart_round_after_restoring_finished_match_snapshot_restores_pre_round_scores() {
        let mut controller = GameController::new_with_seed(Some(777), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);
        if controller.in_passing_phase() {
            let pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller.submit_pass(PlayerPosition::South, pass).unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }
        let pre_scores = [85, 90, 95, 40];
        let round = controller.match_state().round().clone();
        controller.set_round_and_scores_for_test(round, pre_scores);

        while !controller.is_round_ready_for_scoring() {
            let seat = controller.expected_to_play();
            assert!(controller.autoplay_one(seat.next()).is_some());
        }
        assert!(controller.finish_round_if_ready().is_some());
        assert!(controller.match_over());

        let snap =
            hearts_core::game::serialization::MatchSnapshot::capture_full(controller.match_state());
        // 1. Explicit round_start_scores path.
        let mut restored =
            GameController::new_from_match_state(snap.clone().try_restore_full().unwrap());
        assert!(restored.match_over());
        restored.restart_round();
        assert!(!restored.match_over());
        assert_eq!(restored.standings(), pre_scores);

        // 2. Legacy snapshot lacking round_start_scores derives pre-round scores.
        let mut legacy = snap;
        legacy.round_start_scores = None;
        let mut legacy_ctrl =
            GameController::new_from_match_state(legacy.try_restore_full().unwrap());
        assert!(legacy_ctrl.match_over());
        legacy_ctrl.restart_round();
        assert!(!legacy_ctrl.match_over());
        assert_eq!(legacy_ctrl.standings(), pre_scores);
    }

    #[test]
    fn easy_legacy_explain_and_playing_phase_auto_pass_guard() {
        let mut controller = GameController::new_with_seed(Some(42), PlayerPosition::North);
        controller.set_bot_difficulty(BotDifficulty::EasyLegacy);
        if controller.in_passing_phase() {
            let pass = controller.simple_pass_for(PlayerPosition::South).unwrap();
            controller.submit_pass(PlayerPosition::South, pass).unwrap();
            controller
                .submit_auto_passes_for_others(PlayerPosition::South)
                .unwrap();
            controller.resolve_passes().unwrap();
        }

        // Calling submit_auto_passes_for_others outside Passing must fail fast.
        assert!(matches!(
            controller.submit_auto_passes_for_others(PlayerPosition::South),
            Err(hearts_core::model::passing::PassingError::NotInPassingPhase)
        ));

        // Play Trick-1 lead so next seat has multiple legal cards.
        let leader = controller.expected_to_play();
        let lead_card = controller.legal_moves(leader)[0];
        controller.play(leader, lead_card).unwrap();

        let next = controller.expected_to_play();
        let legal = controller.legal_moves(next);
        let explained = controller.explain_candidates_for(next);
        assert_eq!(explained.len(), legal.len());
        assert_eq!(explained[0].0, legal[0]);
        assert!(explained.windows(2).all(|w| w[0].1 > w[1].1));
    }

    #[test]
    fn moon_shooter_with_12_hearts_at_trick_9_is_not_aborted() {
        let mut tracker = crate::bot::UnseenTracker::new();
        let scores = hearts_core::model::score::ScoreBoard::new();
        // 36 cards played (Trick 9 complete), North holds 12 hearts (QS still unplayed), others 0.
        let totals = [12, 0, 0, 0];
        let tricks_won = [6, 1, 1, 1];
        let high_wins = [4, 0, 0, 0];
        GameController::update_moon_states_step(
            &mut tracker,
            &scores,
            totals,
            tricks_won,
            high_wins,
            36,
            PlayerPosition::North,
            2,
        );
        assert_eq!(
            tracker.moon_state(PlayerPosition::North),
            crate::bot::MoonState::Committed
        );
    }

    #[test]
    fn new_from_match_state_synthetic_mid_round_heart_lead_does_not_fabricate_voids() {
        use hearts_core::game::match_state::MatchState;
        use hearts_core::model::hand::Hand;
        use hearts_core::model::round::{RoundPhase, RoundState};
        use hearts_core::model::trick::Trick;

        // Synthetic mid-round position (no trick_history, hearts_broken == true)
        // where North already led 5H while still holding non-heart cards.
        let mut current = Trick::new(PlayerPosition::North);
        current
            .play(PlayerPosition::North, Card::new(Rank::Five, Suit::Hearts))
            .unwrap();
        let hands = [
            Hand::with_cards(vec![
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Spades),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Five, Suit::Clubs),
                Card::new(Rank::Five, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Spades),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Seven, Suit::Hearts),
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Six, Suit::Spades),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Spades),
            ]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current,
            Vec::new(),
            true,
        );
        let mut ms = MatchState::with_seed_round_direction(
            1,
            4,
            PassingDirection::Hold,
            PlayerPosition::North,
        );
        ms.set_round(round);

        let mut controller = GameController::new_from_match_state(ms);
        assert!(controller.trick_started_hearts_broken);

        // Complete the trick so note_trick_completion_with_pre_broken runs.
        controller
            .play(PlayerPosition::East, Card::new(Rank::Six, Suit::Hearts))
            .unwrap();
        controller
            .play(PlayerPosition::South, Card::new(Rank::Seven, Suit::Hearts))
            .unwrap();
        controller
            .play(PlayerPosition::West, Card::new(Rank::Eight, Suit::Hearts))
            .unwrap();

        let ctx = controller.bot_context(PlayerPosition::South);
        for suit in [Suit::Clubs, Suit::Diamonds, Suit::Spades] {
            assert!(
                !ctx.tracker.is_void(PlayerPosition::North, suit),
                "North must not be marked falsely void in {suit:?}"
            );
        }
    }
}
