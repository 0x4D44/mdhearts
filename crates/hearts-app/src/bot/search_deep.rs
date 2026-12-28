// Whole-Trick Bitmask PIMC Search Engine
//
// Replaces the legacy cloning/cheating DeepSearch with a fast, 100% fair,
// zero-allocation bitmask Perfect Information Monte Carlo (PIMC) search:
// - Samples K belief-consistent opponent worlds via `tracker.sample_world`
//   (Common Random Numbers: same K worlds evaluate every legal root move).
// - Deterministic RNG seed derived strictly from public round state + our own hand.
// - Hands off endgame positions (<= 6 cards for Hard, <= 7 for Search) directly to the
//   exact bitmask double-dummy `EndgameSolver`, with clean fallback if time/node capped.
// - Never stops mid-trick: every searched trick completes all 4 plays so trick winners
//   and penalty transfers are observed accurately.
// - Sharp bitmask Hearts opponent policy + calibrated centipoint leaf evaluator
//   (`1 penalty pt = -100`) + subtle PlayPlanner tie-breaker.

pub use super::endgame::match_win_prob;
use super::endgame::{
    ACE_OF_SPADES_BIT, AS_MASK, BitState, EndgameSolver, HEARTS_MASK, KING_OF_SPADES_BIT, KS_MASK,
    MatchEvalContext, PENALTY_MASK, QS_MASK, QUEEN_OF_SPADES_BIT, SUIT_MASKS, TWO_OF_CLUBS_MASK,
    apply_moon_scoring, card_to_bit, cards_to_mask, equivalence_reps_for_alive, hand_to_mask,
    highest_bit, is_deterministic_mode, lowest_bit, match_leverage_bp_per_pt, public_position_seed,
    root_equivalence_reps, should_use_exact_endgame, tracker_known_voids, utility_for_seat,
    warm_up_met,
};
use super::nn_eval::{PlayEval, belief_net, play_net};
use super::{
    BotContext, BotDifficulty, DecisionLimit, PlayPlanner, PlayPlannerHard, card_sort_key,
};
use hearts_core::model::card::Card;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::suit::Suit;
use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use std::cell::RefCell;
use std::sync::atomic::Ordering;
use web_time::Instant;

// ============================================================================
// Public Result Type
// ============================================================================

#[derive(Debug, Clone)]
pub struct DeepSearchResult {
    pub best_move: Card,
    pub candidate_scores: Vec<(Card, i32)>,
    pub nodes_searched: usize,
    pub worlds_sampled: usize,
    pub depth_reached: u8,
    pub elapsed_ms: u32,
    pub used_endgame_solver: bool,
    pub tt_hits: usize,
}

// ============================================================================
// Configuration Helpers
// ============================================================================

/// Check if unified bitmask PIMC search is enabled (default: true).
pub(crate) fn deep_search_enabled() -> bool {
    std::env::var("MDH_SEARCH_DEEPER_ENABLED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on"))
        .unwrap_or(true)
}

/// Rollout depth parameter (kept for MDH_SEARCH_MAX_DEPTH compatibility; full-round rollout
/// always plays all remaining tricks to trick 13 so there is zero horizon truncation).
fn target_trick_depth(ctx: &BotContext<'_>) -> u8 {
    if let Ok(raw) = std::env::var("MDH_SEARCH_MAX_DEPTH")
        && let Ok(v) = raw.trim().parse::<u8>()
    {
        return v.clamp(1, 13);
    }
    ctx.hand().len().min(13) as u8
}

/// Number of PIMC worlds to sample (Common Random Numbers across all root moves).
fn pimc_world_count(ctx: &BotContext<'_>) -> usize {
    if let Ok(raw) = std::env::var("MDH_SEARCH_BELIEF_SAMPLES")
        && let Ok(v) = raw.trim().parse::<usize>()
    {
        return v.clamp(1, 256);
    }
    match ctx.difficulty {
        BotDifficulty::SearchLookahead => 80,
        _ => 40,
    }
}

/// Extra stage-2 CRN worlds evaluated on the top deduplicated root contenders:
/// - `SearchLookahead`: 144 tactical-arm IS 2-trick CRN worlds (160 at 6-card non-Max^n)
/// - `FutureHard`: 48 fast 1-arm Policy CRN worlds on up to 3 close unique equivalence classes
fn pimc_refine_world_count(ctx: &BotContext<'_>) -> usize {
    if std::env::var_os("MDH_SEARCH_BELIEF_SAMPLES").is_some() {
        return 0;
    }
    match ctx.difficulty {
        BotDifficulty::SearchLookahead => {
            if ctx.hand().len() == 6 {
                160
            } else {
                144
            }
        }
        BotDifficulty::FutureHard => 48,
        _ => 0,
    }
}

/// Default wall-clock cap per move in milliseconds (shared with `search.rs` telemetry).
pub(crate) fn difficulty_time_cap_ms(ctx: &BotContext<'_>) -> u32 {
    if let Ok(raw) = std::env::var("MDH_SEARCH_TIME_MS")
        && let Ok(v) = raw.trim().parse::<u32>()
    {
        return v.clamp(5, 10_000);
    }
    if matches!(ctx.difficulty, BotDifficulty::FutureHard)
        && let Ok(raw) = std::env::var("MDH_HARD_TIME_CAP_MS")
        && let Ok(v) = raw.trim().parse::<u32>()
    {
        return v.clamp(5, 10_000);
    }
    match ctx.difficulty {
        BotDifficulty::SearchLookahead => 150,
        _ => 40,
    }
}

/// Runtime-tunable neural PlayNet integration config, parsed once per search move.
#[derive(Clone, Copy, Debug)]
struct NnPlayConfig {
    /// Blend weight `λ ∈ [0.0, 1.0]` for `nn_leaf_utility` at SO-ISMCTS / FutureHard Stage-2 leaves
    /// (`0.0` = pure rollout, `1.0` = pure NN leaf, `(0, 1)` = variance-reduced hybrid blend).
    leaf_weight: f32,
    /// Prior weight `w ∈ [0.0, 1.0]` for `PlayNet` policy priors at internal IS nodes.
    policy_weight: f32,
    /// Optional Stage-2 SO-ISMCTS descent budget override (`MDH_NN_PLAY_ITERS`).
    iters_override: Option<usize>,
}

impl NnPlayConfig {
    fn from_env() -> Self {
        let leaf_weight = std::env::var("MDH_NN_PLAY_LEAF_WEIGHT")
            .ok()
            .and_then(|raw| {
                let s = raw.trim().to_ascii_lowercase();
                if s == "off" || s == "false" {
                    Some(0.0)
                } else {
                    s.parse::<f32>().ok().filter(|v| v.is_finite())
                }
            })
            .unwrap_or(0.15)
            .clamp(0.0, 1.0);

        let policy_weight = std::env::var("MDH_NN_PLAY_POLICY")
            .ok()
            .and_then(|raw| {
                let s = raw.trim().to_ascii_lowercase();
                match s.as_str() {
                    "0" | "false" | "off" => Some(0.0),
                    "1" | "true" | "on" => Some(1.0),
                    _ => s.parse::<f32>().ok().filter(|v| v.is_finite()),
                }
            })
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);

        let iters_override = std::env::var("MDH_NN_PLAY_ITERS")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .map(|v| v.clamp(64, 16_000));

        Self {
            leaf_weight,
            policy_weight,
            iters_override,
        }
    }

    #[inline]
    fn any_enabled(&self) -> bool {
        self.leaf_weight > 0.0 || self.policy_weight > 0.0
    }
}

/// Calibrate `PlayNet` moon probability output.
///
/// `PlayNet` v2 is trained with unweighted moon BCE (`w_pos = 1.0, w_neg = 1.0`), so its
/// sigmoid outputs are directly calibrated probabilities (identity clamped to `[0.0, 1.0]`).
#[inline]
pub fn calibrate_playnet_moon_prob(p_hat: f32) -> f32 {
    p_hat.clamp(0.0, 1.0)
}

/// Analytical Shoot-the-Moon + Match Equity utility for `root_seat` from a calibrated `PlayEval`
/// `ev` and public round/trick/scoreboard state.
///
/// - Terminal states (`rem_pts == 0`) return exact `apply_moon_scoring` + MET even mid-trick.
/// - Remaining penalty predictions are normalized to conserve `rem_pts`.
/// - Moon probabilities are strictly gated to `0.0` for any seat whose moon is mathematically
///   dead (another seat already scored, `penalties[s] + rem_pts < 26`, or `s` already played on
///   a dirty trick without winning it).
/// - Round 1 (`base_scores == [0; 4]`): returns `round(-E_eff * 100.0)` centipoints.
/// - Match rounds: smooth sub-point MET utility blended with exact moon-flip utilities.
#[allow(clippy::too_many_arguments)]
pub fn nn_leaf_utility_from_eval(
    penalties: [u8; 4],
    rem_pts: u8,
    trick_len: u8,
    trick_pts: u8,
    trick_winner: u8,
    trick_played_mask: u8,
    root_seat: u8,
    base_scores: [u32; 4],
    ev: &PlayEval,
) -> i32 {
    let root = (root_seat & 3) as usize;
    let is_match = (base_scores[0] | base_scores[1] | base_scores[2] | base_scores[3]) != 0;

    if rem_pts == 0 {
        let eff = apply_moon_scoring(penalties);
        if !is_match {
            return -(eff[root] as i32) * 100;
        }
        let final_scores = [
            base_scores[0].saturating_add(eff[0] as u32),
            base_scores[1].saturating_add(eff[1] as u32),
            base_scores[2].saturating_add(eff[2] as u32),
            base_scores[3].saturating_add(eff[3] as u32),
        ];
        let win_bp = (match_win_prob(final_scores, root_seat) * 10_000.0).round() as i32;
        return win_bp - (eff[root] as i32) * 2;
    }

    let rem_pts_f = rem_pts as f32;
    let mut rem_abs = [0.0f32; 4];
    let mut p_moon_abs = [0.0f32; 4];
    let mut rem_sum = 0.0f32;

    for rel in 0..4usize {
        let abs = (root + rel) & 3;
        let r = ev.rem_pen_rel[rel].clamp(0.0, rem_pts_f);
        rem_abs[abs] = r;
        rem_sum += r;
        p_moon_abs[abs] = ev.moon_prob_rel[rel].clamp(0.0, 1.0);
    }

    // Enforce exact conservation of remaining penalty points across all 4 seats.
    if rem_pts_f > 0.0 {
        if rem_sum > 1e-4 {
            let scale = rem_pts_f / rem_sum;
            for r in &mut rem_abs {
                *r *= scale;
            }
        } else {
            rem_abs = [rem_pts_f * 0.25; 4];
        }
    } else {
        rem_abs = [0.0; 4];
    }

    // Strictly zero out p_moon[s] whenever moon is mathematically dead for seat `s`.
    for s in 0..4usize {
        let other_scored = penalties.iter().enumerate().any(|(k, &p)| k != s && p > 0);
        let cannot_reach_26 = (penalties[s] as u16) + (rem_pts as u16) < 26;
        let lost_dirty_trick = trick_len > 0
            && trick_pts > 0
            && (trick_played_mask & (1u8 << s)) != 0
            && trick_winner != s as u8;
        if other_scored || cannot_reach_26 || lost_dirty_trick {
            p_moon_abs[s] = 0.0;
        }
    }

    let mut sum_p_moon: f32 = p_moon_abs.iter().sum();
    if sum_p_moon > 1.0 {
        let inv = 1.0 / sum_p_moon;
        for p in &mut p_moon_abs {
            *p *= inv;
        }
        sum_p_moon = 1.0;
    }
    if is_match {
        sum_p_moon = 0.0;
        for p in &mut p_moon_abs {
            if *p <= 0.001 {
                *p = 0.0;
            } else {
                sum_p_moon += *p;
            }
        }
    }
    let p_no_moon = (1.0 - sum_p_moon).max(0.0);

    // Recover conditional no-moon expected remaining penalties with strict conservation
    // (`sum(cond_rem) == rem_pts_f`, zero phantom penalty points):
    // E[raw[s]] = 26 * p_moon[s] + (1 - sum_p_moon) * (penalties[s] + E[rem[s] | no_moon]).
    let mut cond_rem = [0.0f32; 4];
    if rem_pts_f > 0.0 {
        let mut cond_rem_sum = 0.0f32;
        for s in 0..4usize {
            let pen_s = penalties[s] as f32;
            let raw_s = pen_s + rem_abs[s];
            let cr = if p_no_moon > 1e-3 {
                ((raw_s - 26.0 * p_moon_abs[s]) / p_no_moon - pen_s).clamp(0.0, rem_pts_f)
            } else {
                rem_abs[s].clamp(0.0, rem_pts_f)
            };
            cond_rem[s] = cr;
            cond_rem_sum += cr;
        }
        if cond_rem_sum > 1e-4 {
            let scale = rem_pts_f / cond_rem_sum;
            for cr in &mut cond_rem {
                *cr *= scale;
            }
        } else {
            cond_rem = [rem_pts_f * 0.25; 4];
        }
    }
    let mut cond_no_moon = [0.0f32; 4];
    for s in 0..4usize {
        cond_no_moon[s] = ((penalties[s] as f32) + cond_rem[s]).min(26.0);
    }

    if !is_match {
        let opp_moon_sum: f32 = (0..4usize)
            .filter(|&j| j != root)
            .map(|j| p_moon_abs[j])
            .sum();
        let e_eff = (p_no_moon * cond_no_moon[root] + opp_moon_sum * 26.0).clamp(0.0, 26.0);
        return (-e_eff * 100.0).round() as i32;
    }

    // Match rounds: smooth sub-point MET interpolation for no-moon outcome
    let mut base_int = [0u32; 4];
    let mut frac = [0.0f32; 4];
    for s in 0..4usize {
        let fl = cond_no_moon[s].floor();
        base_int[s] = base_scores[s].saturating_add(fl as u32);
        frac[s] = cond_no_moon[s] - fl;
    }
    let p0 = match_win_prob(base_int, root_seat);
    let mut p_interp = p0;
    for s in 0..4usize {
        if frac[s] > 1e-4 {
            let mut bumped = base_int;
            bumped[s] = bumped[s].saturating_add(1);
            let p1 = match_win_prob(bumped, root_seat);
            p_interp += frac[s] * (p1 - p0);
        }
    }
    let u_nomoon = p_interp.clamp(0.0, 1.0) * 10_000.0 - 2.0 * cond_no_moon[root];

    let mut total_u = p_no_moon * u_nomoon;
    for (j, &pj) in p_moon_abs.iter().enumerate() {
        if pj > 0.0 {
            let mut moon_scores = base_scores;
            for (s, sc) in moon_scores.iter_mut().enumerate() {
                if s != j {
                    *sc = sc.saturating_add(26);
                }
            }
            let eff_root = if j == root { 0.0f32 } else { 26.0f32 };
            let u_moon = match_win_prob(moon_scores, root_seat) * 10_000.0 - 2.0 * eff_root;
            total_u += pj * u_moon;
        }
    }
    total_u.round() as i32
}

/// True when `state` is on a match round where remaining penalty points can still push at least
/// one seat across the 99 -> 100 bust discontinuity, causing Jensen bias in `MET(base + E[raw])`.
#[inline]
fn is_bust_cliff_leaf(state: &BitState, mctx: &MatchEvalContext) -> bool {
    if !mctx.is_match_round() {
        return false;
    }
    let rem_pts = state.remaining_penalty_points() as u32;
    let max_cur = (0..4usize)
        .map(|i| mctx.base_scores[i].saturating_add(state.penalties[i] as u32))
        .max()
        .unwrap_or(0);
    max_cur.saturating_add(rem_pts.min(25)) >= 100
}

/// Non-peeking neural leaf utility directly from a `BitState` for `root_seat`.
/// Terminal states (`all_hands_mask == 0` or `rem_pts == 0`) always return
/// exact `utility_for_seat(apply_moon_scoring(state.penalties), root_seat, mctx)`.
#[inline]
pub(crate) fn nn_leaf_utility(state: &BitState, root_seat: u8, mctx: &MatchEvalContext) -> i32 {
    let rem_pts = state.remaining_penalty_points();
    if state.all_hands_mask() == 0 || rem_pts == 0 {
        return utility_for_seat(apply_moon_scoring(state.penalties), root_seat, mctx);
    }
    let mut ev = play_net().eval_value_bit_state(state, root_seat, mctx);
    for p in &mut ev.moon_prob_rel {
        *p = calibrate_playnet_moon_prob(*p);
    }
    let mut trick_played_mask = 0u8;
    for &(s, _) in state.trick_cards.iter().take(state.trick_len as usize) {
        trick_played_mask |= 1u8 << (s & 3);
    }
    nn_leaf_utility_from_eval(
        state.penalties,
        rem_pts,
        state.trick_len,
        state.trick_pts,
        state.trick_winner,
        trick_played_mask,
        root_seat,
        mctx.base_scores,
        &ev,
    )
}

/// Public strictly non-peeking wrapper evaluating `nn_leaf_utility` from a `BotContext`.
pub fn nn_leaf_utility_for_ctx(ctx: &BotContext<'_>) -> i32 {
    let mctx = MatchEvalContext::from_ctx(ctx);
    warm_up_met(&mctx);
    let mut hands = [0u64; 4];
    for seat in PlayerPosition::LOOP {
        hands[seat.index()] = hand_to_mask(ctx.round.hand(seat));
    }
    let state =
        BitState::from_masks_round_and_voids(hands, ctx.round, tracker_known_voids(ctx.tracker));
    nn_leaf_utility(&state, ctx.seat.index() as u8, &mctx)
}

// ============================================================================
// Fast Bitmask Opponent Policy (zero allocation, live-rank & void aware)
// ============================================================================

/// Count cards in `other_suit` strictly higher and strictly lower than `bit`.
/// Equivalence-invariant: any two cards with no live intervening card produce identical counts.
#[inline]
fn higher_lower_out(other_suit: u64, bit: u8) -> (u32, u32) {
    let below_mask = (1u64 << bit) - 1;
    let lower_out = (other_suit & below_mask).count_ones();
    let higher_out = (other_suit & !(below_mask | (1u64 << bit))).count_ones();
    (higher_out, lower_out)
}

/// Count `(live_top_wins, dead_cards)` in `my_hand`:
/// - `live_top_wins`: cards in suits opponents STILL hold (`other != 0`) that beat every opponent card.
/// - `dead_cards`: cards in suits where all opponents are already void (`other == 0`).
///
/// Separating dead suits prevents low dead cards (e.g. `{2♣, 3♣, 2♦, 3♦}`) from falsely triggering
/// `we_shooting = true` when we do not control the lead or cannot run the table!
#[inline]
fn count_top_winners(my_hand: u64, other_hands: u64) -> (u32, u32) {
    let mut live_wins = 0u32;
    let mut dead_cards = 0u32;
    for &sm in &SUIT_MASKS {
        let mine = my_hand & sm;
        if mine == 0 {
            continue;
        }
        let other = other_hands & sm;
        if other == 0 {
            dead_cards += mine.count_ones();
        } else {
            let opp_hi = highest_bit(other);
            let above_opp = mine & !(((1u64 << opp_hi) - 1) | (1u64 << opp_hi));
            live_wins += above_opp.count_ones();
        }
    }
    (live_wins, dead_cards)
}

#[inline]
fn seat_played_in_trick(state: &BitState, target: u8) -> bool {
    state
        .trick_cards
        .iter()
        .take(state.trick_len as usize)
        .any(|&(s, _)| s == target)
}

/// Pick the highest-danger card across suits in `mask` using live `(lower_out, higher_out)`
/// and short-suit void preference (equivalence-invariant).
#[inline]
fn highest_danger_across_suits(mask: u64, other_hands: u64) -> u8 {
    let mut best_bit = lowest_bit(mask);
    let mut best_key = i32::MIN;
    for &suit_mask in &SUIT_MASKS {
        let s = mask & suit_mask;
        if s == 0 {
            continue;
        }
        let hi = highest_bit(s);
        let cnt = s.count_ones() as i32;
        let other_suit = other_hands & suit_mask;
        let key = if other_suit == 0 {
            // Dead suit: still mildly desirable to clear short dead suits
            12 + (6 - cnt.min(6)) * 6
        } else {
            let (higher_out, lower_out) = higher_lower_out(other_suit, hi);
            (lower_out as i32) * 12 - (higher_out as i32) * 5 + (6 - cnt.min(6)) * 6
        };
        if key > best_key {
            best_key = key;
            best_bit = hi;
        }
    }
    best_bit
}

/// Pick the lowest-danger card across suits in `mask` using live `(lower_out, higher_out)`
/// (equivalence-invariant).
#[inline]
fn lowest_danger_across_suits(mask: u64, other_hands: u64) -> u8 {
    let mut best_bit = lowest_bit(mask);
    let mut best_key = i32::MAX;
    for &suit_mask in &SUIT_MASKS {
        let s = mask & suit_mask;
        if s == 0 {
            continue;
        }
        let lo = lowest_bit(s);
        let other_suit = other_hands & suit_mask;
        let key = if other_suit == 0 {
            -10
        } else {
            let (higher_out, lower_out) = higher_lower_out(other_suit, lo);
            (lower_out as i32) * 10 - (higher_out as i32) * 3
        };
        if key < best_key {
            best_key = key;
            best_bit = lo;
        }
    }
    best_bit
}

/// Returns `true` iff letting `shooter` successfully shoot the moon (+26 to every other seat)
/// clinches a near-certain match victory (`>= 0.99` win prob) for `seat`.
#[inline]
fn shooter_moon_clinches_for_seat(mctx: &MatchEvalContext, shooter: u8, seat: u8) -> bool {
    if !mctx.is_match_round() || shooter == seat {
        return false;
    }
    let mut moon_scores = mctx.base_scores;
    for (i, sc) in moon_scores.iter_mut().enumerate() {
        if i != shooter as usize {
            *sc = sc.saturating_add(26);
        }
    }
    match_win_prob(moon_scores, seat) >= 0.99
}

/// Returns `true` iff winning the current trick with `play_bit` leaves `seat` with stranded
/// high cards (or Q♠ / high hearts) and NO safe low exit card to lead next.
#[inline]
fn leaves_stranded_high_without_exit(
    rem_after_win: u64,
    other_hands: u64,
    hearts_broken: bool,
) -> bool {
    let mut has_safe_exit = false;
    let mut has_stranded_high = false;
    let heart_lead_ok = hearts_broken || (rem_after_win & !HEARTS_MASK) == 0;
    for (suit, &sm) in SUIT_MASKS.iter().enumerate() {
        let rem_s = rem_after_win & sm;
        if rem_s == 0 {
            continue;
        }
        let other_s = other_hands & sm;
        let lo_r = lowest_bit(rem_s);
        let (lo_hi, lo_lo) = higher_lower_out(other_s, lo_r);
        if other_s != 0 && lo_hi > 0 && lo_lo <= 1 && (suit != 3 || (lo_lo == 0 && heart_lead_ok)) {
            has_safe_exit = true;
        }
        if other_s == 0 || lo_hi == 0 || (suit == 3 && lo_lo > 0) || (rem_s & QS_MASK) != 0 {
            has_stranded_high = true;
        }
    }
    !has_safe_exit && has_stranded_high
}

