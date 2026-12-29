use super::endgame::{MatchEvalContext, match_leverage_bp_per_pt, match_win_prob, warm_up_met};
use super::nn_eval::{PassEval, card_to_bit, pass_net};
use super::{
    BotContext, BotDifficulty, BotStyle, ScoreSnapshot, card_sort_key, determine_style,
    snapshot_scores,
};
use crate::debug::debug_enabled;
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::suit::Suit;
use std::cmp::Ordering;

pub struct PassPlanner;

impl PassPlanner {
    pub fn choose(hand: &Hand, ctx: &BotContext<'_>) -> Option<[Card; 3]> {
        let plan = evaluate_pass_plan(hand, ctx)?;

        if plan.candidates.len() >= 2
            && let Some(pimc_pick) =
                super::search_deep::choose_pass_pimc_scored(ctx, &plan.candidates, None)
        {
            if debug_enabled() {
                eprintln!(
                    "mdhearts: pass pimc style={:?} dir={:?} cards=[{}, {}, {}]",
                    plan.style, ctx.passing_direction, pimc_pick[0], pimc_pick[1], pimc_pick[2]
                );
            }
            return Some(pimc_pick);
        }

        if debug_enabled() {
            eprintln!(
                "mdhearts: pass best style={:?} dir={:?} score={} cards=[{}, {}, {}]",
                plan.style,
                ctx.passing_direction,
                plan.best_score,
                plan.best_picks[0],
                plan.best_picks[1],
                plan.best_picks[2]
            );
        }

        Some(plan.best_picks)
    }

    /// Build the structurally diverse PIMC candidate pool for `hand` under `ctx`
    /// (empty when PIMC pass verification is skipped or a clear heuristic winner exists).
    pub fn pimc_candidates(hand: &Hand, ctx: &BotContext<'_>) -> Vec<([Card; 3], i32)> {
        evaluate_pass_plan(hand, ctx)
            .map(|plan| plan.candidates)
            .unwrap_or_default()
    }
}

/// Default blend weight for `PassNet` utility inside `PassPlanner` (`0.0` disables `PassNet`).
const DEFAULT_NN_PASS_WEIGHT: f32 = 0.35;

/// Conversion from `PassNet` expected-penalty-point utility to `PassPlanner` score units
/// (~2,000 planner units per expected penalty point, matching bare Q♠ = -26,000 / 13 pts).
const NN_PTS_TO_PLANNER_SCALE: f32 = 2_000.0;

/// Number of top `PassNet` triples injected into the Pass PIMC pool.
const NN_INJECT_COUNT: usize = 8;

/// Extra triples injected per structural leak: fewer hearts than the planner's pick, and
/// shedding a Q♠ the planner keeps.
const NN_STRUCTURAL_COUNT: usize = 2;

/// Maximum `PassPlanner` score gap below `best_score` for a `PassNet` injection. Wide enough for
/// strategic disagreements (high-heart and kept-Q♠ scoring), while extreme tactical guardrails
/// (kingmaker busts at `-28_000`, hopeless 6w/7l moon passes at `-30_000`) are never bypassed.
const NN_INJECT_MAX_GAP: i32 = 20_000;

/// Attenuation factor for `NormalHeuristic` score blending relative to `MDH_NN_PASS_WEIGHT`.
/// `Normal` decides directly from the blended heuristic score (without Pass PIMC verification),
/// so attenuating to `0.30x` (~`0.105` at default `0.35`) captures `PassNet`'s positional
/// upgrade while preserving crisp tactical heuristics.
const NORMAL_NN_BLEND_SCALE: f32 = 0.30;
#[inline]
fn parse_nn_pass_weight(raw: &str) -> f32 {
    match raw.trim().parse::<f32>() {
        Ok(v) if v.is_finite() && v >= 0.0 => v.clamp(0.0, 10.0),
        _ => DEFAULT_NN_PASS_WEIGHT,
    }
}

/// Read `MDH_NN_PASS_WEIGHT` (`f32` in `0.0..=10.0`, `0.0` disables `PassNet` completely).
pub(crate) fn nn_pass_weight() -> f32 {
    match std::env::var("MDH_NN_PASS_WEIGHT") {
        Ok(raw) => parse_nn_pass_weight(&raw),
        Err(_) => DEFAULT_NN_PASS_WEIGHT,
    }
}

/// Convert `PassNet` v2 outputs into a match-aware utility in expected penalty points saved
/// (higher is better).
///
/// `PassNet` v2 trains `expected_pen_self` and `expected_pen_target` on post-moon-scoring
/// effective penalties with Huber loss (`delta = 3.9` pts, which clips rare ±26 moon spikes),
/// and trains `p_moon_self` / `p_moon_target` with unweighted BCE so both are calibrated
/// probabilities:
/// - `AggressiveMoon`: rewards `p_moon_self` positively (and penalizes `p_moon_target`) so
///   PassNet reinforces `score_moon_pass` instead of fighting it with `-expected_pen_self`.
/// - Round 1 / non-match (`max_score == 0`): clean round-expected utility plus calibrated
///   moon tail terms.
/// - Match rounds (`max_score > 0`): true 4-player `endgame::match_win_prob` evaluation over
///   `(E[self], E[target], split(26 - E[self] - E[target]) across other 2 seats)` plus exact
///   moon-flip `match_win_prob` weighted by calibrated `p_moon_self` & `p_moon_target`,
///   converted to penalty-point equivalent units via local match leverage.
#[inline]
fn nn_pass_utility_pts(ev: PassEval, eval: &PassEvalContext) -> f32 {
    let mut p_moon_self = ev.p_moon_self.clamp(0.0, 1.0);
    let mut p_moon_target = ev.p_moon_target.clamp(0.0, 1.0);
    let sum_moon = p_moon_self + p_moon_target;
    if sum_moon > 1.0 {
        let inv = 1.0 / sum_moon;
        p_moon_self *= inv;
        p_moon_target *= inv;
    }

    if eval.style == BotStyle::AggressiveMoon {
        // Align with `score_moon_pass`: reward calibrated `p_moon_self` positively (and penalize
        // gifting a moon to target) without fighting `score_moon_pass` via `-expected_pen_self`.
        return 6.5 * p_moon_self - 16.0 * p_moon_target;
    }

    let is_match = eval.snapshot.max_score > 0 && eval.self_seat != eval.target_seat;
    if !is_match {
        const MOON_SELF_PTS: f32 = 6.5;
        const MOON_TARGET_PTS: f32 = 18.0;
        return -ev.expected_pen_self + MOON_SELF_PTS * p_moon_self
            - MOON_TARGET_PTS * p_moon_target;
    }

    let p_no_moon = (1.0 - p_moon_self - p_moon_target).max(0.0);
    let e_self_raw = ev.expected_pen_self.clamp(0.0, 26.0);
    let e_tgt_raw = ev.expected_pen_target.clamp(0.0, 26.0);
    let sum_st = e_self_raw + e_tgt_raw;
    let (es, et, eo) = if sum_st <= 26.0 {
        (e_self_raw, e_tgt_raw, (26.0 - sum_st) * 0.5)
    } else {
        let scale = 26.0 / sum_st;
        (e_self_raw * scale, e_tgt_raw * scale, 0.0)
    };

    let mut exp_pen = [eo; 4];
    exp_pen[eval.self_seat] = es;
    exp_pen[eval.target_seat] = et;

    // Smooth sub-point MET evaluation for the no-moon branch
    let mut base_int = [0u32; 4];
    let mut frac = [0.0f32; 4];
    for s in 0..4usize {
        let fl = exp_pen[s].floor();
        base_int[s] = eval.base_scores[s].saturating_add(fl as u32);
        frac[s] = exp_pen[s] - fl;
    }
    let self_u8 = eval.self_seat as u8;
    let p0 = match_win_prob(base_int, self_u8);
    let mut p_nomoon = p0;
    for s in 0..4usize {
        if frac[s] > 1e-4 {
            let mut bumped = base_int;
            bumped[s] = bumped[s].saturating_add(1);
            let p1 = match_win_prob(bumped, self_u8);
            p_nomoon += frac[s] * (p1 - p0);
        }
    }
    let mut expected_win_prob = p_no_moon * p_nomoon.clamp(0.0, 1.0);

    // Exact moon-flip MET utilities weighted by calibrated unweighted v2 moon probabilities
    if p_moon_self > 1e-4 {
        let mut self_moon_scores = eval.base_scores;
        for (s, sc) in self_moon_scores.iter_mut().enumerate() {
            if s != eval.self_seat {
                *sc = sc.saturating_add(26);
            }
        }
        expected_win_prob += p_moon_self * match_win_prob(self_moon_scores, self_u8);
    }
    if p_moon_target > 1e-4 {
        let mut tgt_moon_scores = eval.base_scores;
        for (s, sc) in tgt_moon_scores.iter_mut().enumerate() {
            if s != eval.target_seat {
                *sc = sc.saturating_add(26);
            }
        }
        expected_win_prob += p_moon_target * match_win_prob(tgt_moon_scores, self_u8);
    }

    // Convert MET basis-point delta into penalty-point equivalent units via local match leverage,
    // with a mild own-penalty tie-breaker when MET is flat near 0.0 / 1.0.
    let bp_delta = (expected_win_prob - eval.base_win_prob) * 10_000.0;
    let denom = eval.bp_per_pt.clamp(45.0, 350.0);
    (bp_delta / denom) - 0.10 * e_self_raw
}

