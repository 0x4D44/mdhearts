use hearts_app::bot::{
    BotDifficulty, BotStyle, DecisionLimit, MoonState, PlayPlanner, PlayPlannerHard,
    determine_style,
    search::{self, ContParts, Stats},
};
use hearts_app::controller::{GameController, ThinkConfig, TimeoutFallback};
use hearts_core::game::serialization::MatchSnapshot;
use hearts_core::model::card::Card;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::PlayOutcome;
use hearts_core::model::suit::Suit;
use serde::Serialize;
use std::collections::HashSet;
use std::time::Duration;
use wasm_bindgen::prelude::*;
use web_time::Instant;

fn seat_name(pos: PlayerPosition) -> &'static str {
    match pos {
        PlayerPosition::North => "north",
        PlayerPosition::East => "east",
        PlayerPosition::South => "south",
        PlayerPosition::West => "west",
    }
}

fn parse_seat(s: &str) -> Result<PlayerPosition, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "n" | "north" => Ok(PlayerPosition::North),
        "e" | "east" => Ok(PlayerPosition::East),
        "s" | "south" => Ok(PlayerPosition::South),
        "w" | "west" => Ok(PlayerPosition::West),
        other => Err(format!("invalid seat: {other}")),
    }
}

fn difficulty_name(diff: BotDifficulty) -> &'static str {
    match diff {
        BotDifficulty::EasyLegacy => "easy",
        BotDifficulty::NormalHeuristic => "normal",
        BotDifficulty::FutureHard => "hard",
        BotDifficulty::SearchLookahead => "search",
    }
}

fn parse_difficulty(s: &str) -> Result<BotDifficulty, String> {
    match s.trim().to_ascii_lowercase().as_str() {
        "easy" | "legacy" => Ok(BotDifficulty::EasyLegacy),
        "normal" | "heuristic" | "default" => Ok(BotDifficulty::NormalHeuristic),
        "hard" | "future" | "future_hard" => Ok(BotDifficulty::FutureHard),
        "search" | "lookahead" | "search_lookahead" => Ok(BotDifficulty::SearchLookahead),
        other => Err(format!("invalid difficulty: {other}")),
    }
}

fn style_name(style: BotStyle) -> &'static str {
    match style {
        BotStyle::Cautious => "cautious",
        BotStyle::AggressiveMoon => "aggressive_moon",
        BotStyle::HuntLeader => "hunt_leader",
    }
}

fn moon_state_name(ms: MoonState) -> &'static str {
    match ms {
        MoonState::Inactive => "inactive",
        MoonState::Considering => "considering",
        MoonState::Committed => "committed",
    }
}

fn suit_name(suit: Suit) -> &'static str {
    match suit {
        Suit::Clubs => "clubs",
        Suit::Diamonds => "diamonds",
        Suit::Spades => "spades",
        Suit::Hearts => "hearts",
    }
}

fn parse_card(code: &str) -> Result<Card, String> {
    let raw = code.trim().to_ascii_uppercase();
    let mut chars = raw.chars();
    let Some(suit_char) = chars.next_back() else {
        return Err(format!("invalid card code: {code}"));
    };
    let rank_str = chars.as_str();
    if rank_str.is_empty() {
        return Err(format!("invalid card code: {code}"));
    }
    let rank = match rank_str {
        "2" => Rank::Two,
        "3" => Rank::Three,
        "4" => Rank::Four,
        "5" => Rank::Five,
        "6" => Rank::Six,
        "7" => Rank::Seven,
        "8" => Rank::Eight,
        "9" => Rank::Nine,
        "10" | "T" => Rank::Ten,
        "J" => Rank::Jack,
        "Q" => Rank::Queen,
        "K" => Rank::King,
        "A" => Rank::Ace,
        _ => return Err(format!("invalid card rank in {code}")),
    };
    let suit = match suit_char {
        'C' => Suit::Clubs,
        'D' => Suit::Diamonds,
        'S' => Suit::Spades,
        'H' => Suit::Hearts,
        _ => return Err(format!("invalid card suit in {code}")),
    };
    Ok(Card::new(rank, suit))
}

fn sort_cards(cards: &mut [Card]) {
    cards.sort_by_key(|c| (c.suit as u8, c.rank.value()));
}

#[derive(Debug, Clone, Serialize)]
struct SeatMap<T> {
    north: T,
    east: T,
    south: T,
    west: T,
}