#[inline]
fn choose_policy_card(state: &BitState, seat: u8, legal: u64, mctx: &MatchEvalContext) -> u8 {
    if legal.count_ones() <= 1 {
        return lowest_bit(legal);
    }

    let my_hand = state.hands[seat as usize];
    let my_cnt = my_hand.count_ones();
    let other_hands = state.all_hands_mask() & !my_hand;
    let qs_in_other = (other_hands & QS_MASK) != 0;

    // Detect moon state from exact round penalties in this world (+ root style prior + hand bosses)
    let mut sole_taker: Option<u8> = None;
    let mut takers = 0u8;
    for (i, &p) in state.penalties.iter().enumerate() {
        if p > 0 {
            takers += 1;
            sole_taker = Some(i as u8);
        }
    }

    // If an opponent is already winning a dirty trick and `seat` cannot follow higher in
    // `lead_suit`, OR `seat` is void in `lead_suit` and forced to slough a penalty card onto an
    // opponent's winning trick, an opponent is guaranteed to take >= 1 point -> moon is DEAD!
    let moon_dead_this_trick = if state.trick_len > 0 && state.trick_winner != seat {
        let lead_suit = state.trick_lead_suit;
        let follow = legal & SUIT_MASKS[lead_suit as usize];
        if state.trick_pts > 0 {
            let win_bit = lead_suit * 13 + state.trick_win_rank;
            let follow_above = follow & !(((1u64 << win_bit) - 1) | (1u64 << win_bit));
            follow_above == 0
        } else {
            follow == 0 && (legal & !PENALTY_MASK) == 0
        }
    } else {
        false
    };

    // Allow strong hands (including opponents!) to play an aggressive moon line when:
    // - `self_moon_seat` is active and still has genuine live-winner control (aborting collapsed
    //   attempts with 0 live winners, or only 1 live winner in midgame, to avoid suicide!), OR
    // - sole taker at >= 8 pts with strong live winners / >= 13 sole pts with boss support (and
    //   relaxed for a flagged `moon_threat_opponent` so simulated shooters actually try to run
    //   their suits instead of self-aborting!), OR
    // - any seat (even at 0..7 pts) holding a genuine monster near-lock moon hand (counting dead
    //   cards ONLY on lead when `live_top_wins >= 1 && live_top_wins + dead_cards == my_cnt`).
    let sole_or_clean =
        !moon_dead_this_trick && (takers == 0 || (takers == 1 && sole_taker == Some(seat)));
    let we_shooting = if !sole_or_clean {
        false
    } else {
        let (live_top_wins, dead_cards) = count_top_winners(my_hand, other_hands);
        let my_pts = state.penalties[seat as usize];
        let locked_run =
            state.trick_len == 0 && live_top_wins >= 1 && live_top_wins + dead_cards == my_cnt;
        if mctx.self_moon_seat == Some(seat) {
            locked_run
                || (my_cnt >= 10 && live_top_wins >= 1)
                || live_top_wins >= 2
                || (live_top_wins == 1 && my_cnt <= 3)
        } else {
            let flagged_threat_moon = mctx.moon_threat_opponent == Some(seat)
                && my_pts >= 13
                && (live_top_wins >= 2 || my_cnt <= 5);
            let established_moon = takers == 1
                && my_pts >= 8
                && (locked_run
                    || flagged_threat_moon
                    || (live_top_wins >= 2 && live_top_wins * 2 >= my_cnt)
                    || (my_pts >= 13
                        && (live_top_wins * 2 >= my_cnt
                            || (my_cnt <= 6 && live_top_wins + 2 >= my_cnt)))
                    || (my_pts >= 18 && live_top_wins >= 2));
            if established_moon {
                true
            } else if my_cnt >= 3 {
                if locked_run {
                    true
                } else {
                    let my_hearts = my_hand & HEARTS_MASK;
                    let has_boss_heart = my_hearts != 0
                        && higher_lower_out(other_hands & HEARTS_MASK, highest_bit(my_hearts)).0
                            == 0;
                    has_boss_heart
                        && live_top_wins >= 3
                        && ((my_cnt >= 6 && live_top_wins + 2 >= my_cnt)
                            || (my_pts >= 5 && live_top_wins + 1 >= my_cnt))
                }
            } else {
                false
            }
        }
    };

    let opp_moon_threat = if takers == 1 {
        sole_taker.filter(|&t| {
            t != seat
                && (state.penalties[t as usize] >= 5
                    || (state.penalties[t as usize] >= 4 && my_cnt <= 11)
                    || mctx.moon_threat_opponent == Some(t))
        })
    } else if takers == 0 {
        mctx.moon_threat_opponent.filter(|&t| t != seat)
    } else {
        None
    };

    // Lightweight MET match awareness: self-bust caution (`my_proj >= 82`) and sole-leader
    // `bust_target` (opponent projected `>= 85` when we are dynamically sole match leader and
    // NO player has already reached `>= 100`).
    let my_proj =
        mctx.base_scores[seat as usize].saturating_add(state.penalties[seat as usize] as u32);
    let self_bust_caution = mctx.is_match_round() && my_proj >= 82;
    let bust_target: Option<u8> = if mctx.is_match_round() && my_proj < 100 {
        let mut i_am_sole_leader = true;
        let mut any_opp_busted = false;
        let mut best_target: Option<(u32, u8)> = None;
        for o in 0..4u8 {
            if o == seat {
                continue;
            }
            let o_now =
                mctx.base_scores[o as usize].saturating_add(state.penalties[o as usize] as u32);
            if o_now >= 100 {
                any_opp_busted = true;
                break;
            }
            if o_now <= my_proj {
                i_am_sole_leader = false;
                break;
            }
            if o_now >= 85
                && opp_moon_threat != Some(o)
                && best_target.is_none_or(|(bs, _)| o_now > bs)
            {
                best_target = Some((o_now, o));
            }
        }
        if i_am_sole_leader && !any_opp_busted {
            best_target.map(|(_, o)| o)
        } else {
            None
        }
    } else {
        None
    };

    // Private `qs_known_holder` knowledge (strictly for `mctx.root_seat` — never peeks!).
    let root_qs_holder = if seat == mctx.root_seat && qs_in_other {
        mctx.qs_known_holder
    } else {
        None
    };

    // ------------------------------------------------------------------------
    // Case 1: Leading a new trick
    // ------------------------------------------------------------------------
    if state.trick_len == 0 {
        if we_shooting {
            // Cash guaranteed top winners (`higher_out == 0`) first — prefer live boss hearts
            // (e.g. A♥ draining enemy hearts) or live non-heart bosses instead of leading K♥
            // into A♥ or letting losers outscore bosses.
            let mut best_boss: Option<(i32, u8)> = None;
            for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate() {
                let s = legal & suit_mask;
                if s == 0 {
                    continue;
                }
                let hi = highest_bit(s);
                let other_suit = other_hands & suit_mask;
                let (higher_out, _) = higher_lower_out(other_suit, hi);
                if higher_out == 0 {
                    let my_suit_cnt = s.count_ones() as i32;
                    let other_cnt = other_suit.count_ones() as i32;
                    let key = if other_cnt > 0 {
                        if suit == 3 {
                            // Live boss heart (e.g. A♥) safely drains opponent hearts
                            220 + my_suit_cnt * 10 + other_cnt * 4
                        } else {
                            // Live non-heart boss squeezes opponents without risking hearts
                            200 + my_suit_cnt * 10 + other_cnt * 4
                        }
                    } else if suit == 3 {
                        150 + my_suit_cnt * 5
                    } else {
                        120 + my_suit_cnt * 5
                    };
                    if best_boss.is_none_or(|(bk, _)| key > bk) {
                        best_boss = Some((key, hi));
                    }
                }
            }
            if let Some((_, boss_bit)) = best_boss {
                return boss_bit;
            }
            // No guaranteed boss: avoid leading a non-boss heart directly into a higher heart
            let non_hearts = legal & !HEARTS_MASK;
            if non_hearts != 0 {
                return highest_danger_across_suits(non_hearts, other_hands);
            }
            return highest_bit(legal);
        }

        if let Some(shooter) = opp_moon_threat {
            let h = legal & HEARTS_MASK;
            if h != 0 {
                let shooter_void_hearts = (state.known_voids[shooter as usize] & (1u8 << 3)) != 0;
                if shooter_void_hearts {
                    // Shooter is void in Hearts: lead lowest heart to break moon cheaply!
                    return lowest_bit(h);
                }
                let hi_h = highest_bit(h);
                let (h_higher, _) = higher_lower_out(other_hands & HEARTS_MASK, hi_h);
                if h_higher == 0 {
                    // Holding the guaranteed highest remaining heart: lead it to break the moon!
                    // Never lead K♥/Q♥ into a non-void moon shooter's A♥.
                    return hi_h;
                }
                if (legal & !HEARTS_MASK) == 0 {
                    return hi_h;
                }
            }
        }

        // Spade flush: NEVER flush Q♠ when opp_moon_threat (including >=5-pt sole taker) is active!
        // Also avoid flushing with J♠ when an opponent is already known void in Spades (risks
        // eating heart sloughs unless we have a guaranteed ducking low spade and only 1 void opp).
        if opp_moon_threat.is_none()
            && qs_in_other
            && (my_hand & (QS_MASK | KS_MASK | AS_MASK)) == 0
        {
            let low_spades = legal & SUIT_MASKS[2] & ((1u64 << QUEEN_OF_SPADES_BIT) - 1);
            if low_spades != 0 {
                let mut spade_void_opps = 0u8;
                for opp in 0..4u8 {
                    if opp != seat && (state.known_voids[opp as usize] & (1u8 << 2)) != 0 {
                        spade_void_opps += 1;
                    }
                }
                if spade_void_opps == 0 {
                    return highest_bit(low_spades);
                } else if spade_void_opps == 1 {
                    let lo_s = lowest_bit(low_spades);
                    let (s_hi, s_lo) = higher_lower_out(other_hands & SUIT_MASKS[2], lo_s);
                    if s_hi > 0 && s_lo == 0 {
                        return lo_s;
                    }
                }
            }
        }

        // Choose safest low lead using live relative ranks + known_voids
        let mut best_bit = lowest_bit(legal);
        let mut best_score = i32::MIN;
        for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate() {
            let s_legal = legal & suit_mask;
            if s_legal == 0 {
                continue;
            }
            let low_bit = lowest_bit(s_legal);
            let my_suit_cnt = s_legal.count_ones() as i32;
            let other_suit = other_hands & suit_mask;
            let other_suit_cnt = other_suit.count_ones() as i32;
            let (higher_out, lower_out) = higher_lower_out(other_suit, low_bit);

            let suit_bit = 1u8 << (suit as u8);
            let mut void_opps = 0i32;
            for opp in 0..4u8 {
                if opp != seat && (state.known_voids[opp as usize] & suit_bit) != 0 {
                    void_opps += 1;
                }
            }
            let guaranteed_duck = higher_out > 0 && lower_out == 0;

            let mut score = -(lower_out as i32) * 16 + (higher_out as i32) * 3;
            if suit == 3 {
                if opp_moon_threat.is_some() {
                    // Never voluntarily lead a low heart (e.g. 2♥) to an active non-void shooter
                    score -= 120;
                } else if guaranteed_duck {
                    // Live-rank heart lead safety: lowest remaining heart is a clean exit
                    score += 4;
                } else if lower_out <= 2 && higher_out >= 2 {
                    score -= 6;
                } else {
                    score -= 30;
                }
            }
            if suit == 2 && qs_in_other && low_bit > QUEEN_OF_SPADES_BIT {
                // Never lead K♠/A♠ into live Q♠ if avoidable
                score -= 140;
            }
            if low_bit == QUEEN_OF_SPADES_BIT {
                score -= 180;
            }
            if suit == 2 && low_bit < QUEEN_OF_SPADES_BIT {
                // Protect Q♠ / A♠ / K♠ guards on lead: avoid stripping <= 3 low spade guards
                let low_spade_guards =
                    (my_hand & SUIT_MASKS[2] & ((1u64 << QUEEN_OF_SPADES_BIT) - 1)).count_ones();
                if (my_hand & QS_MASK) != 0 && low_spade_guards <= 3 {
                    score -= match low_spade_guards {
                        0 | 1 => 110,
                        2 => 75,
                        _ => 40,
                    };
                } else if qs_in_other
                    && (my_hand & (AS_MASK | KS_MASK)) != 0
                    && low_spade_guards <= 3
                {
                    score -= match low_spade_guards {
                        0 | 1 => 95,
                        2 => 60,
                        _ => 30,
                    };
                }
            }
            if other_suit_cnt == 0 {
                // Guaranteed void by all opponents -> forced to win and eat sloughs!
                score -= 115;
            } else {
                if higher_out > 0 {
                    score += 28;
                    if guaranteed_duck {
                        score += if self_bust_caution { 30 } else { 18 };
                    }
                } else {
                    // Guaranteed to win the trick
                    score -= if self_bust_caution { 90 } else { 65 };
                }
                // Heavily penalize leading suits where opponents are publicly known void
                // (unless we hold a guaranteed ducking exit)
                if void_opps > 0 && !guaranteed_duck {
                    let bust_extra = if self_bust_caution { 15 } else { 0 };
                    if higher_out == 0 {
                        score -= void_opps * (75 + bust_extra);
                    } else {
                        score -= void_opps
                            * (if qs_in_other && suit != 2 { 45 } else { 32 } + bust_extra);
                    }
                }
                // Favor building voids in short minor suits with safe low cards & no known voids
                if suit < 2
                    && my_suit_cnt <= 2
                    && higher_out >= 3
                    && lower_out <= 4
                    && void_opps == 0
                {
                    score += 18;
                }
            }
            if score > best_score {
                best_score = score;
                best_bit = low_bit;
            }
        }
        return best_bit;
    }

    // ------------------------------------------------------------------------
    // Case 2: Following suit
    // ------------------------------------------------------------------------
    let lead_suit = state.trick_lead_suit;
    let lead_suit_mask = SUIT_MASKS[lead_suit as usize];
    if (legal & lead_suit_mask) != 0 {
        let win_bit = lead_suit * 13 + state.trick_win_rank;
        let below = legal & ((1u64 << win_bit) - 1);
        let above = legal & !(((1u64 << win_bit) - 1) | (1u64 << win_bit));
        let other_suit = other_hands & lead_suit_mask;

        if we_shooting {
            return if above != 0 {
                highest_bit(above)
            } else {
                lowest_bit(legal)
            };
        }

        // Moon defense: if an opponent shooting the moon is winning a penalty trick (or a
        // mid/late side-suit lead while we hold a heart to lead next), overtake to break their moon!
        // Also overtake a teammate's low lead on a heart/penalty trick with a boss/high card when
        // the moon shooter still sits behind us.
        if let Some(shooter) = opp_moon_threat
            && above != 0
        {
            let safe_above = above & !QS_MASK;
            let pool = if safe_above != 0 { safe_above } else { above };
            if state.trick_winner == shooter
                && (state.trick_pts > 0
                    || lead_suit == 3
                    || (my_cnt <= 9 && (my_hand & HEARTS_MASK) != 0))
            {
                return if state.trick_len == 3 {
                    highest_bit(pool)
                } else {
                    let lo = lowest_bit(pool);
                    let (lo_higher, _) = higher_lower_out(other_suit, lo);
                    if lo_higher == 0 {
                        highest_bit(pool)
                    } else {
                        lo
                    }
                };
            }
            if state.trick_winner != shooter
                && !seat_played_in_trick(state, shooter)
                && (lead_suit == 3 || state.trick_pts > 0)
            {
                let hi = highest_bit(pool);
                let (hi_higher, _) = higher_lower_out(other_suit, hi);
                if hi_higher == 0 || ((lead_suit == 3 || state.trick_pts >= 13) && hi_higher <= 1) {
                    return hi;
                }
            }
        }

        // Dump Q♠ immediately under K♠/A♠ unless the current winner is a moon threat, a moon
        // threat sits behind us and could still overtake K♠ with A♠, OR dumping Q♠ would
        // kingmake a third player's match win!
        let winner_is_moon_risk = opp_moon_threat == Some(state.trick_winner);
        let shooter_behind_can_overtake = state.trick_win_rank < 12
            && opp_moon_threat.is_some_and(|sh| !seat_played_in_trick(state, sh));
        let would_kingmake_qs_follow = if lead_suit == 2
            && (legal & QS_MASK) != 0
            && mctx.bust_relevant
            && state.trick_winner != seat
        {
            let any_already_busted = (0..4usize)
                .any(|i| mctx.base_scores[i].saturating_add(state.penalties[i] as u32) >= 100);
            if any_already_busted {
                false
            } else {
                let w = state.trick_winner as usize;
                let w_before = mctx.base_scores[w]
                    .saturating_add(state.penalties[w] as u32)
                    .saturating_add(state.trick_pts as u32);
                w_before < 100
                    && w_before.saturating_add(13) >= 100
                    && (0..4usize).any(|o| {
                        if o == seat as usize {
                            return false;
                        }
                        let o_proj = if o == w {
                            w_before.saturating_add(13)
                        } else {
                            mctx.base_scores[o].saturating_add(state.penalties[o] as u32)
                        };
                        o_proj <= my_proj
                    })
            }
        } else {
            false
        };
        if lead_suit == 2
            && (legal & QS_MASK) != 0
            && state.trick_win_rank > 10
            && !winner_is_moon_risk
            && !shooter_behind_can_overtake
            && (!would_kingmake_qs_follow || legal == QS_MASK)
        {
            return QUEEN_OF_SPADES_BIT;
        }

        // 4th seat: full information about this trick's penalties
        if state.trick_len == 3 {
            if state.trick_pts == 0 {
                // Clean trick: normally burn highest non-Q♠ card, EXCEPT at `<= 7` cards
                // if winning forces us to lead into stranded high cards with no safe exit left.
                let safe = legal & !QS_MASK;
                if safe == 0 {
                    return QUEEN_OF_SPADES_BIT;
                }
                let hi = highest_bit(safe);
                let safe_below = below & !QS_MASK;
                if my_cnt <= 7
                    && (hi % 13) > state.trick_win_rank
                    && safe_below != 0
                    && state.remaining_penalty_points() > 0
                {
                    let rem_after_win = my_hand & !(1u64 << hi);
                    if leaves_stranded_high_without_exit(
                        rem_after_win,
                        other_hands,
                        state.hearts_broken,
                    ) {
                        return highest_bit(safe_below);
                    }
                }
                return hi;
            }
            // Dirty trick: duck with highest card below winner (avoiding Q♠ onto moon/kingmake risk);
            // if forced to win, burn highest non-Q♠
            if below != 0 {
                if (winner_is_moon_risk || would_kingmake_qs_follow) && (below & !QS_MASK) != 0 {
                    return highest_bit(below & !QS_MASK);
                }
                return highest_bit(below);
            }
            let safe = legal & !QS_MASK;
            return if safe != 0 {
                highest_bit(safe)
            } else {
                QUEEN_OF_SPADES_BIT
            };
        }

        // 2nd or 3rd seat
        if state.is_first_trick && lead_suit == 0 {
            // Trick 1 clubs: safe to shed high club
            return highest_bit(legal);
        }

        // Count known-void opponents still behind us in this trick
        let suit_bit = 1u8 << lead_suit;
        let seats_behind = 3 - state.trick_len;
        let mut void_behind = 0u8;
        for step in 1..=seats_behind {
            let opp = (seat + step) & 3;
            if (state.known_voids[opp as usize] & suit_bit) != 0 {
                void_behind += 1;
            }
        }

        // Private Q♠-holder awareness (strictly for `root_seat` from cards we passed):
        // If `qs_known_holder` ALREADY played on this clean Spade trick without dropping Q♠,
        // Q♠ CANNOT land on this trick -> safely shed A♠/K♠ unless winning at <= 7 cards would
        // leave us stranded with no safe exit!
        let qs_holder_already_played =
            root_qs_holder.is_some_and(|h| seat_played_in_trick(state, h));
        if lead_suit == 2
            && state.trick_pts == 0
            && void_behind == 0
            && qs_holder_already_played
            && (legal & (AS_MASK | KS_MASK)) != 0
        {
            let hi_spade = highest_bit(legal & (AS_MASK | KS_MASK));
            let safe_below = below & !QS_MASK;
            let stranded_risk = my_cnt <= 7
                && safe_below != 0
                && state.remaining_penalty_points() > 0
                && leaves_stranded_high_without_exit(
                    my_hand & !(1u64 << hi_spade),
                    other_hands,
                    state.hearts_broken,
                );
            if !stranded_risk {
                return hi_spade;
            }
        }

        // Blind spot #1: On early fresh minor suits (unseen_suit >= 7, no known voids behind us,
        // clean trick, <= 3 cards in suit, and either 3rd seat, Q♠ gone, or known Q♠ holder
        // already played!), shed dangerous high honors (A/K/Q) instead of stranding them.
        if lead_suit < 2
            && state.trick_pts == 0
            && void_behind == 0
            && my_cnt >= 8
            && other_suit.count_ones() >= 7
            && legal.count_ones() <= 3
            && !(self_bust_caution
                && my_proj + 13 >= 100
                && qs_in_other
                && !qs_holder_already_played)
            && (state.trick_len == 2
                || !qs_in_other
                || qs_holder_already_played
                || (legal.count_ones() <= 2 && other_suit.count_ones() >= 8))
        {
            let hi = highest_bit(legal);
            let (hi_higher, hi_lower) = higher_lower_out(other_suit, hi);
            if hi_higher <= 2 && hi_lower >= 4 {
                return hi;
            }
        }

        // 2nd/3rd seat: duck cleanly below the current trick winner whenever possible.
        if below != 0 {
            let safe_below = below & !QS_MASK;
            return if safe_below != 0 {
                highest_bit(safe_below)
            } else {
                highest_bit(below)
            };
        }

        // Forced to overtake (above != 0):
        // Blind spot #2: if our lowest winning card already has `higher_out == 0`, NO opponent
        // can overtake us anyway -> burn our HIGHEST boss card instead of stranding it!
        let safe_above = above & !QS_MASK;
        let pool = if safe_above != 0 { safe_above } else { above };
        let lo = lowest_bit(pool);
        let (lo_higher, _) = higher_lower_out(other_suit, lo);
        return if lo_higher == 0 {
            highest_bit(pool)
        } else {
            lo
        };
    }

    // ------------------------------------------------------------------------
    // Case 3: Void in lead suit (Sloughing / Discarding)
    // ------------------------------------------------------------------------
    if we_shooting {
        let non_pen = legal & !PENALTY_MASK;
        return if non_pen != 0 {
            lowest_danger_across_suits(non_pen, other_hands)
        } else {
            lowest_danger_across_suits(legal, other_hands)
        };
    }

    let hearts = legal & HEARTS_MASK;
    let trick_has_qs = state.trick_pts >= 13;

    // Blind spot #3 (moon-threat awareness): NEVER feed Q♠ or high hearts to an active moon
    // shooter, a sole point-taker at >= 5 pts, or someone winning a trick already containing Q♠
    // when nobody else has points!
    // Refined for 2nd/3rd seat: if `shooter` sits behind us, they can ONLY win this trick if they
    // are NOT known void in `lead_suit` AND a card strictly higher than `win_bit` is still out.
    let lead_win_bit = state.trick_lead_suit * 13 + state.trick_win_rank;
    let avoid_feed_moon = if let Some(shooter) = opp_moon_threat {
        state.trick_winner == shooter
            || (!seat_played_in_trick(state, shooter)
                && (state.known_voids[shooter as usize] & (1u8 << state.trick_lead_suit)) == 0
                && higher_lower_out(
                    other_hands & SUIT_MASKS[state.trick_lead_suit as usize],
                    lead_win_bit,
                )
                .0 > 0)
    } else {
        takers == 0 && trick_has_qs && state.trick_winner != seat
    };

    if avoid_feed_moon {
        let non_pen = legal & !PENALTY_MASK;
        if non_pen != 0 {
            // Preserve Aces/Kings/stoppers so we can still win a trick later and break the moon!
            return lowest_danger_across_suits(non_pen, other_hands);
        }
        if hearts != 0 {
            return lowest_bit(hearts);
        }
        return QUEEN_OF_SPADES_BIT;
    }

    // Blind spot #3 (kingmaker, bust-target & match-leader awareness on 2nd/3rd/4th-seat sloughs):
    let w = state.trick_winner as usize;
    let winner_likely_holds = if state.trick_len == 3 {
        true
    } else {
        let suit_bit = 1u8 << state.trick_lead_suit;
        let seats_behind = 3 - state.trick_len;
        let all_behind_void = (1..=seats_behind).all(|step| {
            let opp = (seat + step) & 3;
            (state.known_voids[opp as usize] & suit_bit) != 0
        });
        state.trick_win_rank >= 10 || all_behind_void
    };

    // Compute dynamic strict match leader from `base_scores + current penalties` (not static `mctx.min_player`)
    let feeding_leader = if mctx.is_match_round() && state.trick_len == 3 {
        let mut dyn_min = u32::MAX;
        let mut dyn_leader = 0u8;
        let mut dyn_unique = true;
        for i in 0..4usize {
            let sc = mctx.base_scores[i].saturating_add(state.penalties[i] as u32);
            if sc < dyn_min {
                dyn_min = sc;
                dyn_leader = i as u8;
                dyn_unique = true;
            } else if sc == dyn_min {
                dyn_unique = false;
            }
        }
        dyn_unique
            && dyn_leader != seat
            && opp_moon_threat != Some(dyn_leader)
            && state.trick_winner == dyn_leader
    } else {
        false
    };
    let feeding_bust_target =
        bust_target.is_some_and(|t| state.trick_winner == t && winner_likely_holds);

    let any_already_busted =
        (0..4usize).any(|i| mctx.base_scores[i].saturating_add(state.penalties[i] as u32) >= 100);
    let (would_kingmake_qs, would_kingmake_heart) = if mctx.bust_relevant
        && !any_already_busted
        && winner_likely_holds
        && state.trick_winner != seat
    {
        let w_before = mctx.base_scores[w]
            .saturating_add(state.penalties[w] as u32)
            .saturating_add(state.trick_pts as u32);
        let is_kingmake = |add_pts: u32| -> bool {
            if w_before >= 100 || w_before.saturating_add(add_pts) < 100 {
                return false;
            }
            (0..4usize).any(|o| {
                if o == seat as usize {
                    return false;
                }
                let o_proj = if o == w {
                    w_before.saturating_add(add_pts)
                } else {
                    mctx.base_scores[o].saturating_add(state.penalties[o] as u32)
                };
                o_proj <= my_proj
            })
        };
        (is_kingmake(13), is_kingmake(1))
    } else {
        (false, false)
    };

    // Fellow-defender moon-kill slough: shooter cannot win this trick (already played and lost,
    // known void in lead suit, or fellow defender already played an unbeatable boss card).
    // Putting ANY penalty (including Q♠ even in 2nd/3rd seat!) onto a fellow defender kills the
    // moon immediately for the entire round!
    if opp_moon_threat.is_some() && state.trick_winner != seat {
        if (legal & QS_MASK) != 0 && !would_kingmake_qs {
            return QUEEN_OF_SPADES_BIT;
        }
        if hearts != 0 && !would_kingmake_heart {
            return highest_bit(hearts);
        }
    }

    // Standard sharp Hearts sloughing priority (live-rank & match-aware):
    // 1. Dump Q♠ (unless it would kingmake a rival's match win and we have alternatives)
    if (legal & QS_MASK) != 0 && (!would_kingmake_qs || legal == QS_MASK) {
        return QUEEN_OF_SPADES_BIT;
    }
    // 1b. If we are sole match leader and a single heart busts our bust_target RIGHT NOW
    //     to clinch the match, feed the highest heart immediately (even before A♠/K♠)!
    if feeding_bust_target && hearts != 0 && !would_kingmake_heart {
        let target_proj = mctx.base_scores[w]
            .saturating_add(state.penalties[w] as u32)
            .saturating_add(state.trick_pts as u32);
        if target_proj < 100 && target_proj.saturating_add(1) >= 100 {
            return highest_bit(hearts);
        }
    }
    // 2. Dump A♠ / K♠ while Q♠ is still held by an opponent
    if qs_in_other {
        if (legal & AS_MASK) != 0 {
            return ACE_OF_SPADES_BIT;
        }
        if (legal & KS_MASK) != 0 {
            return KING_OF_SPADES_BIT;
        }
    }
    // 3. Dump dangerous high hearts (using live relative rank!) or feed match leader / bust_target
    if hearts != 0 && !would_kingmake_heart {
        let hi_h = highest_bit(hearts);
        let (h_higher, h_lower) = higher_lower_out(other_hands & HEARTS_MASK, hi_h);
        if feeding_bust_target
            || (feeding_leader && h_lower >= 1)
            || (h_lower >= 3 && h_higher <= 5)
            || (h_higher == 0 && h_lower >= 1)
        {
            return hi_h;
        }
    }
    // 4. Dump dangerous high minor honors (boss/near-boss in live suits) before low heart cushions
    let mut best_minor_honor = 0u8;
    let mut best_minor_key = i32::MIN;
    for &suit_mask in SUIT_MASKS.iter().take(2) {
        let s = legal & suit_mask;
        if s == 0 {
            continue;
        }
        let other_suit = other_hands & suit_mask;
        if other_suit == 0 {
            continue;
        }
        let hi = highest_bit(s);
        let (higher_out, lower_out) = higher_lower_out(other_suit, hi);
        if (higher_out <= 2 && lower_out >= 2) || (higher_out == 0 && lower_out >= 1) {
            let cnt = s.count_ones() as i32;
            let key = (lower_out as i32) * 12 - (higher_out as i32) * 14 + (6 - cnt.min(6)) * 5;
            if key > best_minor_key {
                best_minor_key = key;
                best_minor_honor = hi;
            }
        }
    }
    if best_minor_key > i32::MIN {
        return best_minor_honor;
    }
    // 5. Dump remaining hearts (unless kingmaking)
    if hearts != 0 && !would_kingmake_heart {
        return highest_bit(hearts);
    }
    // 6. Dump highest-danger off-suit card (avoiding kingmaker Q♠ and kingmaker hearts if alternatives exist)
    let mut fallback_pool = legal;
    if would_kingmake_qs && (fallback_pool & !QS_MASK) != 0 {
        fallback_pool &= !QS_MASK;
    }
    if would_kingmake_heart && (fallback_pool & !HEARTS_MASK) != 0 {
        fallback_pool &= !HEARTS_MASK;
    }
    highest_danger_across_suits(fallback_pool, other_hands)
}

// ============================================================================
// Full-Round Bitmask Playout (zero horizon effect, zero strategy fusion)
// ============================================================================

/// Play out the remainder of the round completely (to trick 13, or until no penalties remain)
/// using the sharp non-peeking bitmask Hearts policy for all 4 seats, returning final raw
/// penalties `[u8; 4]`.
#[inline]
pub(crate) fn rollout_raw_penalties(
    state: &BitState,
    mctx: &MatchEvalContext,
    nodes: &mut usize,
) -> [u8; 4] {
    let mut cur = *state;

    loop {
        let to_play = cur.to_play();
        if cur.hands[to_play as usize] == 0 {
            break;
        }
        if cur.trick_len == 0 && cur.remaining_penalty_points() == 0 {
            break;
        }
        let legal = cur.legal_mask(to_play);
        if legal == 0 {
            break;
        }
        *nodes += 1;
        let card_bit = choose_policy_card(&cur, to_play, legal, mctx);
        let (next, _) = cur.play_card(to_play, card_bit);
        cur = next;
    }

    cur.penalties
}

/// Play out the remainder of the round completely (to trick 13, or until no penalties remain)
/// using the sharp non-peeking bitmask Hearts policy for all 4 seats, then return exact
/// terminal Shoot-the-Moon + match-aware utility for `root_seat`.
#[inline]
pub(crate) fn rollout_to_round_end(
    state: &BitState,
    root_seat: u8,
    mctx: &MatchEvalContext,
    nodes: &mut usize,
) -> i32 {
    let raw = rollout_raw_penalties(state, mctx, nodes);
    let eff = apply_moon_scoring(raw);
    utility_for_seat(eff, root_seat, mctx)
}

/// Trainer-only rollout in which every seat in `moon_mask` (bit `s` = seat `s`) may initiate a moon
/// run, not just the single `mctx.self_moon_seat` that live search supports. Matches
/// `rollout_raw_penalties` exactly when `moon_mask` holds only `mctx.self_moon_seat`.
fn trainer_rollout_raw_penalties(
    state: &BitState,
    mctx: &MatchEvalContext,
    moon_mask: u8,
    nodes: &mut usize,
) -> [u8; 4] {
    let mut cur = *state;
    let mut seat_mctx = *mctx;
    loop {
        let to_play = cur.to_play();
        let legal = cur.legal_mask(to_play);
        if legal == 0 || (cur.trick_len == 0 && cur.remaining_penalty_points() == 0) {
            break;
        }
        *nodes += 1;
        seat_mctx.self_moon_seat = ((moon_mask >> to_play) & 1 != 0).then_some(to_play);
        let card_bit = choose_policy_card(&cur, to_play, legal, &seat_mctx);
        cur = cur.play_card(to_play, card_bit).0;
    }
    cur.penalties
}

/// Seats whose full 13-card post-pass hand supports a moon attempt.
fn trainer_moon_mask(opening_hands: &[u64; 4], mctx: &MatchEvalContext) -> u8 {
    (0..4u8)
        .filter(|&s| post_pass_hand_supports_moon(opening_hands[s as usize], mctx, s))
        .fold(0, |mask, s| mask | (1 << s))
}