struct PassPlanEval {
    style: BotStyle,
    best_score: i32,
    best_picks: [Card; 3],
    candidates: Vec<([Card; 3], i32)>,
}

fn evaluate_pass_plan(hand: &Hand, ctx: &BotContext<'_>) -> Option<PassPlanEval> {
    if hand.len() < 3 {
        return None;
    }

    let style = determine_style(ctx);
    let snapshot = snapshot_scores(ctx.scores);
    let passing_target = ctx.passing_direction.target(ctx.seat);
    let non_tied = snapshot.max_score > snapshot.min_score;
    let any_already_busted = snapshot.max_score >= 100;
    let target_score = ctx.scores.score(passing_target);
    // In Hearts, lowest score is the match leader (winning); highest score is trailing (closest to 100).
    // Check `target_score == snapshot.min_score` for tie symmetry when 2+ opponents tie for lowest score.
    let passing_to_leader = non_tied
        && passing_target != ctx.seat
        && target_score == snapshot.min_score
        && (snapshot.has_strict_leader || snapshot.max_score - snapshot.min_score >= 10);
    let bust_threshold = if matches!(
        ctx.difficulty,
        BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
    ) {
        85
    } else {
        90
    };
    let passing_to_bust_target = style == BotStyle::HuntLeader
        && !any_already_busted
        && passing_target != ctx.seat
        && target_score >= bust_threshold
        && target_score < 100;
    let my_score = ctx.scores.score(ctx.seat);
    let third_seat_beats_or_ties_us = PlayerPosition::LOOP
        .iter()
        .copied()
        .any(|s| s != ctx.seat && s != passing_target && ctx.scores.score(s) <= my_score);
    let passing_to_kingmaker_target = non_tied
        && !any_already_busted
        && passing_target != ctx.seat
        && my_score > snapshot.min_score
        && (82..100).contains(&target_score)
        && third_seat_beats_or_ties_us;

    let cards: Vec<Card> = hand.iter().copied().collect();
    let orig_counts = suit_tally(&cards);
    let orig_has_qs = cards.iter().any(|c| c.is_queen_of_spades());
    let orig_has_as = cards
        .iter()
        .any(|c| c.suit == Suit::Spades && c.rank == Rank::Ace);
    let orig_has_ks = cards
        .iter()
        .any(|c| c.suit == Suit::Spades && c.rank == Rank::King);
    let orig_raw_spade_guards = cards
        .iter()
        .filter(|c| c.suit == Suit::Spades && c.rank < Rank::Queen)
        .count();
    let orig_low_spade_guards = cards
        .iter()
        .filter(|c| c.suit == Suit::Spades && c.rank <= Rank::Eight)
        .count();
    let orig_base_spade_guards =
        compute_effective_spade_guards(orig_raw_spade_guards, orig_low_spade_guards);
    let orig_spade_guards = if orig_has_qs {
        orig_base_spade_guards + usize::from(orig_has_as) + usize::from(orig_has_ks)
    } else {
        orig_base_spade_guards
    };
    let n = cards.len();

    let self_seat = ctx.seat.index();
    let target_seat = passing_target.index();
    let base_scores = [
        ctx.scores.score(PlayerPosition::North),
        ctx.scores.score(PlayerPosition::East),
        ctx.scores.score(PlayerPosition::South),
        ctx.scores.score(PlayerPosition::West),
    ];

    let use_pimc_pass = matches!(
        ctx.difficulty,
        BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
    ) && ctx.passing_direction.requires_selection()
        && n == 13;

    let nn_weight = nn_pass_weight();
    let use_nn_pass = nn_weight > 0.0
        && n == 13
        && ctx.passing_direction.requires_selection()
        && !matches!(ctx.difficulty, BotDifficulty::EasyLegacy);
    let effective_nn_blend_weight = if use_pimc_pass {
        nn_weight
    } else {
        nn_weight * NORMAL_NN_BLEND_SCALE
    };

    let (bp_per_pt, base_win_prob) = if use_nn_pass && snapshot.max_score > 0 {
        let mctx = MatchEvalContext::from_ctx(ctx);
        warm_up_met(&mctx);
        (
            match_leverage_bp_per_pt(&mctx, self_seat as u8) as f32,
            match_win_prob(base_scores, self_seat as u8),
        )
    } else {
        (100.0f32, 0.25f32)
    };

    let eval_ctx = PassEvalContext {
        direction: ctx.passing_direction,
        style,
        passing_to_leader,
        passing_to_bust_target,
        passing_to_kingmaker_target,
        my_score,
        target_score,
        snapshot,
        orig_counts,
        orig_spade_guards,
        self_seat,
        target_seat,
        base_scores,
        bp_per_pt,
        base_win_prob,
    };

    let (pass_precomp, card_bits) = if use_nn_pass {
        let mut bits = [0u8; 13];
        let mut mask = 0u64;
        for (idx, &c) in cards.iter().enumerate() {
            let b = card_to_bit(c);
            bits[idx] = b;
            mask |= 1u64 << b;
        }
        (
            Some(pass_net().prepare_hand(mask, ctx.passing_direction, ctx.scores, ctx.seat)),
            bits,
        )
    } else {
        (None, [0u8; 13])
    };

    let moon_eval = if use_pimc_pass {
        Some(super::evaluate_moon_hand(ctx))
    } else {
        None
    };
    let inject_moon_alts = use_pimc_pass
        && style != BotStyle::AggressiveMoon
        && moon_eval.is_some_and(|e| {
            e.has_heart_control
                && ((e.winners >= 7 && e.losers <= 6)
                    || (my_score > snapshot.min_score + 20 && e.winners >= 6 && e.losers <= 7))
        });
    let inject_safe_alts = use_pimc_pass && style == BotStyle::AggressiveMoon;
    let mut allow_extras_to_force_pimc = inject_safe_alts
        || moon_eval.is_some_and(|e| e.has_heart_control && e.winners >= 7 && e.losers <= 6);
    let safe_eval_ctx = PassEvalContext {
        style: BotStyle::Cautious,
        ..eval_ctx
    };

    let mut best: Option<(i32, [Card; 3], [Card; 3])> = None;
    let mut all_scored: Vec<(i32, [Card; 3], [Card; 3])> = if use_pimc_pass {
        Vec::with_capacity(286)
    } else {
        Vec::new()
    };
    let mut cross_mode_scored: Vec<(i32, [Card; 3], [Card; 3], i32)> =
        if inject_moon_alts || inject_safe_alts {
            Vec::with_capacity(286)
        } else {
            Vec::new()
        };
    let mut nn_scored: Vec<(f32, [Card; 3], [Card; 3], i32)> = if use_pimc_pass && use_nn_pass {
        Vec::with_capacity(286)
    } else {
        Vec::new()
    };

    for i in 0..n - 2 {
        for j in i + 1..n - 1 {
            for k in j + 1..n {
                let triple = [cards[i], cards[j], cards[k]];
                let base_score = score_pass_triple(&cards, [i, j, k], &triple, &eval_ctx);
                let mut score = base_score;
                let mut ordered = triple;
                ordered.sort_by_key(|card| card_sort_key(*card));

                if let Some(ref precomp) = pass_precomp {
                    let pass_mask =
                        (1u64 << card_bits[i]) | (1u64 << card_bits[j]) | (1u64 << card_bits[k]);
                    let ev = precomp.eval_pass(pass_mask);
                    let nn_u = nn_pass_utility_pts(ev, &eval_ctx);
                    let nn_blend =
                        (nn_u * NN_PTS_TO_PLANNER_SCALE * effective_nn_blend_weight).round() as i32;
                    score = base_score.saturating_add(nn_blend);
                    if use_pimc_pass {
                        nn_scored.push((nn_u, triple, ordered, score));
                    }
                }

                if use_pimc_pass {
                    all_scored.push((score, triple, ordered));
                    if inject_moon_alts {
                        let m_score = score_moon_pass(&cards, [i, j, k], &triple, &eval_ctx);
                        cross_mode_scored.push((m_score, triple, ordered, score));
                    } else if inject_safe_alts {
                        let s_score = score_pass_triple(&cards, [i, j, k], &triple, &safe_eval_ctx);
                        cross_mode_scored.push((s_score, triple, ordered, score));
                    }
                }

                match &mut best {
                    None => best = Some((score, triple, ordered)),
                    Some((best_score, best_triple, best_ordered)) => {
                        if score > *best_score
                            || (score == *best_score
                                && compare_sorted_triples(&ordered, best_ordered) == Ordering::Less)
                        {
                            *best_score = score;
                            *best_triple = triple;
                            *best_ordered = ordered;
                        }
                    }
                }
            }
        }
    }

    let (best_score, best_picks, best_ordered) = best?;
    let candidates = if use_pimc_pass {
        all_scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| compare_sorted_triples(&a.2, &b.2))
        });
        let mut extra_candidates: Vec<(i32, [Card; 3], [Card; 3])> = Vec::new();
        if !cross_mode_scored.is_empty() {
            cross_mode_scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| compare_sorted_triples(&a.2, &b.2))
            });
            for (rank_idx, &(_, triple, ordered, primary_score)) in
                cross_mode_scored.iter().take(2).enumerate()
            {
                // Calibrate cross-mode score relative to primary `best_score` so PIMC rollouts
                // arbitrate Moon vs Safe fairly without corrupting `best_planner_score`.
                let calibrated = primary_score
                    .max(best_score.saturating_sub(3_200 + (rank_idx as i32) * 800))
                    .min(best_score);
                extra_candidates.push((calibrated, triple, ordered));
            }
        }
        if !nn_scored.is_empty() {
            nn_scored.sort_by(|a, b| {
                b.0.total_cmp(&a.0)
                    .then_with(|| compare_sorted_triples(&a.2, &b.2))
            });
            let eligible_nn: Vec<(f32, [Card; 3], [Card; 3], i32)> = nn_scored
                .iter()
                .take(NN_INJECT_COUNT)
                .copied()
                .filter(|&(_, _, _, primary_score)| {
                    best_score.saturating_sub(primary_score) <= NN_INJECT_MAX_GAP
                })
                .collect();
            if let Some(&(best_nn_u, _, top_nn_ordered, _)) = eligible_nn.first() {
                // If PassNet's top eligible pick disagrees with PassPlanner's, let Pass PIMC
                // arbitrate even when heuristic scores look like a runaway winner.
                allow_extras_to_force_pimc |= top_nn_ordered != best_ordered;
                for (nn_u, triple, ordered, primary_score) in eligible_nn {
                    let nn_delta_pts = (best_nn_u - nn_u).max(0.0);
                    let nn_delta_planner = (nn_delta_pts * NN_PTS_TO_PLANNER_SCALE).round() as i32;
                    // Convert PassNet utility delta into PassPlanner-scale prior score without
                    // exceeding `best_score` (preserving `best_planner_score` in Pass PIMC).
                    let calibrated = primary_score
                        .max(best_score.saturating_sub(2_400i32.saturating_add(nn_delta_planner)))
                        .min(best_score);
                    extra_candidates.push((calibrated, triple, ordered));
                }
            }

            // Passing several hearts or keeping Q♠ is where the best pass most often never
            // reached the pool, so always let PIMC compare PassNet's best alternatives.
            let hearts = |t: &[Card; 3]| t.iter().filter(|c| c.suit == Suit::Hearts).count();
            let sheds_qs = |t: &[Card; 3]| t.iter().any(|c| c.is_queen_of_spades());
            let best_hearts = hearts(&best_picks);
            let mut inject = |wanted: &dyn Fn(&[Card; 3]) -> bool| {
                for &(_, triple, ordered, primary_score) in nn_scored
                    .iter()
                    .filter(|item| wanted(&item.1))
                    .take(NN_STRUCTURAL_COUNT)
                {
                    if best_score.saturating_sub(primary_score) <= NN_INJECT_MAX_GAP {
                        let calibrated = primary_score.max(best_score.saturating_sub(4_800));
                        extra_candidates.push((calibrated, triple, ordered));
                        allow_extras_to_force_pimc = true;
                    }
                }
            };
            if best_hearts >= 2 {
                inject(&|t| hearts(t) < best_hearts);
            }
            if orig_has_qs && !sheds_qs(&best_picks) {
                inject(&sheds_qs);
            }
        }
        select_pimc_pass_candidates(
            &all_scored,
            best_score,
            orig_counts,
            orig_has_qs,
            &extra_candidates,
            allow_extras_to_force_pimc,
        )
    } else {
        Vec::new()
    };

    Some(PassPlanEval {
        style,
        best_score,
        best_picks,
        candidates,
    })
}