impl<T> SeatMap<T> {
    fn from_fn<F: FnMut(PlayerPosition) -> T>(mut f: F) -> Self {
        Self {
            north: f(PlayerPosition::North),
            east: f(PlayerPosition::East),
            south: f(PlayerPosition::South),
            west: f(PlayerPosition::West),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct TrickPlayDto {
    seat: &'static str,
    card: String,
}

#[derive(Debug, Clone, Serialize)]
struct TrickSummaryDto {
    winner: &'static str,
    plays: Vec<TrickPlayDto>,
    penalties: u8,
}

#[derive(Debug, Clone, Serialize)]
struct BeliefDto {
    qs_risk: f32,
    moon_likelihood: f32,
    entropy: f32,
}

#[derive(Debug, Clone, Serialize)]
struct TrackerDto {
    unseen_count: usize,
    voids: SeatMap<Vec<&'static str>>,
    moon_states: SeatMap<&'static str>,
    beliefs: SeatMap<BeliefDto>,
}

#[derive(Debug, Clone, Serialize)]
struct ContPartsDto {
    feed: i32,
    self_capture: i32,
    next_start: i32,
    next_probe: i32,
    qs_risk: i32,
    ctrl_hearts: i32,
    ctrl_handoff: i32,
    moon_relief: i32,
    capped_delta: i32,
}

impl From<ContParts> for ContPartsDto {
    fn from(p: ContParts) -> Self {
        Self {
            feed: p.feed,
            self_capture: p.self_capture,
            next_start: p.next_start,
            next_probe: p.next_probe,
            qs_risk: p.qs_risk,
            ctrl_hearts: p.ctrl_hearts,
            ctrl_handoff: p.ctrl_handoff,
            moon_relief: p.moon_relief,
            capped_delta: p.capped_delta,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct CandidateDto {
    card: String,
    base_score: i32,
    total_score: i32,
    parts: Option<ContPartsDto>,
}

#[derive(Debug, Clone, Serialize)]
struct SearchStatsDto {
    scanned: usize,
    elapsed_ms: u32,
    scanned_phase_a: usize,
    scanned_phase_b: usize,
    scanned_phase_c: usize,
    leverage_score: u8,
    tier: String,
    utilization: u8,
    depth2_samples: usize,
    next3_tiny_hits: usize,
    endgame_dp_hits: usize,
    planner_nudge_hits: usize,
}

impl From<Stats> for SearchStatsDto {
    fn from(s: Stats) -> Self {
        Self {
            scanned: s.scanned,
            elapsed_ms: s.elapsed_ms,
            scanned_phase_a: s.scanned_phase_a,
            scanned_phase_b: s.scanned_phase_b,
            scanned_phase_c: s.scanned_phase_c,
            leverage_score: s.leverage_score,
            tier: format!("{:?}", s.tier),
            utilization: s.utilization,
            depth2_samples: s.depth2_samples,
            next3_tiny_hits: s.next3_tiny_hits,
            endgame_dp_hits: s.endgame_dp_hits,
            planner_nudge_hits: s.planner_nudge_hits,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ExplainDto {
    seat: &'static str,
    difficulty: &'static str,
    style: &'static str,
    chosen: Option<String>,
    elapsed_ms: u32,
    candidates: Vec<CandidateDto>,
    stats: Option<SearchStatsDto>,
}

#[derive(Debug, Clone, Serialize)]
struct RoundScoreRow {
    round_number: u32,
    deltas: [u32; 4],
    totals: [u32; 4],
    moon_shooter: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
struct EngineStateDto {
    seed: String,
    round_number: u32,
    passing_direction: String,
    phase: &'static str,
    hearts_broken: bool,
    expected_to_play: &'static str,
    trick_leader: &'static str,
    trick_number: usize,
    human_seat: Option<&'static str>,
    seat_difficulties: SeatMap<&'static str>,
    think_limit_ms: u32,
    hands: SeatMap<Vec<String>>,
    legal_moves: Vec<String>,
    current_trick: Vec<TrickPlayDto>,
    last_trick: Option<TrickSummaryDto>,
    penalties_this_round: [u8; 4],
    tricks_won_this_round: [u8; 4],
    standings: [u32; 4],
    round_history: Vec<RoundScoreRow>,
    match_over: bool,
    match_winner: Option<&'static str>,
    pass_submitted: SeatMap<bool>,
    pass_received: Option<Vec<String>>,
    tracker: TrackerDto,
    last_bot_explain: Option<ExplainDto>,
}

#[derive(Debug, Clone, Serialize)]
struct PlayResultDto {
    seat: &'static str,
    card: String,
    trick_completed: bool,
    trick_winner: Option<&'static str>,
    trick_penalties: u8,
    round_ready: bool,
    explain: Option<ExplainDto>,
    state: EngineStateDto,
}

#[derive(Debug, Clone, Serialize)]
struct WeightsDto {
    normal: String,
    hard: String,
}

#[wasm_bindgen]
pub struct HeartsEngine {
    controller: GameController,
    seat_difficulties: [BotDifficulty; 4],
    human_seat: Option<PlayerPosition>,
    last_bot_explain: Option<ExplainDto>,
    pass_received: Option<Vec<String>>,
    round_history: Vec<RoundScoreRow>,
}

impl HeartsEngine {
    fn build_controller(seed: Option<u64>, difficulty: BotDifficulty) -> GameController {
        let mut ctrl = GameController::new_with_seed(seed, PlayerPosition::South);
        ctrl.set_bot_difficulty(difficulty);
        ctrl.set_think_config(ThinkConfig {
            max_duration: Duration::from_millis(1500),
            fallback: TimeoutFallback::HeuristicBest,
        });
        ctrl
    }

    fn compute_explain(
        &self,
        seat: PlayerPosition,
        difficulty: BotDifficulty,
        chosen: Option<Card>,
    ) -> ExplainDto {
        self.compute_explain_and_choice(seat, difficulty, chosen).1
    }

    /// Runs ONE unified evaluation for `seat` at `difficulty` (respecting `think_config`) and
    /// returns `(chosen_card, ExplainDto)` with live `search::last_stats()` so `step_bot_internal`
    /// never runs two separate searches per move and `explain.chosen` always matches the played card.
    fn compute_explain_and_choice(
        &self,
        seat: PlayerPosition,
        difficulty: BotDifficulty,
        chosen_override: Option<Card>,
    ) -> (Option<Card>, ExplainDto) {
        let start = Instant::now();
        let legal = self.controller.legal_moves(seat);
        let base_ctx = self.controller.bot_context(seat);
        let ctx = hearts_app::bot::BotContext::new(
            seat,
            base_ctx.round,
            base_ctx.scores,
            base_ctx.passing_direction,
            base_ctx.tracker,
            difficulty,
        );
        let style = determine_style(&ctx);

        let decision_limit =
            self.controller
                .think_config()
                .limit_millis()
                .map(|ms| DecisionLimit {
                    deadline: Some(start + Duration::from_millis(ms as u64)),
                    cancel: None,
                });

        let (chosen_card, candidates, stats): (
            Option<Card>,
            Vec<CandidateDto>,
            Option<SearchStatsDto>,
        ) = match difficulty {
            BotDifficulty::EasyLegacy => {
                let pick = legal.first().copied();
                let cands = legal
                    .iter()
                    .enumerate()
                    .map(|(i, c)| CandidateDto {
                        card: c.to_string(),
                        base_score: -(i as i32),
                        total_score: -(i as i32),
                        parts: None,
                    })
                    .collect();
                (pick, cands, None)
            }
            BotDifficulty::NormalHeuristic => {
                let mut pairs = PlayPlanner::explain_candidates(&legal, &ctx);
                pairs.sort_by_key(|a| std::cmp::Reverse(a.1));
                let pick = pairs.first().map(|(c, _)| *c);
                let cands = pairs
                    .into_iter()
                    .map(|(c, score)| CandidateDto {
                        card: c.to_string(),
                        base_score: score,
                        total_score: score,
                        parts: None,
                    })
                    .collect();
                (pick, cands, None)
            }
            BotDifficulty::FutureHard | BotDifficulty::SearchLookahead => {
                if legal.is_empty() {
                    (None, Vec::new(), None)
                } else {
                    let mut rows = PlayPlannerHard::explain_candidates_verbose_parts_with_limit(
                        &legal,
                        &ctx,
                        decision_limit.as_ref(),
                    );
                    if rows.is_empty() {
                        let mut pairs = PlayPlanner::explain_candidates(&legal, &ctx);
                        pairs.sort_by_key(|a| std::cmp::Reverse(a.1));
                        let pick = pairs
                            .first()
                            .map(|(c, _)| *c)
                            .or_else(|| legal.first().copied());
                        let cands = pairs
                            .into_iter()
                            .map(|(c, score)| CandidateDto {
                                card: c.to_string(),
                                base_score: score,
                                total_score: score,
                                parts: None,
                            })
                            .collect();
                        (pick, cands, None)
                    } else {
                        rows.sort_by_key(|a| std::cmp::Reverse(a.3));
                        let pick = rows
                            .first()
                            .map(|(c, _, _, _)| *c)
                            .or_else(|| legal.first().copied());
                        let cands = rows
                            .into_iter()
                            .map(|(c, base, parts, total)| CandidateDto {
                                card: c.to_string(),
                                base_score: base,
                                total_score: total,
                                parts: Some(parts.into()),
                            })
                            .collect();
                        let st = search::last_stats().map(SearchStatsDto::from);
                        (pick, cands, st)
                    }
                }
            }
        };

        let final_chosen = chosen_override.or(chosen_card);
        let elapsed_ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let chosen_str = final_chosen
            .map(|c| c.to_string())
            .or_else(|| candidates.first().map(|c| c.card.clone()));

        let dto = ExplainDto {
            seat: seat_name(seat),
            difficulty: difficulty_name(difficulty),
            style: style_name(style),
            chosen: chosen_str,
            elapsed_ms,
            candidates,
            stats,
        };
        (final_chosen, dto)
    }

    fn build_state_dto(&self) -> EngineStateDto {
        let phase = if self.controller.match_over() {
            "match_over"
        } else if self.controller.is_round_ready_for_scoring() {
            "round_over"
        } else if self.controller.in_passing_phase() {
            "passing"
        } else {
            "playing"
        };

        let expected = self.controller.expected_to_play();
        let mut legal = if phase == "playing" {
            self.controller.legal_moves(expected)
        } else {
            Vec::new()
        };
        sort_cards(&mut legal);

        let hands = SeatMap::from_fn(|seat| {
            let mut h = self.controller.hand(seat);
            sort_cards(&mut h);
            h.into_iter().map(|c| c.to_string()).collect()
        });

        let current_trick = self
            .controller
            .trick_plays()
            .into_iter()
            .map(|(s, c)| TrickPlayDto {
                seat: seat_name(s),
                card: c.to_string(),
            })
            .collect();

        let last_trick = self.controller.last_trick().map(|lt| {
            let penalties: u8 = lt.plays.iter().map(|(_, c)| c.penalty_value()).sum();
            TrickSummaryDto {
                winner: seat_name(lt.winner),
                plays: lt
                    .plays
                    .iter()
                    .map(|(s, c)| TrickPlayDto {
                        seat: seat_name(*s),
                        card: c.to_string(),
                    })
                    .collect(),
                penalties,
            }
        });

        let tracker_ref = self.controller.unseen_tracker();
        let tracker = TrackerDto {
            unseen_count: tracker_ref.unseen_count(),
            voids: SeatMap::from_fn(|seat| {
                Suit::ALL
                    .iter()
                    .copied()
                    .filter(|&suit| tracker_ref.is_void(seat, suit))
                    .map(suit_name)
                    .collect()
            }),
            moon_states: SeatMap::from_fn(|seat| moon_state_name(tracker_ref.moon_state(seat))),
            beliefs: SeatMap::from_fn(|seat| {
                let b = tracker_ref.belief_state(seat);
                BeliefDto {
                    qs_risk: b.queen_spades_risk(),
                    moon_likelihood: b.moon_likelihood(),
                    entropy: b.entropy(),
                }
            }),
        };

        let round = self.controller.match_state().round();
        let trick_number = if phase == "passing" {
            0
        } else {
            (round.trick_history().len() + 1).min(13)
        };
        let pass_submitted = match round.phase() {
            hearts_core::model::round::RoundPhase::Passing(ps) => {
                SeatMap::from_fn(|seat| ps.submissions()[seat.index()].is_some())
            }
            hearts_core::model::round::RoundPhase::Playing => SeatMap::from_fn(|_| false),
        };

        EngineStateDto {
            seed: self.controller.seed().to_string(),
            round_number: self.controller.round_number(),
            passing_direction: self.controller.passing_direction().as_str().to_string(),
            phase,
            hearts_broken: self.controller.hearts_broken(),
            expected_to_play: seat_name(expected),
            trick_leader: seat_name(self.controller.trick_leader()),
            trick_number,
            human_seat: self.human_seat.map(seat_name),
            seat_difficulties: SeatMap::from_fn(|s| {
                difficulty_name(self.seat_difficulties[s.index()])
            }),
            think_limit_ms: self.controller.think_config().limit_millis().unwrap_or(0),
            hands,
            legal_moves: legal.into_iter().map(|c| c.to_string()).collect(),
            current_trick,
            last_trick,
            penalties_this_round: self.controller.penalties_this_round(),
            tricks_won_this_round: self.controller.tricks_won_this_round(),
            standings: self.controller.standings(),
            round_history: self.round_history.clone(),
            match_over: self.controller.match_over(),
            match_winner: self.controller.match_winner().map(seat_name),
            pass_submitted,
            pass_received: self.pass_received.clone(),
            tracker,
            last_bot_explain: self.last_bot_explain.clone(),
        }
    }

    fn parse_pass_cards(cards_json: &str) -> Result<[Card; 3], String> {
        let codes: Vec<String> =
            serde_json::from_str(cards_json).map_err(|e| format!("invalid cards json: {e}"))?;
        if codes.len() != 3 {
            return Err(format!("expected 3 cards to pass, got {}", codes.len()));
        }
        let c0 = parse_card(&codes[0])?;
        let c1 = parse_card(&codes[1])?;
        let c2 = parse_card(&codes[2])?;
        Ok([c0, c1, c2])
    }

    fn new_internal(seed: Option<u64>, difficulty: BotDifficulty) -> Self {
        Self {
            controller: Self::build_controller(seed, difficulty),
            seat_difficulties: [difficulty; 4],
            human_seat: Some(PlayerPosition::South),
            last_bot_explain: None,
            pass_received: None,
            round_history: Vec::new(),
        }
    }

    fn pass_all_except(&mut self, except: Option<PlayerPosition>) -> Result<(), String> {
        let already_submitted = match self.controller.match_state().round().phase() {
            hearts_core::model::round::RoundPhase::Passing(ps) => *ps.submissions(),
            hearts_core::model::round::RoundPhase::Playing => [None; 4],
        };
        for seat in PlayerPosition::LOOP {
            if Some(seat) == except || already_submitted[seat.index()].is_some() {
                continue;
            }
            self.controller
                .set_bot_difficulty(self.seat_difficulties[seat.index()]);
            let cards = self
                .controller
                .simple_pass_for(seat)
                .ok_or_else(|| format!("could not compute pass for {}", seat_name(seat)))?;
            self.controller
                .submit_pass(seat, cards)
                .map_err(|e| format!("pass failed for {}: {e:?}", seat_name(seat)))?;
        }
        Ok(())
    }

    fn submit_pass_internal(&mut self, cards_json: &str) -> Result<EngineStateDto, String> {
        if !self.controller.in_passing_phase() {
            return Err("not in passing phase".to_string());
        }
        let human = self.human_seat.unwrap_or(PlayerPosition::South);
        let cards = Self::parse_pass_cards(cards_json)?;
        let before_hand: HashSet<Card> = self.controller.hand(human).into_iter().collect();

        self.controller
            .submit_pass(human, cards)
            .map_err(|e| format!("human pass rejected: {e:?}"))?;
        self.pass_all_except(Some(human))?;
        self.controller
            .resolve_passes()
            .map_err(|e| format!("resolve_passes failed: {e:?}"))?;

        let after_hand = self.controller.hand(human);
        let mut received: Vec<Card> = after_hand
            .into_iter()
            .filter(|c| !before_hand.contains(c))
            .collect();
        sort_cards(&mut received);
        self.pass_received = Some(received.into_iter().map(|c| c.to_string()).collect());
        self.last_bot_explain = None;
        Ok(self.build_state_dto())
    }

    fn auto_pass_all_internal(&mut self) -> Result<EngineStateDto, String> {
        if !self.controller.in_passing_phase() {
            return Err("not in passing phase".to_string());
        }
        let tracked = self.human_seat;
        let before_hand: HashSet<Card> = tracked
            .map(|h| self.controller.hand(h).into_iter().collect())
            .unwrap_or_default();
        self.pass_all_except(None)?;
        self.controller
            .resolve_passes()
            .map_err(|e| format!("resolve_passes failed: {e:?}"))?;
        if let Some(h) = tracked {
            let mut received: Vec<Card> = self
                .controller
                .hand(h)
                .into_iter()
                .filter(|c| !before_hand.contains(c))
                .collect();
            sort_cards(&mut received);
            self.pass_received = Some(received.into_iter().map(|c| c.to_string()).collect());
        } else {
            self.pass_received = None;
        }
        self.last_bot_explain = None;
        Ok(self.build_state_dto())
    }

    fn play_card_internal(&mut self, card_code: &str) -> Result<PlayResultDto, String> {
        if self.controller.in_passing_phase() {
            return Err("cannot play during passing phase".to_string());
        }
        if self.controller.is_round_ready_for_scoring() || self.controller.match_over() {
            return Err("round is over".to_string());
        }
        let seat = self.controller.expected_to_play();
        let card = parse_card(card_code)?;
        self.pass_received = None;
        let outcome = self
            .controller
            .play(seat, card)
            .map_err(|e| format!("illegal play {card}: {e:?}"))?;
        let (trick_completed, trick_winner, trick_penalties) = match outcome {
            PlayOutcome::TrickCompleted { winner, penalties } => {
                (true, Some(seat_name(winner)), penalties)
            }
            PlayOutcome::Played => (false, None, 0),
        };
        let round_ready = self.controller.is_round_ready_for_scoring();
        Ok(PlayResultDto {
            seat: seat_name(seat),
            card: card.to_string(),
            trick_completed,
            trick_winner,
            trick_penalties,
            round_ready,
            explain: None,
            state: self.build_state_dto(),
        })
    }

    fn step_bot_internal(&mut self) -> Result<PlayResultDto, String> {
        if self.controller.in_passing_phase() {
            return Err("cannot step bot during passing phase".to_string());
        }
        if self.controller.is_round_ready_for_scoring() || self.controller.match_over() {
            return Err("round is over".to_string());
        }
        let seat = self.controller.expected_to_play();
        let diff = self.seat_difficulties[seat.index()];
        self.controller.set_bot_difficulty(diff);
        self.pass_received = None;

        // Single unified search: computes move, candidate scores, and live search stats in one pass.
        let (chosen_card, explain) = self.compute_explain_and_choice(seat, diff, None);
        let played_card = chosen_card.ok_or_else(|| "bot had no legal move".to_string())?;

        let outcome = self
            .controller
            .play(seat, played_card)
            .map_err(|e| format!("bot play {played_card} failed: {e:?}"))?;

        self.last_bot_explain = Some(explain.clone());

        let (trick_completed, trick_winner, trick_penalties) = match outcome {
            PlayOutcome::TrickCompleted { winner, penalties } => {
                (true, Some(seat_name(winner)), penalties)
            }
            PlayOutcome::Played => (false, None, 0),
        };

        let round_ready = self.controller.is_round_ready_for_scoring();
        Ok(PlayResultDto {
            seat: seat_name(seat),
            card: played_card.to_string(),
            trick_completed,
            trick_winner,
            trick_penalties,
            round_ready,
            explain: Some(explain),
            state: self.build_state_dto(),
        })
    }

    fn finish_round_internal(&mut self) -> EngineStateDto {
        if self.controller.is_round_ready_for_scoring() && !self.controller.match_over() {
            let round_number = self.controller.round_number();
            let before = self.controller.standings();
            let raw_pens = self.controller.penalties_this_round();
            let moon_shooter = PlayerPosition::LOOP
                .iter()
                .copied()
                .find(|&p| raw_pens[p.index()] == 26)
                .map(seat_name);
            let _ = self.controller.finish_round_if_ready();
            let after = self.controller.standings();
            let deltas = [
                after[0].saturating_sub(before[0]),
                after[1].saturating_sub(before[1]),
                after[2].saturating_sub(before[2]),
                after[3].saturating_sub(before[3]),
            ];
            self.round_history.push(RoundScoreRow {
                round_number,
                deltas,
                totals: after,
                moon_shooter,
            });
            self.pass_received = None;
            self.last_bot_explain = None;
        }
        self.build_state_dto()
    }

    fn new_match_internal(
        &mut self,
        seed: Option<u64>,
        difficulty: BotDifficulty,
    ) -> EngineStateDto {
        let think_config = self.controller.think_config();
        let mut ctrl = Self::build_controller(seed, difficulty);
        ctrl.set_think_config(think_config);
        self.controller = ctrl;
        self.seat_difficulties = [difficulty; 4];
        self.last_bot_explain = None;
        self.pass_received = None;
        self.round_history.clear();
        self.build_state_dto()
    }

    fn restart_round_internal(&mut self) -> EngineStateDto {
        let was_match_over = self.controller.match_over();
        let round_num = self.controller.round_number();
        self.controller.restart_round();
        if was_match_over
            && self
                .round_history
                .last()
                .is_some_and(|row| row.round_number == round_num)
        {
            self.round_history.pop();
        }
        if self.controller.match_over() {
            let seed = self.controller.seed();
            let seat_diffs = self.seat_difficulties;
            let think_config = self.controller.think_config();
            let mut ctrl = Self::build_controller(Some(seed), seat_diffs[0]);
            ctrl.set_think_config(think_config);
            self.controller = ctrl;
            self.seat_difficulties = seat_diffs;
            self.round_history.clear();
        }
        self.last_bot_explain = None;
        self.pass_received = None;
        self.build_state_dto()
    }

    fn import_snapshot_internal(&mut self, json: &str) -> Result<EngineStateDto, String> {
        let snap: MatchSnapshot =
            serde_json::from_str(json).map_err(|e| format!("invalid snapshot: {e}"))?;
        let state = snap.try_restore_full()?;
        let diff = self.seat_difficulties[0];
        let mut ctrl = GameController::new_from_match_state(state);
        ctrl.set_bot_difficulty(diff);
        ctrl.set_think_config(self.controller.think_config());
        self.controller = ctrl;
        self.last_bot_explain = None;
        self.pass_received = None;
        self.round_history.clear();
        Ok(self.build_state_dto())
    }
}

#[wasm_bindgen]
impl HeartsEngine {
    #[wasm_bindgen(constructor)]
    pub fn new(seed: Option<u64>, difficulty: &str) -> Result<HeartsEngine, JsValue> {
        console_error_panic_hook::set_once();
        let diff = parse_difficulty(difficulty).map_err(|e| JsValue::from_str(&e))?;
        Ok(Self::new_internal(seed, diff))
    }

    pub fn new_match(&mut self, seed: Option<u64>, difficulty: &str) -> Result<String, JsValue> {
        let diff = parse_difficulty(difficulty).map_err(|e| JsValue::from_str(&e))?;
        let state = self.new_match_internal(seed, diff);
        Ok(serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string()))
    }

    pub fn restart_round(&mut self) -> String {
        let state = self.restart_round_internal();
        serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn set_difficulty(&mut self, difficulty: &str) -> Result<String, JsValue> {
        let diff = parse_difficulty(difficulty).map_err(|e| JsValue::from_str(&e))?;
        self.seat_difficulties = [diff; 4];
        self.controller.set_bot_difficulty(diff);
        Ok(self.state_json())
    }

    pub fn set_seat_difficulty(&mut self, seat: &str, difficulty: &str) -> Result<String, JsValue> {
        let pos = parse_seat(seat).map_err(|e| JsValue::from_str(&e))?;
        let diff = parse_difficulty(difficulty).map_err(|e| JsValue::from_str(&e))?;
        self.seat_difficulties[pos.index()] = diff;
        Ok(self.state_json())
    }

    pub fn set_human_seat(&mut self, seat: Option<String>) -> Result<String, JsValue> {
        self.human_seat = match seat {
            Some(s) if !s.trim().is_empty() && !s.eq_ignore_ascii_case("none") => {
                Some(parse_seat(&s).map_err(|e| JsValue::from_str(&e))?)
            }
            _ => None,
        };
        Ok(self.state_json())
    }

    pub fn set_think_limit_ms(&mut self, ms: u32) -> String {
        self.controller.set_think_config(ThinkConfig {
            max_duration: Duration::from_millis(ms as u64),
            fallback: TimeoutFallback::HeuristicBest,
        });
        self.state_json()
    }

    pub fn state_json(&self) -> String {
        serde_json::to_string(&self.build_state_dto()).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn suggest_pass(&mut self, seat: &str) -> Result<String, JsValue> {
        let pos = parse_seat(seat).map_err(|e| JsValue::from_str(&e))?;
        self.controller
            .set_bot_difficulty(self.seat_difficulties[pos.index()]);
        let cards = self
            .controller
            .simple_pass_for(pos)
            .ok_or_else(|| JsValue::from_str("no pass suggestion available"))?;
        let list: Vec<String> = cards.iter().map(|c| c.to_string()).collect();
        Ok(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()))
    }

    pub fn submit_pass(&mut self, cards_json: &str) -> Result<String, JsValue> {
        let state = self
            .submit_pass_internal(cards_json)
            .map_err(|e| JsValue::from_str(&e))?;
        Ok(serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string()))
    }

    pub fn auto_pass_all(&mut self) -> Result<String, JsValue> {
        let state = self
            .auto_pass_all_internal()
            .map_err(|e| JsValue::from_str(&e))?;
        Ok(serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string()))
    }

    pub fn play_card(&mut self, card_code: &str) -> Result<String, JsValue> {
        let res = self
            .play_card_internal(card_code)
            .map_err(|e| JsValue::from_str(&e))?;
        Ok(serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_string()))
    }

    pub fn step_bot(&mut self) -> Result<String, JsValue> {
        let res = self
            .step_bot_internal()
            .map_err(|e| JsValue::from_str(&e))?;
        Ok(serde_json::to_string(&res).unwrap_or_else(|_| "{}".to_string()))
    }

    pub fn finish_round(&mut self) -> String {
        let state = self.finish_round_internal();
        serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn explain_seat(
        &self,
        seat: &str,
        difficulty_override: Option<String>,
    ) -> Result<String, JsValue> {
        let pos = parse_seat(seat).map_err(|e| JsValue::from_str(&e))?;
        let diff = match difficulty_override {
            Some(s) if !s.trim().is_empty() => {
                parse_difficulty(&s).map_err(|e| JsValue::from_str(&e))?
            }
            _ => self.seat_difficulties[pos.index()],
        };
        let dto = self.compute_explain(pos, diff, None);
        Ok(serde_json::to_string(&dto).unwrap_or_else(|_| "{}".to_string()))
    }

    pub fn export_snapshot(&self) -> String {
        let snap = MatchSnapshot::capture_full(self.controller.match_state());
        serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn import_snapshot(&mut self, json: &str) -> Result<String, JsValue> {
        let state = self
            .import_snapshot_internal(json)
            .map_err(|e| JsValue::from_str(&e))?;
        Ok(serde_json::to_string(&state).unwrap_or_else(|_| "{}".to_string()))
    }

    pub fn weights_info(&self) -> String {
        let dto = WeightsDto {
            normal: hearts_app::bot::debug_weights_string(),
            hard: hearts_app::bot::debug_hard_weights_string(),
        };
        serde_json::to_string(&dto).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Helper for passing direction display (keeps PassingDirection imported if needed).
#[allow(dead_code)]
fn _passing_dir_label(dir: PassingDirection) -> &'static str {
    dir.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::game::serialization::RoundPhaseSnapshot;

    #[test]
    fn full_round_autoplay_works_for_all_difficulties() {
        for diff in [
            BotDifficulty::EasyLegacy,
            BotDifficulty::NormalHeuristic,
            BotDifficulty::FutureHard,
            BotDifficulty::SearchLookahead,
        ] {
            let mut engine = HeartsEngine::new_internal(Some(42), diff);
            let st = engine.build_state_dto();
            assert_eq!(st.phase, "passing");
            assert_eq!(st.trick_number, 0);
            let st = engine.auto_pass_all_internal().expect("auto pass");
            assert_eq!(st.phase, "playing");
            assert_eq!(st.trick_number, 1);

            let mut plays = 0;
            while !engine.controller.is_round_ready_for_scoring() {
                let res = engine.step_bot_internal().expect("bot step");
                let expl = res.explain.expect("explain present");
                assert_eq!(expl.chosen.as_deref(), Some(res.card.as_str()));
                if matches!(
                    diff,
                    BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
                ) {
                    assert!(
                        expl.stats.is_some(),
                        "expected live search stats for {:?}",
                        diff
                    );
                }
                plays += 1;
                assert!(plays <= 52);
            }
            assert_eq!(plays, 52);
            let after = engine.finish_round_internal();
            assert_eq!(after.round_history.len(), 1);
            assert_eq!(after.round_number, 2);
        }
    }

    #[test]
    fn snapshot_roundtrip_preserves_seed_and_scores() {
        let mut engine = HeartsEngine::new_internal(Some(1234), BotDifficulty::NormalHeuristic);
        engine.auto_pass_all_internal().unwrap();
        engine.step_bot_internal().unwrap();
        let snap = engine.export_snapshot();
        let mut restored = HeartsEngine::new_internal(Some(9999), BotDifficulty::NormalHeuristic);
        restored.import_snapshot_internal(&snap).unwrap();
        assert_eq!(restored.controller.seed(), 1234);
        assert_eq!(restored.controller.trick_plays().len(), 1);
    }

    #[test]
    fn parse_card_rejects_multibyte_utf8_without_panicking() {
        assert!(parse_card("Q♠").is_err());
        assert!(parse_card("♠").is_err());
        assert!(parse_card("♥2").is_err());
        assert!(parse_card("").is_err());
        assert_eq!(
            parse_card("10H").unwrap(),
            Card::new(Rank::Ten, Suit::Hearts)
        );
        assert_eq!(
            parse_card("ts").unwrap(),
            Card::new(Rank::Ten, Suit::Spades)
        );
    }

    #[test]
    fn finish_round_is_idempotent_at_match_end() {
        let mut engine = HeartsEngine::new_internal(Some(77), BotDifficulty::EasyLegacy);
        // Set scores high enough that the very first completed round ends the match (>= 100)
        // with a unique leader (avoids Hearts tie-at-min continuation).
        let mut snap: MatchSnapshot = serde_json::from_str(&engine.export_snapshot()).unwrap();
        snap.scores = [90, 95, 96, 97];
        snap.round_start_scores = Some([90, 95, 96, 97]);
        engine
            .import_snapshot_internal(&serde_json::to_string(&snap).unwrap())
            .unwrap();

        engine.auto_pass_all_internal().unwrap();
        while !engine.controller.is_round_ready_for_scoring() {
            engine.step_bot_internal().unwrap();
        }

        let first = engine.finish_round_internal();
        assert!(first.match_over);
        assert_eq!(first.phase, "match_over");
        assert_eq!(first.round_history.len(), 1);

        // Calling finish_round a second time must be a no-op (no double-scoring or duplicate row).
        let second = engine.finish_round_internal();
        assert!(second.match_over);
        assert_eq!(second.standings, first.standings);
        assert_eq!(second.round_history.len(), 1);
    }

    #[test]
    fn new_match_preserves_think_limit_ms() {
        let mut engine = HeartsEngine::new_internal(Some(10), BotDifficulty::NormalHeuristic);
        engine.set_think_limit_ms(420);
        assert_eq!(engine.build_state_dto().think_limit_ms, 420);

        let st = engine.new_match_internal(Some(20), BotDifficulty::FutureHard);
        assert_eq!(st.think_limit_ms, 420);
        assert_eq!(st.seed, "20");
    }

    #[test]
    fn import_snapshot_rejects_malformed_inputs_and_clears_history() {
        let mut engine = HeartsEngine::new_internal(Some(55), BotDifficulty::EasyLegacy);
        engine.auto_pass_all_internal().unwrap();
        while !engine.controller.is_round_ready_for_scoring() {
            engine.step_bot_internal().unwrap();
        }
        engine.finish_round_internal();
        assert_eq!(engine.build_state_dto().round_history.len(), 1);

        // Capture a valid snapshot as baseline for corruption tests.
        let valid_json = engine.export_snapshot();
        let base_snap: MatchSnapshot = serde_json::from_str(&valid_json).unwrap();

        // 1. Multi-byte UTF-8 card code in hand.
        let mut bad_utf8 = base_snap.clone();
        bad_utf8.round.as_mut().unwrap().hands[0][0] = "Q♠".to_string();
        assert!(
            engine
                .import_snapshot_internal(&serde_json::to_string(&bad_utf8).unwrap())
                .is_err()
        );

        // 2. Duplicate card across hands.
        let mut dup_card = base_snap.clone();
        let first_card = dup_card.round.as_ref().unwrap().hands[0][0].clone();
        dup_card.round.as_mut().unwrap().hands[1][0] = first_card;
        assert!(
            engine
                .import_snapshot_internal(&serde_json::to_string(&dup_card).unwrap())
                .is_err()
        );

        // 3. Hold direction while in Passing phase.
        let mut bad_hold = base_snap.clone();
        bad_hold.passing_direction = "Hold".to_string();
        bad_hold.round.as_mut().unwrap().phase = RoundPhaseSnapshot::Passing {
            submissions: Box::new([None, None, None, None]),
        };
        assert!(
            engine
                .import_snapshot_internal(&serde_json::to_string(&bad_hold).unwrap())
                .is_err()
        );

        // 4. Huge round_number that would hang RNG fast-forward.
        let mut huge_round = base_snap.clone();
        huge_round.round_number = 999_999_999;
        assert!(
            engine
                .import_snapshot_internal(&serde_json::to_string(&huge_round).unwrap())
                .is_err()
        );

        // 5. Invalid passing submission card (would panic on unwrap in restore_full).
        let mut bad_sub = base_snap.clone();
        bad_sub.passing_direction = "Left".to_string();
        bad_sub.round.as_mut().unwrap().phase = RoundPhaseSnapshot::Passing {
            submissions: Box::new([
                Some(["BAD".to_string(), "2C".to_string(), "3C".to_string()]),
                None,
                None,
                None,
            ]),
        };
        assert!(
            engine
                .import_snapshot_internal(&serde_json::to_string(&bad_sub).unwrap())
                .is_err()
        );

        // History is still intact after rejected imports, and cleared on valid import.
        assert_eq!(engine.build_state_dto().round_history.len(), 1);
        let imported = engine.import_snapshot_internal(&valid_json).unwrap();
        assert!(imported.round_history.is_empty());
    }

    #[test]
    fn import_partial_pass_snapshot_completes_passing_cleanly() {
        let mut source = HeartsEngine::new_internal(Some(321), BotDifficulty::NormalHeuristic);
        // Submit pass for North only, then export snapshot.
        let north_pass = source
            .controller
            .simple_pass_for(PlayerPosition::North)
            .expect("north pass");
        source
            .controller
            .submit_pass(PlayerPosition::North, north_pass)
            .expect("north submit");
        let snap_json = source.export_snapshot();

        // 1. Human submits South pass on imported partial-pass snapshot.
        let mut engine_human =
            HeartsEngine::new_internal(Some(999), BotDifficulty::NormalHeuristic);
        let st = engine_human.import_snapshot_internal(&snap_json).unwrap();
        assert_eq!(st.phase, "passing");
        let south_pass = engine_human
            .controller
            .simple_pass_for(PlayerPosition::South)
            .unwrap();
        let south_json =
            serde_json::to_string(&south_pass.iter().map(|c| c.to_string()).collect::<Vec<_>>())
                .unwrap();
        let after = engine_human.submit_pass_internal(&south_json).unwrap();
        assert_eq!(after.phase, "playing");

        // 2. Auto-pass all on imported partial-pass snapshot also completes cleanly.
        let mut engine_auto = HeartsEngine::new_internal(Some(999), BotDifficulty::NormalHeuristic);
        engine_auto.import_snapshot_internal(&snap_json).unwrap();
        let after_auto = engine_auto.auto_pass_all_internal().unwrap();
        assert_eq!(after_auto.phase, "playing");
    }

    #[test]
    fn restart_round_after_match_over_resets_cleanly() {
        let mut engine = HeartsEngine::new_internal(Some(88), BotDifficulty::EasyLegacy);
        let mut snap: MatchSnapshot = serde_json::from_str(&engine.export_snapshot()).unwrap();
        snap.scores = [90, 95, 96, 97];
        snap.round_start_scores = Some([90, 95, 96, 97]);
        engine
            .import_snapshot_internal(&serde_json::to_string(&snap).unwrap())
            .unwrap();
        engine.auto_pass_all_internal().unwrap();
        while !engine.controller.is_round_ready_for_scoring() {
            engine.step_bot_internal().unwrap();
        }
        let ended = engine.finish_round_internal();
        assert_eq!(ended.phase, "match_over");
        assert_eq!(ended.round_history.len(), 1);

        // Restarting after match_over replays the final round with pre-round scores and pops the row.
        let restarted = engine.restart_round_internal();
        assert!(!restarted.match_over);
        assert_eq!(restarted.phase, "passing");
        assert_eq!(restarted.seed, "88");
        assert_eq!(restarted.standings, [90, 95, 96, 97]);
        assert!(restarted.round_history.is_empty());

        // Replaying the final round after restart yields a single round_history row (no duplicate).
        engine.auto_pass_all_internal().unwrap();
        while !engine.controller.is_round_ready_for_scoring() {
            engine.step_bot_internal().unwrap();
        }
        let re_ended = engine.finish_round_internal();
        assert_eq!(re_ended.phase, "match_over");
        assert_eq!(re_ended.round_history.len(), 1);
    }

    #[test]
    fn partial_pass_snapshot_exposes_pass_submitted_for_south() {
        let mut source = HeartsEngine::new_internal(Some(654), BotDifficulty::NormalHeuristic);
        let south_pass = source
            .controller
            .simple_pass_for(PlayerPosition::South)
            .expect("south pass");
        source
            .controller
            .submit_pass(PlayerPosition::South, south_pass)
            .expect("south submit");
        let snap_json = source.export_snapshot();

        let mut restored = HeartsEngine::new_internal(Some(1), BotDifficulty::NormalHeuristic);
        let st = restored.import_snapshot_internal(&snap_json).unwrap();
        assert_eq!(st.phase, "passing");
        assert!(st.pass_submitted.south);
        assert!(!st.pass_submitted.north);
        assert!(!st.pass_submitted.east);
        assert!(!st.pass_submitted.west);

        let after = restored.auto_pass_all_internal().unwrap();
        assert_eq!(after.phase, "playing");
        assert!(!after.pass_submitted.south);
        assert!(!after.pass_submitted.north);
        assert!(!after.pass_submitted.east);
        assert!(!after.pass_submitted.west);
        assert_eq!(after.pass_received.as_ref().map(Vec::len), Some(3));
    }
}