/// Offline trainer helper: bootstrap variance-reduced expected remaining raw penalties and moon
/// frequencies from `ctx` across `extra_worlds` belief-sampled worlds (plus the true world with
/// exact `EndgameSolver` Max^n when `use_exact_endgame` is true).
///
/// Returns `(sum_rem_pen_rel, sum_moon_rel, worlds_counted)`.
/// - When `use_exact_endgame == true` (`<= 6` cards): includes `true_bs` + up to `extra_worlds`
///   sampled consistent worlds solved via exact Max^n (with rollout fallback on node cap).
/// - When `use_exact_endgame == false` (`> 6` cards): runs fast bitmask rollouts on up to
///   `extra_worlds` sampled consistent worlds (caller adds the actual round outcome for `K = extra_worlds + 1`).
pub fn trainer_bootstrap_play_worlds(
    ctx: &BotContext<'_>,
    extra_worlds: usize,
    use_exact_endgame: bool,
    seed: u64,
) -> ([f32; 4], [f32; 4], u32) {
    let mctx = MatchEvalContext::from_ctx(ctx);
    let seat = ctx.seat.index() as u8;
    let known_voids = tracker_known_voids(ctx.tracker);
    let pen_before = ctx.round.penalty_totals();
    let mut sampler = ctx
        .tracker
        .world_sampler_with_nn_alpha(ctx.seat, ctx.round, 0.0);
    let mut rng = SmallRng::seed_from_u64(seed);
    let mut nodes = 0usize;

    // Cards already played by each seat: added to a sampled world, they rebuild its opening hands.
    let mut played = [0u64; 4];
    let tricks = ctx.round.trick_history().iter();
    for play in tricks
        .chain(std::iter::once(ctx.round.current_trick()))
        .flat_map(|t| t.plays())
    {
        played[play.position.index()] |= 1u64 << card_to_bit(play.card);
    }
    let own_moon = mctx.self_moon_seat.map_or(0, |s| 1u8 << s);
    let mut rollout = |world: &BitState| {
        let opening = std::array::from_fn(|s| world.hands[s] | played[s]);
        let moon_mask = own_moon | trainer_moon_mask(&opening, &mctx);
        trainer_rollout_raw_penalties(world, &mctx, moon_mask, &mut nodes)
    };

    let mut sum_rem = [0.0f32; 4];
    let mut sum_moon = [0.0f32; 4];
    let mut count = 0u32;

    if use_exact_endgame {
        let mut true_hands = [0u64; 4];
        for s in PlayerPosition::LOOP {
            true_hands[s.index()] = hand_to_mask(ctx.round.hand(s));
        }
        let mut worlds = Vec::with_capacity(1 + extra_worlds);
        worlds.push(BitState::from_masks_round_and_voids(
            true_hands,
            ctx.round,
            known_voids,
        ));
        for _ in 0..extra_worlds {
            let hands = sampler.sample_masks(&mut rng);
            worlds.push(BitState::from_masks_round_and_voids(
                hands,
                ctx.round,
                known_voids,
            ));
        }
        let solved = super::endgame::solve_worlds_raw(&worlds, &mctx, 12_000);
        for (w, res) in worlds.iter().zip(solved) {
            let final_raw = res.unwrap_or_else(|| rollout(w));
            for rel in 0..4 {
                let abs = ((seat as usize) + rel) & 3;
                sum_rem[rel] += final_raw[abs].saturating_sub(pen_before[abs]) as f32;
                if final_raw[abs] == 26 {
                    sum_moon[rel] += 1.0;
                }
            }
            count += 1;
        }
    } else {
        for _ in 0..extra_worlds {
            let hands = sampler.sample_masks(&mut rng);
            let bs = BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);
            let final_raw = rollout(&bs);
            for rel in 0..4 {
                let abs = ((seat as usize) + rel) & 3;
                sum_rem[rel] += final_raw[abs].saturating_sub(pen_before[abs]) as f32;
                if final_raw[abs] == 26 {
                    sum_moon[rel] += 1.0;
                }
            }
            count += 1;
        }
    }

    (sum_rem, sum_moon, count)
}

/// Offline trainer helper: bootstrap variance-reduced post-pass outcomes across `extra_worlds`
/// randomly dealt opponent worlds (using `fast_bitmask_pass` + `rollout_raw_penalties`).
///
/// Returns `(sum_eff_self, sum_eff_target, sum_moon_self, sum_moon_target, worlds_counted)`.
pub fn trainer_bootstrap_pass_worlds(
    rem10_mask: u64,
    pass3_mask: u64,
    seat: PlayerPosition,
    dir: PassingDirection,
    scores: hearts_core::model::score::ScoreBoard,
    extra_worlds: usize,
    seed: u64,
) -> (f32, f32, f32, f32, u32) {
    if !dir.requires_selection() || extra_worlds == 0 {
        return (0.0, 0.0, 0.0, 0.0, 0);
    }
    let full_mask = (rem10_mask | pass3_mask) & ((1u64 << 52) - 1);
    let our_seat = seat.index();
    let our_seat_u8 = our_seat as u8;
    let pass_target = dir.target(seat).index();

    let mut opp_seats = [0usize; 3];
    let mut opp_targets = [0usize; 3];
    let mut oi = 0usize;
    for pos in PlayerPosition::LOOP {
        if pos != seat {
            opp_seats[oi] = pos.index();
            opp_targets[oi] = dir.target(pos).index();
            oi += 1;
        }
    }

    let mut unseen = [0u8; 39];
    let mut ulen = 0usize;
    for bit in 0..52u8 {
        if (full_mask & (1u64 << bit)) == 0 && ulen < 39 {
            unseen[ulen] = bit;
            ulen += 1;
        }
    }
    if ulen != 39 {
        return (0.0, 0.0, 0.0, 0.0, 0);
    }

    let snap = super::snapshot_scores(scores);
    let base_scores = [
        scores.score(PlayerPosition::North),
        scores.score(PlayerPosition::East),
        scores.score(PlayerPosition::South),
        scores.score(PlayerPosition::West),
    ];
    let base_mctx = MatchEvalContext {
        base_scores,
        min_player: snap.min_player.index() as u8,
        has_strict_leader: snap.has_strict_leader,
        bust_relevant: snap.max_score.saturating_add(26) >= 100,
        moon_threat_opponent: None,
        self_moon_seat: None,
        root_seat: our_seat_u8,
        qs_known_holder: if (pass3_mask & QS_MASK) != 0 {
            Some(pass_target as u8)
        } else {
            None
        },
    };

    let mut rng = SmallRng::seed_from_u64(seed);
    let mut nodes = 0usize;
    let mut sum_eff_self = 0.0f32;
    let mut sum_eff_tgt = 0.0f32;
    let mut sum_moon_self = 0.0f32;
    let mut sum_moon_tgt = 0.0f32;

    for _ in 0..extra_worlds {
        for i in (1..39).rev() {
            let j = rng.gen_range(0..=i);
            unseen.swap(i, j);
        }

        let mut hands = [0u64; 4];
        hands[our_seat] = full_mask;
        for k in 0..3 {
            let mut h = 0u64;
            for &b in &unseen[k * 13..(k + 1) * 13] {
                h |= 1u64 << b;
            }
            hands[opp_seats[k]] = h;
        }

        let mut opp_passes = [0u64; 3];
        for k in 0..3 {
            opp_passes[k] = fast_bitmask_pass(
                hands[opp_seats[k]],
                dir,
                base_scores,
                opp_seats[k],
                opp_targets[k],
            );
        }
        hands[our_seat] &= !pass3_mask;
        for k in 0..3 {
            hands[opp_seats[k]] &= !opp_passes[k];
        }
        hands[pass_target] |= pass3_mask;
        for k in 0..3 {
            hands[opp_targets[k]] |= opp_passes[k];
        }

        let leader = (0..4u8)
            .find(|&s| (hands[s as usize] & TWO_OF_CLUBS_MASK) != 0)
            .unwrap_or(0);

        let state = BitState {
            hands,
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: leader,
            trick_lead_suit: 0,
            trick_winner: leader,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: true,
            penalties: [0; 4],
            known_voids: [0; 4],
        };

        let moon_mask = trainer_moon_mask(&hands, &base_mctx);
        let raw = trainer_rollout_raw_penalties(&state, &base_mctx, moon_mask, &mut nodes);
        let eff = apply_moon_scoring(raw);
        sum_eff_self += eff[our_seat] as f32;
        sum_eff_tgt += eff[pass_target] as f32;
        if raw[our_seat] == 26 {
            sum_moon_self += 1.0;
        }
        if raw[pass_target] == 26 {
            sum_moon_tgt += 1.0;
        }
    }

    (
        sum_eff_self,
        sum_eff_tgt,
        sum_moon_self,
        sum_moon_tgt,
        extra_worlds as u32,
    )
}

// ============================================================================
// Zero-Allocation Flat-Arena 2-3 Trick SO-ISMCTS (Cowling-Powley-Whitehouse)
// ============================================================================

const IS_MAX_NODES: usize = 4_096;
const IS_MAX_EDGES: usize = 16_384;
const IS_NO_IDX: u32 = u32::MAX;
const IS_MAX_INTERNAL_BRANCH: usize = 6;

#[derive(Clone, Copy)]
struct IsNode {
    obs_key: u64,
    next_sibling: u32,
    first_edge: u32,
    visits: u32,
    edge_count: u16,
    _pad: u16,
}

#[derive(Clone, Copy)]
struct IsEdge {
    value_sum: i64,
    prior: f32,
    norm_sum: f32,
    visits: u32,
    avail_visits: u32,
    first_child: u32,
    card_bit: u8,
    _pad: [u8; 3],
}

struct IsArena {
    nodes: Vec<IsNode>,
    edges: Vec<IsEdge>,
}

impl IsArena {
    fn new() -> Self {
        Self {
            nodes: Vec::with_capacity(IS_MAX_NODES),
            edges: Vec::with_capacity(IS_MAX_EDGES),
        }
    }

    #[inline]
    fn reset(&mut self) {
        self.nodes.clear();
        self.edges.clear();
    }

    #[inline]
    fn alloc_node(&mut self, obs_key: u64, next_sibling: u32) -> Option<u32> {
        if self.nodes.len() >= IS_MAX_NODES {
            return None;
        }
        let idx = self.nodes.len() as u32;
        self.nodes.push(IsNode {
            obs_key,
            next_sibling,
            first_edge: IS_NO_IDX,
            visits: 0,
            edge_count: 0,
            _pad: 0,
        });
        Some(idx)
    }

    #[inline]
    fn find_or_create_child(&mut self, parent_edge_idx: u32, obs_key: u64) -> Option<u32> {
        let mut cur = self.edges[parent_edge_idx as usize].first_child;
        while cur != IS_NO_IDX {
            let n = &self.nodes[cur as usize];
            if n.obs_key == obs_key {
                return Some(cur);
            }
            cur = n.next_sibling;
        }
        let head = self.edges[parent_edge_idx as usize].first_child;
        let child_idx = self.alloc_node(obs_key, head)?;
        self.edges[parent_edge_idx as usize].first_child = child_idx;
        Some(child_idx)
    }

    /// Expand an internal IS node with up to `IS_MAX_INTERNAL_BRANCH` compact, publicly
    /// non-equivalent candidate cards, using `PlayNet` masked softmax policy priors when
    /// `policy_weight > 0.0` (blended with the warm `pol_bit` prior).
    #[allow(clippy::too_many_arguments)]
    fn expand_internal_node(
        &mut self,
        node_idx: u32,
        cur: &BitState,
        root_seat: u8,
        legal: u64,
        public_alive: u64,
        pol_bit: u8,
        policy_weight: f32,
        mctx: &MatchEvalContext,
    ) -> bool {
        let pub_reps = equivalence_reps_for_alive(legal, public_alive);
        let pol_rep = pub_reps[pol_bit as usize];
        let nn_eval = if policy_weight > 0.0 && legal.count_ones() > 1 {
            Some(play_net().eval_policy_bit_state(cur, root_seat, mctx, legal))
        } else {
            None
        };

        let mut cands = [0u8; 13];
        let mut n_cands = 0usize;
        let mut seen = 0u64;

        let push_rep = |bit: u8, seen: &mut u64, cands: &mut [u8; 13], n_cands: &mut usize| {
            if (legal & (1u64 << bit)) == 0 {
                return;
            }
            let rep = pub_reps[bit as usize];
            let m = 1u64 << rep;
            if (*seen & m) == 0 && *n_cands < 13 {
                *seen |= m;
                cands[*n_cands] = rep;
                *n_cands += 1;
            }
        };

        // Always put `choose_policy_card` rep first (slot 0), then PlayNet v2's top-3
        // distinct legal equivalence reps (sorted by max policy logit per equivalence class).
        push_rep(pol_rep, &mut seen, &mut cands, &mut n_cands);
        if let Some(ref ev) = nn_eval {
            let mut nn_reps = [(0u8, f32::NEG_INFINITY); 13];
            let mut nn_rep_cnt = 0usize;
            let mut m = legal;
            while m != 0 {
                let b = m.trailing_zeros() as u8;
                m &= m - 1;
                let logit = ev.policy_logits[b as usize];
                if !logit.is_finite() {
                    continue;
                }
                let rep = pub_reps[b as usize];
                if let Some(entry) = nn_reps[..nn_rep_cnt].iter_mut().find(|(r, _)| *r == rep) {
                    if logit > entry.1 {
                        entry.1 = logit;
                    }
                } else if nn_rep_cnt < 13 {
                    nn_reps[nn_rep_cnt] = (rep, logit);
                    nn_rep_cnt += 1;
                }
            }
            nn_reps[..nn_rep_cnt].sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            for &(rep, _) in nn_reps[..nn_rep_cnt].iter().take(3) {
                push_rep(rep, &mut seen, &mut cands, &mut n_cands);
            }
        }

        // Add high-value tactical alternatives first so capping at `IS_MAX_INTERNAL_BRANCH`
        // keeps the most meaningful plans (duck vs overtake, high vs low exit, Q♠/heart/void slough)
        if cur.trick_len == 0 {
            for &sm in &SUIT_MASKS {
                let s = legal & sm;
                if s != 0 {
                    push_rep(lowest_bit(s), &mut seen, &mut cands, &mut n_cands);
                }
            }
            for &sm in &SUIT_MASKS {
                let s = legal & sm & !QS_MASK;
                if s != 0 {
                    push_rep(highest_bit(s), &mut seen, &mut cands, &mut n_cands);
                }
            }
        } else {
            let follow = legal & SUIT_MASKS[cur.trick_lead_suit as usize];
            if follow != 0 {
                let win_bit = cur.trick_lead_suit * 13 + cur.trick_win_rank;
                let below = follow & ((1u64 << win_bit) - 1);
                let above = follow & !(((1u64 << win_bit) - 1) | (1u64 << win_bit));
                if below != 0 {
                    let safe_b = below & !QS_MASK;
                    if safe_b != 0 {
                        push_rep(highest_bit(safe_b), &mut seen, &mut cands, &mut n_cands);
                        push_rep(lowest_bit(safe_b), &mut seen, &mut cands, &mut n_cands);
                    }
                    push_rep(highest_bit(below), &mut seen, &mut cands, &mut n_cands);
                }
                if above != 0 {
                    let safe_a = above & !QS_MASK;
                    if safe_a != 0 {
                        push_rep(lowest_bit(safe_a), &mut seen, &mut cands, &mut n_cands);
                        push_rep(highest_bit(safe_a), &mut seen, &mut cands, &mut n_cands);
                    }
                    push_rep(lowest_bit(above), &mut seen, &mut cands, &mut n_cands);
                }
            } else {
                // Void slough: guarantee at least one non-penalty discard alongside penalty cards,
                // then Q♠, highest/lowest heart, highest/lowest non-penalty, and A♠/K♠.
                let other_hands = cur.all_hands_mask() & !cur.hands[root_seat as usize];
                let non_pen = legal & !PENALTY_MASK;
                if non_pen != 0 && (seen & !PENALTY_MASK) == 0 {
                    push_rep(
                        highest_danger_across_suits(non_pen, other_hands),
                        &mut seen,
                        &mut cands,
                        &mut n_cands,
                    );
                }
                if (legal & QS_MASK) != 0 {
                    push_rep(QUEEN_OF_SPADES_BIT, &mut seen, &mut cands, &mut n_cands);
                }
                if (legal & HEARTS_MASK) != 0 {
                    push_rep(
                        highest_bit(legal & HEARTS_MASK),
                        &mut seen,
                        &mut cands,
                        &mut n_cands,
                    );
                    push_rep(
                        lowest_bit(legal & HEARTS_MASK),
                        &mut seen,
                        &mut cands,
                        &mut n_cands,
                    );
                }
                if non_pen != 0 {
                    push_rep(
                        highest_danger_across_suits(non_pen, other_hands),
                        &mut seen,
                        &mut cands,
                        &mut n_cands,
                    );
                    push_rep(
                        lowest_danger_across_suits(non_pen, other_hands),
                        &mut seen,
                        &mut cands,
                        &mut n_cands,
                    );
                }
                if (legal & AS_MASK) != 0 {
                    push_rep(ACE_OF_SPADES_BIT, &mut seen, &mut cands, &mut n_cands);
                }
                if (legal & KS_MASK) != 0 {
                    push_rep(KING_OF_SPADES_BIT, &mut seen, &mut cands, &mut n_cands);
                }
            }
        }

        // Fill any remaining legal public reps up to cap
        let mut m = legal;
        while m != 0 && n_cands < IS_MAX_INTERNAL_BRANCH {
            let b = m.trailing_zeros() as u8;
            m &= m - 1;
            push_rep(b, &mut seen, &mut cands, &mut n_cands);
        }

        let count = n_cands.min(IS_MAX_INTERNAL_BRANCH);
        if count == 0 || self.edges.len() + count > IS_MAX_EDGES {
            return false;
        }

        let first_edge = self.edges.len() as u32;
        if count == 1 {
            self.edges.push(IsEdge {
                value_sum: 0,
                prior: 1.0,
                norm_sum: 0.0,
                visits: 0,
                avail_visits: 0,
                first_child: IS_NO_IDX,
                card_bit: cands[0],
                _pad: [0; 3],
            });
        } else {
            let pol_prior = 0.55f32;
            let alt_prior = (1.0 - pol_prior) / ((count - 1) as f32);
            let mut priors = [0.0f32; IS_MAX_INTERNAL_BRANCH];
            for (i, slot) in priors.iter_mut().take(count).enumerate() {
                *slot = if i == 0 { pol_prior } else { alt_prior };
            }

            if let Some(ref ev) = nn_eval {
                let nn_probs = ev.policy_probs(legal);
                let mut nn_p = [0.0f32; IS_MAX_INTERNAL_BRANCH];
                let mut m_all = legal;
                while m_all != 0 {
                    let b = m_all.trailing_zeros() as usize;
                    m_all &= m_all - 1;
                    let rep = pub_reps[b];
                    for i in 0..count {
                        if cands[i] == rep {
                            nn_p[i] += nn_probs[b];
                            break;
                        }
                    }
                }
                let mut sum_nn = 0.0f32;
                for p in &mut nn_p[..count] {
                    *p = p.max(0.02);
                    sum_nn += *p;
                }
                if sum_nn > 0.0 {
                    let inv = 1.0 / sum_nn;
                    for i in 0..count {
                        let np = nn_p[i] * inv;
                        priors[i] = (1.0 - policy_weight) * priors[i] + policy_weight * np;
                    }
                }

                // Place the highest-prior edge at slot 0 so PUCT's slot-0 FPU bonus matches it.
                let mut best_i = 0usize;
                for i in 1..count {
                    if priors[i] > priors[best_i] {
                        best_i = i;
                    }
                }
                if best_i != 0 {
                    cands.swap(0, best_i);
                    priors.swap(0, best_i);
                }
            }

            for i in 0..count {
                self.edges.push(IsEdge {
                    value_sum: 0,
                    prior: priors[i],
                    norm_sum: 0.0,
                    visits: 0,
                    avail_visits: 0,
                    first_child: IS_NO_IDX,
                    card_bit: cands[i],
                    _pad: [0; 3],
                });
            }
        }

        let node = &mut self.nodes[node_idx as usize];
        node.first_edge = first_edge;
        node.edge_count = count as u16;
        true
    }
}

thread_local! {
    static SO_ISMCTS_ARENA: RefCell<IsArena> = RefCell::new(IsArena::new());
}

/// Compact 18-bit public observation key for Trick-2 / Trick-3 Information-Set nodes.
/// Never reads hidden opponent card identities!
#[inline]
fn compact_is_obs_key(
    cur: &BitState,
    root_seat: u8,
    prev_trick_winner: u8,
    legal: u64,
    mctx: &MatchEvalContext,
) -> u64 {
    let winner_rel = ((prev_trick_winner + 4 - root_seat) & 3) as u64;
    let next_trick_len = (cur.trick_len & 3) as u64;
    let next_lead_suit = if cur.trick_len == 0 {
        4u64
    } else {
        (cur.trick_lead_suit & 3) as u64
    };
    let dirty_flag = if cur.trick_pts >= 13 {
        2u64
    } else if cur.trick_pts > 0 {
        1u64
    } else {
        0u64
    };
    let hearts_broken = u64::from(cur.hearts_broken);
    let follow_mask = if cur.trick_len > 0 {
        legal & SUIT_MASKS[cur.trick_lead_suit as usize]
    } else {
        0u64
    };
    let can_duck = if follow_mask != 0 {
        let win_bit = cur.trick_lead_suit * 13 + cur.trick_win_rank;
        u64::from((follow_mask & ((1u64 << win_bit) - 1)) != 0)
    } else {
        0u64
    };
    let mut takers = 0u8;
    let mut sole_taker = 0u8;
    for (i, &p) in cur.penalties.iter().enumerate() {
        if p > 0 {
            takers += 1;
            sole_taker = i as u8;
        }
    }
    let opp_moon = u64::from(
        (takers == 1
            && sole_taker != root_seat
            && (cur.penalties[sole_taker as usize] >= 4
                || mctx.moon_threat_opponent == Some(sole_taker)))
            || (takers == 0 && mctx.moon_threat_opponent.is_some_and(|t| t != root_seat)),
    );
    let cur_winner_rel = if cur.trick_len > 0 {
        ((cur.trick_winner + 4 - root_seat) & 3) as u64
    } else {
        0u64
    };
    let win_rank_bucket = if cur.trick_len == 0 || cur.trick_win_rank <= 5 {
        0u64 // leading or 2..=7
    } else if cur.trick_win_rank <= 8 {
        1u64 // 8..=10
    } else if cur.trick_win_rank <= 10 {
        2u64 // J..=Q
    } else {
        3u64 // K..=A
    };
    let qs_still_alive = u64::from((cur.all_hands_mask() & QS_MASK) != 0);
    let is_void_follow = u64::from(cur.trick_len > 0 && follow_mask == 0);
    winner_rel
        | (next_trick_len << 2)
        | (next_lead_suit << 4)
        | (dirty_flag << 7)
        | (hearts_broken << 9)
        | (can_duck << 10)
        | (opp_moon << 11)
        | (cur_winner_rel << 12)
        | (win_rank_bucket << 14)
        | (qs_still_alive << 16)
        | (is_void_follow << 17)
}

#[inline]
fn card_from_bit(bit: u8) -> Card {
    let suit = Suit::from_index((bit / 13) as usize).unwrap_or(Suit::Clubs);
    let rank = Rank::from_value((bit % 13) + 2).unwrap_or(Rank::Two);
    Card::new(rank, suit)
}

/// Public strictly non-peeking wrapper returning the 18-bit SO-ISMCTS observation key for `ctx`.
pub fn compact_is_obs_key_for_ctx(ctx: &BotContext<'_>, prev_trick_winner: PlayerPosition) -> u64 {
    let mctx = MatchEvalContext::from_ctx(ctx);
    let mut hands = [0u64; 4];
    for seat in PlayerPosition::LOOP {
        hands[seat.index()] = hand_to_mask(ctx.round.hand(seat));
    }
    let state =
        BitState::from_masks_round_and_voids(hands, ctx.round, tracker_known_voids(ctx.tracker));
    let root_seat = ctx.seat.index() as u8;
    let legal = state.legal_mask(root_seat);
    compact_is_obs_key(
        &state,
        root_seat,
        prev_trick_winner.index() as u8,
        legal,
        &mctx,
    )
}

/// Expand a fresh internal SO-ISMCTS node for `ctx` (using `root_public_alive` from an earlier
/// trick and `pol_card` as slot-0 policy card) and return `(expanded_edge_cards, selectable_cards)`
/// under `so_ismcts_avail_mask`.
pub fn so_ismcts_expand_and_selectable_cards(
    ctx: &BotContext<'_>,
    root_public_alive: &[Card],
    pol_card: Card,
    policy_weight: f32,
) -> (Vec<Card>, Vec<Card>) {
    let mut hands = [0u64; 4];
    for seat in PlayerPosition::LOOP {
        hands[seat.index()] = hand_to_mask(ctx.round.hand(seat));
    }
    let state =
        BitState::from_masks_round_and_voids(hands, ctx.round, tracker_known_voids(ctx.tracker));
    let root_seat = ctx.seat.index() as u8;
    let legal = state.legal_mask(root_seat);
    let public_alive = cards_to_mask(root_public_alive);

    let mctx = MatchEvalContext::from_ctx(ctx);
    let mut arena = IsArena::new();
    let Some(node_idx) = arena.alloc_node(0, IS_NO_IDX) else {
        return (Vec::new(), Vec::new());
    };
    if !arena.expand_internal_node(
        node_idx,
        &state,
        root_seat,
        legal,
        public_alive,
        card_to_bit(pol_card),
        policy_weight,
        &mctx,
    ) {
        return (Vec::new(), Vec::new());
    }

    let avail_mask = so_ismcts_avail_mask(&arena, node_idx, legal, &state);
    let node = arena.nodes[node_idx as usize];
    let start = node.first_edge as usize;
    let end = start + (node.edge_count as usize);
    let mut expanded = Vec::with_capacity(node.edge_count as usize);
    let mut selectable = Vec::with_capacity(node.edge_count as usize);
    for e in &arena.edges[start..end] {
        let c = card_from_bit(e.card_bit);
        expanded.push(c);
        if (avail_mask & (1u64 << e.card_bit)) != 0 {
            selectable.push(c);
        }
    }
    (expanded, selectable)
}

/// Advance `cur` from right after `root_seat` played a card until `root_seat`'s next turn
/// (completing the current trick and playing opponents' cards on the next trick via
/// `choose_policy_card`). Returns `Some(prev_trick_winner)` if `root_seat` has a next decision,
/// or `None` if the round reached a terminal state (`hands == 0` or `rem_pts == 0`).
#[inline]
fn advance_to_next_root_turn(
    cur: &mut BitState,
    root_seat: u8,
    mctx: &MatchEvalContext,
    nodes: &mut usize,
) -> Option<u8> {
    let mut prev_winner = cur.trick_leader;
    while cur.trick_len != 0 {
        let to_play = cur.to_play();
        if cur.hands[to_play as usize] == 0 {
            return None;
        }
        let legal = cur.legal_mask(to_play);
        if legal == 0 {
            return None;
        }
        *nodes += 1;
        let card_bit = choose_policy_card(cur, to_play, legal, mctx);
        let (next, completed) = cur.play_card(to_play, card_bit);
        *cur = next;
        if let Some((w, _)) = completed {
            prev_winner = w;
        }
    }

    if cur.hands[root_seat as usize] == 0 || cur.remaining_penalty_points() == 0 {
        return None;
    }

    while cur.to_play() != root_seat {
        let to_play = cur.to_play();
        if cur.hands[to_play as usize] == 0 {
            return None;
        }
        let legal = cur.legal_mask(to_play);
        if legal == 0 {
            return None;
        }
        *nodes += 1;
        let card_bit = choose_policy_card(cur, to_play, legal, mctx);
        let (next, _) = cur.play_card(to_play, card_bit);
        *cur = next;
    }

    Some(prev_winner)
}

/// Build the legal, equivalence-deduplicated availability bitmask for `select_so_ismcts_edge`.
///
/// Iterates the node's `<= 5` edges in index order (preserving slot 0 `pol_bit` / `PlayNet` top)
/// and keeps at most one legal edge per *current* equivalence class in `cur` via
/// `root_equivalence_reps(legal, cur)`.
///
/// Prevents both:
/// 1. Silently banning a tactical node edge (e.g. `9♣` at slot 0 when `8♣` died on Trick 1)
///    whose current equivalence class has a lower canonical rank (`7♣`).
/// 2. Splitting visits across two node edges that became equivalent in `cur`.
#[inline]
fn so_ismcts_avail_mask(arena: &IsArena, node_idx: u32, legal: u64, cur: &BitState) -> u64 {
    let node = arena.nodes[node_idx as usize];
    if node.edge_count == 0 || node.first_edge == IS_NO_IDX || legal == 0 {
        return 0;
    }
    let start = node.first_edge as usize;
    let end = start + (node.edge_count as usize);
    let reps = root_equivalence_reps(legal, cur);
    let mut seen_classes = 0u64;
    let mut avail_mask = 0u64;
    for e in &arena.edges[start..end] {
        let bit = e.card_bit;
        let bit_mask = 1u64 << bit;
        if (legal & bit_mask) == 0 {
            continue;
        }
        let class_mask = 1u64 << reps[bit as usize];
        if (seen_classes & class_mask) == 0 {
            seen_classes |= class_mask;
            avail_mask |= bit_mask;
        }
    }
    avail_mask
}