/// Build a structurally diverse candidate pool (up to 16 triples) for PIMC pass verification.
/// Injects the best structurally diverse triples within `DIVERSE_WINDOW` (5,000) — Club-void,
/// Diamond-void, Spade-void, Heart-shed, Keep-Q♠, Pass-Q♠ — plus any cross-mode Moon/Safe
/// candidates, then fills remaining slots within `STRICT_WINDOW` (3,500).
/// Checks `chosen.len() >= 2` AFTER diversity injection so a diverse candidate inside
/// `DIVERSE_WINDOW` is never dropped prematurely, while a runaway heuristic winner still skips PIMC.
fn select_pimc_pass_candidates(
    all_scored: &[(i32, [Card; 3], [Card; 3])],
    best_score: i32,
    orig_counts: [usize; 4],
    hand_has_qs: bool,
    extra_candidates: &[(i32, [Card; 3], [Card; 3])],
    allow_extras_to_force_pimc: bool,
) -> Vec<([Card; 3], i32)> {
    if all_scored.is_empty() {
        return Vec::new();
    }

    const MAX_CANDIDATES: usize = 16;
    const STRICT_WINDOW: i32 = 3_500;
    const DIVERSE_WINDOW: i32 = 5_000;

    let mut chosen: Vec<(i32, [Card; 3], [Card; 3])> = Vec::with_capacity(MAX_CANDIDATES);
    let push_unique = |chosen: &mut Vec<(i32, [Card; 3], [Card; 3])>,
                       item: (i32, [Card; 3], [Card; 3])| {
        if let Some(existing) = chosen.iter_mut().find(|(_, _, ord)| *ord == item.2) {
            if item.0 > existing.0 {
                existing.0 = item.0;
            }
        } else if chosen.len() < MAX_CANDIDATES {
            chosen.push(item);
        }
    };

    // Always include the top-ranked PassPlanner triple.
    push_unique(&mut chosen, all_scored[0]);

    // Include structurally diverse best triples within DIVERSE_WINDOW:
    // best Club-void, Diamond-void, Spade-void, Heart-shed, Keep-Q♠, and Pass-Q♠.
    if orig_counts[0] > 0
        && orig_counts[0] <= 3
        && let Some(&item) = all_scored.iter().find(|(s, t, _)| {
            best_score - *s <= DIVERSE_WINDOW
                && t.iter().filter(|c| c.suit == Suit::Clubs).count() == orig_counts[0]
        })
    {
        push_unique(&mut chosen, item);
    }

    if orig_counts[1] > 0
        && orig_counts[1] <= 3
        && let Some(&item) = all_scored.iter().find(|(s, t, _)| {
            best_score - *s <= DIVERSE_WINDOW
                && t.iter().filter(|c| c.suit == Suit::Diamonds).count() == orig_counts[1]
        })
    {
        push_unique(&mut chosen, item);
    }

    if orig_counts[3] > 0
        && orig_counts[3] <= 3
        && let Some(&item) = all_scored.iter().find(|(s, t, _)| {
            best_score - *s <= DIVERSE_WINDOW
                && t.iter().filter(|c| c.suit == Suit::Spades).count() == orig_counts[3]
        })
    {
        push_unique(&mut chosen, item);
    }

    if orig_counts[2] > 0 {
        let heart_shed = all_scored
            .iter()
            .find(|(s, t, _)| {
                best_score - *s <= DIVERSE_WINDOW
                    && t.iter()
                        .filter(|c| c.suit == Suit::Hearts && c.rank >= Rank::Seven)
                        .count()
                        >= 2
            })
            .or_else(|| {
                let min_hearts = orig_counts[2].min(2);
                all_scored.iter().find(|(s, t, _)| {
                    best_score - *s <= DIVERSE_WINDOW
                        && t.iter().filter(|c| c.suit == Suit::Hearts).count() >= min_hearts
                })
            });
        if let Some(&item) = heart_shed {
            push_unique(&mut chosen, item);
        }
    }

    if hand_has_qs {
        if let Some(&item) = all_scored.iter().find(|(s, t, _)| {
            best_score - *s <= DIVERSE_WINDOW && !t.iter().any(|c| c.is_queen_of_spades())
        }) {
            push_unique(&mut chosen, item);
        }
        if let Some(&item) = all_scored.iter().find(|(s, t, _)| {
            best_score - *s <= DIVERSE_WINDOW && t.iter().any(|c| c.is_queen_of_spades())
        }) {
            push_unique(&mut chosen, item);
        }
    }

    // Inject cross-mode Moon / Safe arbitration candidates, but do NOT let weaker desperation
    // moon alts bypass the clear-winner skip when primary candidates already have a runaway winner.
    let has_close_primary = chosen.len() >= 2
        || all_scored
            .iter()
            .skip(1)
            .any(|item| best_score - item.0 <= STRICT_WINDOW);
    if has_close_primary || allow_extras_to_force_pimc {
        for &item in extra_candidates {
            push_unique(&mut chosen, item);
        }
    }

    // Fill remaining slots up to MAX_CANDIDATES with top overall triples within STRICT_WINDOW.
    for &item in all_scored {
        if chosen.len() >= MAX_CANDIDATES || best_score - item.0 > STRICT_WINDOW {
            break;
        }
        push_unique(&mut chosen, item);
    }

    if chosen.len() < 2 {
        return Vec::new();
    }

    chosen.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| compare_sorted_triples(&a.2, &b.2))
    });
    chosen.into_iter().map(|(s, t, _)| (t, s)).collect()
}