/// Select an edge at an expanded `IsNode` via Cowling-Powley-Whitehouse SO-ISMCTS PUCT,
/// updating `avail_visits` ONLY on edges legal in the sampled world.
#[inline]
fn select_so_ismcts_edge(
    arena: &mut IsArena,
    node_idx: u32,
    avail_mask: u64,
    c_puct: f32,
    parent_q_norm: f32,
) -> Option<u32> {
    let node = arena.nodes[node_idx as usize];
    if node.edge_count == 0 || node.first_edge == IS_NO_IDX {
        return None;
    }
    let start = node.first_edge as usize;
    let end = start + (node.edge_count as usize);
    let fpu = (parent_q_norm - 0.15).clamp(-4.0, 4.0);

    let mut best_idx = None;
    let mut best_score = f32::NEG_INFINITY;
    for (offset, e) in arena.edges[start..end].iter_mut().enumerate() {
        let ei = start + offset;
        if (avail_mask & (1u64 << e.card_bit)) == 0 {
            continue;
        }
        e.avail_visits += 1;
        let q = if e.visits > 0 {
            e.norm_sum / (e.visits as f32)
        } else if offset == 0 {
            parent_q_norm + 0.05
        } else {
            fpu
        };
        let u = c_puct * e.prior * ((e.avail_visits as f32).sqrt() / (1.0 + (e.visits as f32)));
        let score = q + u;
        if score > best_score {
            best_score = score;
            best_idx = Some(ei as u32);
        }
    }
    best_idx
}

/// Run a single SO-ISMCTS descent starting from an already-selected root edge `root_edge_idx`
/// on a concrete sampled world `root_state`, descending up to `max_tree_depth` (`1` = 2-trick,
/// `2` = 3-trick) of our own decisions, evaluating the leaf via rollout, `nn_leaf_utility`, or
/// their variance-reduced hybrid blend, and backpropagating exact raw utility `u` and
/// scale-normalized `u_norm` up the path.
#[inline]
#[allow(clippy::too_many_arguments)]
fn so_ismcts_descend_from_root_edge(
    arena: &mut IsArena,
    root_edge_idx: u32,
    root_state: &BitState,
    root_seat: u8,
    public_alive: u64,
    mctx: &MatchEvalContext,
    max_tree_depth: u8,
    c_puct: f32,
    ref_mean: i32,
    norm_scale: f32,
    nn_cfg: &NnPlayConfig,
    nodes_searched: &mut usize,
) -> i32 {
    let root_card = arena.edges[root_edge_idx as usize].card_bit;
    let (mut cur, _) = root_state.play_card(root_seat, root_card);

    let mut path_nodes = [0u32; 4];
    let mut path_edges = [0u32; 4];
    let mut path_n_nodes = 1usize;
    let mut path_n_edges = 1usize;
    path_nodes[0] = 0;
    path_edges[0] = root_edge_idx;

    let mut parent_edge_idx = root_edge_idx;
    let mut depth = 1u8;
    let mut at_root_turn = false;
    let mut reached_terminal = false;

    while depth <= max_tree_depth {
        let Some(prev_winner) =
            advance_to_next_root_turn(&mut cur, root_seat, mctx, nodes_searched)
        else {
            reached_terminal = true;
            break;
        };
        at_root_turn = true;
        let legal = cur.legal_mask(root_seat);
        if legal == 0 {
            reached_terminal = true;
            break;
        }
        let obs_key = compact_is_obs_key(&cur, root_seat, prev_winner, legal, mctx);
        let Some(child_node_idx) = arena.find_or_create_child(parent_edge_idx, obs_key) else {
            break;
        };
        path_nodes[path_n_nodes] = child_node_idx;
        path_n_nodes += 1;

        let needs_expand = arena.nodes[child_node_idx as usize].first_edge == IS_NO_IDX;
        if needs_expand {
            let pol_bit = choose_policy_card(&cur, root_seat, legal, mctx);
            if !arena.expand_internal_node(
                child_node_idx,
                &cur,
                root_seat,
                legal,
                public_alive,
                pol_bit,
                nn_cfg.policy_weight,
                mctx,
            ) {
                break;
            }
        }

        let avail_mask = so_ismcts_avail_mask(arena, child_node_idx, legal, &cur);
        let parent_e = arena.edges[parent_edge_idx as usize];
        let parent_q = if parent_e.visits > 0 {
            parent_e.norm_sum / (parent_e.visits as f32)
        } else {
            0.0
        };
        let Some(edge_idx) =
            select_so_ismcts_edge(arena, child_node_idx, avail_mask, c_puct, parent_q)
        else {
            break;
        };

        path_edges[path_n_edges] = edge_idx;
        path_n_edges += 1;

        let card_bit = arena.edges[edge_idx as usize].card_bit;
        *nodes_searched += 1;
        let (next, _) = cur.play_card(root_seat, card_bit);
        cur = next;
        at_root_turn = false;

        parent_edge_idx = edge_idx;
        if needs_expand {
            break;
        }
        depth += 1;
    }

    let w = nn_cfg.leaf_weight;
    let u = if reached_terminal {
        utility_for_seat(apply_moon_scoring(cur.penalties), root_seat, mctx)
    } else if w <= 0.0 {
        rollout_to_round_end(&cur, root_seat, mctx, nodes_searched)
    } else if !at_root_turn
        && advance_to_next_root_turn(&mut cur, root_seat, mctx, nodes_searched).is_none()
    {
        utility_for_seat(apply_moon_scoring(cur.penalties), root_seat, mctx)
    } else {
        // Bust-cliff Jensen guard: on match rounds where remaining points can cross 99 -> 100,
        // `MET(base + E[raw])` flattens the match-ending cliff; use pure rollout instead.
        let eff_w = if w < 0.999 && is_bust_cliff_leaf(&cur, mctx) {
            0.0
        } else {
            w
        };
        if eff_w <= 0.0 {
            rollout_to_round_end(&cur, root_seat, mctx, nodes_searched)
        } else if eff_w >= 0.999 {
            nn_leaf_utility(&cur, root_seat, mctx)
        } else {
            let nn_v = nn_leaf_utility(&cur, root_seat, mctx);
            let roll_v = rollout_to_round_end(&cur, root_seat, mctx, nodes_searched);
            ((1.0 - eff_w) * (roll_v as f32) + eff_w * (nn_v as f32)).round() as i32
        }
    };
    let u_norm = (((u - ref_mean) as f32) / norm_scale).clamp(-4.5, 4.5);

    for &n_idx in &path_nodes[..path_n_nodes] {
        arena.nodes[n_idx as usize].visits += 1;
    }
    for &e_idx in &path_edges[..path_n_edges] {
        let e = &mut arena.edges[e_idx as usize];
        e.visits += 1;
        e.value_sum += u as i64;
        e.norm_sum += u_norm;
    }
    u
}

/// Run Stage-2 Flat-Arena SO-ISMCTS over `shortlist_reps` (unique public equivalence reps)
/// for `SearchLookahead`. Returns `(root_value_sums, root_visit_counts, worlds_sampled_delta)`.
///
/// Uses CRN-paired worlds across shortlisted root contenders (zero deal-to-deal variance!) while
/// running full Cowling-Powley-Whitehouse SO-ISMCTS PUCT inside each root move's 2–3 trick subtree.
#[allow(clippy::too_many_arguments)]
fn run_so_ismcts_stage2(
    shortlist_reps: &[usize],
    legal_bits: &[u8],
    stage1_scores: &[i32],
    ctx: &BotContext<'_>,
    root_seat: u8,
    known_voids: [u8; 4],
    public_alive: u64,
    mctx: &MatchEvalContext,
    bp_per_pt: i32,
    deterministic: bool,
    stage2_deadline: Option<Instant>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    nn_cfg: &NnPlayConfig,
    sampler: &mut super::tracker::WorldSampler,
    rng: &mut SmallRng,
    nodes_searched: &mut usize,
) -> (Vec<i64>, Vec<u32>, usize) {
    let k = shortlist_reps.len();
    if k < 2 {
        return (vec![0; k], vec![0; k], 0);
    }

    let top_s1 = shortlist_reps
        .iter()
        .map(|&idx| stage1_scores[idx])
        .max()
        .unwrap_or(0);

    let max_tree_depth: u8 = 2;
    let c_puct: f32 = 0.65;
    let norm_scale = (10 * bp_per_pt).max(150) as f32;
    let ref_mean = top_s1;

    let max_paired_worlds: usize = if let Some(total_iters) = nn_cfg.iters_override {
        (total_iters / k).max(32)
    } else if nn_cfg.any_enabled() {
        if deterministic {
            (640 / k).clamp(128, 320)
        } else {
            #[cfg(target_arch = "wasm32")]
            let cap = (480 / k).clamp(96, 240);
            #[cfg(not(target_arch = "wasm32"))]
            let cap = (800 / k).clamp(160, 384);
            cap
        }
    } else if deterministic {
        (480 / k).clamp(96, 240)
    } else {
        #[cfg(target_arch = "wasm32")]
        let cap = (360 / k).clamp(72, 180);
        #[cfg(not(target_arch = "wasm32"))]
        let cap = (600 / k).clamp(120, 256);
        cap
    };

    let live_mcts_deadline = stage2_deadline;

    let mut out_sums = vec![0i64; k];
    let mut out_visits = vec![0u32; k];
    let mut worlds_done = 0usize;

    SO_ISMCTS_ARENA.with(|cell| {
        let mut arena = cell.borrow_mut();
        arena.reset();

        let _ = arena.alloc_node(0, IS_NO_IDX);
        arena.nodes[0].first_edge = 0;
        arena.nodes[0].edge_count = k as u16;
        for &idx in shortlist_reps {
            arena.edges.push(IsEdge {
                value_sum: 0,
                prior: 0.0,
                norm_sum: 0.0,
                visits: 0,
                avail_visits: 0,
                first_child: IS_NO_IDX,
                card_bit: legal_bits[idx],
                _pad: [0; 3],
            });
        }

        for _ in 0..max_paired_worlds {
            if let Some(c) = cancel
                && c.load(Ordering::Relaxed)
            {
                break;
            }
            if let Some(dl) = live_mcts_deadline
                && Instant::now() >= dl
            {
                break;
            }
            let hands = sampler.sample_masks(rng);
            let root_state = BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);

            for pos in 0..k {
                arena.edges[pos].avail_visits += 1;
                let _ = so_ismcts_descend_from_root_edge(
                    &mut arena,
                    pos as u32,
                    &root_state,
                    root_seat,
                    public_alive,
                    mctx,
                    max_tree_depth,
                    c_puct,
                    ref_mean,
                    norm_scale,
                    nn_cfg,
                    nodes_searched,
                );
            }
            worlds_done += 1;
        }

        for pos in 0..k {
            out_sums[pos] = arena.edges[pos].value_sum;
            out_visits[pos] = arena.edges[pos].visits;
        }
    });

    (out_sums, out_visits, worlds_done)
}

/// Reconcile Stage-2 CRN refinement scores on `shortlist` with Stage-1 scores on non-shortlist
/// moves so frozen Stage-1 scores can NEVER steal `best_move` from refined Stage-2 contenders.
fn reconcile_stage2_scores(
    stage1_scores: &[i32],
    shortlist: &[usize],
    shortlist_stage2_scores: &[i32],
) -> Vec<i32> {
    let mut final_scores = stage1_scores.to_vec();
    if shortlist.is_empty() {
        return final_scores;
    }
    let mut in_shortlist = vec![false; stage1_scores.len()];
    let mut sum_before = 0i64;
    let mut sum_after = 0i64;
    let mut min_short = i32::MAX;
    for (&idx, &s2) in shortlist.iter().zip(shortlist_stage2_scores.iter()) {
        in_shortlist[idx] = true;
        sum_before += stage1_scores[idx] as i64;
        sum_after += s2 as i64;
        final_scores[idx] = s2;
        if s2 < min_short {
            min_short = s2;
        }
    }
    let delta = ((sum_after - sum_before) / (shortlist.len() as i64)) as i32;
    let max_ns_shifted = (0..stage1_scores.len())
        .filter(|&i| !in_shortlist[i])
        .map(|i| stage1_scores[i].saturating_add(delta))
        .max();
    let extra_shift = match max_ns_shifted {
        Some(m) if m >= min_short => m.saturating_sub(min_short).saturating_add(1),
        _ => 0,
    };
    for (i, score) in final_scores.iter_mut().enumerate() {
        if !in_shortlist[i] {
            *score = stage1_scores[i]
                .saturating_add(delta)
                .saturating_sub(extra_shift);
        }
    }
    final_scores
}

/// Public bitmask of all cards still alive (in our own hand, on the current trick, or unseen in
/// `ctx.tracker`). Strictly fair: never inspects hidden opponent hands.
fn public_alive_mask(ctx: &BotContext<'_>) -> u64 {
    let mut alive = hand_to_mask(ctx.hand());
    for play in ctx.round.current_trick().plays() {
        alive |= 1u64 << card_to_bit(play.card);
    }
    for suit in Suit::ALL {
        for rank in Rank::ORDERED {
            let c = Card::new(rank, suit);
            if ctx.tracker.is_unseen(c) {
                alive |= 1u64 << card_to_bit(c);
            }
        }
    }
    alive
}

// ============================================================================
// Main Unified Entry Point
// ============================================================================

pub(crate) fn run_pimc_search(
    legal: &[Card],
    ctx: &BotContext<'_>,
    limit: Option<&DecisionLimit<'_>>,
) -> Option<DeepSearchResult> {
    if legal.is_empty() {
        return None;
    }

    // Fast path: forced single legal move (zero sampling, zero allocations)
    if legal.len() == 1 {
        let c = legal[0];
        return Some(DeepSearchResult {
            best_move: c,
            candidate_scores: vec![(c, 0)],
            nodes_searched: 1,
            worlds_sampled: 0,
            depth_reached: 0,
            elapsed_ms: 0,
            used_endgame_solver: false,
            tt_hits: 0,
        });
    }

    if let Some(l) = limit
        && l.expired()
    {
        return None;
    }

    // Warm up the one-time MET, BeliefNet, and PlayNet OnceLocks BEFORE starting the per-move
    // wall-clock timer so table/weight init never eats into the very first move's think budget.
    let is_search_diff = matches!(ctx.difficulty, BotDifficulty::SearchLookahead);
    let mctx = MatchEvalContext::from_ctx(ctx);
    warm_up_met(&mctx);
    let _ = belief_net();
    let nn_cfg = NnPlayConfig::from_env();
    if (is_search_diff && nn_cfg.any_enabled()) || (!is_search_diff && nn_cfg.leaf_weight > 0.0) {
        let _ = play_net();
    }
    let root_seat = ctx.seat.index() as u8;

    let start = Instant::now();

    let deterministic = is_deterministic_mode();
    let cap_ms = difficulty_time_cap_ms(ctx);
    let cancel = limit.and_then(|l| l.cancel);
    let ext_deadline = limit.and_then(|l| l.deadline);

    // 1. Exact Double-Dummy PIMC Endgame Solver when gated in (`<= 5` cards always; `6` cards
    //    for Search only when `remaining_penalty_points <= 8 || moon_possible`).
    // Cap `solve_pimc` to <= 80% (`<= 5` cards) or <= 75% (`6+` cards) of total move budget so a
    // timed-out endgame attempt NEVER starves the Stage-1 rollout fallback.
    let tried_endgame = should_use_exact_endgame(ctx);
    if tried_endgame {
        let soft_eg_dl = if !deterministic {
            let total_ms = match limit.and_then(|l| l.remaining_millis()) {
                Some(rem) => rem.min(cap_ms),
                None => cap_ms,
            };
            let eg_ms = if ctx.hand().len() <= 5 {
                ((total_ms as u64) * 4 / 5).max(4)
            } else {
                ((total_ms as u64) * 3 / 4).max(4)
            };
            let eg_dl = start + std::time::Duration::from_millis(eg_ms);
            Some(match ext_deadline {
                Some(ext) => ext.min(eg_dl),
                None => eg_dl,
            })
        } else {
            None
        };

        if let Some(eg) = EndgameSolver::solve_pimc_with_budget(legal, ctx, soft_eg_dl, limit) {
            let elapsed_ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
            return Some(DeepSearchResult {
                best_move: eg.best_move,
                candidate_scores: eg.candidate_scores,
                nodes_searched: eg.nodes_searched,
                worlds_sampled: eg.worlds_solved,
                depth_reached: ctx.hand().len().min(u8::MAX as usize) as u8,
                elapsed_ms,
                used_endgame_solver: true,
                tt_hits: eg.tt_hits,
            });
        }

        // If external limit itself expired/cancelled during endgame, stop immediately.
        if let Some(l) = limit
            && l.expired()
        {
            return None;
        }
    }

    let base_scores = PlayPlanner::explain_candidates(legal, ctx);

    let bp_per_pt = match_leverage_bp_per_pt(&mctx, root_seat);

    // 2. Whole-Trick Bitmask PIMC Search
    // Compute deadlines from `Instant::now()` AFTER any endgame attempt:
    // - Guarantee at least `min(world_count, 16)` Stage-1 rollout worlds (unless cancelled or
    //   external `limit` expires) for both Hard and Search.
    // - In LIVE `SearchLookahead` (`!deterministic && !tried_endgame`), cap Stage 1 at 45% of
    //   effective move budget so Stage-2 SO-ISMCTS is never starved to 0ms.
    let now = Instant::now();
    let world_count = pimc_world_count(ctx);
    let refine_worlds = pimc_refine_world_count(ctx);
    let min_fallback_worlds = world_count.min(16);
    let total_rem_ms = if tried_endgame {
        let elapsed_so_far = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
        cap_ms.saturating_sub(elapsed_so_far).max(15)
    } else {
        cap_ms
    };
    let cap_deadline = if deterministic {
        None
    } else {
        Some(now + std::time::Duration::from_millis(total_rem_ms as u64))
    };
    let stage1_deadline = if deterministic {
        None
    } else if !tried_endgame && refine_worlds > 0 {
        let eff_ms = match ext_deadline {
            Some(ext) => {
                let ext_rem = ext
                    .saturating_duration_since(now)
                    .as_millis()
                    .min(u32::MAX as u128) as u32;
                ext_rem.min(total_rem_ms)
            }
            None => total_rem_ms,
        };
        let s1_ms = ((eff_ms as u64) * 45 / 100).max(5);
        Some(now + std::time::Duration::from_millis(s1_ms))
    } else {
        cap_deadline
    };

    let stage1_should_stop = |done_worlds: usize| -> bool {
        if let Some(c) = cancel
            && c.load(Ordering::Relaxed)
        {
            return true;
        }
        if let Some(ext) = ext_deadline
            && Instant::now() >= ext
        {
            return true;
        }
        if done_worlds >= min_fallback_worlds
            && let Some(s1_dl) = stage1_deadline
            && Instant::now() >= s1_dl
        {
            return true;
        }
        false
    };

    let stage2_deadline = if deterministic {
        ext_deadline
    } else {
        match (ext_deadline, cap_deadline) {
            (Some(ext), Some(cap_dl)) => Some(ext.min(cap_dl)),
            (Some(ext), None) => Some(ext),
            (None, Some(cap_dl)) => Some(cap_dl),
            (None, None) => None,
        }
    };

    let trick_depth = target_trick_depth(ctx);
    let known_voids = tracker_known_voids(ctx.tracker);

    let seed = public_position_seed(ctx) ^ 0x9E37_79B9_7F4A_7C15;
    let mut rng = SmallRng::seed_from_u64(seed);

    let legal_bits: Vec<u8> = legal.iter().map(|&c| card_to_bit(c)).collect();
    let legal_mask = cards_to_mask(legal);
    let public_alive = public_alive_mask(ctx);
    let pub_reps = equivalence_reps_for_alive(legal_mask, public_alive);

    // Unique public equivalence representatives (ordered by first occurrence in `legal_bits`)
    let mut unique_pub_reps: Vec<u8> = Vec::with_capacity(legal.len());
    let mut seen_pub_mask = 0u64;
    for &bit in &legal_bits {
        let rep = pub_reps[bit as usize];
        let rm = 1u64 << rep;
        if (seen_pub_mask & rm) == 0 {
            seen_pub_mask |= rm;
            unique_pub_reps.push(rep);
        }
    }

    // Calibrated uncertainty-scaled PlayPlanner prior:
    // - Round 1 (`!is_match_round()`): exact centipoint caps (`-50 / -45 / -15 / 0`).
    // - Match rounds: scaled proportionally by `bp_per_pt / 100` so trailing seats' compressed
    //   10..40 bp MET equity is never drowned out by 1-ply non-MET heuristics.
    // - Moon-defense prior guard (P0 #5): when `mctx.moon_threat_opponent` is active AND letting
    //   them shoot does NOT clinch our match win, do NOT crush PlayPlanner's massive `-20,000`
    //   `feeding_moon_shooter` penalty down to `-15` / `0` at `hand_len >= 6`!
    let best_base = base_scores.iter().map(|&(_, s)| s).max().unwrap_or(0);
    let hand_len = ctx.hand().len();
    let committed_moon = mctx.self_moon_seat.is_some();
    let (prior_div, base_prior_cap) = if committed_moon {
        (30i32, 50i32)
    } else if hand_len >= 10 {
        (60i32, 45i32)
    } else if hand_len >= 7 {
        (90i32, 15i32)
    } else {
        (1i32, 0i32)
    };
    let prior_cap = if !mctx.is_match_round() || base_prior_cap == 0 {
        base_prior_cap
    } else {
        ((base_prior_cap * bp_per_pt) / 100).clamp(8, 220)
    };
    let guard_moon_feed = hand_len >= 6
        && mctx.moon_threat_opponent.is_some_and(|sh| {
            sh != root_seat && !shooter_moon_clinches_for_seat(&mctx, sh, root_seat)
        });
    let moon_def_cap = ((150 * bp_per_pt) / 100).clamp(150, 800);
    let priors: Vec<i32> = legal
        .iter()
        .map(|&card| {
            let base = base_scores
                .iter()
                .find(|(c, _)| *c == card)
                .map(|(_, s)| *s)
                .unwrap_or(0);
            let delta = base.saturating_sub(best_base);
            if guard_moon_feed && delta <= -10_000 {
                let eff_cap = prior_cap.max(moon_def_cap);
                let eff_div = if base_prior_cap > 0 { prior_div } else { 40 };
                let scaled = if !mctx.is_match_round() {
                    delta / eff_div
                } else {
                    ((delta as i64) * (bp_per_pt as i64) / ((eff_div as i64) * 100)) as i32
                };
                return scaled.clamp(-eff_cap, 0);
            }
            if prior_cap == 0 {
                return 0;
            }
            let scaled = if !mctx.is_match_round() {
                delta / prior_div
            } else {
                ((delta as i64) * (bp_per_pt as i64) / ((prior_div as i64) * 100)) as i32
            };
            scaled.clamp(-prior_cap, 0)
        })
        .collect();

    let mut score_sums = vec![0i64; legal.len()];
    let mut world_counts = vec![0usize; legal.len()];
    let mut worlds_sampled = 0usize;
    let mut nodes_searched = 0usize;
    let mut sampler = ctx.tracker.world_sampler(ctx.seat, ctx.round);

    // Stage 1: 2-round Sequential Halving with CRN when > 4 unique public equivalence classes
    // exist; concentrates the second half of Stage-1 rollouts on the top-4 unique reps.
    let use_halving = unique_pub_reps.len() > 4 && world_count >= 8;
    let round1_worlds = if use_halving {
        world_count / 2
    } else {
        world_count
    };

    for _ in 0..round1_worlds {
        if stage1_should_stop(worlds_sampled) {
            break;
        }

        let hands = sampler.sample_masks(&mut rng);
        let root_state = BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);

        // Collapse equivalent root moves within this sampled world
        let reps = root_equivalence_reps(legal_mask, &root_state);
        let mut rep_scores = [None::<i32>; 52];

        for &bit in &legal_bits {
            let rep = reps[bit as usize];
            if rep_scores[rep as usize].is_some() {
                continue;
            }
            let (next_state, _) = root_state.play_card(root_seat, rep);
            let v = rollout_to_round_end(&next_state, root_seat, &mctx, &mut nodes_searched);
            rep_scores[rep as usize] = Some(v);
        }

        for (idx, &bit) in legal_bits.iter().enumerate() {
            let rep = reps[bit as usize];
            score_sums[idx] += rep_scores[rep as usize].unwrap_or(0) as i64;
            world_counts[idx] += 1;
        }
        worlds_sampled += 1;
    }

    if worlds_sampled == 0 {
        let cancelled = cancel.is_some_and(|c| c.load(Ordering::Relaxed));
        let ext_expired = ext_deadline.is_some_and(|ext| Instant::now() >= ext);
        if cancelled || ext_expired {
            return None;
        }
    }

    let r1_scores: Vec<i32> = (0..legal.len())
        .map(|idx| {
            if world_counts[idx] > 0 {
                let avg = (score_sums[idx] / (world_counts[idx] as i64)) as i32;
                avg + priors[idx]
            } else {
                base_scores
                    .iter()
                    .find(|(c, _)| *c == legal[idx])
                    .map(|(_, s)| *s)
                    .unwrap_or(0)
            }
        })
        .collect();

    let mut stage1_scores = r1_scores.clone();

    // Round 2 of Sequential Halving: top-4 unique public equivalence classes get the remaining
    // Stage-1 CRN worlds, then reconcile non-top-4 display scores so eliminated moves stay below.
    if use_halving && worlds_sampled > 0 && worlds_sampled < world_count {
        let mut ranked_r1: Vec<(usize, i32)> =
            (0..legal.len()).map(|idx| (idx, r1_scores[idx])).collect();
        ranked_r1.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| card_sort_key(legal[a.0]).cmp(&card_sort_key(legal[b.0])))
        });

        let mut top4_pub_mask = 0u64;
        let mut top4_reps: Vec<u8> = Vec::with_capacity(4);
        for &(idx, _) in &ranked_r1 {
            let prep = pub_reps[legal_bits[idx] as usize];
            let pm = 1u64 << prep;
            if (top4_pub_mask & pm) == 0 {
                top4_pub_mask |= pm;
                top4_reps.push(prep);
                if top4_reps.len() == 4 {
                    break;
                }
            }
        }

        let top4_expanded: Vec<usize> = (0..legal.len())
            .filter(|&idx| (top4_pub_mask & (1u64 << pub_reps[legal_bits[idx] as usize])) != 0)
            .collect();
        let top4_mask = top4_expanded
            .iter()
            .fold(0u64, |acc, &idx| acc | (1u64 << legal_bits[idx]));

        let mut r2_done = 0usize;
        let r2_target = world_count - worlds_sampled;
        for _ in 0..r2_target {
            if stage1_should_stop(worlds_sampled) {
                break;
            }
            let hands = sampler.sample_masks(&mut rng);
            let root_state = BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);
            let reps = root_equivalence_reps(top4_mask, &root_state);
            let mut rep_scores = [None::<i32>; 52];

            for &idx in &top4_expanded {
                let rep = reps[legal_bits[idx] as usize];
                if rep_scores[rep as usize].is_some() {
                    continue;
                }
                let (next_state, _) = root_state.play_card(root_seat, rep);
                let v = rollout_to_round_end(&next_state, root_seat, &mctx, &mut nodes_searched);
                rep_scores[rep as usize] = Some(v);
            }

            for &idx in &top4_expanded {
                let rep = reps[legal_bits[idx] as usize];
                score_sums[idx] += rep_scores[rep as usize].unwrap_or(0) as i64;
                world_counts[idx] += 1;
            }
            r2_done += 1;
            worlds_sampled += 1;
        }

        if r2_done > 0 {
            let top4_r12_scores: Vec<i32> = top4_expanded
                .iter()
                .map(|&idx| {
                    let avg = (score_sums[idx] / (world_counts[idx] as i64)) as i32;
                    avg + priors[idx]
                })
                .collect();
            stage1_scores = reconcile_stage2_scores(&r1_scores, &top4_expanded, &top4_r12_scores);
        }
    }

    // Stage 2 (SearchLookahead & FutureHard): deduplicate contenders by public equivalence class
    // BEFORE `.take(3)` so adjacent cards (e.g. 6♣, 7♣, 8♣) never crowd out genuine #2/#3 moves,
    // refine unique reps with Double-Estimator Information-Set 2-trick lookahead, and propagate
    // refined scores to equivalent siblings before `reconcile_stage2_scores`.
    let mut final_scores = stage1_scores.clone();
    if refine_worlds > 0 && worlds_sampled > 0 && unique_pub_reps.len() >= 2 {
        let mut ranked_idx: Vec<(usize, i32)> = (0..legal.len())
            .map(|idx| (idx, stage1_scores[idx]))
            .collect();
        ranked_idx.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| card_sort_key(legal[a.0]).cmp(&card_sort_key(legal[b.0])))
        });

        let top_score = ranked_idx[0].1;
        let is_search_diff = matches!(ctx.difficulty, BotDifficulty::SearchLookahead);
        let base_gap = if is_search_diff { 260 } else { 250 };
        let close_gap = if !mctx.is_match_round() {
            base_gap
        } else {
            let scaled = (base_gap * bp_per_pt) / 100;
            let min_gap = if mctx.bust_relevant && bp_per_pt >= 40 {
                550
            } else {
                80
            };
            scaled.clamp(min_gap, 2_500)
        };
        let shortlist_cap = 3usize;
        let mut shortlist_reps: Vec<usize> = Vec::with_capacity(shortlist_cap);
        let mut shortlist_pub_reps: Vec<u8> = Vec::with_capacity(shortlist_cap);
        let mut seen_s2_mask = 0u64;
        for &(idx, score) in &ranked_idx {
            if top_score - score > close_gap {
                break;
            }
            let prep = pub_reps[legal_bits[idx] as usize];
            let pm = 1u64 << prep;
            if (seen_s2_mask & pm) != 0 {
                continue;
            }
            seen_s2_mask |= pm;
            shortlist_reps.push(idx);
            shortlist_pub_reps.push(prep);
            if shortlist_reps.len() == shortlist_cap {
                break;
            }
        }

        if shortlist_reps.len() >= 2 {
            if is_search_diff {
                // Stage 2 for `SearchLookahead`: Zero-Allocation Flat-Arena 2-3 Trick SO-ISMCTS!
                let (mcts_sums, mcts_visits, mcts_worlds) = run_so_ismcts_stage2(
                    &shortlist_reps,
                    &legal_bits,
                    &stage1_scores,
                    ctx,
                    root_seat,
                    known_voids,
                    public_alive,
                    &mctx,
                    bp_per_pt,
                    deterministic,
                    stage2_deadline,
                    cancel,
                    &nn_cfg,
                    &mut sampler,
                    &mut rng,
                    &mut nodes_searched,
                );
                worlds_sampled += mcts_worlds;

                if mcts_worlds > 0 {
                    let mut shortlist_expanded: Vec<usize> = Vec::with_capacity(legal.len());
                    let mut shortlist_expanded_scores: Vec<i32> = Vec::with_capacity(legal.len());

                    for (pos, (&rep_idx, &prep)) in shortlist_reps
                        .iter()
                        .zip(shortlist_pub_reps.iter())
                        .enumerate()
                    {
                        let s1_n = world_counts[rep_idx] as i64;
                        let s2_n = mcts_visits[pos] as i64;
                        let combined_base = if s1_n + s2_n > 0 {
                            ((score_sums[rep_idx] + mcts_sums[pos]) / (s1_n + s2_n)) as i32
                        } else {
                            stage1_scores[rep_idx] - priors[rep_idx]
                        };

                        // Propagate refined Stage-2 base score to every publicly equivalent sibling,
                        // preserving each sibling's own PlayPlanner prior tie-breaker.
                        for sib_idx in 0..legal.len() {
                            if pub_reps[legal_bits[sib_idx] as usize] == prep {
                                shortlist_expanded.push(sib_idx);
                                shortlist_expanded_scores.push(combined_base + priors[sib_idx]);
                            }
                        }
                    }

                    final_scores = reconcile_stage2_scores(
                        &stage1_scores,
                        &shortlist_expanded,
                        &shortlist_expanded_scores,
                    );
                }
            } else {
                // Fast 1-arm Policy CRN Stage 2 for `FutureHard`: zero discarded arm compute,
                // low latency and strictly lower variance.
                let mut s2_sums = vec![0i64; shortlist_reps.len()];
                let mut s2_worlds = 0usize;

                for _ in 0..refine_worlds {
                    if let Some(c) = cancel
                        && c.load(Ordering::Relaxed)
                    {
                        break;
                    }
                    if let Some(dl) = stage2_deadline
                        && Instant::now() >= dl
                    {
                        break;
                    }
                    let hands = sampler.sample_masks(&mut rng);
                    let root_state =
                        BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);

                    for (pos, &idx) in shortlist_reps.iter().enumerate() {
                        let (mut next_state, _) = root_state.play_card(root_seat, legal_bits[idx]);
                        let v = if nn_cfg.leaf_weight > 0.0 {
                            if advance_to_next_root_turn(
                                &mut next_state,
                                root_seat,
                                &mctx,
                                &mut nodes_searched,
                            )
                            .is_none()
                            {
                                utility_for_seat(
                                    apply_moon_scoring(next_state.penalties),
                                    root_seat,
                                    &mctx,
                                )
                            } else {
                                let eff_w = if nn_cfg.leaf_weight < 0.999
                                    && is_bust_cliff_leaf(&next_state, &mctx)
                                {
                                    0.0
                                } else {
                                    nn_cfg.leaf_weight
                                };
                                if eff_w <= 0.0 {
                                    rollout_to_round_end(
                                        &next_state,
                                        root_seat,
                                        &mctx,
                                        &mut nodes_searched,
                                    )
                                } else if eff_w >= 0.999 {
                                    nn_leaf_utility(&next_state, root_seat, &mctx)
                                } else {
                                    let nn_v = nn_leaf_utility(&next_state, root_seat, &mctx);
                                    let roll_v = rollout_to_round_end(
                                        &next_state,
                                        root_seat,
                                        &mctx,
                                        &mut nodes_searched,
                                    );
                                    ((1.0 - eff_w) * (roll_v as f32) + eff_w * (nn_v as f32))
                                        .round() as i32
                                }
                            }
                        } else {
                            rollout_to_round_end(&next_state, root_seat, &mctx, &mut nodes_searched)
                        };
                        s2_sums[pos] += v as i64;
                    }
                    s2_worlds += 1;
                    worlds_sampled += 1;
                }

                if s2_worlds > 0 {
                    let s2_n = s2_worlds as i64;
                    let mut shortlist_expanded: Vec<usize> = Vec::with_capacity(legal.len());
                    let mut shortlist_expanded_scores: Vec<i32> = Vec::with_capacity(legal.len());

                    for (pos, (&rep_idx, &prep)) in shortlist_reps
                        .iter()
                        .zip(shortlist_pub_reps.iter())
                        .enumerate()
                    {
                        let s1_n = world_counts[rep_idx] as i64;
                        let combined_base =
                            ((score_sums[rep_idx] + s2_sums[pos]) / (s1_n + s2_n)) as i32;

                        for sib_idx in 0..legal.len() {
                            if pub_reps[legal_bits[sib_idx] as usize] == prep {
                                shortlist_expanded.push(sib_idx);
                                shortlist_expanded_scores.push(combined_base + priors[sib_idx]);
                            }
                        }
                    }

                    final_scores = reconcile_stage2_scores(
                        &stage1_scores,
                        &shortlist_expanded,
                        &shortlist_expanded_scores,
                    );
                }
            }
        }
    }

    let mut candidates: Vec<(Card, i32)> = Vec::with_capacity(legal.len());
    for (idx, &card) in legal.iter().enumerate() {
        candidates.push((card, final_scores[idx]));
    }

    candidates.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| card_sort_key(a.0).cmp(&card_sort_key(b.0)))
    });

    let elapsed_ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
    let best_move = candidates[0].0;

    Some(DeepSearchResult {
        best_move,
        candidate_scores: candidates,
        nodes_searched,
        worlds_sampled,
        depth_reached: trick_depth,
        elapsed_ms,
        used_endgame_solver: false,
        tt_hits: 0,
    })
}

// ============================================================================
// Bitmask PIMC Passing (CRN full-round simulation over top PassPlanner triples)
// ============================================================================

#[allow(dead_code)] // Called by choose_pass_pimc (wired from PassPlanner::choose after merge)
#[inline]
fn pass_splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Fast bitmask 13-card opening moon-hand evaluator aligned 1-to-1 with `mod.rs::evaluate_moon_hand`:
/// returns `(winners, losers, strict_losers, has_heart_control)`.
#[inline]
fn eval_opening_moon_mask(hand: u64) -> (u32, u32, u32, bool) {
    const ACE_H: u64 = 1u64 << (3 * 13 + 12);
    const KING_H: u64 = 1u64 << (3 * 13 + 11);

    let hearts = hand & HEARTS_MASK;
    let heart_cnt = hearts.count_ones();
    let has_heart_control =
        (hearts & ACE_H) != 0 && (heart_cnt >= 3 || (heart_cnt >= 2 && (hearts & KING_H) != 0));

    let mut winners = 0u32;
    let mut losers = 0u32;
    let mut strict_losers = 0u32;

    for (suit, &sm) in SUIT_MASKS.iter().enumerate() {
        let s = (hand & sm) >> (suit * 13);
        if s == 0 {
            continue;
        }
        let cnt = s.count_ones();
        let top3_gaps = (0x1C00u64 & !s).count_ones();
        let top4_gaps = (0x1E00u64 & !s).count_ones();
        let top5_gaps = (0x1F00u64 & !s).count_ones();
        let long_running =
            cnt >= 6 && (top3_gaps == 0 || (top4_gaps <= 1 && (top5_gaps <= 1 || cnt >= 7)));

        let mut holes = 0u32;
        let mut top_solid = 0u32;
        let mut suit_strict_non_top = 0u32;
        let mut seen_one_gap_loser = false;
        let mut r = 12i32;
        while r >= 0 {
            if (s & (1u64 << r)) != 0 {
                if holes == 0 {
                    top_solid += 1;
                } else {
                    suit_strict_non_top += 1;
                }
                let is_winner = if holes == 0 || long_running {
                    true
                } else if holes == 1 && cnt >= 4 {
                    if !seen_one_gap_loser {
                        seen_one_gap_loser = true;
                        false
                    } else {
                        true
                    }
                } else {
                    false
                };
                if is_winner {
                    winners += 1;
                } else {
                    losers += 1;
                }
            } else {
                holes += 1;
            }
            r -= 1;
        }
        let unseen_opp = 13u32.saturating_sub(cnt);
        if top_solid < unseen_opp {
            strict_losers += suit_strict_non_top;
        }
    }

    (winners, losers, strict_losers, has_heart_control)
}

/// Fast bitmask opponent pass heuristic: returns a 3-bit mask of the 3 cards an opponent
/// would typically pass from a 13-card hand (~60ns, zero heap allocations).
/// Direction-aware (`Left`/`Right`/`Across`), score-aware (kingmaker avoidance, bust-target
/// feeding, hunt-leader pressure, self-bust urgency), counts held `A♠`/`K♠` alongside `Q♠` as
/// guards, penalizes doubleton minor honors (`A♦ 5♦`), checks complete voiding of 2/3-card minor
/// suits, and detects moon-pass hands (`winners >= 7` with heart control) to keep winners and pass losers.
#[inline]
fn fast_bitmask_pass(
    hand: u64,
    direction: PassingDirection,
    base_scores: [u32; 4],
    seat: usize,
    target: usize,
) -> u64 {
    let mut suit_cnt = [0i32; 4];
    for (s, &sm) in SUIT_MASKS.iter().enumerate() {
        suit_cnt[s] = (hand & sm).count_ones() as i32;
    }

    // Score-aware match flags (no-op on Round 1 / tied or already-busted scores)
    let min_score = base_scores.into_iter().min().unwrap_or(0);
    let max_score = base_scores.into_iter().max().unwrap_or(0);
    let score_active = max_score > min_score && max_score < 100 && seat != target;
    let opp_score = base_scores[seat & 3];
    let tgt_score = base_scores[target & 3];
    let kingmaker_target = score_active
        && opp_score > min_score
        && (82..100).contains(&tgt_score)
        && (0..4usize).any(|s| s != (seat & 3) && s != (target & 3) && base_scores[s] <= opp_score);
    let sole_leader = score_active
        && opp_score == min_score
        && base_scores.iter().filter(|&&sc| sc == min_score).count() == 1;
    let bust_target = sole_leader && (85..100).contains(&tgt_score);
    let hunt_leader = score_active
        && !kingmaker_target
        && tgt_score == min_score
        && (opp_score > min_score || max_score.saturating_sub(min_score) >= 10);
    let self_danger = score_active && !kingmaker_target && opp_score >= 75;

    // Aligned moon-pass detection (`winners >= 7` with heart control & <= 5 pre-pass losers,
    // or 0 strict losers)
    let (m_winners, m_losers, m_strict_losers, m_heart_ctrl) = eval_opening_moon_mask(hand);
    if m_strict_losers == 0 || (m_heart_ctrl && m_winners >= 7 && m_losers <= 5) {
        // Moon pass: pass the 3 weakest non-honor losers (preferring low cards in short non-heart
        // suits to strip losers while preserving every A/K/Q and boss hearts).
        let mut top_scores = [i32::MIN; 3];
        let mut top_bits = [0u8; 3];
        let mut m = hand;
        while m != 0 {
            let bit = m.trailing_zeros() as u8;
            m &= m - 1;
            let suit = (bit / 13) as usize;
            let rank = (bit % 13) as i32;
            let cnt = suit_cnt[suit];
            let is_top_honor = rank >= 10;
            let score = if is_top_honor {
                -500 - rank * 10 - if suit == 3 { 80 } else { 0 }
            } else {
                let short_bonus = if suit < 3 && cnt <= 3 {
                    (4 - cnt) * 18
                } else {
                    0
                };
                let heart_pen = if suit == 3 { -25 } else { 0 };
                let two_c_bonus = if bit == 0 { 12 } else { 0 };
                (12 - rank) * 10 + short_bonus + heart_pen + two_c_bonus
            };
            if score > top_scores[0] {
                top_scores[2] = top_scores[1];
                top_bits[2] = top_bits[1];
                top_scores[1] = top_scores[0];
                top_bits[1] = top_bits[0];
                top_scores[0] = score;
                top_bits[0] = bit;
            } else if score > top_scores[1] {
                top_scores[2] = top_scores[1];
                top_bits[2] = top_bits[1];
                top_scores[1] = score;
                top_bits[1] = bit;
            } else if score > top_scores[2] {
                top_scores[2] = score;
                top_bits[2] = bit;
            }
        }
        return (1u64 << top_bits[0]) | (1u64 << top_bits[1]) | (1u64 << top_bits[2]);
    }

    let low_spade_guards =
        (hand & SUIT_MASKS[2] & ((1u64 << QUEEN_OF_SPADES_BIT) - 1)).count_ones() as i32;
    // Count held A♠/K♠ alongside Q♠ as spade guards for Q♠!
    let qs_guards = (hand & SUIT_MASKS[2] & !QS_MASK).count_ones() as i32;
    let safe_high_spade = low_spade_guards >= 3 || ((hand & QS_MASK) != 0 && qs_guards >= 4);

    // Direction-aware spade guard nuance (aligned with `pass.rs`):
    // - 3-guard Q♠ scores near 56 (Left) / 72 (Across/Hold) / 86 (Right).
    // - Unguarded A♠/K♠ (<= 2 guards) are riskier to hold when passing Left.
    let (qs_dir_adj, hi_spade_dir_adj) = match direction {
        PassingDirection::Left => (4i32, 4i32),
        PassingDirection::Right => (2i32, -2i32),
        PassingDirection::Across | PassingDirection::Hold => (0, 0),
    };
    let mut qs_score = if qs_guards >= 4 {
        40
    } else if qs_guards == 3 {
        match direction {
            PassingDirection::Left => 56,
            PassingDirection::Across | PassingDirection::Hold => 72,
            PassingDirection::Right => 86,
        }
    } else {
        132 + qs_dir_adj
    };
    if kingmaker_target {
        qs_score -= 180;
    } else {
        if bust_target {
            qs_score += if qs_guards < 4 { 45 } else { 20 };
        }
        if hunt_leader && qs_guards < 4 {
            let gap_step = (opp_score.saturating_sub(min_score).min(40) / 10) as i32;
            qs_score += 18 + gap_step * 5;
        }
        if self_danger && qs_guards < 4 {
            qs_score += 18;
        }
    }

    let heart_score_adj = |rank: i32| -> i32 {
        if kingmaker_target {
            if tgt_score >= 98 { -60 } else { -30 }
        } else if rank >= 5 {
            let mut adj = 0i32;
            if bust_target {
                adj += 18;
            }
            if hunt_leader {
                let gap_step = (opp_score.saturating_sub(min_score).min(40) / 10) as i32;
                adj += 8 + gap_step * 3;
            }
            if self_danger {
                adj += 10;
            }
            adj
        } else {
            0
        }
    };

    let mut top_scores = [i32::MIN; 3];
    let mut top_bits = [0u8; 3];
    let mut card_scores = [i32::MIN; 52];

    let mut m = hand;
    while m != 0 {
        let bit = m.trailing_zeros() as u8;
        m &= m - 1;
        let suit = (bit / 13) as usize;
        let rank = (bit % 13) as i32; // 0=2 .. 12=A
        let cnt = suit_cnt[suit];

        let score = if bit == QUEEN_OF_SPADES_BIT {
            qs_score
        } else if bit == ACE_OF_SPADES_BIT {
            if safe_high_spade {
                36
            } else {
                114 + hi_spade_dir_adj
            }
        } else if bit == KING_OF_SPADES_BIT {
            if safe_high_spade {
                32
            } else {
                102 + hi_spade_dir_adj
            }
        } else if suit == 3 {
            // Hearts: pass high honors, keep low hearts as cushions (adjusted by match score)
            let base_h = match rank {
                12 => 78,
                11 => 70,
                10 => 62,
                9 => 50,
                8 => 38,
                _ => rank * 3,
            };
            base_h + heart_score_adj(rank)
        } else if suit < 2 {
            // Clubs / Diamonds: singleton gets immediate void bonus; doubleton minor honors
            // (e.g. A♦ 5♦, K♣ 4♣) get an explicit trap penalty; 2/3-card complete voids are
            // evaluated explicitly as full-suit packages below.
            let singleton_bonus = if cnt == 1 { 40 } else { 0 };
            let doubleton_honor_pen = if cnt == 2 {
                match rank {
                    12 => 18,
                    11 => 14,
                    10 => 10,
                    _ => 0,
                }
            } else {
                0
            };
            let honor_bonus = match rank {
                12 => 56,
                11 => 46,
                10 => 36,
                9 => 24,
                _ => rank * 2,
            };
            let two_clubs_adj = if bit == 0 && cnt >= 3 { -8 } else { 0 };
            singleton_bonus + doubleton_honor_pen + honor_bonus + two_clubs_adj
        } else {
            // Spades below Q♠: keep as guards unless completely short
            if rank >= 9 { 18 } else { rank }
        };

        card_scores[bit as usize] = score;

        // Insert into top-3 array (descending)
        if score > top_scores[0] {
            top_scores[2] = top_scores[1];
            top_bits[2] = top_bits[1];
            top_scores[1] = top_scores[0];
            top_bits[1] = top_bits[0];
            top_scores[0] = score;
            top_bits[0] = bit;
        } else if score > top_scores[1] {
            top_scores[2] = top_scores[1];
            top_bits[2] = top_bits[1];
            top_scores[1] = score;
            top_bits[1] = bit;
        } else if score > top_scores[2] {
            top_scores[2] = score;
            top_bits[2] = bit;
        }
    }

    let mut best_mask = (1u64 << top_bits[0]) | (1u64 << top_bits[1]) | (1u64 << top_bits[2]);
    let mut best_total = top_scores[0]
        .saturating_add(top_scores[1])
        .saturating_add(top_scores[2]);

    // Complete-void check for 2-card and 3-card minor suits (Clubs / Diamonds):
    // reward voiding the entire suit as a package instead of stranding a singleton.
    for (s, &sm) in SUIT_MASKS.iter().enumerate().take(2) {
        let cnt = suit_cnt[s];
        let suit_cards = hand & sm;
        if cnt == 3 {
            let mut sum = 0i32;
            let mut cm = suit_cards;
            while cm != 0 {
                let b = cm.trailing_zeros() as usize;
                cm &= cm - 1;
                sum = sum.saturating_add(card_scores[b]);
            }
            let void_bonus = if s == 0 && (suit_cards & TWO_OF_CLUBS_MASK) != 0 {
                110
            } else {
                135
            };
            let cand_total = sum.saturating_add(void_bonus);
            if cand_total > best_total {
                best_total = cand_total;
                best_mask = suit_cards;
            }
        } else if cnt == 2 {
            let mut sum = 0i32;
            let mut cm = suit_cards;
            while cm != 0 {
                let b = cm.trailing_zeros() as usize;
                cm &= cm - 1;
                sum = sum.saturating_add(card_scores[b]);
            }
            // Pick best 3rd card outside this minor suit
            let mut best_other_bit = 0u8;
            let mut best_other_score = i32::MIN;
            let mut om = hand & !sm;
            while om != 0 {
                let b = om.trailing_zeros() as usize;
                om &= om - 1;
                if card_scores[b] > best_other_score {
                    best_other_score = card_scores[b];
                    best_other_bit = b as u8;
                }
            }
            if best_other_score > i32::MIN {
                let void_bonus = if s == 0 && (suit_cards & TWO_OF_CLUBS_MASK) != 0 {
                    95
                } else {
                    115
                };
                let cand_total = sum
                    .saturating_add(best_other_score)
                    .saturating_add(void_bonus);
                if cand_total > best_total {
                    best_total = cand_total;
                    best_mask = suit_cards | (1u64 << best_other_bit);
                }
            }
        }
    }

    best_mask
}

/// Lightweight bitmask check on our actual post-pass 13-card hand to decide whether THIS
/// candidate's post-pass hand should roll out with `self_moon_seat = Some(our_seat)`.
/// Aligned 1-to-1 with `mod.rs::evaluate_moon_hand`: requires `A♥` + heart depth (or 0 strict
/// losers), charges 1 mandatory loser under `holes == 1 && cnt >= 4`, and uses exact `cnt >= 6`
/// running-suit criteria (`top3_gaps == 0 || (top4_gaps <= 1 && (top5_gaps <= 1 || cnt >= 7))`).
#[inline]
fn post_pass_hand_supports_moon(hand: u64, mctx: &MatchEvalContext, seat: u8) -> bool {
    let (winners, losers, strict_losers, has_heart_control) = eval_opening_moon_mask(hand);
    if strict_losers == 0 {
        return true;
    }
    if !has_heart_control {
        return false;
    }

    let trailing_by_over_15 = if mctx.is_match_round() {
        let min_s = mctx.base_scores.into_iter().min().unwrap_or(0);
        mctx.base_scores[seat as usize].saturating_sub(min_s) > 15
    } else {
        false
    };

    (winners >= 9 && losers <= 4)
        || (winners >= 8 && losers <= 2)
        || (trailing_by_over_15 && winners >= 8 && losers <= 3)
}

/// Evaluate candidate pass triples via Common Random Numbers full-round bitmask PIMC rollouts.
/// Strictly fair & deterministic: RNG seed depends ONLY on `ctx.seat`, `ctx.hand()`,
/// `ctx.passing_direction`, and `ctx.scores` — never reads hidden opponent hands.
pub fn choose_pass_pimc(ctx: &BotContext<'_>, candidates: &[[Card; 3]]) -> Option<[Card; 3]> {
    let scored: Vec<([Card; 3], i32)> = candidates
        .iter()
        .enumerate()
        .map(|(idx, &triple)| (triple, -(idx as i32) * 300))
        .collect();
    choose_pass_pimc_scored(ctx, &scored, None)
}

#[inline]
fn pass_pimc_cand_mctx(
    mctx: &MatchEvalContext,
    post_pass_our_hand: u64,
    cand_mask: u64,
    our_seat: u8,
    pass_target: usize,
) -> MatchEvalContext {
    let mut cand_mctx = *mctx;
    cand_mctx.self_moon_seat =
        post_pass_hand_supports_moon(post_pass_our_hand, mctx, our_seat).then_some(our_seat);
    cand_mctx.qs_known_holder = if (cand_mask & QS_MASK) != 0 {
        Some(pass_target as u8)
    } else {
        None
    };
    cand_mctx
}