struct PassEvalContext {
    direction: PassingDirection,
    style: BotStyle,
    passing_to_leader: bool,
    passing_to_bust_target: bool,
    passing_to_kingmaker_target: bool,
    my_score: u32,
    target_score: u32,
    snapshot: ScoreSnapshot,
    orig_counts: [usize; 4],
    orig_spade_guards: usize,
    self_seat: usize,
    target_seat: usize,
    base_scores: [u32; 4],
    bp_per_pt: f32,
    base_win_prob: f32,
}

fn score_pass_triple(
    cards: &[Card],
    pass_idx: [usize; 3],
    triple: &[Card; 3],
    eval: &PassEvalContext,
) -> i32 {
    if eval.style == BotStyle::AggressiveMoon {
        return score_moon_pass(cards, pass_idx, triple, eval);
    }

    // Tally remaining 10-card hand structure without heap allocations.
    let mut rem_counts = [0usize; 4];
    let mut has_qs = false;
    let mut has_as = false;
    let mut has_ks = false;
    let mut spade_guards = 0usize;
    let mut low_spade_guards = 0usize; // 2♠..=8♠ (true ducking guards)

    let mut rem_low_hearts = 0usize; // 2♥..=6♥
    let mut rem_high_hearts = 0usize; // 10♥..=A♥
    let mut rem_high_clubs = 0usize; // J♣..=A♣
    let mut rem_low_clubs = 0usize; // 2♣..=7♣
    let mut rem_high_diamonds = 0usize; // J♦..=A♦
    let mut rem_low_diamonds = 0usize; // 2♦..=7♦
    let mut rem_singleton_rank = [0u8; 4];

    for (idx, &card) in cards.iter().enumerate() {
        if idx == pass_idx[0] || idx == pass_idx[1] || idx == pass_idx[2] {
            continue;
        }
        let s_idx = suit_index(card.suit);
        rem_counts[s_idx] += 1;
        rem_singleton_rank[s_idx] = card.rank.value();

        match card.suit {
            Suit::Spades => match card.rank {
                Rank::Queen => has_qs = true,
                Rank::Ace => has_as = true,
                Rank::King => has_ks = true,
                _ => {
                    spade_guards += 1;
                    if card.rank <= Rank::Eight {
                        low_spade_guards += 1;
                    }
                }
            },
            Suit::Hearts => {
                if card.rank <= Rank::Six {
                    rem_low_hearts += 1;
                } else if card.rank >= Rank::Ten {
                    rem_high_hearts += 1;
                }
            }
            Suit::Clubs => {
                if card.rank >= Rank::Jack {
                    rem_high_clubs += 1;
                } else if card.rank <= Rank::Seven {
                    rem_low_clubs += 1;
                }
            }
            Suit::Diamonds => {
                if card.rank >= Rank::Jack {
                    rem_high_diamonds += 1;
                } else if card.rank <= Rank::Seven {
                    rem_low_diamonds += 1;
                }
            }
        }
    }

    let created_club_void = rem_counts[0] == 0 && eval.orig_counts[0] > 0;
    let created_diamond_void = rem_counts[1] == 0 && eval.orig_counts[1] > 0;
    let has_minor_void = rem_counts[0] == 0 || rem_counts[1] == 0;
    let passed_qs = triple.iter().any(|c| c.is_queen_of_spades());
    let passed_spade_honors = triple
        .iter()
        .filter(|c| c.suit == Suit::Spades && matches!(c.rank, Rank::Ace | Rank::King))
        .count();
    // High-mid spades (9♠..=J♠) fail to duck under low spade leads when we lack at least
    // 2 true low guards (<= 8♠), so discount them to half value unless backed by >= 2 low spades.
    // When keeping Q♠, holding A♠ and/or K♠ removes the cards that can force Q♠ onto us,
    // so each held A♠/K♠ counts as +1 effective guard.
    let base_spade_guards = compute_effective_spade_guards(spade_guards, low_spade_guards);
    let effective_spade_guards = if has_qs {
        base_spade_guards + usize::from(has_as) + usize::from(has_ks)
    } else {
        base_spade_guards
    };

    let mut score: i32 = 0;
    if passed_qs && passed_spade_honors > 0 {
        // Mild penalty for bundling A♠/K♠ with Q♠ in the same pass (hands the recipient
        // spade control alongside Q♠ instead of forcing them to absorb an unprotected Q♠).
        score -= (passed_spade_honors as i32) * 800;
    }

    // 1. Evaluate remaining 10-card hand card-by-card (higher = healthier remaining hand).
    for (idx, &card) in cards.iter().enumerate() {
        if idx == pass_idx[0] || idx == pass_idx[1] || idx == pass_idx[2] {
            continue;
        }
        let s_idx = suit_index(card.suit);
        let suit_len = rem_counts[s_idx];

        match card.suit {
            Suit::Spades => match card.rank {
                Rank::Queen => {
                    score += match effective_spade_guards {
                        0 => -26_000,
                        1 => -22_000,
                        2 => -16_000,
                        3 => {
                            if has_minor_void {
                                2_500
                            } else if eval.direction == PassingDirection::Left {
                                -1_500
                            } else if eval.direction == PassingDirection::Right {
                                -3_500
                            } else {
                                -2_500
                            }
                        }
                        _ => 4_500, // 4+ effective spade guards: keep Q♠ as a weapon
                    };
                }
                Rank::Ace => {
                    if has_qs {
                        score += if effective_spade_guards <= 2 {
                            -1_500
                        } else {
                            0
                        };
                    } else {
                        score += match effective_spade_guards {
                            0 => -15_500,
                            1 => -12_500,
                            2 => -8_500,
                            3 => -2_500,
                            _ => 1_500,
                        };
                        if passed_qs && effective_spade_guards <= 2 {
                            score -= if eval.direction == PassingDirection::Right {
                                2_500
                            } else {
                                6_000
                            };
                        }
                        if eval.direction == PassingDirection::Left && effective_spade_guards <= 2 {
                            score -= 2_000;
                        } else if eval.direction == PassingDirection::Right
                            && effective_spade_guards >= 3
                        {
                            score += 1_000;
                        }
                    }
                }
                Rank::King => {
                    if has_qs {
                        score += if effective_spade_guards <= 2 {
                            -1_200
                        } else {
                            0
                        };
                    } else {
                        score += match effective_spade_guards {
                            0 => -14_500,
                            1 => -11_500,
                            2 => -7_500,
                            3 => -2_000,
                            _ => 1_200,
                        };
                        if passed_qs && effective_spade_guards <= 2 {
                            score -= if eval.direction == PassingDirection::Right {
                                2_500
                            } else {
                                6_000
                            };
                        }
                        if eval.direction == PassingDirection::Left && effective_spade_guards <= 2 {
                            score -= 2_000;
                        } else if eval.direction == PassingDirection::Right
                            && effective_spade_guards >= 3
                        {
                            score += 1_000;
                        }
                    }
                }
                Rank::Jack => {
                    score += 250; // Useful Q♠-flusher, slightly weaker as a ducking guard
                }
                Rank::Ten | Rank::Nine => {
                    score += 350; // Mid spade guards: less safe than 2♠..=8♠
                }
                _ => {
                    score += 500; // True low spade guards (2♠..=8♠) protect against Q♠
                }
            },
            Suit::Hearts => {
                // Keep low hearts (2♥..=5♥) as vital ducking cards; shed high hearts.
                score += match card.rank {
                    Rank::Two => 3_200,
                    Rank::Three => 2_600,
                    Rank::Four => 1_900,
                    Rank::Five => 1_200,
                    Rank::Six => 400,
                    Rank::Seven => -400,
                    Rank::Eight => -1_400,
                    Rank::Nine => -2_600,
                    Rank::Ten => -4_200,
                    Rank::Jack => -5_800,
                    Rank::Queen => -7_600,
                    Rank::King => -9_500,
                    Rank::Ace => -11_500,
                };
            }
            Suit::Diamonds => {
                // Diamonds are slightly more dangerous than Clubs (Trick 1 is penalty-free Clubs).
                let base = match card.rank {
                    Rank::Ace => -6_200,
                    Rank::King => -4_800,
                    Rank::Queen => -3_400,
                    Rank::Jack => -1_800,
                    Rank::Ten => -900,
                    Rank::Nine => -300,
                    Rank::Eight => -100,
                    Rank::Seven => 0,
                    Rank::Six => 150,
                    Rank::Five => 300,
                    Rank::Four => 450,
                    Rank::Three => 600,
                    Rank::Two => 700,
                };
                score += base;
                if card.rank >= Rank::Queen {
                    if suit_len == 1 {
                        // Bare singleton A♦/K♦/Q♦ is far worse than a doubleton.
                        score -= if card.rank >= Rank::King {
                            3_400
                        } else {
                            2_400
                        };
                    } else if suit_len == 2 {
                        score -= 1_600;
                    } else if suit_len >= 5 {
                        score += 900;
                    }
                }
            }
            Suit::Clubs => {
                let base = match card.rank {
                    Rank::Ace => -5_400,
                    Rank::King => -4_200,
                    Rank::Queen => -3_000,
                    Rank::Jack => -1_500,
                    Rank::Ten => -700,
                    Rank::Nine => -250,
                    Rank::Eight => -50,
                    Rank::Seven => 0,
                    Rank::Six => 100,
                    Rank::Five => 250,
                    Rank::Four => 350,
                    Rank::Three => 450,
                    Rank::Two => 150, // Neutral/mild keep; never blocks a Club void!
                };
                score += base;
                if card.rank >= Rank::Queen {
                    if suit_len == 1 {
                        score -= if card.rank >= Rank::King {
                            2_800
                        } else {
                            2_000
                        };
                    } else if suit_len == 2 {
                        score -= 1_300;
                    } else if suit_len >= 5 {
                        score += 800;
                    }
                }
            }
        }
    }

    // 2. Heart guard danger: strictly non-positive so keeping high hearts (10♥..A♥)
    // can NEVER earn a net positive phantom cushion bonus.
    if rem_high_hearts > 0 {
        let unguarded = rem_high_hearts.saturating_sub(rem_low_hearts);
        score -= (unguarded as i32) * 2_400;
    }

    // 3. Unprotected minor-honor cluster penalty (multiple J..A with zero low escape cards).
    if rem_high_clubs >= 2 && rem_low_clubs == 0 {
        score -= (rem_high_clubs as i32 - 1) * 3_200;
    }
    if rem_high_diamonds >= 2 && rem_low_diamonds == 0 {
        score -= (rem_high_diamonds as i32 - 1) * 3_200;
    }

    // 4. Minor-suit void creation (classic expert play: free sloughs for Q♠ and high hearts!).
    let has_dump_ammo =
        has_qs || rem_high_hearts >= 2 || (has_as && !has_qs) || (has_ks && !has_qs);
    if created_diamond_void {
        score += 6_000;
        if has_dump_ammo {
            score += 1_500;
        }
        if eval.direction == PassingDirection::Left {
            score += 500;
        }
    } else if rem_counts[1] == 1 && eval.orig_counts[1] > 1 && rem_singleton_rank[1] <= 6 {
        score += 1_500;
    }

    if created_club_void {
        score += 5_200;
        if has_dump_ammo {
            // Trick 1 Clubs forbids sloughing penalties, so Club void dump-ammo value is smaller.
            score += 500;
        }
        if eval.direction == PassingDirection::Left {
            score += 500;
        }
    } else if rem_counts[0] == 1 && eval.orig_counts[0] > 1 && rem_singleton_rank[0] <= 6 {
        score += 1_200;
    }

    // Voiding Hearts is only a small bonus if we weren't throwing away low ducking hearts.
    if rem_counts[2] == 0 && eval.orig_counts[2] > 0 {
        score += 1_200;
    }

    // 5. Pass-direction nuance: passing 2♣ Left (`seat.next()`) puts us in 4th seat on Trick 1,
    // and LHO acts after us so well-guarded minor suits are safer when passing Left.
    let two_clubs = Card::new(Rank::Two, Suit::Clubs);
    if eval.direction == PassingDirection::Left && triple.contains(&two_clubs) {
        score += 600;
    }
    if eval.direction == PassingDirection::Left && (rem_counts[1] >= 4 || rem_counts[0] >= 4) {
        score += 400;
    }

    // 5b. Moon-gift hazard check: avoid concentrating top heart control and multiple bosses
    // into a single opponent's hand when a comparable split pass exists (skip when busting).
    if !eval.passing_to_bust_target && eval.direction.requires_selection() {
        let passed_high_hearts = triple
            .iter()
            .filter(|c| c.suit == Suit::Hearts && c.rank >= Rank::Ten)
            .count();
        let passed_very_high_hearts = triple
            .iter()
            .filter(|c| c.suit == Suit::Hearts && c.rank >= Rank::Queen)
            .count();
        let passed_aces = triple.iter().filter(|c| c.rank == Rank::Ace).count();
        let passed_ah = triple.contains(&Card::new(Rank::Ace, Suit::Hearts));
        let passed_kh = triple.contains(&Card::new(Rank::King, Suit::Hearts));

        if passed_high_hearts == 3 && passed_ah && passed_kh {
            score -= 4_000;
        } else if passed_high_hearts == 3 && (passed_ah || passed_kh) {
            score -= 2_200;
        } else if (passed_ah && passed_kh && (passed_aces >= 2 || passed_qs))
            || (passed_aces >= 2 && passed_very_high_hearts >= 1)
        {
            score -= 1_800;
        }
    }

    // 6. Scoreboard & leader targeting (ONLY when scores are non-tied; never on Round 1 0-0-0-0!).
    let passed_penalties: i32 = triple.iter().map(|c| c.penalty_value() as i32).sum();
    // Exclude low ducking hearts (2♥..=6♥) and 4+-guarded Q♠ (measured on the ORIGINAL
    // 13-card hand so bundling a low spade with Q♠ cannot bypass the 4-guard check) from
    // positive penalty-dumping multipliers.
    let targeted_penalties: i32 = triple
        .iter()
        .map(|c| {
            if c.is_queen_of_spades() {
                if eval.orig_spade_guards >= 4 || passed_spade_honors == 2 {
                    0
                } else {
                    13
                }
            } else if c.suit == Suit::Hearts && c.rank >= Rank::Seven {
                1
            } else {
                0
            }
        })
        .sum();

    if eval.passing_to_kingmaker_target && passed_penalties > 0 {
        // Don't feed penalties to an opponent near 100 when we trail a third seat (kingmaking!).
        score -= passed_penalties * 1_400;
        if eval.target_score < 100 && eval.target_score + (passed_penalties as u32) >= 100 {
            score -= 10_000;
        }
    } else if targeted_penalties > 0 {
        if eval.passing_to_leader {
            let lead_gap = eval
                .my_score
                .saturating_sub(eval.snapshot.min_score)
                .min(40) as i32;
            score += targeted_penalties * (350 + (lead_gap / 10) * 100);
        }
        if eval.passing_to_bust_target {
            // We are in 1st place and max_player is >= 85/90: push them over 100 to win!
            score += targeted_penalties * 700;
        }
        if eval.my_score >= 75 {
            // Self-preservation near 100: extra urgency to shed dangerous points.
            score += targeted_penalties * 400;
        }
    }

    score
}