/// Evaluate up to 16 scored candidate pass triples (`(triple, planner_score)`) via Common Random
/// Numbers full-round bitmask PIMC rollouts with multi-stage Sequential Halving, MET utility,
/// calibrated PassPlanner score-delta prior, and strict `DecisionLimit` + wall-clock safety cap.
/// - `SearchLookahead` (`> 6` candidates): 3-stage halving `N×48 -> top-4×128 -> top-2×256`
/// - `SearchLookahead` (`<= 6` candidates): 2-stage halving `N×96 -> top-2/3×256`
/// - `FutureHard` (and others): 2-stage halving `N×48 -> top-2×64`
pub fn choose_pass_pimc_scored(
    ctx: &BotContext<'_>,
    candidates: &[([Card; 3], i32)],
    limit: Option<&DecisionLimit<'_>>,
) -> Option<[Card; 3]> {
    if candidates.is_empty() {
        return None;
    }
    if let Some(l) = limit
        && l.expired()
    {
        return None;
    }

    const MAX_PASS_CANDIDATES: usize = 16;
    let our_hand_mask = hand_to_mask(ctx.hand());
    let mut valid: Vec<([Card; 3], u64, i32)> =
        Vec::with_capacity(candidates.len().min(MAX_PASS_CANDIDATES));
    for &(triple, score) in candidates {
        let m = cards_to_mask(&triple);
        if m.count_ones() == 3
            && (m & !our_hand_mask) == 0
            && !valid.iter().any(|&(_, em, _)| em == m)
        {
            valid.push((triple, m, score));
            if valid.len() == MAX_PASS_CANDIDATES {
                break;
            }
        }
    }
    if valid.is_empty() {
        return None;
    }
    if valid.len() == 1
        || !ctx.passing_direction.requires_selection()
        || our_hand_mask.count_ones() != 13
    {
        return Some(valid[0].0);
    }

    // Build deterministic seed strictly from public scores + direction + our seat + our 13-card hand
    let mut seed: u64 = 0xA5A5_5A5A_F00D_CAFE;
    seed = pass_splitmix64(seed ^ (ctx.seat.index() as u64));
    seed = pass_splitmix64(seed ^ our_hand_mask);
    seed = pass_splitmix64(seed ^ (ctx.passing_direction as u64));
    let score_pack = ((ctx.scores.score(PlayerPosition::North) as u64) & 0xFFFF)
        | (((ctx.scores.score(PlayerPosition::East) as u64) & 0xFFFF) << 16)
        | (((ctx.scores.score(PlayerPosition::South) as u64) & 0xFFFF) << 32)
        | (((ctx.scores.score(PlayerPosition::West) as u64) & 0xFFFF) << 48);
    seed = pass_splitmix64(seed ^ score_pack);
    let mut rng = SmallRng::seed_from_u64(seed);

    let is_search = matches!(ctx.difficulty, BotDifficulty::SearchLookahead);
    let use_three_stage = is_search && valid.len() > 6;
    let stage1_worlds = if is_search {
        if use_three_stage { 48usize } else { 96usize }
    } else {
        48usize
    };

    let our_seat = ctx.seat.index();
    let our_seat_u8 = our_seat as u8;
    // Warm up MET OnceLock + compute leverage BEFORE starting Pass PIMC's wall-clock cap!
    let mctx = MatchEvalContext::from_ctx(ctx);
    let bp_per_pt = match_leverage_bp_per_pt(&mctx, our_seat_u8);

    let deterministic = is_deterministic_mode();
    #[cfg(target_arch = "wasm32")]
    let pass_pimc_cap_ms: u64 = if is_search { 60 } else { 35 };
    #[cfg(not(target_arch = "wasm32"))]
    let pass_pimc_cap_ms: u64 = if is_search { 120 } else { 60 };

    let pass_start = Instant::now();
    let ext_deadline = limit.and_then(|l| l.deadline);
    let deadline = if deterministic {
        ext_deadline
    } else {
        let cap_dl = pass_start + std::time::Duration::from_millis(pass_pimc_cap_ms);
        match ext_deadline {
            Some(ext) => Some(ext.min(cap_dl)),
            None => Some(cap_dl),
        }
    };
    // Reserve Stage 1 to <= 50% of LIVE pass budget (once min-worlds guard is met) so Stage 2
    // (top-4) and Stage 3 (top-2) always retain budget to refine close pass candidates.
    let stage1_deadline = if deterministic {
        None
    } else {
        let eff_pass_ms = match ext_deadline {
            Some(ext) => {
                let ext_rem = ext
                    .saturating_duration_since(pass_start)
                    .as_millis()
                    .min(u64::MAX as u128) as u64;
                ext_rem.min(pass_pimc_cap_ms)
            }
            None => pass_pimc_cap_ms,
        };
        Some(pass_start + std::time::Duration::from_millis((eff_pass_ms / 2).max(5)))
    };
    let cancel = limit.and_then(|l| l.cancel);

    let pass_dir = ctx.passing_direction;
    let pass_target = pass_dir.target(ctx.seat).index();
    let mut opp_seats = [0usize; 3];
    let mut opp_targets = [0usize; 3];
    let mut oi = 0usize;
    for pos in PlayerPosition::LOOP {
        if pos != ctx.seat {
            opp_seats[oi] = pos.index();
            opp_targets[oi] = pass_dir.target(pos).index();
            oi += 1;
        }
    }

    // Collect the 39 unseen card bits (all cards not in our 13-card hand)
    let mut unseen = [0u8; 39];
    let mut ulen = 0usize;
    for bit in 0..52u8 {
        if (our_hand_mask & (1u64 << bit)) == 0 {
            unseen[ulen] = bit;
            ulen += 1;
        }
    }
    debug_assert_eq!(ulen, 39);

    let mut sums = vec![0i64; valid.len()];
    let mut counts = vec![0usize; valid.len()];
    let mut nodes = 0usize;

    let sample_post_pass_base = |rng: &mut SmallRng, unseen: &mut [u8; 39]| -> [u64; 4] {
        // Fisher-Yates shuffle of the 39 unseen cards
        for i in (1..39).rev() {
            let j = rng.gen_range(0..=i);
            unseen.swap(i, j);
        }

        let mut dealt = [0u64; 4];
        dealt[our_seat] = our_hand_mask;
        for k in 0..3 {
            let mut h = 0u64;
            for &b in &unseen[k * 13..(k + 1) * 13] {
                h |= 1u64 << b;
            }
            dealt[opp_seats[k]] = h;
        }

        // Opponents choose their 3-card passes independently of our candidate choice
        let mut opp_passes = [0u64; 3];
        for k in 0..3 {
            opp_passes[k] = fast_bitmask_pass(
                dealt[opp_seats[k]],
                pass_dir,
                mctx.base_scores,
                opp_seats[k],
                opp_targets[k],
            );
        }

        // Apply opponent passes once to construct base post-pass hands
        let mut base_hands = dealt;
        for k in 0..3 {
            base_hands[opp_seats[k]] &= !opp_passes[k];
        }
        for k in 0..3 {
            base_hands[opp_targets[k]] |= opp_passes[k];
        }
        base_hands
    };

    let eval_cand_on_base = |base_hands: [u64; 4], cand_mask: u64, nodes: &mut usize| -> i32 {
        let mut hands = base_hands;
        hands[our_seat] &= !cand_mask;
        hands[pass_target] |= cand_mask;

        let leader = (0..4u8)
            .find(|&s| (hands[s as usize] & TWO_OF_CLUBS_MASK) != 0)
            .unwrap_or(0);

        let state = BitState {
            hands,
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: leader,
            trick_lead_suit: 0,
            trick_winner: leader,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: true,
            penalties: [0; 4],
            known_voids: [0; 4],
        };

        let cand_mctx =
            pass_pimc_cand_mctx(&mctx, hands[our_seat], cand_mask, our_seat_u8, pass_target);
        rollout_to_round_end(&state, our_seat_u8, &cand_mctx, nodes)
    };

    // Stage 1: evaluate all <= 16 candidates on the exact same CRN deals
    let min_s1_worlds = stage1_worlds.min(16);
    let mut s1_done = 0usize;
    for _ in 0..stage1_worlds {
        if let Some(c) = cancel
            && c.load(Ordering::Relaxed)
        {
            break;
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            break;
        }
        if s1_done >= min_s1_worlds
            && let Some(s1_dl) = stage1_deadline
            && Instant::now() >= s1_dl
        {
            break;
        }

        let base_hands = sample_post_pass_base(&mut rng, &mut unseen);
        for (cidx, &(_, cand_mask, _)) in valid.iter().enumerate() {
            let u = eval_cand_on_base(base_hands, cand_mask, &mut nodes);
            sums[cidx] += u as i64;
            counts[cidx] += 1;
        }
        s1_done += 1;
    }

    // Min-world guard: never decide from fewer than `min(stage1_worlds, 16)` worlds
    if s1_done < min_s1_worlds {
        return None;
    }

    // Calibrated PassPlanner score-delta prior + explicit moon-gift hazard penalty
    // (penalizing passing 3 high hearts >= 10♥ or A♥+K♥ + side Ace to one opponent when not
    // busting them; scaled proportionally by bp_per_pt on match rounds).
    let best_planner_score = valid.iter().map(|&(_, _, s)| s).max().unwrap_or(0);
    let pass_prior_cap = if !mctx.is_match_round() {
        60i32
    } else {
        ((60 * bp_per_pt) / 100).clamp(10, 200)
    };
    let busting_pass_target = mctx.is_match_round()
        && mctx.has_strict_leader
        && mctx.min_player == our_seat_u8
        && mctx.base_scores[pass_target] >= 80
        && !mctx.base_scores.iter().any(|&s| s >= 100);
    const HIGH_HEARTS_10_PLUS: u64 = 0x1F00u64 << 39; // 10♥, J♥, Q♥, K♥, A♥
    const ACE_H: u64 = 1u64 << (3 * 13 + 12);
    const KING_H: u64 = 1u64 << (3 * 13 + 11);
    const SIDE_ACES: u64 = (1u64 << 12) | (1u64 << (13 + 12)) | (1u64 << (2 * 13 + 12));

    let priors: Vec<i32> = valid
        .iter()
        .map(|&(_, cand_mask, pscore)| {
            let delta = pscore.saturating_sub(best_planner_score) as i64;
            let scaled = if !mctx.is_match_round() {
                delta / 80
            } else {
                (delta * (bp_per_pt as i64)) / 8_000
            };
            let base_prior = (scaled as i32).clamp(-pass_prior_cap, 0);

            let moon_gift_cp = if busting_pass_target {
                0i32
            } else {
                let high_h = (cand_mask & HIGH_HEARTS_10_PLUS).count_ones();
                let has_ah = (cand_mask & ACE_H) != 0;
                let has_kh = (cand_mask & KING_H) != 0;
                if high_h == 3 {
                    if has_ah && has_kh {
                        -120
                    } else if has_ah || has_kh {
                        -90
                    } else {
                        -65
                    }
                } else if has_ah && has_kh && (cand_mask & SIDE_ACES) != 0 {
                    -100
                } else {
                    0
                }
            };
            let moon_gift_adj = if !mctx.is_match_round() || moon_gift_cp == 0 {
                moon_gift_cp
            } else {
                ((moon_gift_cp as i64 * bp_per_pt as i64) / 100) as i32
            };
            base_prior.saturating_add(moon_gift_adj)
        })
        .collect();

    let scale_pass_gap = |base_gap: i32| -> i32 {
        if !mctx.is_match_round() {
            return base_gap;
        }
        let scaled = (base_gap * bp_per_pt) / 100;
        let floor = if mctx.bust_relevant && bp_per_pt >= 40 {
            (base_gap * 2).min(360)
        } else {
            (base_gap / 3).max(30)
        };
        scaled.clamp(floor, 2_000)
    };

    let rank_indices = |indices: &[usize], sums: &[i64], counts: &[usize]| -> Vec<(usize, i32)> {
        let mut r: Vec<(usize, i32)> = indices
            .iter()
            .map(|&idx| {
                let avg = (sums[idx] / (counts[idx] as i64)) as i32;
                (idx, avg.saturating_add(priors[idx]))
            })
            .collect();
        r.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        r
    };

    let all_indices: Vec<usize> = (0..valid.len()).collect();
    let ranked_s1 = rank_indices(&all_indices, &sums, &counts);

    // Paired-CRN SE-racing stage runner: stops early after `min_se_worlds` (`48`) once the
    // leading finalist separates from every rival by `> 2.5 * SE` (preventing rollout overfitting
    // and reclaiming compute when a clear winner exists).
    let run_crn_stage = |finalists: &[usize],
                         worlds: usize,
                         rng: &mut SmallRng,
                         unseen: &mut [u8; 39],
                         sums: &mut [i64],
                         counts: &mut [usize],
                         nodes: &mut usize|
     -> usize {
        let m = finalists.len();
        let mut done = 0usize;
        let mut pair_sum = [0.0f64; 4];
        let mut pair_sq = [0.0f64; 4];
        let mut world_u = [0i32; 4];
        const MIN_SE_WORLDS: usize = 48;

        for _ in 0..worlds {
            if let Some(c) = cancel
                && c.load(Ordering::Relaxed)
            {
                break;
            }
            if let Some(dl) = deadline
                && Instant::now() >= dl
            {
                break;
            }
            let base_hands = sample_post_pass_base(rng, unseen);
            for (k, &cidx) in finalists.iter().enumerate() {
                let u = eval_cand_on_base(base_hands, valid[cidx].1, nodes);
                sums[cidx] += u as i64;
                counts[cidx] += 1;
                if k < 4 {
                    world_u[k] = u;
                }
            }
            if (2..=4).contains(&m) {
                for k in 1..m {
                    let d = (world_u[0] - world_u[k]) as f64;
                    pair_sum[k] += d;
                    pair_sq[k] += d * d;
                }
            }
            done += 1;

            // Check paired-CRN SE early stopping every 16 worlds after `MIN_SE_WORLDS`
            if done >= MIN_SE_WORLDS && (done & 15) == 0 && (2..=4).contains(&m) {
                let n = done as f64;
                let s0 = (sums[finalists[0]] as f64 / counts[finalists[0]] as f64)
                    + (priors[finalists[0]] as f64);
                let mut decisive = true;
                if m == 2 {
                    let s1 = (sums[finalists[1]] as f64 / counts[finalists[1]] as f64)
                        + (priors[finalists[1]] as f64);
                    let mean_d = pair_sum[1] / n;
                    let var_d = ((pair_sq[1] - n * mean_d * mean_d) / (n - 1.0)).max(0.0);
                    let se = (var_d / (counts[finalists[0]] as f64)).sqrt();
                    decisive = (s0 - s1).abs() > 2.5 * se.max(1.0);
                } else {
                    for k in 1..m {
                        let sk = (sums[finalists[k]] as f64 / counts[finalists[k]] as f64)
                            + (priors[finalists[k]] as f64);
                        let mean_d = pair_sum[k] / n;
                        let var_d = ((pair_sq[k] - n * mean_d * mean_d) / (n - 1.0)).max(0.0);
                        let se = (var_d / (counts[finalists[0]] as f64)).sqrt();
                        if (s0 - sk) <= 2.5 * se.max(1.0) {
                            decisive = false;
                            break;
                        }
                    }
                }
                if decisive {
                    break;
                }
            }
        }
        done
    };

    if use_three_stage {
        // 3-stage Sequential Halving for SearchLookahead with > 6 candidates:
        // Stage 1: N×48 -> Stage 2: top-4×128 -> Stage 3: top-2×256
        let s2_finalists: Vec<usize> = ranked_s1.iter().take(4).map(|&(idx, _)| idx).collect();
        let _ = run_crn_stage(
            &s2_finalists,
            128,
            &mut rng,
            &mut unseen,
            &mut sums,
            &mut counts,
            &mut nodes,
        );
        let ranked_s2 = rank_indices(&s2_finalists, &sums, &counts);
        if ranked_s2.len() >= 2
            && ranked_s2[0].1.saturating_sub(ranked_s2[1].1) <= scale_pass_gap(220)
        {
            let s3_finalists = [ranked_s2[0].0, ranked_s2[1].0];
            let s3_done = run_crn_stage(
                &s3_finalists,
                256,
                &mut rng,
                &mut unseen,
                &mut sums,
                &mut counts,
                &mut nodes,
            );
            if s3_done > 0 {
                let ranked_s3 = rank_indices(&s3_finalists, &sums, &counts);
                return Some(valid[ranked_s3[0].0].0);
            }
        }
        return Some(valid[ranked_s2[0].0].0);
    }

    if is_search {
        // 2-stage Sequential Halving for SearchLookahead with <= 6 candidates:
        // Stage 1: N×96 -> Stage 2: top-2/3 × 256
        if ranked_s1.len() >= 2
            && ranked_s1[0].1.saturating_sub(ranked_s1[1].1) <= scale_pass_gap(180)
        {
            let use_three = ranked_s1.len() >= 3
                && ranked_s1[0].1.saturating_sub(ranked_s1[2].1) <= scale_pass_gap(90);
            let mut finalists_buf = [ranked_s1[0].0, ranked_s1[1].0, 0];
            let finalists = if use_three {
                finalists_buf[2] = ranked_s1[2].0;
                &finalists_buf[..3]
            } else {
                &finalists_buf[..2]
            };
            let s2_done = run_crn_stage(
                finalists,
                256,
                &mut rng,
                &mut unseen,
                &mut sums,
                &mut counts,
                &mut nodes,
            );
            if s2_done > 0 {
                let ranked_s2 = rank_indices(finalists, &sums, &counts);
                return Some(valid[ranked_s2[0].0].0);
            }
        }
    } else if ranked_s1.len() >= 2
        && ranked_s1[0].1.saturating_sub(ranked_s1[1].1) <= scale_pass_gap(180)
    {
        // 2-stage Sequential Halving for FutureHard: N×48 -> top-2×64
        let finalists = [ranked_s1[0].0, ranked_s1[1].0];
        let s2_done = run_crn_stage(
            &finalists,
            64,
            &mut rng,
            &mut unseen,
            &mut sums,
            &mut counts,
            &mut nodes,
        );
        if s2_done > 0 {
            let ranked_s2 = rank_indices(&finalists, &sums, &counts);
            return Some(valid[ranked_s2[0].0].0);
        }
    }

    Some(valid[ranked_s1[0].0].0)
}

// ============================================================================
// Integration with PlayPlannerHard
// ============================================================================

impl PlayPlannerHard {
    pub(crate) fn evaluate_with_deep_search(
        legal: &[Card],
        ctx: &BotContext<'_>,
        limit: Option<&super::DecisionLimit<'_>>,
    ) -> Option<DeepSearchResult> {
        if !deep_search_enabled() {
            return None;
        }
        run_pimc_search(legal, ctx, limit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::UnseenTracker;
    use hearts_core::model::deck::Deck;
    use hearts_core::model::hand::Hand;
    use hearts_core::model::passing::PassingDirection;
    use hearts_core::model::player::PlayerPosition;
    use hearts_core::model::rank::Rank;
    use hearts_core::model::round::{RoundPhase, RoundState};
    use hearts_core::model::score::ScoreBoard;
    use hearts_core::model::suit::Suit;
    use hearts_core::model::trick::Trick;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    fn unit_env_lock() -> &'static Mutex<()> {
        &crate::cli::ENV_LOCK
    }

    struct DetEnvGuard(Option<std::ffi::OsString>);
    impl DetEnvGuard {
        fn enable() -> Self {
            let prev = std::env::var_os("MDH_HARD_DETERMINISTIC");
            unsafe {
                std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
            }
            Self(prev)
        }
    }
    impl Drop for DetEnvGuard {
        fn drop(&mut self) {
            if let Some(ref prev) = self.0 {
                unsafe {
                    std::env::set_var("MDH_HARD_DETERMINISTIC", prev);
                }
            } else {
                unsafe {
                    std::env::remove_var("MDH_HARD_DETERMINISTIC");
                }
            }
        }
    }

    /// Build a midgame or endgame round from a real deal played forward `target_tricks` tricks,
    /// then produce an alternate `RoundState` with IDENTICAL public info & our hand but
    /// rotated/permuted hidden opponent hands (preserving exact public hand sizes).
    fn build_twin_rounds(
        seed: u64,
        target_tricks: usize,
    ) -> (PlayerPosition, RoundState, RoundState) {
        let deck = Deck::shuffled_with_seed(seed);
        let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        for _ in 0..(target_tricks * 4) {
            let to_play = round
                .current_trick()
                .plays()
                .last()
                .map(|p| p.position.next())
                .unwrap_or_else(|| round.current_trick().leader());
            let legal = round.legal_cards(to_play);
            if legal.is_empty() {
                break;
            }
            round.play_card(to_play, legal[0]).unwrap();
        }
        let our_seat = round.current_trick().leader();

        // Construct a mutated twin round where the 3 opponents' hidden cards are rotated
        // across opponent seats while keeping our_seat's hand, trick history, current trick,
        // and public opponent hand sizes identical.
        let opps: Vec<PlayerPosition> = PlayerPosition::LOOP
            .iter()
            .copied()
            .filter(|&s| s != our_seat)
            .collect();
        let mut all_opp_cards: Vec<Card> = Vec::new();
        let mut opp_lens = [0usize; 3];
        for (i, &opp) in opps.iter().enumerate() {
            let cards = round.hand(opp).cards();
            opp_lens[i] = cards.len();
            all_opp_cards.extend_from_slice(cards);
        }
        // Rotate opponent cards so every opponent gets completely different hidden cards
        let rot = (all_opp_cards.len() / 2).max(1);
        all_opp_cards.rotate_left(rot);

        let mut twin_hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        twin_hands[our_seat.index()] = round.hand(our_seat).clone();
        let mut cursor = 0usize;
        for (i, &opp) in opps.iter().enumerate() {
            let len = opp_lens[i];
            twin_hands[opp.index()] =
                Hand::with_cards(all_opp_cards[cursor..cursor + len].to_vec());
            cursor += len;
        }

        let twin = RoundState::from_hands_with_state(
            twin_hands,
            round.starting_player(),
            round.passing_direction(),
            RoundPhase::Playing,
            round.current_trick().clone(),
            round.trick_history().to_vec(),
            round.hearts_broken(),
        );

        (our_seat, round, twin)
    }

    #[test]
    fn non_cheating_invariance_for_hard_and_search_midgame_and_endgame() {
        let _lock = unit_env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let _det = DetEnvGuard::enable();
        let scores = ScoreBoard::new();
        for (target_tricks, label) in [(4usize, "midgame (9 cards)"), (8usize, "endgame (5 cards)")]
        {
            let (seat, round_a, round_b) = build_twin_rounds(2026, target_tricks);
            let mut tracker_a = UnseenTracker::new();
            tracker_a.reset_for_round(&round_a);
            let mut tracker_b = UnseenTracker::new();
            tracker_b.reset_for_round(&round_b);

            let legal = round_a.legal_cards(seat);
            assert!(
                legal.len() >= 2,
                "expected >= 2 legal moves in {label}, got {}",
                legal.len()
            );

            for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
                let ctx_a = BotContext::new(
                    seat,
                    &round_a,
                    scores,
                    PassingDirection::Hold,
                    &tracker_a,
                    diff,
                );
                let ctx_b = BotContext::new(
                    seat,
                    &round_b,
                    scores,
                    PassingDirection::Hold,
                    &tracker_b,
                    diff,
                );

                let res_a = run_pimc_search(&legal, &ctx_a, None).expect("search A");
                let res_b = run_pimc_search(&legal, &ctx_b, None).expect("search B");

                assert_eq!(
                    res_a.best_move, res_b.best_move,
                    "{diff:?} in {label} must not depend on hidden opponent hands"
                );
                assert_eq!(
                    res_a.candidate_scores, res_b.candidate_scores,
                    "{diff:?} in {label} candidate scores must be invariant to hidden opponent hands"
                );
                assert_eq!(res_a.worlds_sampled, res_b.worlds_sampled);
                assert_eq!(res_a.nodes_searched, res_b.nodes_searched);
            }
        }
    }