fn score_moon_pass(
    cards: &[Card],
    pass_idx: [usize; 3],
    _triple: &[Card; 3],
    eval: &PassEvalContext,
) -> i32 {
    let mut rem_counts = [0usize; 4];
    let mut rem_masks = [0u16; 4];
    for (idx, &card) in cards.iter().enumerate() {
        if idx == pass_idx[0] || idx == pass_idx[1] || idx == pass_idx[2] {
            continue;
        }
        let s_idx = suit_index(card.suit);
        rem_counts[s_idx] += 1;
        rem_masks[s_idx] |= 1u16 << card.rank.value();
    }

    let mut score: i32 = 0;

    // Sequence-aware moon evaluation of the remaining 10-card hand:
    // Keep genuine running winners in top-anchored suits (e.g. A-K-Q-J-10-9-8♦)
    // over isolated mid/high losers (e.g. J♣, 7♥).
    for (s_idx, suit) in [Suit::Clubs, Suit::Diamonds, Suit::Hearts, Suit::Spades]
        .into_iter()
        .enumerate()
    {
        let rem_len = rem_counts[s_idx];
        if rem_len == 0 {
            // Creating a void in a non-heart side suit eliminates losers cleanly.
            if suit != Suit::Hearts && eval.orig_counts[s_idx] > 0 {
                score += 4_000;
            }
            continue;
        }

        let mask = rem_masks[s_idx];
        let has_rank = |r: Rank| (mask & (1u16 << r.value())) != 0;
        let top3_gaps = [Rank::Ace, Rank::King, Rank::Queen]
            .iter()
            .filter(|&&r| !has_rank(r))
            .count();
        let top4_gaps = [Rank::Ace, Rank::King, Rank::Queen, Rank::Jack]
            .iter()
            .filter(|&&r| !has_rank(r))
            .count();
        let top5_gaps = [Rank::Ace, Rank::King, Rank::Queen, Rank::Jack, Rank::Ten]
            .iter()
            .filter(|&&r| !has_rank(r))
            .count();
        let long_running = rem_len >= 6
            && (top3_gaps == 0 || (top4_gaps <= 1 && (top5_gaps <= 1 || rem_len >= 7)));

        let mut seen_one_gap_loser = false;
        for rank in Rank::ORDERED.into_iter().rev() {
            if !has_rank(rank) {
                continue;
            }
            let rank_val = rank.value() as i32;
            let higher_missing = Rank::ORDERED
                .iter()
                .filter(|&&r| r.value() > rank.value() && !has_rank(r))
                .count();
            // Match `mod.rs::evaluate_moon_hand`: when `!long_running` and
            // `higher_missing == 1 && rem_len >= 4`, the first card loses to the missing higher
            // card (cap Ace-less 4-card suits like K-Q-J-10 to at most `rem_len - 1` winners).
            let is_winner = if higher_missing == 0 || long_running {
                true
            } else if higher_missing == 1 && rem_len >= 4 {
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
                score += 6_500 + rank_val * 260;
                if suit == Suit::Hearts {
                    score += 1_500;
                }
            } else {
                // Loser card in remaining hand: strongly prefer passing losers away!
                // Slight preference to shed lower/non-heart losers over heart losers when tied.
                score -= 5_500 + (15 - rank_val) * 220;
                if suit == Suit::Hearts {
                    score += 1_200;
                }
            }

            if suit == Suit::Spades && rank == Rank::Queen {
                if has_rank(Rank::Ace) || has_rank(Rank::King) || rem_len >= 3 {
                    // Retain Q♠ for moon runs when protected by A♠/K♠ or spade length (>= 3),
                    // never hoarding a bare singleton Q♠ that loses to unseen A♠/K♠.
                    score += 4_500;
                } else if rem_len == 1 {
                    // Bare unprotected Q♠ loses to unseen A♠/K♠ and breaks our moon: shed it!
                    score -= 4_000;
                }
            }
        }
    }

    score
}