    #[test]
    fn choose_explain_and_stats_parity_for_hard_and_search() {
        let _lock = unit_env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let _det = DetEnvGuard::enable();
        let (seat, round, _) = build_twin_rounds(777, 3);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let scores = ScoreBoard::new();
        let legal = round.legal_cards(seat);
        assert!(legal.len() >= 2);

        for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
            let ctx = BotContext::new(seat, &round, scores, PassingDirection::Hold, &tracker, diff);
            let chosen = PlayPlannerHard::choose(&legal, &ctx).expect("choose");
            let explained = PlayPlannerHard::explain_candidates(&legal, &ctx);
            let parts = PlayPlannerHard::explain_candidates_verbose_parts(&legal, &ctx);
            assert_eq!(
                explained[0].0, chosen,
                "explain top must match choose for {diff:?}"
            );
            assert_eq!(
                parts[0].0, chosen,
                "verbose_parts top must match choose for {diff:?}"
            );
            let stats = crate::bot::search::last_stats().expect("last_stats populated");
            assert!(stats.scanned >= 1);
        }
    }

    #[test]
    fn stage2_crn_non_shortlisted_move_can_never_steal_best_move() {
        // Stage 1 scores: moves 0, 1, 2 are shortlisted (-100, -120, -150);
        // moves 3 and 4 are NOT shortlisted (-200, -250).
        // Suppose Stage 2's sampled worlds are much harsher, dropping shortlisted moves to
        // (-500, -450, -520) — well below move 3's frozen Stage-1 score of -200!
        // Reconciled scores MUST still pick from shortlist (move 1 at -450), and every
        // non-shortlisted move must rank strictly below the shortlist while keeping move 3 > move 4.
        let stage1 = [-100, -120, -150, -200, -250];
        let shortlist = [0usize, 1, 2];
        let stage2_short = [-500, -450, -520];

        let reconciled = reconcile_stage2_scores(&stage1, &shortlist, &stage2_short);
        let best_idx = (0..reconciled.len())
            .max_by_key(|&i| reconciled[i])
            .unwrap();
        assert_eq!(
            best_idx, 1,
            "best move must be shortlisted move 1, not frozen non-shortlisted move 3"
        );
        assert!(
            shortlist.contains(&best_idx),
            "best_move must strictly come from shortlist"
        );
        for &s_idx in &shortlist {
            assert!(
                reconciled[s_idx] > reconciled[3] && reconciled[s_idx] > reconciled[4],
                "every shortlisted move must outrank non-shortlisted moves"
            );
        }
        assert!(
            reconciled[3] > reconciled[4],
            "relative order among non-shortlisted moves must be preserved"
        );
    }

    #[test]
    fn choose_pass_pimc_is_deterministic_non_cheating_and_valid() {
        let _lock = unit_env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let _det = DetEnvGuard::enable();
        let deck = Deck::shuffled_with_seed(4242);
        let round_a = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);

        // Build a twin deal where North's hand is IDENTICAL, while East/South/West's 39 cards
        // are rotated across the 3 opponent seats.
        let our_seat = PlayerPosition::North;
        let mut opp_cards: Vec<Card> = Vec::with_capacity(39);
        for opp in [
            PlayerPosition::East,
            PlayerPosition::South,
            PlayerPosition::West,
        ] {
            opp_cards.extend_from_slice(round_a.hand(opp).cards());
        }
        opp_cards.rotate_left(17);
        let twin_hands = [
            round_a.hand(PlayerPosition::North).clone(),
            Hand::with_cards(opp_cards[0..13].to_vec()),
            Hand::with_cards(opp_cards[13..26].to_vec()),
            Hand::with_cards(opp_cards[26..39].to_vec()),
        ];
        let round_b = RoundState::from_hands_with_state(
            twin_hands,
            round_a.starting_player(),
            PassingDirection::Left,
            RoundPhase::Playing,
            Trick::new(round_a.starting_player()),
            vec![],
            false,
        );

        let hand_cards = round_a.hand(our_seat).cards();
        assert_eq!(hand_cards.len(), 13);
        let candidates: Vec<[Card; 3]> = vec![
            [hand_cards[0], hand_cards[1], hand_cards[2]],
            [hand_cards[3], hand_cards[4], hand_cards[5]],
            [hand_cards[6], hand_cards[7], hand_cards[8]],
            [hand_cards[10], hand_cards[11], hand_cards[12]],
            [hand_cards[0], hand_cards[6], hand_cards[12]],
        ];

        let mut tracker_a = UnseenTracker::new();
        tracker_a.reset_for_round(&round_a);
        let mut tracker_b = UnseenTracker::new();
        tracker_b.reset_for_round(&round_b);
        let scores = ScoreBoard::new();

        for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
            let ctx_a = BotContext::new(
                our_seat,
                &round_a,
                scores,
                PassingDirection::Left,
                &tracker_a,
                diff,
            );
            let ctx_b = BotContext::new(
                our_seat,
                &round_b,
                scores,
                PassingDirection::Left,
                &tracker_b,
                diff,
            );
            let pick_a1 = choose_pass_pimc(&ctx_a, &candidates).expect("pass pick A1");
            let pick_a2 = choose_pass_pimc(&ctx_a, &candidates).expect("pass pick A2");
            let pick_b = choose_pass_pimc(&ctx_b, &candidates).expect("pass pick B");

            assert!(
                candidates.contains(&pick_a1),
                "chosen pass must be one of the supplied candidates"
            );
            assert_eq!(pick_a1, pick_a2, "choose_pass_pimc must be deterministic");
            assert_eq!(
                pick_a1, pick_b,
                "choose_pass_pimc must not peek at hidden opponent hands"
            );
        }
    }

    #[test]
    fn rollout_policy_tactics_known_voids_boss_burn_and_no_moon_qs_flush() {
        let mctx = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // 1. Forced to overtake in 2nd seat with multiple guaranteed winners (higher_out == 0):
        // North holds A♣ and Q♣; K♣ is already gone; East led 5♣; opponents have only 2♣, 3♣.
        // North must burn A♣ (highest boss) instead of Q♣!
        let st_boss = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Clubs),
                ]),
                cards_to_mask(&[Card::new(Rank::Two, Suit::Clubs)]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Five, Suit::Clubs))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 0,
            trick_winner: 3,
            trick_win_rank: 3, // Five
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        let legal_boss = st_boss.legal_mask(0);
        let picked_boss = choose_policy_card(&st_boss, 0, legal_boss, &mctx);
        assert_eq!(
            picked_boss,
            card_to_bit(Card::new(Rank::Ace, Suit::Clubs)),
            "2nd seat forced to overtake with guaranteed bosses must burn highest boss A♣"
        );

        // 2. Never flush Q♠ when an opponent moon threat is active!
        let st_no_flush = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Two, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Five, Suit::Diamonds),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 10, 0, 0], // East is sole taker at 10 pts -> opp_moon_threat!
            known_voids: [0; 4],
        };
        let legal_nf = st_no_flush.legal_mask(0);
        let picked_nf = choose_policy_card(&st_no_flush, 0, legal_nf, &mctx);
        assert_eq!(
            picked_nf,
            card_to_bit(Card::new(Rank::Two, Suit::Diamonds)),
            "Must NOT flush J♠ when East is an active moon threat"
        );

        // 3. Sloughing: never feed Q♠ to a sole point-taker at >= 5 pts!
        let st_slough = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::King, Suit::Diamonds),
                ]),
                cards_to_mask(&[Card::new(Rank::Two, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Clubs)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
                (2, card_to_bit(Card::new(Rank::Five, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Six, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1, // East (sole taker at 6 pts!) is winning
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 6, 0, 0],
            known_voids: [0; 4],
        };
        let legal_sl = st_slough.legal_mask(0);
        let picked_sl = choose_policy_card(&st_slough, 0, legal_sl, &mctx);
        assert_eq!(
            picked_sl,
            card_to_bit(Card::new(Rank::King, Suit::Diamonds)),
            "Must NOT slough Q♠ onto sole point-taker at >= 5 pts"
        );
    }

    #[test]
    fn pimc_search_respects_cancel_flag() {
        let prev = {
            let mut t = Trick::new(PlayerPosition::North);
            t.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
                .unwrap();
            t.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
                .unwrap();
            t.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
                .unwrap();
            t.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
                .unwrap();
            t
        };
        let hands = [
            Hand::with_cards(vec![
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Spades),
                Card::new(Rank::Nine, Suit::Hearts),
                Card::new(Rank::Ten, Suit::Clubs),
                Card::new(Rank::Jack, Suit::Diamonds),
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::King, Suit::Hearts),
            ]),
            Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Diamonds)]),
            Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Spades)]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            Trick::new(PlayerPosition::North),
            vec![prev],
            true,
        );
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            PlayerPosition::North,
            &round,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::SearchLookahead,
        );
        let legal = round.legal_cards(PlayerPosition::North);
        let cancel = AtomicBool::new(true);
        let limit = DecisionLimit {
            deadline: None,
            cancel: Some(&cancel),
        };
        assert!(run_pimc_search(&legal, &ctx, Some(&limit)).is_none());
    }

    #[test]
    fn so_ismcts_flat_arena_expansion_puct_and_avail_visits() {
        // Verify Flat-Arena SO-ISMCTS builds a zero-allocation 2-3 trick tree, updates
        // `avail_visits` ONLY on available edges, and resets in O(1) without reallocating.
        let mut arena = IsArena::new();
        arena.reset();
        let root = arena.alloc_node(0, IS_NO_IDX).expect("root");
        assert_eq!(root, 0);
        arena.nodes[0].first_edge = 0;
        arena.nodes[0].edge_count = 2;
        arena.edges.push(IsEdge {
            value_sum: 0,
            prior: 0.5,
            norm_sum: 0.0,
            visits: 0,
            avail_visits: 0,
            first_child: IS_NO_IDX,
            card_bit: 0,
            _pad: [0; 3],
        });
        arena.edges.push(IsEdge {
            value_sum: 0,
            prior: 0.5,
            norm_sum: 0.0,
            visits: 0,
            avail_visits: 0,
            first_child: IS_NO_IDX,
            card_bit: 1,
            _pad: [0; 3],
        });
        let picked = select_so_ismcts_edge(&mut arena, 0, 1u64 << 1, 0.85, 0.0);
        assert_eq!(picked, Some(1));
        assert_eq!(arena.edges[0].avail_visits, 0);
        assert_eq!(arena.edges[1].avail_visits, 1);

        let cap_n = arena.nodes.capacity();
        let cap_e = arena.edges.capacity();
        arena.reset();
        assert_eq!(arena.nodes.len(), 0);
        assert_eq!(arena.edges.len(), 0);
        assert_eq!(arena.nodes.capacity(), cap_n);
        assert_eq!(arena.edges.capacity(), cap_e);
    }

    #[test]
    fn public_equivalence_dedup_collapses_adjacent_cards_and_keeps_distinct_contender() {
        // Adjacent 6♣, 7♣, 8♣ with no intervening unseen club share one public equivalence class,
        // while 2♦ is a distinct equivalence class!
        let legal = [
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ];
        let legal_mask = cards_to_mask(&legal);
        // Suppose all 52 cards are alive (even with all other clubs alive, 6-7-8 are consecutive!)
        let alive = (1u64 << 52) - 1;
        let reps = equivalence_reps_for_alive(legal_mask, alive);
        let r6 = reps[card_to_bit(legal[0]) as usize];
        let r7 = reps[card_to_bit(legal[1]) as usize];
        let r8 = reps[card_to_bit(legal[2]) as usize];
        let r2d = reps[card_to_bit(legal[3]) as usize];
        assert_eq!(r6, r7);
        assert_eq!(r7, r8);
        assert_ne!(r6, r2d);
    }

    #[test]
    fn choose_policy_card_r3_tactical_fixes() {
        // 1. Step-6 kingmaker Heart leak: North (seat 0, score 50) is void in Clubs in 4th seat.
        // East (seat 1, score 99!) is winning a 0-pt club trick; South (seat 2, score 20) is min_player.
        // Giving East 1 heart pushes East to 100 -> South wins the match (kingmaker!).
        // North holds 5♥ and 4♦ -> MUST NOT slough 5♥ in Step 6!
        let mctx_km = MatchEvalContext {
            base_scores: [50, 99, 20, 60],
            min_player: 2,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_km = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[Card::new(Rank::Six, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Seven, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Eight, Suit::Diamonds)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
                (2, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1, // East at 99!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        let picked_km = choose_policy_card(&st_km, 0, st_km.legal_mask(0), &mctx_km);
        assert_eq!(
            picked_km,
            card_to_bit(Card::new(Rank::Four, Suit::Diamonds)),
            "Step-6 fallback must exclude HEARTS_MASK when would_kingmake_heart is true"
        );

        // 2. Q♠-under-K♠/A♠ guard: East (sole taker at 6 pts) led K♠; North holds Q♠ and 4♠.
        // Must NOT dump Q♠ onto East (would put East at 19 pts toward a moon)!
        let mctx_plain = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_qs_moon = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
                cards_to_mask(&[Card::new(Rank::Two, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Spades)]),
                cards_to_mask(&[Card::new(Rank::Five, Suit::Spades)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::King, Suit::Spades))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 1,
            trick_lead_suit: 2,
            trick_winner: 1,
            trick_win_rank: 11, // King
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 6, 0, 0], // East sole taker >= 5 pts
            known_voids: [0; 4],
        };
        let picked_qs = choose_policy_card(&st_qs_moon, 0, st_qs_moon.legal_mask(0), &mctx_plain);
        assert_eq!(
            picked_qs,
            card_to_bit(Card::new(Rank::Four, Suit::Spades)),
            "must NOT dump Q♠ under K♠ onto a sole >=5-pt moon candidate"
        );

        // 3. `we_shooting` lead: North has 18 sole pts, holds K♥ (NOT boss, East has A♥) and A♣ (boss!).
        // Must cash guaranteed boss A♣ instead of leading K♥ into A♥!
        let st_shoot = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [18, 0, 0, 0],
            known_voids: [0; 4],
        };
        let picked_shoot = choose_policy_card(&st_shoot, 0, st_shoot.legal_mask(0), &mctx_plain);
        assert_ne!(
            picked_shoot,
            card_to_bit(Card::new(Rank::King, Suit::Hearts)),
            "shooting seat must cash guaranteed non-heart boss instead of leading K♥ into A♥"
        );

        // 4. `opp_moon_threat` lead:
        // 4a) When shooter (East) is known void in Hearts -> lead lowest heart (2♥) cheaply!
        // 4b) When shooter is NOT void in Hearts and we hold highest heart (A♥) -> lead A♥!
        let st_def_base = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Diamonds),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 15, 0, 0],
            known_voids: [0; 4],
        };
        let picked_boss_h =
            choose_policy_card(&st_def_base, 0, st_def_base.legal_mask(0), &mctx_plain);
        assert_eq!(
            picked_boss_h,
            card_to_bit(Card::new(Rank::Ace, Suit::Hearts)),
            "holding highest remaining heart against active shooter must lead A♥ to guarantee break"
        );

        let mut st_def_void = st_def_base;
        st_def_void.known_voids[1] = 1u8 << 3; // East known void in Hearts
        let picked_low_h =
            choose_policy_card(&st_def_void, 0, st_def_void.legal_mask(0), &mctx_plain);
        assert_eq!(
            picked_low_h,
            card_to_bit(Card::new(Rank::Two, Suit::Hearts)),
            "when shooter is known void in Hearts, lead lowest heart (2♥) to break moon cheaply"
        );

        // 5. Spade flush skips J♠ when an opponent is known void in Spades
        let st_flush_void = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Two, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Diamonds),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0, 0, 1u8 << 2, 0], // South known void in Spades!
        };
        let picked_flush =
            choose_policy_card(&st_flush_void, 0, st_flush_void.legal_mask(0), &mctx_plain);
        assert_eq!(
            picked_flush,
            card_to_bit(Card::new(Rank::Two, Suit::Diamonds)),
            "must NOT blindly flush J♠ when an opponent is known void in Spades"
        );
    }

    #[test]
    fn fast_bitmask_pass_counts_low_spade_guards_and_voids_short_minors() {
        // 1. Hand holding A♠, K♠, Q♠, J♠ (only 1 low spade guard!): previously `suit_cnt[2] == 4`
        // falsely marked spades "safe"! Now it MUST pass Q♠, A♠, K♠.
        let dangerous_spades = cards_to_mask(&[
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
        ]);
        let pass1 = fast_bitmask_pass(dangerous_spades, PassingDirection::Left, [0; 4], 0, 1);
        assert_eq!(pass1.count_ones(), 3);
        assert_eq!(pass1 & !dangerous_spades, 0);
        assert_eq!(
            pass1,
            QS_MASK | AS_MASK | KS_MASK,
            "A♠-K♠-Q♠-J♠ has only 1 low guard and must pass Q♠, A♠, K♠"
        );

        // 2. Hand with Q♠ + 4 low spade guards (2♠, 3♠, 4♠, 5♠) and high hearts A♥, K♥, Q♥:
        // Q♠ is safely guarded -> should pass A♥, K♥, Q♥ instead of Q♠!
        let guarded_qs = cards_to_mask(&[
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
        ]);
        let pass2 = fast_bitmask_pass(guarded_qs, PassingDirection::Left, [0; 4], 0, 1);
        assert_eq!(pass2.count_ones(), 3);
        assert_eq!(
            pass2 & QS_MASK,
            0,
            "well-guarded Q♠ (4 low guards) should be kept"
        );

        // 3. Hand with a 2-card minor suit (A♦, 2♦) + K♥, Q♥, low clubs/spades:
        // Complete-void package should void Diamonds (A♦, 2♦, K♥) instead of leaving singleton 2♦!
        let void_diamonds = cards_to_mask(&[
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
        ]);
        let pass3 = fast_bitmask_pass(void_diamonds, PassingDirection::Left, [0; 4], 0, 1);
        assert_eq!(pass3.count_ones(), 3);
        assert_eq!(
            pass3 & SUIT_MASKS[1],
            void_diamonds & SUIT_MASKS[1],
            "2-card Diamonds (A♦, 2♦) should be completely voided rather than stranded as singleton 2♦"
        );

        // 4. Random 13-card hands invariant: always returns 3 distinct bits inside `hand`
        let mut rng = SmallRng::seed_from_u64(0xCAFE_BABE_1234_5678);
        let mut deck_bits: [u8; 52] = std::array::from_fn(|i| i as u8);
        for _ in 0..200 {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck_bits.swap(i, j);
            }
            let mut h = 0u64;
            for &b in &deck_bits[..13] {
                h |= 1u64 << b;
            }
            let p = fast_bitmask_pass(h, PassingDirection::Left, [0; 4], 0, 1);
            assert_eq!(p.count_ones(), 3);
            assert_eq!(p & !h, 0);
        }
    }

    #[test]
    fn choose_pass_pimc_scored_respects_prior_determinism_and_limit() {
        let _lock = unit_env_lock().lock().unwrap_or_else(|e| e.into_inner());
        let _det = DetEnvGuard::enable();
        let deck = Deck::shuffled_with_seed(9001);
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let scores = ScoreBoard::new();
        let ctx = BotContext::new(
            PlayerPosition::North,
            &round,
            scores,
            PassingDirection::Left,
            &tracker,
            BotDifficulty::FutureHard,
        );
        let cards = round.hand(PlayerPosition::North).cards();
        let scored = vec![
            ([cards[0], cards[1], cards[2]], 5000),
            ([cards[3], cards[4], cards[5]], 4800),
            ([cards[6], cards[7], cards[8]], 1000),
        ];

        let p1 = choose_pass_pimc_scored(&ctx, &scored, None).expect("scored pick 1");
        let p2 = choose_pass_pimc_scored(&ctx, &scored, None).expect("scored pick 2");
        assert_eq!(p1, p2, "choose_pass_pimc_scored must be deterministic");
        assert!(scored.iter().any(|(t, _)| *t == p1));

        // Cancelled DecisionLimit must return None immediately
        let cancel = AtomicBool::new(true);
        let limit = DecisionLimit {
            deadline: None,
            cancel: Some(&cancel),
        };
        assert!(
            choose_pass_pimc_scored(&ctx, &scored, Some(&limit)).is_none(),
            "cancelled DecisionLimit must return None"
        );
    }

    #[test]
    fn r8_so_ismcts_descend_populates_trick2_tree_without_strategy_fusion() {
        let mctx = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_root = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        let mut arena = IsArena::new();
        arena.reset();
        let _ = arena.alloc_node(0, IS_NO_IDX);
        arena.nodes[0].first_edge = 0;
        arena.nodes[0].edge_count = 1;
        arena.edges.push(IsEdge {
            value_sum: 0,
            prior: 1.0,
            norm_sum: 0.0,
            visits: 0,
            avail_visits: 0,
            first_child: IS_NO_IDX,
            card_bit: card_to_bit(Card::new(Rank::Six, Suit::Clubs)),
            _pad: [0; 3],
        });
        let public_alive = st_root.all_hands_mask();
        let nn_cfg = NnPlayConfig {
            leaf_weight: 0.15,
            policy_weight: 1.0,
            iters_override: None,
        };
        let mut nodes = 0usize;
        for _ in 0..16 {
            let _ = so_ismcts_descend_from_root_edge(
                &mut arena,
                0,
                &st_root,
                0,
                public_alive,
                &mctx,
                2,
                0.85,
                -200,
                600.0,
                &nn_cfg,
                &mut nodes,
            );
        }
        assert_eq!(arena.edges[0].visits, 16);
        assert!(arena.nodes.len() >= 2, "must expand Trick-2 IS child node");
        assert_ne!(arena.edges[0].first_child, IS_NO_IDX);
    }

    #[test]
    fn r4_choose_policy_card_moon_defense_and_exact_kingmaker_fixes() {
        let mctx_plain = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // 1. Moon-defense lead: MUST NOT lead K♥ straight into non-void shooter's A♥!
        let st_kh_into_ah = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Diamonds),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 10, 0, 0], // East sole shooter (non-void in hearts!)
            known_voids: [0; 4],
        };
        let pick1 = choose_policy_card(&st_kh_into_ah, 0, st_kh_into_ah.legal_mask(0), &mctx_plain);
        assert_ne!(
            pick1,
            card_to_bit(Card::new(Rank::King, Suit::Hearts)),
            "must NOT lead K♥ into non-void moon shooter's A♥"
        );

        // 2. Moon-defense lead fallback: MUST NOT lead low heart (2♥) to non-void shooter!
        let st_low_h = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 6, 0, 0], // East sole shooter at >= 5 pts!
            known_voids: [0; 4],
        };
        let pick2 = choose_policy_card(&st_low_h, 0, st_low_h.legal_mask(0), &mctx_plain);
        assert_eq!(
            pick2,
            card_to_bit(Card::new(Rank::Five, Suit::Clubs)),
            "must NOT lead 2♥ to an active non-void moon shooter"
        );

        // 3. Moon-defense follow: overtake teammate's 5♥ with A♥ when shooter (West, 6 pts) sits 4th!
        let st_overtake_behind = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (2, card_to_bit(Card::new(Rank::Five, Suit::Hearts))), // South (teammate) led 5♥
                (3, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 2,
            trick_lead_suit: 3,
            trick_winner: 2,
            trick_win_rank: 3, // Five
            trick_pts: 1,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 0, 6], // West (seat 3, NOT yet played!) is shooter at 6 pts (>= 5!)
            known_voids: [0; 4],
        };
        // Note: trick_cards has length 1 (South=2 led), so West=3 would play next in real order;
        // set South=3 leading, North=0 playing 2nd, East=1 3rd, South=2 (shooter!) sitting 4th!
        let st_overtake_4th = BitState {
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Five, Suit::Hearts))), // West (teammate) led 5♥
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 3,
            trick_winner: 3,
            trick_win_rank: 3,
            trick_pts: 1,
            penalties: [0, 0, 6, 0], // South (seat 2, sits 4th!) is shooter at 6 pts
            hands: [
                st_overtake_behind.hands[0],
                st_overtake_behind.hands[1],
                st_overtake_behind.hands[3], // South holds K♥
                st_overtake_behind.hands[2],
            ],
            ..st_overtake_behind
        };
        let pick3 = choose_policy_card(
            &st_overtake_4th,
            0,
            st_overtake_4th.legal_mask(0),
            &mctx_plain,
        );
        assert_eq!(
            pick3,
            card_to_bit(Card::new(Rank::Ace, Suit::Hearts)),
            "2nd seat must overtake teammate's 5♥ with A♥ when moon shooter sits behind us"
        );

        // 4. Strip shooter's clean side-suit lead at my_cnt == 8 (<= 9) while holding a heart!
        let st_strip8 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Spades),
                    Card::new(Rank::Seven, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Ten, Suit::Diamonds),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Spades),
                    Card::new(Rank::Nine, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Ten, Suit::Spades),
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Seven, Suit::Clubs))), // West (shooter) led 7♣
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 0,
            trick_winner: 3,
            trick_win_rank: 5, // Seven
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 0, 6], // West sole shooter at 6 pts!
            known_voids: [0; 4],
        };
        let pick4 = choose_policy_card(&st_strip8, 0, st_strip8.legal_mask(0), &mctx_plain);
        assert_eq!(
            pick4,
            card_to_bit(Card::new(Rank::Ace, Suit::Clubs)),
            "must overtake shooter's clean side-suit lead at 8 cards while holding a heart"
        );

        // 5. MUST NOT dump Q♠ under K♠ when moon shooter sits behind us (could hold A♠!),
        //    but SHOULD dump Q♠ under A♠!
        let st_qs_under_ks = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Two, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Three, Suit::Clubs),
                ]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Clubs)]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::King, Suit::Spades))), // West (non-shooter) led K♠
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 2,
            trick_winner: 3,
            trick_win_rank: 11, // King
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 6, 0], // South (seat 2, sits behind!) is shooter at 6 pts!
            known_voids: [0; 4],
        };
        let pick5a = choose_policy_card(
            &st_qs_under_ks,
            0,
            st_qs_under_ks.legal_mask(0),
            &mctx_plain,
        );
        assert_eq!(
            pick5a,
            card_to_bit(Card::new(Rank::Four, Suit::Spades)),
            "must NOT dump Q♠ under K♠ when moon shooter sits behind us"
        );
        let mut st_qs_under_as = st_qs_under_ks;
        st_qs_under_as.trick_cards[0] = (3, ACE_OF_SPADES_BIT);
        st_qs_under_as.trick_win_rank = 12; // Ace
        let pick5b = choose_policy_card(
            &st_qs_under_as,
            0,
            st_qs_under_as.legal_mask(0),
            &mctx_plain,
        );
        assert_eq!(
            pick5b, QUEEN_OF_SPADES_BIT,
            "SHOULD dump Q♠ under non-shooter's unbeatable A♠ even with shooter behind"
        );

        // 6. Exact kingmaker check when `seat == min_player`!
        // Base = [80, 82, 95, 90] -> North (seat 0) started as min_player (80), took 5 pts -> my_now=85.
        // East has 82 <= 85! South (seat 2) is winning 4th-seat trick at 95.
        // Dumping Q♠ pushes South to 108 -> East (82) wins the match! North MUST play 4♦!
        let mctx_min_km = MatchEvalContext {
            base_scores: [80, 82, 95, 90],
            min_player: 0, // North IS min_player!
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_min_km = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[Card::new(Rank::Six, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Seven, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Eight, Suit::Diamonds)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (2, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 2, // South at 95!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [5, 0, 0, 0], // North took 5 -> my_now=85 > East=82!
            known_voids: [0; 4],
        };
        let pick6 = choose_policy_card(&st_min_km, 0, st_min_km.legal_mask(0), &mctx_min_km);
        assert_eq!(
            pick6,
            card_to_bit(Card::new(Rank::Four, Suit::Diamonds)),
            "exact kingmaker check must block Q♠ bust even when seat == min_player"
        );
    }

    #[test]
    fn r5_moon_defense_slough_stopper_preservation_and_moon_kill() {
        let mctx_plain = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // 1. [CRITICAL] `avoid_feed_moon` MUST preserve Aces/Kings/stoppers via
        //    `lowest_danger_across_suits`, NOT throw away A♦/K♠!
        let st_preserve = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::Three, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))), // East (shooter) led A♣
                (2, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1, // East (shooter at 10 pts) is winning!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 10, 0, 0],
            known_voids: [0; 4],
        };
        let pick_preserve =
            choose_policy_card(&st_preserve, 0, st_preserve.legal_mask(0), &mctx_plain);
        assert_eq!(
            pick_preserve,
            card_to_bit(Card::new(Rank::Three, Suit::Diamonds)),
            "avoid_feed_moon must discard low non-penalty 3♦ and preserve A♦/K♠ stoppers"
        );

        // 2. [HIGH] Fellow-defender moon-kill slough:
        //    (a) 4th seat, shooter East already played and LOST to fellow defender South -> dump Q♠!
        let st_kill_qs = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Two, Suit::Clubs))), // East (shooter) already played!
                (2, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))), // South (fellow defender) winning!
                (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 2, // Fellow defender South winning!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 10, 0, 0], // East sole shooter at 10 pts
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(&st_kill_qs, 0, st_kill_qs.legal_mask(0), &mctx_plain),
            QUEEN_OF_SPADES_BIT,
            "4th-seat fellow-defender moon-kill slough must dump Q♠"
        );

        //    (b) Holding A♠ (with Q♠ still out!), A♦, K♥, 5♥ -> MUST dump K♥ immediately to kill
        //        the moon rather than dumping A♠ or A♦!
        let st_kill_heart = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Spades), // Q♠ still out!
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Six, Suit::Spades),
                ]),
            ],
            ..st_kill_qs
        };
        assert_eq!(
            choose_policy_card(&st_kill_heart, 0, st_kill_heart.legal_mask(0), &mctx_plain),
            card_to_bit(Card::new(Rank::King, Suit::Hearts)),
            "fellow-defender moon-kill slough must dump highest heart K♥ instead of A♠/A♦"
        );
    }

    #[test]
    fn r5_early_moon_recognition_collapsed_abort_and_policy_precision() {
        let mctx_plain = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // 1. Opponent early-moon recognition at takers == 0 (0 pts taken yet!) with monster hand:
        //    East (seat 1) holds 6 cards: A♥ (boss heart!), K♥, A♣, A♦, A♠, 2♣ (top_wins = 4, 4+2 >= 6).
        //    Leading must cash boss heart A♥ (we_shooting == true) instead of ducking 2♣!
        let st_opp_monster = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Two, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 0, 0], // takers == 0!
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(
                &st_opp_monster,
                1,
                st_opp_monster.legal_mask(1),
                &mctx_plain
            ),
            card_to_bit(Card::new(Rank::Ace, Suit::Hearts)),
            "opponent with monster near-lock moon hand at takers == 0 must cash boss heart A♥"
        );

        // 2. Collapsed `self_moon_seat` abort: North has self_moon_seat=Some(0), 6 cards (<10),
        //    4 pts (<13), and 0 top winners! On West's 5♣ lead, North holds 6♣ (loses to A♣) and 2♣;
        //    must abort moon attempt and duck 2♣ instead of overtaking with 6♣!
        let mctx_self_moon = MatchEvalContext {
            self_moon_seat: Some(0),
            ..mctx_plain
        };
        let st_collapsed = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Queen, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::Jack, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Five, Suit::Clubs))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 0,
            trick_winner: 3,
            trick_win_rank: 3, // Five
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [4, 0, 0, 0], // < 13 pts, 0 top winners, 6 cards < 10
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(
                &st_collapsed,
                0,
                st_collapsed.legal_mask(0),
                &mctx_self_moon
            ),
            card_to_bit(Card::new(Rank::Two, Suit::Clubs)),
            "collapsed self_moon_seat with 0 top winners, <13 pts, <10 cards must abort and duck"
        );

        // 3. `is_kingmake` when another seat is ALREADY >= 100: don't hoard Q♠!
        let mctx_already_100 = MatchEvalContext {
            base_scores: [50, 95, 20, 100], // West ALREADY >= 100 -> match ends anyway!
            min_player: 2,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_already_100 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[Card::new(Rank::Six, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Seven, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Eight, Suit::Diamonds)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))), // East (95) winning
                (2, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1,
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(
                &st_already_100,
                0,
                st_already_100.legal_mask(0),
                &mctx_already_100
            ),
            QUEEN_OF_SPADES_BIT,
            "when another seat is already >= 100, do not hoard Q♠ under kingmaker guard"
        );

        // 4. 2nd-seat K♥ (`hi_higher == 1`) on Heart lead when opp_moon_threat sits behind us!
        let st_kh_2nd = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts), // shooter South holds A♥ (hi_higher == 1!)
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Five, Suit::Hearts))), // West led 5♥
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 3,
            trick_winner: 3,
            trick_win_rank: 3, // Five
            trick_pts: 1,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 10, 0], // South (seat 2, behind us!) is moon shooter!
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(&st_kh_2nd, 0, st_kh_2nd.legal_mask(0), &mctx_plain),
            card_to_bit(Card::new(Rank::King, Suit::Hearts)),
            "2nd seat holding K♥ (hi_higher == 1) on Heart lead against shooter behind must play K♥"
        );
    }

    #[test]
    fn r5_compact_is_obs_key_distinguishes_moon_and_dirty_contexts() {
        let mctx_leader = MatchEvalContext {
            base_scores: [50, 10, 40, 45],
            min_player: 1,
            has_strict_leader: true,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let base_trick = [
            (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
            (2, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
            (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
            (0, 0),
        ];
        let st_clean = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                ]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Five, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Six, Suit::Diamonds)]),
            ],
            trick_cards: base_trick,
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1,
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };
        let mut st_moon = st_clean;
        st_moon.penalties = [0, 10, 0, 0];
        assert_ne!(
            compact_is_obs_key(&st_clean, 0, 1, st_clean.legal_mask(0), &mctx_leader),
            compact_is_obs_key(&st_moon, 0, 1, st_moon.legal_mask(0), &mctx_leader),
            "compact_is_obs_key must separate moon-threat IS from normal IS"
        );
    }

    #[test]
    fn r6_dead_suit_we_shooting_fix_and_policy_hardenings() {
        let mctx_plain = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // 1. [HIGH] Dead-suit false-positive `we_shooting` suicide:
        //    North holds `{2♣, 3♣, 2♦, 3♦, 4♦, 2♠}` while opponents are void in Clubs & Diamonds
        //    (holding only Spades + Hearts). `count_top_winners` must return `(0, 5)` (NOT `5`!)
        //    and North must NOT trigger `we_shooting = true` when following Spades (`2♠` vs `A♠`)
        //    or leading (`2♠` safe ducking exit, NOT leading dead suits!).
        let st_dead_suit = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ten, Suit::Spades),
                    Card::new(Rank::Nine, Suit::Spades),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Hearts),
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 0, 0],
            known_voids: [0; 4],
        };
        let other = st_dead_suit.all_hands_mask() & !st_dead_suit.hands[0];
        assert_eq!(count_top_winners(st_dead_suit.hands[0], other), (0, 5));
        assert_eq!(
            choose_policy_card(&st_dead_suit, 0, st_dead_suit.legal_mask(0), &mctx_plain),
            card_to_bit(Card::new(Rank::Two, Suit::Spades)),
            "dead-suit hand must NOT trigger we_shooting=true and must lead safe ducking 2♠!"
        );

        // 2. [HIGH] Mid-trick `moon_dead_this_trick` abort:
        //    North has `self_moon_seat = Some(0)` with 15 pts, West led A♥ (trick_pts=1, winning),
        //    North is VOID in hearts and holds Q♠ + 2♣. North CANNOT overtake A♥ -> moon is dead
        //    this trick -> MUST dump Q♠ onto West instead of sloughing 2♣ as if still shooting!
        let mctx_self_moon = MatchEvalContext {
            self_moon_seat: Some(0),
            ..mctx_plain
        };
        let st_mid_dead = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Ace, Suit::Hearts))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 3,
            trick_winner: 3,
            trick_win_rank: 12,
            trick_pts: 1,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [15, 0, 0, 0],
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(&st_mid_dead, 0, st_mid_dead.legal_mask(0), &mctx_self_moon),
            QUEEN_OF_SPADES_BIT,
            "mid-trick dead moon (cannot overtake dirty trick) must abort we_shooting and dump Q♠"
        );

        // 3. Protect Q♠ guards on lead: holding Q♠ + 2♠ (1 guard) and 3♣ + 8♣ -> lead 3♣, NOT 2♠!
        let st_guard_lead = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::King, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::Six, Suit::Spades),
                    Card::new(Rank::Ten, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Clubs),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Seven, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Clubs),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(&st_guard_lead, 0, st_guard_lead.legal_mask(0), &mctx_plain),
            card_to_bit(Card::new(Rank::Four, Suit::Clubs)),
            "must protect Q♠'s low spade guard and lead 4♣ instead of 2♠"
        );

        // 4. 2nd/3rd-seat refined `avoid_feed_moon` + Q♠ moon-kill even when trick_len < 3:
        //    West (fellow defender) led A♣ (unbeatable boss!), North (2nd seat, void in clubs)
        //    holds Q♠ + 2♦ while South (seat 2, behind us!) is moon shooter at 10 pts.
        //    Because A♣ is unbeatable, South CANNOT win -> North dumps Q♠ onto West in 2nd seat!
        let st_kill_2nd = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))), // West led unbeatable A♣!
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 0,
            trick_winner: 3, // Fellow defender West winning with unbeatable A♣!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 0, 10, 0], // South (seat 2) is moon shooter!
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(&st_kill_2nd, 0, st_kill_2nd.legal_mask(0), &mctx_plain),
            QUEEN_OF_SPADES_BIT,
            "2nd-seat slough onto fellow defender's unbeatable A♣ must dump Q♠ to kill shooter's moon"
        );
    }

    #[test]
    fn r6_fast_bitmask_pass_moon_and_direction_nuance() {
        // Monster moon hand: 9 top honors (A/K/Q in 3 suits) + A♥/K♥/Q♥/J♥ -> MUST keep all top honors
        // and pass the 3 low losers (`2♣, 3♣, 2♦`)!
        let moon_hand = cards_to_mask(&[
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ]);
        let mp = fast_bitmask_pass(moon_hand, PassingDirection::Left, [0; 4], 0, 1);
        assert_eq!(mp.count_ones(), 3);
        let expected_losers = cards_to_mask(&[
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ]);
        assert_eq!(
            mp, expected_losers,
            "monster moon hand must keep all top honors and pass the 3 low losers"
        );
    }

    #[test]
    fn r7_post_pass_moon_check_we_shooting_abort_and_policy_fixes() {
        let mctx_plain = MatchEvalContext {
            base_scores: [20, 20, 20, 20],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // 1. `post_pass_hand_supports_moon`: Safe gutted post-pass hand MUST return false;
        //    true Moon post-pass hand MUST return true!
        let gutted_safe = cards_to_mask(&[
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
        ]);
        assert!(
            !post_pass_hand_supports_moon(gutted_safe, &mctx_plain, 0),
            "gutted safe post-pass hand must NOT set self_moon_seat"
        );
        let monster_moon = cards_to_mask(&[
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ]);
        assert!(
            post_pass_hand_supports_moon(monster_moon, &mctx_plain, 0),
            "true moon post-pass hand must set self_moon_seat"
        );

        // 2. Collapsed `self_moon_seat` with 14 pts & 8 cards but only 0 live winners MUST abort!
        let mctx_self = MatchEvalContext {
            self_moon_seat: Some(0),
            ..mctx_plain
        };
        let st_collapsed = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Six, Suit::Spades),
                    Card::new(Rank::Seven, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Ten, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Spades),
                ]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Queen, Suit::Clubs))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 0,
            trick_winner: 3,
            trick_win_rank: 10, // Queen
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [14, 0, 0, 0],
            known_voids: [0, 1, 0, 0], // East known void in clubs -> no fresh-minor honor shed
        };
        // Give East 7♥ instead of A♣ so wait: North still needs A♣ out (in South) -> 0 live winners!
        let mut st_collapsed = st_collapsed;
        st_collapsed.hands[1] = (st_collapsed.hands[1]
            & !(1u64 << card_to_bit(Card::new(Rank::Ace, Suit::Clubs))))
            | (1u64 << card_to_bit(Card::new(Rank::Eight, Suit::Hearts)));
        st_collapsed.hands[2] = (st_collapsed.hands[2]
            & !(1u64 << card_to_bit(Card::new(Rank::Seven, Suit::Hearts))))
            | (1u64 << card_to_bit(Card::new(Rank::Ace, Suit::Clubs)));
        assert_eq!(
            choose_policy_card(&st_collapsed, 0, st_collapsed.legal_mask(0), &mctx_self),
            card_to_bit(Card::new(Rank::Two, Suit::Clubs)),
            "collapsed self_moon_seat with 0 live winners must abort and duck 2♣ (not overtake K♣)"
        );

        // 3. `moon_dead_this_trick` on clean trick when void and forced to slough a penalty card:
        //    North has self_moon_seat=Some(0), void in clubs, holds only {Q♠, 2♥} -> forced to give
        //    points to West -> moon is DEAD -> must dump Q♠ (not 2♥ as if still shooting)!
        let st_forced_pen = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Hearts),
                ]),
                cards_to_mask(&[Card::new(Rank::Five, Suit::Hearts)]),
            ],
            trick_cards: [
                (3, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 3,
            trick_lead_suit: 0,
            trick_winner: 3,
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [10, 0, 0, 0],
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(&st_forced_pen, 0, st_forced_pen.legal_mask(0), &mctx_self),
            QUEEN_OF_SPADES_BIT,
            "forced penalty slough onto opponent kills moon and must dump Q♠ instead of 2♥"
        );

        // 4. 4th-seat endgame heart exit fix: when !hearts_broken and we still hold non-hearts
        //    (A♣), 2♥ is NOT a legal exit -> must duck 3♦ instead of winning A♦!
        let st_unbroken_exit = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Five, Suit::Diamonds))),
                (2, card_to_bit(Card::new(Rank::Six, Suit::Diamonds))),
                (3, card_to_bit(Card::new(Rank::Seven, Suit::Diamonds))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 1,
            trick_winner: 3,
            trick_win_rank: 5, // Seven
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: false,
            penalties: [0, 0, 0, 0],
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(
                &st_unbroken_exit,
                0,
                st_unbroken_exit.legal_mask(0),
                &mctx_plain
            ),
            card_to_bit(Card::new(Rank::Three, Suit::Diamonds)),
            "with !hearts_broken, 2♥ is not a legal lead exit -> 4th seat must duck 3♦"
        );

        // 5. MET-aware sloughing: sole leader feeds bust_target at 99 (98+1) immediately (even before A♠!),
        //    and 2nd-seat kingmaker check avoids dumping Q♠ onto 92-pt opp winning with A♣!
        let mctx_bust_target = MatchEvalContext {
            base_scores: [50, 98, 75, 80],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_bust_feed = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Eight, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
                (2, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1, // East at 99!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(
                &st_bust_feed,
                0,
                st_bust_feed.legal_mask(0),
                &mctx_bust_target
            ),
            card_to_bit(Card::new(Rank::Two, Suit::Hearts)),
            "sole match leader must feed 2♥ to bust East at 99+1=100 immediately, even before A♠"
        );

        // 2nd-seat kingmaker avoidance: base=[60, 20, 92, 70], seat 0 (North=60) void in clubs,
        // South (92) led A♣! Dumping Q♠ onto South gives South 105 and hands East (20) the match!
        let mctx_km2 = MatchEvalContext {
            base_scores: [60, 20, 92, 70],
            min_player: 1,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_km2 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Diamonds),
                ]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Diamonds)]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (2, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Four, Suit::Clubs))),
                (0, 0),
                (0, 0),
            ],
            trick_len: 2,
            trick_leader: 2,
            trick_lead_suit: 0,
            trick_winner: 2, // South at 92 winning with A♣!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };
        assert_ne!(
            choose_policy_card(&st_km2, 0, st_km2.legal_mask(0), &mctx_km2),
            QUEEN_OF_SPADES_BIT,
            "3rd-seat slough onto 92-pt opp winning with A♣ must avoid kingmaking Q♠ dump"
        );
    }

    #[test]
    fn r8_pass_moon_alignment_qs_holder_and_policy_hardenings() {
        let mctx_plain = MatchEvalContext {
            base_scores: [20, 20, 20, 20],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };

        // 1. `post_pass_hand_supports_moon` rejects K♥+Q♥ without A♥ AND rejects A-K-5-4-3-2
        let no_ah_hand = cards_to_mask(&[
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Two, Suit::Clubs),
        ]);
        assert!(
            !post_pass_hand_supports_moon(no_ah_hand, &mctx_plain, 0),
            "post_pass_hand_supports_moon must reject K♥+Q♥ without A♥"
        );
        let ak5432 = cards_to_mask(&[
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Two, Suit::Spades),
        ]);
        assert!(
            !post_pass_hand_supports_moon(ak5432, &mctx_plain, 0),
            "post_pass_hand_supports_moon must reject A-K-5-4-3-2 false positive"
        );

        // 2. `fast_bitmask_pass` counts held A♠/K♠ alongside Q♠ as guards and separates 3-guard Q♠
        //    by passing direction (Left keeps 3-guard Q♠ over A♥/K♥/Q♥, Right passes Q♠).
        let qs_3guard_with_ak = cards_to_mask(&[
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
        ]);
        let pass_left = fast_bitmask_pass(qs_3guard_with_ak, PassingDirection::Left, [0; 4], 0, 1);
        let pass_right =
            fast_bitmask_pass(qs_3guard_with_ak, PassingDirection::Right, [0; 4], 0, 3);
        assert_eq!(
            pass_left & QS_MASK,
            0,
            "passing Left with 3-guard Q♠ (A♠, K♠, 2♠) should keep Q♠ (score 56 < high hearts)"
        );
        assert_ne!(
            pass_right & QS_MASK,
            0,
            "passing Right with 3-guard Q♠ should pass Q♠ (score 86 > high hearts)"
        );

        // 3. Private `qs_known_holder`: North passed Q♠ to East (seat 1). East led 5♠ (did NOT
        //    play Q♠!). North in 2nd seat holding {A♠, 4♠} knows Q♠ cannot land on this trick
        //    and safely sheds A♠!
        let mctx_qs_known = MatchEvalContext {
            root_seat: 0,
            qs_known_holder: Some(1),
            ..mctx_plain
        };
        let st_spade_shed = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Seven, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Eight, Suit::Spades),
                    Card::new(Rank::Ten, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Clubs),
                    Card::new(Rank::Ten, Suit::Diamonds),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Five, Suit::Spades))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 1,
            trick_lead_suit: 2,
            trick_winner: 1,
            trick_win_rank: 3, // Five
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        assert_eq!(
            choose_policy_card(
                &st_spade_shed,
                0,
                st_spade_shed.legal_mask(0),
                &mctx_qs_known
            ),
            ACE_OF_SPADES_BIT,
            "when known Q♠ holder East already played 5♠, North safely sheds A♠"
        );
        // Without private `qs_known_holder`, North ducks 4♠!
        assert_eq!(
            choose_policy_card(&st_spade_shed, 0, st_spade_shed.legal_mask(0), &mctx_plain),
            card_to_bit(Card::new(Rank::Four, Suit::Spades)),
            "without known Q♠ holder, North must duck 4♠"
        );

        // 4. Early moon-defense trigger at `sole_pts == 4 && my_cnt <= 11`: East holds 4 sole pts
        //    and is winning A♣ -> North void in clubs MUST NOT dump A♥ onto East!
        let st_early_moon4 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Three, Suit::Spades),
                ]),
                cards_to_mask(&[Card::new(Rank::Nine, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Ten, Suit::Diamonds)]),
                cards_to_mask(&[Card::new(Rank::Jack, Suit::Diamonds)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
                (2, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1,
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 4, 0, 0], // East sole taker at 4 pts, North has 10 cards (<= 11)!
            known_voids: [0; 4],
        };
        assert_ne!(
            choose_policy_card(
                &st_early_moon4,
                0,
                st_early_moon4.legal_mask(0),
                &mctx_plain
            ),
            card_to_bit(Card::new(Rank::Ace, Suit::Hearts)),
            "at sole_pts == 4 && my_cnt <= 11, rollout policy must not feed A♥ to sole taker"
        );
    }

    #[test]
    fn r9_so_ismcts_avail_mask_preserves_slot0_and_dedups_classes() {
        // Counterexample: North holds {2♣, 5♣, 7♣, 9♣, K♣, A♣}.
        // At root (`public_alive`), 8♣ was alive, so 7♣ and 9♣ had distinct public reps.
        // On Trick 1, 8♣ was played (so 8♣ is NOT in `cur.all_hands_mask()`).
        // On Trick 2, East leads 10♣ -> pol_bit = 9♣ (slot 0!).
        let north_clubs = cards_to_mask(&[
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Clubs),
        ]);
        let st_trick2 = BitState {
            hands: [
                north_clubs,
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Ten, Suit::Diamonds),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Diamonds),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ten, Suit::Clubs))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1,
            trick_win_rank: 8, // 10♣
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        let eight_c = card_to_bit(Card::new(Rank::Eight, Suit::Clubs));
        let nine_c = card_to_bit(Card::new(Rank::Nine, Suit::Clubs));
        let seven_c = card_to_bit(Card::new(Rank::Seven, Suit::Clubs));
        let king_c = card_to_bit(Card::new(Rank::King, Suit::Clubs));
        let ace_c = card_to_bit(Card::new(Rank::Ace, Suit::Clubs));

        // 8♣ was alive at Trick 1 root, plus all current alive cards + 10♣ on trick.
        let public_alive = st_trick2.all_hands_mask()
            | (1u64 << card_to_bit(Card::new(Rank::Ten, Suit::Clubs)))
            | (1u64 << eight_c);
        assert_eq!(
            st_trick2.all_hands_mask() & (1u64 << eight_c),
            0,
            "8♣ must already be played on Trick 1"
        );

        let legal = st_trick2.legal_mask(0);
        let mctx_zero = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let mut arena = IsArena::new();
        let node_idx = arena.alloc_node(0, IS_NO_IDX).expect("alloc");
        assert!(arena.expand_internal_node(
            node_idx,
            &st_trick2,
            0,
            legal,
            public_alive,
            nine_c,
            0.0,
            &mctx_zero,
        ));
        let node = arena.nodes[node_idx as usize];
        let start = node.first_edge as usize;
        assert_eq!(arena.edges[start].card_bit, nine_c, "9♣ must occupy slot 0");

        let avail = so_ismcts_avail_mask(&arena, node_idx, legal, &st_trick2);
        assert_ne!(
            avail & (1u64 << nine_c),
            0,
            "9♣ (slot 0) must remain selectable after 8♣ died on Trick 1"
        );
        assert_eq!(
            avail & (1u64 << seven_c),
            0,
            "7♣ (equivalent to 9♣ in cur) must not split visits with slot-0 9♣"
        );
        assert!(
            ((avail & (1u64 << king_c)) == 0) || ((avail & (1u64 << ace_c)) == 0),
            "equivalent K♣ and A♣ must not both be active in avail_mask"
        );

        let picked = select_so_ismcts_edge(&mut arena, node_idx, avail, 0.65, 0.0)
            .expect("select_so_ismcts_edge must pick an edge");
        assert_eq!(
            arena.edges[picked as usize].card_bit, nine_c,
            "first PUCT selection must pick slot-0 9♣"
        );
    }

    #[test]
    fn r9_compact_is_obs_key_18bit_tactical_separation_and_bust_cliff_guard() {
        let mctx_r1 = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let mctx_match_safe = MatchEvalContext {
            base_scores: [40, 50, 55, 60],
            ..mctx_r1
        };
        let mctx_match_cliff = MatchEvalContext {
            base_scores: [60, 80, 75, 70],
            bust_relevant: true,
            ..mctx_r1
        };

        // 10♠ vs K♠ lead while holding Q♠ (both cannot duck Q♠, same lead suit/len/dirty!)
        let base_spade = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                ]),
                cards_to_mask(&[Card::new(Rank::Three, Suit::Hearts)]),
                cards_to_mask(&[
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ten, Suit::Spades))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 1,
            trick_lead_suit: 2,
            trick_winner: 1,
            trick_win_rank: 8, // 10♠
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: false,
            penalties: [0, 0, 0, 0],
            known_voids: [0; 4],
        };
        let mut ks_lead = base_spade;
        ks_lead.trick_cards[0] = (1, card_to_bit(Card::new(Rank::King, Suit::Spades)));
        ks_lead.trick_win_rank = 11; // K♠
        assert_ne!(
            compact_is_obs_key(&base_spade, 0, 1, base_spade.legal_mask(0), &mctx_r1),
            compact_is_obs_key(&ks_lead, 0, 1, ks_lead.legal_mask(0), &mctx_r1),
            "10♠ lead vs K♠ lead must produce distinct 18-bit obs_keys"
        );

        // cur_winner_rel: shooter (seat 1) vs fellow defender (seat 2) winning Trick 2
        let mut st_w1 = base_spade;
        st_w1.trick_len = 2;
        st_w1.trick_winner = 1;
        let mut st_w2 = st_w1;
        st_w2.trick_winner = 2;
        assert_ne!(
            compact_is_obs_key(&st_w1, 0, 1, st_w1.legal_mask(0), &mctx_r1),
            compact_is_obs_key(&st_w2, 0, 1, st_w2.legal_mask(0), &mctx_r1),
            "distinct current trick winners must produce distinct obs_keys"
        );

        // qs_still_alive bit
        let mut st_no_qs = base_spade;
        st_no_qs.hands[0] = cards_to_mask(&[
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Two, Suit::Hearts),
        ]);
        assert_ne!(
            compact_is_obs_key(&base_spade, 0, 1, base_spade.legal_mask(0), &mctx_r1),
            compact_is_obs_key(&st_no_qs, 0, 1, st_no_qs.legal_mask(0), &mctx_r1),
            "qs_still_alive must separate Q♠-alive from Q♠-already-played"
        );

        // is_void_follow bit: forced-win follow (A♠ over 10♠) vs void slough (no spades)
        let mut st_forced_win = st_no_qs;
        st_forced_win.hands[0] = cards_to_mask(&[
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Two, Suit::Hearts),
        ]);
        let mut st_void = st_no_qs;
        st_void.hands[0] = cards_to_mask(&[
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Hearts),
        ]);
        assert_ne!(
            compact_is_obs_key(&st_forced_win, 0, 1, st_forced_win.legal_mask(0), &mctx_r1),
            compact_is_obs_key(&st_void, 0, 1, st_void.legal_mask(0), &mctx_r1),
            "is_void_follow must separate forced-win follow from void off-suit slough"
        );

        // Bust-cliff leaf guard
        // base_spade has Q♠ (13) + 6 hearts (6) = 19 rem_pts.
        // Round 1 -> false; [40,50,55,60] + 19 = 79 < 100 -> false; [60,80,75,70] + 19 = 99 < 100 -> false;
        // add 1 penalty to seat 1 (80 + 1 + 19 = 100) -> true!
        assert!(!is_bust_cliff_leaf(&base_spade, &mctx_r1));
        assert!(!is_bust_cliff_leaf(&base_spade, &mctx_match_safe));
        assert!(!is_bust_cliff_leaf(&base_spade, &mctx_match_cliff));
        let mut st_cliff = base_spade;
        st_cliff.penalties[1] = 1;
        assert!(is_bust_cliff_leaf(&st_cliff, &mctx_match_cliff));
    }

    #[test]
    fn r10_mid_trick_rem_pts_zero_is_exact_moon_terminal() {
        let garbage_ev = PlayEval {
            rem_pen_rel: [20.0, 2.0, 2.0, 2.0],
            moon_prob_rel: [0.0, 0.9, 0.0, 0.0],
            policy_logits: [0.0; 52],
        };
        // Mid-trick (`trick_len == 2`, `trick_pts == 0`) after seat 0 already captured all 26 pts:
        // `rem_pts == 0` must immediately return exact moon scoring (0 for shooter, -2600 for others)!
        assert_eq!(
            nn_leaf_utility_from_eval([26, 0, 0, 0], 0, 2, 0, 1, 0b0110, 0, [0; 4], &garbage_ev),
            0,
            "mid-trick rem_pts==0 must return exact 0 for moon shooter"
        );
        assert_eq!(
            nn_leaf_utility_from_eval([26, 0, 0, 0], 0, 2, 0, 1, 0b0110, 2, [0; 4], &garbage_ev),
            -2600,
            "mid-trick rem_pts==0 must return exact -2600 for non-shooter"
        );

        // Also verify `nn_leaf_utility` directly on a mid-trick `BitState` with `rem_pts == 0`.
        let mctx_r1 = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let st_mid_moon = BitState {
            hands: [
                cards_to_mask(&[Card::new(Rank::Four, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Five, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Six, Suit::Clubs)]),
                cards_to_mask(&[Card::new(Rank::Seven, Suit::Clubs)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (2, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
                (0, 0),
                (0, 0),
            ],
            trick_len: 2,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 2,
            trick_win_rank: 1,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [26, 0, 0, 0],
            known_voids: [0; 4],
        };
        assert_eq!(st_mid_moon.remaining_penalty_points(), 0);
        assert_eq!(nn_leaf_utility(&st_mid_moon, 0, &mctx_r1), 0);
        let mut mctx_opp = mctx_r1;
        mctx_opp.root_seat = 2;
        assert_eq!(nn_leaf_utility(&st_mid_moon, 2, &mctx_opp), -2600);
    }

    #[test]
    fn r10_bust_cliff_leaf_74_plus_26_off_by_one() {
        // All 26 penalty points still remaining (Q♠ + all 13 hearts).
        let st_full_26 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Hearts),
                ]),
            ],
            trick_cards: [(0, 0); 4],
            trick_len: 0,
            trick_leader: 0,
            trick_lead_suit: 0,
            trick_winner: 0,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        assert_eq!(st_full_26.remaining_penalty_points(), 26);

        let mctx_74 = MatchEvalContext {
            base_scores: [40, 74, 50, 60],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        assert!(
            !is_bust_cliff_leaf(&st_full_26, &mctx_74),
            "74 + min(26, 25) = 99 < 100: non-moon cannot bust at 74"
        );

        let mut mctx_75 = mctx_74;
        mctx_75.base_scores[1] = 75;
        assert!(
            is_bust_cliff_leaf(&st_full_26, &mctx_75),
            "75 + min(26, 25) = 100 >= 100: non-moon can cross 99 -> 100 bust cliff"
        );
    }

    #[test]
    fn r10_case2_kingmake_qs_guard_under_king_and_ace_of_spades() {
        // East (seat 1) led K♠; South (seat 2) holds Q♠ and 5♠.
        // Scores: North=40 (leader), East=90 (near 100), South=60 (us), West=70.
        // Dumping Q♠ onto East busts East (90+13=103) and kingmakes North=40!
        let mctx_km = MatchEvalContext {
            base_scores: [40, 90, 60, 70],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 2,
            qs_known_holder: None,
        };
        let st = BitState {
            hands: [
                cards_to_mask(&[Card::new(Rank::Three, Suit::Spades)]),
                cards_to_mask(&[Card::new(Rank::Four, Suit::Spades)]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Five, Suit::Spades),
                ]),
                cards_to_mask(&[Card::new(Rank::Six, Suit::Spades)]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::King, Suit::Spades))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 1,
            trick_lead_suit: 2,
            trick_winner: 1,
            trick_win_rank: 11, // K♠
            trick_pts: 0,
            hearts_broken: false,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        let legal = st.legal_mask(2);
        let picked_km = choose_policy_card(&st, 2, legal, &mctx_km);
        assert_eq!(
            picked_km,
            card_to_bit(Card::new(Rank::Five, Suit::Spades)),
            "must NOT dump Q♠ under K♠ when it kingmakes a 3rd player's match win"
        );

        // When South IS the sole leader (40 vs East=90), dumping Q♠ under K♠ busts East to WIN!
        let mctx_bust = MatchEvalContext {
            base_scores: [60, 90, 40, 70],
            min_player: 2,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 2,
            qs_known_holder: None,
        };
        let picked_bust = choose_policy_card(&st, 2, legal, &mctx_bust);
        assert_eq!(
            picked_bust, QUEEN_OF_SPADES_BIT,
            "sole leader must dump Q♠ under K♠ to bust East and clinch the match"
        );
    }

    #[test]
    fn r10_expand_internal_node_retains_non_penalty_void_slough_and_6_branch_cap() {
        // Void in Clubs (lead suit 0); hand has Q♠ + 5 distinct hearts + A♦ + 2♦.
        // Even if `pol_rep` + PlayNet top-3 are all penalty cards, `expand_internal_node`
        // (cap 6) MUST retain at least one non-penalty discard alongside penalty cards.
        let my_hand = cards_to_mask(&[
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
        ]);
        let opp1 = cards_to_mask(&[
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Three, Suit::Clubs),
        ]);
        let opp2 = cards_to_mask(&[
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Four, Suit::Clubs),
        ]);
        let opp3 = cards_to_mask(&[
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
        ]);
        let st = BitState {
            hands: [my_hand, opp1, opp2, opp3],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 1,
            trick_lead_suit: 0,
            trick_winner: 1,
            trick_win_rank: 0,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0; 4],
            known_voids: [0; 4],
        };
        let mctx = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let legal = st.legal_mask(0);
        let public_alive = st.all_hands_mask();
        let mut arena = IsArena::new();
        let node = arena.alloc_node(1, IS_NO_IDX).unwrap();
        assert!(arena.expand_internal_node(
            node,
            &st,
            0,
            legal,
            public_alive,
            QUEEN_OF_SPADES_BIT,
            1.0,
            &mctx,
        ));
        let n = arena.nodes[node as usize];
        assert_eq!(
            n.edge_count as usize, IS_MAX_INTERNAL_BRANCH,
            "should expand full 6-branch cap on rich void slough"
        );
        let start = n.first_edge as usize;
        let edges = &arena.edges[start..start + (n.edge_count as usize)];
        assert!(
            edges
                .iter()
                .any(|e| ((1u64 << e.card_bit) & PENALTY_MASK) == 0),
            "void slough expansion MUST retain at least one non-penalty discard alongside penalty cards"
        );
        // Also verify PlayNet's top-3 distinct legal equivalence reps are all included in the 6 edges.
        let ev = play_net().eval_policy_bit_state(&st, 0, &mctx, legal);
        let pub_reps = equivalence_reps_for_alive(legal, public_alive);
        let mut reps_by_logit: Vec<(u8, f32)> = Vec::new();
        let mut m = legal;
        while m != 0 {
            let b = m.trailing_zeros() as u8;
            m &= m - 1;
            let rep = pub_reps[b as usize];
            let l = ev.policy_logits[b as usize];
            if let Some(slot) = reps_by_logit.iter_mut().find(|(r, _)| *r == rep) {
                if l > slot.1 {
                    slot.1 = l;
                }
            } else {
                reps_by_logit.push((rep, l));
            }
        }
        reps_by_logit.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for &(rep, _) in reps_by_logit.iter().take(3) {
            assert!(
                edges.iter().any(|e| e.card_bit == rep),
                "PlayNet top-3 distinct legal rep {rep} must be present in expanded edges"
            );
        }
    }

    #[test]
    fn r10_score_aware_fast_bitmask_pass_and_qs_known_holder() {
        // Hand with unguarded Q♠ (only 1 low guard) + high hearts + low clubs/diamonds.
        let hand = cards_to_mask(&[
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
        ]);
        // Round 1: passes Q♠.
        let p_r1 = fast_bitmask_pass(hand, PassingDirection::Left, [0; 4], 0, 1);
        assert_ne!(p_r1 & QS_MASK, 0, "Round 1 must pass unguarded Q♠");

        // Kingmaker: seat 0 = 70, target seat 1 = 92, seat 2 = 40 (3rd seat leads!).
        // Must NOT pass Q♠ to bust kingmaker target!
        let p_km = fast_bitmask_pass(hand, PassingDirection::Left, [70, 92, 40, 75], 0, 1);
        assert_eq!(
            p_km & QS_MASK,
            0,
            "score-aware fast_bitmask_pass must NOT pass Q♠ to a kingmaker target"
        );

        // Bust-target: seat 0 = 40 (sole leader), target seat 1 = 92 -> passes Q♠ even with 4 guards!
        let guarded_qs_hand = cards_to_mask(&[
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
        ]);
        let p_bust = fast_bitmask_pass(
            guarded_qs_hand,
            PassingDirection::Left,
            [40, 92, 70, 75],
            0,
            1,
        );
        assert_ne!(
            p_bust & QS_MASK,
            0,
            "sole leader passing to 92-pt bust target should pass Q♠ to clinch the match"
        );

        // Pass PIMC `cand_mctx.qs_known_holder`: set to `Some(pass_target)` iff Q♠ is passed.
        let mctx_base = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let cm_pass_qs = pass_pimc_cand_mctx(&mctx_base, hand & !QS_MASK, QS_MASK, 0, 2);
        assert_eq!(
            cm_pass_qs.qs_known_holder,
            Some(2),
            "Pass PIMC must set qs_known_holder = Some(pass_target) when candidate passes Q♠"
        );
        let cm_keep_qs = pass_pimc_cand_mctx(&mctx_base, hand, 1u64 << 0, 0, 2);
        assert_eq!(
            cm_keep_qs.qs_known_holder, None,
            "Pass PIMC must clear qs_known_holder when candidate does not pass Q♠"
        );
    }

    #[test]
    fn trainer_rollout_lets_any_masked_seat_shoot_and_matches_live_for_self_only() {
        let mctx = MatchEvalContext {
            base_scores: [0; 4],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
            root_seat: 0,
            qs_known_holder: None,
        };
        let self_east = MatchEvalContext {
            self_moon_seat: Some(1),
            ..mctx
        };
        let mut rng = SmallRng::seed_from_u64(77);
        let mut deck: Vec<u8> = (0..52).collect();
        let (mut nodes, mut supported) = (0usize, 0);
        let (mut masked_moons, mut unmasked_moons) = (0, 0);
        for _ in 0..100_000 {
            for i in (1..52).rev() {
                let j = rng.gen_range(0..=i);
                deck.swap(i, j);
            }
            let hands: [u64; 4] = std::array::from_fn(|s| {
                deck[s * 13..(s + 1) * 13]
                    .iter()
                    .fold(0, |h, &b| h | (1u64 << b))
            });
            let mask = trainer_moon_mask(&hands, &mctx);
            // Only East, an opponent of `root_seat` (North), can shoot.
            if mask != 0b0010 {
                continue;
            }
            supported += 1;
            let leader = (0..4u8)
                .find(|&s| hands[s as usize] & TWO_OF_CLUBS_MASK != 0)
                .unwrap();
            let state = BitState {
                hands,
                trick_cards: [(0, 0); 4],
                trick_len: 0,
                trick_leader: leader,
                trick_lead_suit: 0,
                trick_winner: leader,
                trick_win_rank: 0,
                trick_pts: 0,
                hearts_broken: false,
                is_first_trick: true,
                penalties: [0; 4],
                known_voids: [0; 4],
            };
            let live = rollout_raw_penalties(&state, &mctx, &mut nodes);
            let live_east = rollout_raw_penalties(&state, &self_east, &mut nodes);
            let unmasked = trainer_rollout_raw_penalties(&state, &mctx, 0, &mut nodes);
            let masked = trainer_rollout_raw_penalties(&state, &mctx, mask, &mut nodes);
            assert_eq!(unmasked, live);
            assert_eq!(masked, live_east);
            masked_moons += u32::from(masked[1] == 26);
            unmasked_moons += u32::from(unmasked[1] == 26);
        }
        assert!(supported >= 50, "too few shootable deals: {supported}");
        assert!(
            masked_moons > unmasked_moons,
            "masked opponent must moon more often: {masked_moons} vs {unmasked_moons} of {supported}"
        );
    }
}