#[inline]
fn compute_effective_spade_guards(spade_guards: usize, low_spade_guards: usize) -> usize {
    let mid_spade_guards = spade_guards.saturating_sub(low_spade_guards);
    if low_spade_guards >= 2 {
        spade_guards
    } else {
        low_spade_guards + mid_spade_guards / 2
    }
}

fn suit_tally(cards: &[Card]) -> [usize; 4] {
    let mut counts = [0usize; 4];
    for card in cards {
        counts[suit_index(card.suit)] += 1;
    }
    counts
}

#[inline]
fn suit_index(suit: Suit) -> usize {
    match suit {
        Suit::Clubs => 0,
        Suit::Diamonds => 1,
        Suit::Hearts => 2,
        Suit::Spades => 3,
    }
}

fn compare_sorted_triples(a: &[Card; 3], b: &[Card; 3]) -> Ordering {
    for idx in 0..3 {
        let key_a = card_sort_key(a[idx]);
        let key_b = card_sort_key(b[idx]);
        match key_a.cmp(&key_b) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::tracker::UnseenTracker;
    use crate::bot::{BotContext, BotDifficulty};
    use hearts_core::model::card::Card;
    use hearts_core::model::hand::Hand;
    use hearts_core::model::passing::{PassingDirection, PassingState};
    use hearts_core::model::player::PlayerPosition;
    use hearts_core::model::rank::Rank;
    use hearts_core::model::round::{RoundPhase, RoundState};
    use hearts_core::model::score::ScoreBoard;
    use hearts_core::model::suit::Suit;

    fn build_round(
        seat: PlayerPosition,
        hand_cards: &[Card],
        passing_direction: PassingDirection,
    ) -> RoundState {
        let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        hands[seat.index()] = Hand::with_cards(hand_cards.to_vec());
        let phase = RoundPhase::Passing(PassingState::new(passing_direction));
        RoundState::from_hands(hands, seat, passing_direction, phase)
    }

    fn build_scores(values: [u32; 4]) -> ScoreBoard {
        let mut scores = ScoreBoard::new();
        for (idx, value) in values.iter().enumerate() {
            if let Some(pos) = PlayerPosition::from_index(idx) {
                scores.set_score(pos, *value);
            }
        }
        scores
    }

    #[test]
    fn cautious_pass_drops_queen_of_spades() {
        let seat = PlayerPosition::North;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([20, 25, 30, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(picks.contains(&Card::new(Rank::Queen, Suit::Spades)));
    }

    #[test]
    fn round1_tied_zero_passes_bare_qs_to_north() {
        // West passing Left -> North on Round 1 (0-0-0-0 tie): MUST pass bare Q♠!
        let seat = PlayerPosition::West;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "Round 1 must pass bare Q♠ to North, got {:?}",
            picks
        );
    }

    #[test]
    fn keeps_low_hearts_while_passing_minor_honors() {
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(!picks.contains(&Card::new(Rank::Two, Suit::Hearts)));
        assert!(!picks.contains(&Card::new(Rank::Three, Suit::Hearts)));
        assert!(picks.contains(&Card::new(Rank::Ace, Suit::Diamonds)));
        assert!(picks.contains(&Card::new(Rank::King, Suit::Diamonds)));
        assert!(picks.contains(&Card::new(Rank::Queen, Suit::Diamonds)));
    }

    #[test]
    fn voids_three_card_diamond_suit_when_holding_qs() {
        let seat = PlayerPosition::North;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.iter().all(|c| c.suit == Suit::Diamonds),
            "expected to void 3-card Diamonds while keeping guarded Q♠, got {:?}",
            picks
        );
    }

    #[test]
    fn keeps_qs_when_holding_four_low_spade_guards() {
        let seat = PlayerPosition::East;
        let passing = PassingDirection::Across;
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([10, 12, 15, 18]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            !picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "expected to keep Q♠ with 4 low spade guards, got {:?}",
            picks
        );
    }

    #[test]
    fn aggressive_pass_keeps_control_cards() {
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Right;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([35, 36, 40, 38]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        for card in picks.iter() {
            assert_ne!(
                card.suit,
                Suit::Hearts,
                "should keep hearts when attempting moon"
            );
            assert!(
                !(card.suit == Suit::Spades
                    && (*card == Card::new(Rank::Ace, Suit::Spades)
                        || *card == Card::new(Rank::King, Suit::Spades))),
                "should retain spade control cards"
            );
        }
    }

    #[test]
    fn moon_hand_keeps_qs_ah_ad_and_passes_low_losers() {
        let seat = PlayerPosition::North;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([40, 10, 25, 30]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(!picks.contains(&Card::new(Rank::Queen, Suit::Spades)));
        assert!(!picks.contains(&Card::new(Rank::Ace, Suit::Hearts)));
        assert!(!picks.contains(&Card::new(Rank::Ace, Suit::Diamonds)));
        assert!(picks.contains(&Card::new(Rank::Two, Suit::Clubs)));
        assert!(picks.contains(&Card::new(Rank::Four, Suit::Clubs)));
        assert!(picks.contains(&Card::new(Rank::Three, Suit::Diamonds)));
    }

    #[test]
    fn pass_prefers_shedding_multiple_high_clubs() {
        // Updated: previously relied on the buggy -50,000 Q♠ refusal to North (min_player)
        // to avoid passing bare Q♠ and A♥. With bare Q♠/A♥ replaced by safe low cards,
        // verify PassPlanner breaks up an unguarded high-club cluster (A♣/K♣/Q♣/J♣).
        let seat = PlayerPosition::West;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Clubs),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([18, 24, 19, 26]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        let high_clubs = [
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Clubs),
        ];
        let shed_high_clubs = picks
            .iter()
            .filter(|card| high_clubs.contains(card))
            .count();
        assert!(
            shed_high_clubs >= 2,
            "expected at least two high clubs to be passed, got {:?}",
            picks
        );
    }

    #[test]
    fn pass_prefers_void_creation_for_short_suit() {
        let seat = PlayerPosition::East;
        let passing = PassingDirection::Across;
        let hand = vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Seven, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Three, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([15, 22, 18, 20]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );

        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        let club_passes = picks.iter().filter(|card| card.suit == Suit::Clubs).count();
        assert_eq!(
            club_passes, 2,
            "expected full Club void (including 2♣), got {:?}",
            picks
        );
    }

    #[test]
    fn passes_ten_hearts_with_three_low_hearts_no_phantom_cushion() {
        // Previously, keeping 10♥ alongside 2♥,3♥,4♥ earned +5,700 cushion > -4,200 penalty!
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([0, 0, 0, 0]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.contains(&Card::new(Rank::Ten, Suit::Hearts)),
            "10♥ must be passed rather than kept for a phantom heart-cushion bonus, got {:?}",
            picks
        );
    }

    #[test]
    fn prefers_passing_two_clubs_left_not_right() {
        // 5 Clubs + 5 Diamonds + 3 low Hearts: no void/singleton distortion.
        // Keeping 2♣ is +150; 8♣ (-50), 7♣ (0), 7♦ (0) are the top 3 passes on Right,
        // whereas passing Left adds +600 for 2♣ (+450 net) so Left passes 2♣ and Right keeps it.
        let seat = PlayerPosition::North;
        let hand = vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ];
        let scores = build_scores([0, 0, 0, 0]);
        let eval_dir = |dir| {
            let round = build_round(seat, &hand, dir);
            let mut tracker = UnseenTracker::new();
            tracker.reset_for_round(&round);
            let ctx = BotContext::new(
                seat,
                &round,
                scores,
                dir,
                &tracker,
                BotDifficulty::NormalHeuristic,
            );
            PassPlanner::choose(round.hand(seat), &ctx).unwrap()
        };
        let left_picks = eval_dir(PassingDirection::Left);
        let right_picks = eval_dir(PassingDirection::Right);
        assert!(
            left_picks.contains(&Card::new(Rank::Two, Suit::Clubs)),
            "passing Left should favor passing 2♣ to sit 4th on Trick 1, got {:?}",
            left_picks
        );
        assert!(
            !right_picks.contains(&Card::new(Rank::Two, Suit::Clubs)),
            "passing Right should NOT give 2♣ a Left-pass bonus, got {:?}",
            right_picks
        );
    }

    #[test]
    fn avoids_kingmaker_pass_to_max_player_near_100_when_trailing() {
        // North leads at 10, East is at 94 (max_player), South is 2nd at 40, West at 50.
        // South passing Right -> target is East (94)! Passing Q♠ busts East and hands win to North!
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Right; // South.previous() == East (94)
        let hand = vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Seven, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([10, 94, 40, 50]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            !picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "South (40) must NOT pass Q♠ to East (94) and kingmake North (10), got {:?}",
            picks
        );
    }

    #[test]
    fn sequence_aware_moon_pass_keeps_running_diamonds_over_isolated_losers() {
        let seat = PlayerPosition::South;
        let passing = PassingDirection::Left;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts), // isolated heart loser
            Card::new(Rank::Jack, Suit::Clubs),   // isolated club loser
            Card::new(Rank::Four, Suit::Spades),  // isolated spade loser
        ];
        let round = build_round(seat, &hand, passing);
        let scores = build_scores([10, 30, 50, 25]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            passing,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.contains(&Card::new(Rank::Jack, Suit::Clubs)),
            "should pass isolated J♣ loser, got {:?}",
            picks
        );
        assert!(
            picks.contains(&Card::new(Rank::Seven, Suit::Hearts)),
            "should pass isolated 7♥ loser over running 8♦/9♦ winners, got {:?}",
            picks
        );
        assert!(
            picks.contains(&Card::new(Rank::Four, Suit::Spades)),
            "should pass isolated 4♠ loser, got {:?}",
            picks
        );
    }

    #[test]
    fn select_pimc_candidates_skips_clear_winner_and_preserves_structural_diversity() {
        let sort_t = |mut t: [Card; 3]| {
            t.sort_by_key(|c| card_sort_key(*c));
            t
        };
        let c1 = [
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
        ];
        let c2 = [
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Clubs),
        ];
        // Clear winner (gap 5_500 > DIVERSE_WINDOW 5_000): must return empty (skip PIMC).
        let clear = vec![(10_000, c1, sort_t(c1)), (4_500, c2, sort_t(c2))];
        assert!(
            select_pimc_pass_candidates(&clear, 10_000, [3, 3, 4, 3], true, &[], false).is_empty(),
            "clear PassPlanner winner must skip PIMC"
        );

        // Close decision with diverse candidates (Club void, Diamond void, keep Q♠) within 4_000:
        let club_void = [
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
        ];
        let diam_void = [
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
        ];
        let keep_qs = [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Clubs),
        ];
        let close = vec![
            (10_000, c1, sort_t(c1)),
            (9_500, c2, sort_t(c2)),
            (
                9_000,
                [
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Hearts),
                ],
                sort_t([
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Hearts),
                ]),
            ),
            (
                8_800,
                [
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                ],
                sort_t([
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                ]),
            ),
            (
                8_500,
                [
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                ],
                sort_t([
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                ]),
            ),
            (
                8_200,
                [
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                ],
                sort_t([
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                ]),
            ),
            (7_000, keep_qs, sort_t(keep_qs)),
            (6_400, club_void, sort_t(club_void)),
            (6_200, diam_void, sort_t(diam_void)),
        ];
        let pool = select_pimc_pass_candidates(&close, 10_000, [3, 3, 4, 3], true, &[], false);
        assert_eq!(
            pool.len(),
            9,
            "widened 16-candidate pool retains all 9 qualifying triples"
        );
        assert_eq!(
            pool[0],
            (c1, 10_000),
            "ordered by PassPlanner score descending with exact score preserved"
        );
        assert!(
            pool.iter().any(|&(t, s)| t == club_void && s == 6_400),
            "must include best Club-void triple with its score"
        );
        assert!(
            pool.iter().any(|&(t, s)| t == diam_void && s == 6_200),
            "must include best Diamond-void triple with its score"
        );
        assert!(
            pool.iter().any(|&(t, s)| t == keep_qs && s == 7_000),
            "must include best keep-Q♠ triple with its score"
        );

        // Symmetric case: top 6 triples are all keep-Q♠, and best pass-Q♠ sits at index 6
        // within DIVERSE_WINDOW -> must inject the best pass-Q♠ triple so keep-Q♠ cannot crowd it out!
        let keep1 = [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
        ];
        let keep2 = [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
        ];
        let keep3 = [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
        ];
        let keep4 = [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
        ];
        let keep5 = [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
        ];
        let keep6 = [
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
        ];
        let pass_qs = [
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
        ];
        let keep_heavy = vec![
            (10_000, keep1, sort_t(keep1)),
            (9_700, keep2, sort_t(keep2)),
            (9_400, keep3, sort_t(keep3)),
            (9_100, keep4, sort_t(keep4)),
            (8_800, keep5, sort_t(keep5)),
            (8_500, keep6, sort_t(keep6)),
            (6_800, pass_qs, sort_t(pass_qs)),
        ];
        let sym_pool =
            select_pimc_pass_candidates(&keep_heavy, 10_000, [4, 4, 4, 1], true, &[], false);
        assert_eq!(sym_pool.len(), 7);
        assert!(
            sym_pool.iter().any(|&(t, s)| t == pass_qs && s == 6_800),
            "must inject best pass-Q♠ triple within DIVERSE_WINDOW even when 6 keep-Q♠ triples outscore it"
        );

        // L1: gap 4_200 (> STRICT_WINDOW 3_500, <= DIVERSE_WINDOW 5_000) with a Spade-void triple
        // must NOT early-exit before diversity injection!
        let spade_void = [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
        ];
        let l1_scored = vec![
            (10_000, c1, sort_t(c1)),
            (5_800, spade_void, sort_t(spade_void)),
        ];
        let l1_pool =
            select_pimc_pass_candidates(&l1_scored, 10_000, [4, 3, 3, 3], false, &[], false);
        assert_eq!(
            l1_pool.len(),
            2,
            "Spade-void inside DIVERSE_WINDOW=5_000 must not be dropped by STRICT_WINDOW early-exit"
        );
        assert!(
            l1_pool.iter().any(|&(t, s)| t == spade_void && s == 5_800),
            "Spade-void triple must be injected"
        );

        // Pool cap = 16 when > 16 close triples exist.
        let mut many = Vec::new();
        for (idx, r) in Rank::ORDERED.into_iter().enumerate() {
            let t = [
                Card::new(r, Suit::Clubs),
                Card::new(Rank::Ace, Suit::Diamonds),
                Card::new(Rank::King, Suit::Diamonds),
            ];
            many.push((10_000 - (idx as i32) * 100, t, sort_t(t)));
        }
        for (idx, r) in [Rank::Two, Rank::Three, Rank::Four, Rank::Five, Rank::Six]
            .into_iter()
            .enumerate()
        {
            let t = [
                Card::new(r, Suit::Clubs),
                Card::new(Rank::Ace, Suit::Diamonds),
                Card::new(Rank::Queen, Suit::Diamonds),
            ];
            many.push((8_600 - (idx as i32) * 100, t, sort_t(t)));
        }
        let capped = select_pimc_pass_candidates(&many, 10_000, [4, 4, 3, 2], false, &[], false);
        assert_eq!(capped.len(), 16, "candidate pool must cap at 16");
    }

    #[test]
    fn r8_select_pimc_candidates_upgrades_in_window_cross_mode_score() {
        let sort_t = |mut t: [Card; 3]| {
            t.sort_by_key(|c| card_sort_key(*c));
            t
        };
        let best = [
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
        ];
        // In-window Club-void triple (raw primary_score 5_500 = best_score - 4_500 <= DIVERSE_WINDOW),
        // which is ALSO the #1 cross-mode candidate (calibrated = best_score - 3_200 = 6_800).
        let moon1 = [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ];
        // Out-of-window #2 cross-mode candidate (calibrated = best_score - 4_000 = 6_000).
        let moon2 = [
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ];
        let all_scored = vec![(10_000, best, sort_t(best)), (5_500, moon1, sort_t(moon1))];
        let extras = vec![(6_800, moon1, sort_t(moon1)), (6_000, moon2, sort_t(moon2))];
        let pool =
            select_pimc_pass_candidates(&all_scored, 10_000, [3, 4, 3, 3], true, &extras, true);
        let s1 = pool
            .iter()
            .find(|&&(t, _)| t == moon1)
            .expect("moon1 must be in pool")
            .1;
        let s2 = pool
            .iter()
            .find(|&&(t, _)| t == moon2)
            .expect("moon2 must be in pool")
            .1;
        assert_eq!(
            s1, 6_800,
            "in-window cross-mode triple must upgrade to calibrated score 6_800, got {s1}"
        );
        assert!(
            s1 > s2,
            "in-window #1 cross-mode triple ({s1}) must strictly outscore out-of-window #2 ({s2})"
        );
    }

    #[test]
    fn r9_nn_pass_weight_clamps_extreme_and_rejects_invalid() {
        assert_eq!(parse_nn_pass_weight("1e30"), 10.0);
        assert_eq!(parse_nn_pass_weight("12.5"), 10.0);
        assert_eq!(parse_nn_pass_weight("10.0"), 10.0);
        assert_eq!(parse_nn_pass_weight("2.25"), 2.25);
        assert_eq!(parse_nn_pass_weight(" 0.0 "), 0.0);
        assert_eq!(parse_nn_pass_weight("-1.0"), DEFAULT_NN_PASS_WEIGHT);
        assert_eq!(parse_nn_pass_weight("NaN"), DEFAULT_NN_PASS_WEIGHT);
        assert_eq!(parse_nn_pass_weight("inf"), DEFAULT_NN_PASS_WEIGHT);
        assert_eq!(parse_nn_pass_weight("-inf"), DEFAULT_NN_PASS_WEIGHT);
        assert_eq!(parse_nn_pass_weight("1e40"), DEFAULT_NN_PASS_WEIGHT);
        assert_eq!(parse_nn_pass_weight(""), DEFAULT_NN_PASS_WEIGHT);
    }

    #[test]
    fn r10_nn_pass_utility_met_kingmaker_bust_and_aggressive_moon() {
        let mk_ctx = |base_scores: [u32; 4], style: BotStyle| {
            let sb = build_scores(base_scores);
            let snap = snapshot_scores(sb);
            let mctx = MatchEvalContext {
                base_scores,
                min_player: snap.min_player.index() as u8,
                has_strict_leader: snap.has_strict_leader,
                bust_relevant: snap.max_score.saturating_add(26) >= 100,
                moon_threat_opponent: None,
                self_moon_seat: None,
                root_seat: 0,
                qs_known_holder: None,
            };
            warm_up_met(&mctx);
            let bp = if snap.max_score > 0 {
                match_leverage_bp_per_pt(&mctx, 0) as f32
            } else {
                100.0
            };
            let base_p = if snap.max_score > 0 {
                match_win_prob(base_scores, 0)
            } else {
                0.25
            };
            PassEvalContext {
                direction: PassingDirection::Left,
                style,
                passing_to_leader: false,
                passing_to_bust_target: false,
                passing_to_kingmaker_target: false,
                my_score: base_scores[0],
                target_score: base_scores[1],
                snapshot: snap,
                orig_counts: [3, 3, 4, 3],
                orig_spade_guards: 2,
                self_seat: 0,
                target_seat: 1,
                base_scores,
                bp_per_pt: bp,
                base_win_prob: base_p,
            }
        };

        // 1. Kingmaker match round: North=70, East(target)=92, South=50, West=75.
        // Hurting East (e_target=13 -> busts East, hands match to South=50) must score WORSE
        // than keeping East below 100 (e_target=3).
        let km_ctx = mk_ctx([70, 92, 50, 75], BotStyle::Cautious);
        let ev_bust_km = PassEval {
            expected_pen_self: 5.0,
            expected_pen_target: 13.0,
            p_moon_self: 0.0,
            p_moon_target: 0.0,
        };
        let ev_spare_km = PassEval {
            expected_pen_self: 5.0,
            expected_pen_target: 3.0,
            p_moon_self: 0.0,
            p_moon_target: 0.0,
        };
        assert!(
            nn_pass_utility_pts(ev_spare_km, &km_ctx) > nn_pass_utility_pts(ev_bust_km, &km_ctx),
            "4-player MET must penalize busting a kingmaker target when a 3rd seat leads"
        );

        // 2. Bust-target match round: North(sole leader)=55, East(target)=92, South=70, West=75.
        // Busting East (e_target=13 -> North clinches win!) must score BETTER than sparing East.
        let bt_ctx = mk_ctx([55, 92, 70, 75], BotStyle::HuntLeader);
        assert!(
            nn_pass_utility_pts(ev_bust_km, &bt_ctx) > nn_pass_utility_pts(ev_spare_km, &bt_ctx),
            "4-player MET must reward busting target when we are sole match leader"
        );

        // 3. AggressiveMoon mode conflict fix: higher p_moon_self must score strictly HIGHER even
        // when expected_pen_self is much worse (never penalized by `-expected_pen_self`).
        let moon_ctx = mk_ctx([0, 0, 0, 0], BotStyle::AggressiveMoon);
        let ev_high_moon = PassEval {
            expected_pen_self: 15.0,
            expected_pen_target: 4.0,
            p_moon_self: 0.45,
            p_moon_target: 0.0,
        };
        let ev_low_moon = PassEval {
            expected_pen_self: 4.0,
            expected_pen_target: 8.0,
            p_moon_self: 0.05,
            p_moon_target: 0.0,
        };
        assert!(
            nn_pass_utility_pts(ev_high_moon, &moon_ctx)
                > nn_pass_utility_pts(ev_low_moon, &moon_ctx),
            "AggressiveMoon must reward p_moon_self positively without -expected_pen_self penalty"
        );
    }

    fn round1_pool(seed: u64, seat: PlayerPosition) -> Vec<[Card; 3]> {
        let mut ctrl = crate::controller::GameController::new_with_seed_and_direction(
            Some(seed),
            PlayerPosition::North,
            PassingDirection::CYCLE[(seed % 4) as usize],
        );
        ctrl.set_bot_difficulty(BotDifficulty::SearchLookahead);
        let ctx = ctrl.bot_context(seat);
        PassPlanner::pimc_candidates(ctx.hand(), &ctx)
            .into_iter()
            .map(|(t, _)| t)
            .collect()
    }

    #[test]
    fn r11_kept_qs_clear_winner_no_longer_skips_pimc() {
        // Regret-audit seed 23184: the planner's "clear winner" 10♦ J♦ K♦ kept Q♠ K♠ and skipped
        // Pass PIMC, although shedding K♦ Q♠ K♠ was over 5 pts better.
        let pool = round1_pool(23_184, PlayerPosition::North);
        let better = [
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
        ];
        assert!(!pool[0].iter().any(|c| c.is_queen_of_spades()));
        assert!(
            pool.iter().any(|t| better.iter().all(|c| t.contains(c))),
            "pool must offer K♦ Q♠ K♠, got {pool:?}"
        );
    }

    #[test]
    fn r11_heart_heavy_pick_competes_with_lower_heart_passes() {
        // Regret-audit seed 23289: a pool of 5 held only heart-heavy passes.
        let pool = round1_pool(23_289, PlayerPosition::North);
        let hearts = |t: &[Card; 3]| t.iter().filter(|c| c.suit == Suit::Hearts).count();
        assert!(hearts(&pool[0]) >= 2, "planner still prefers hearts here");
        assert!(
            pool.iter().filter(|t| hearts(t) < 2).count() >= 2,
            "pool must offer lower-heart passes, got {pool:?}"
        );
        assert!(pool.len() <= 16);
    }
}
