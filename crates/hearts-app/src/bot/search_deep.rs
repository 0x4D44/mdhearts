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

use super::endgame::{
    ACE_OF_SPADES_BIT, AS_MASK, BitState, EndgameSolver, HEARTS_MASK, KING_OF_SPADES_BIT, KS_MASK,
    MatchEvalContext, PENALTY_MASK, QS_MASK, QUEEN_OF_SPADES_BIT, SUIT_MASKS, apply_moon_scoring,
    card_to_bit, cards_to_mask, endgame_enabled, endgame_max_cards, highest_bit,
    is_deterministic_mode, lowest_bit, public_position_seed, root_equivalence_reps,
    utility_for_seat,
};
use super::{
    BotContext, BotDifficulty, DecisionLimit, MoonState, PlayPlanner, PlayPlannerHard,
    card_sort_key,
};
use hearts_core::model::card::Card;
use rand::SeedableRng;
use rand::rngs::SmallRng;
use std::sync::atomic::Ordering;
use web_time::Instant;

// ============================================================================
// Public Result Type
// ============================================================================

#[derive(Debug, Clone)]
pub struct DeepSearchResult {
    pub best_move: Card,
    pub candidate_scores: Vec<(Card, i32)>,
    pub base_scores: Vec<(Card, i32)>,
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
        BotDifficulty::SearchLookahead => 64,
        _ => 40,
    }
}

/// Extra stage-2 worlds evaluated on the top-3 root contenders for `SearchLookahead`
/// (2-stage successive halving: 64 broad + 192 refined = 256 worlds on top contenders).
fn pimc_refine_world_count(ctx: &BotContext<'_>) -> usize {
    if std::env::var_os("MDH_SEARCH_BELIEF_SAMPLES").is_some() {
        return 0;
    }
    match ctx.difficulty {
        BotDifficulty::SearchLookahead => 192,
        _ => 0,
    }
}

/// Default wall-clock cap per move in milliseconds.
fn difficulty_time_cap_ms(ctx: &BotContext<'_>) -> u32 {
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

// ============================================================================
// Fast Bitmask Opponent Policy (zero allocation, ~20ns/call)
// ============================================================================

#[inline]
fn choose_policy_card(state: &BitState, seat: u8, legal: u64, mctx: &MatchEvalContext) -> u8 {
    if legal.count_ones() <= 1 {
        return lowest_bit(legal);
    }

    // Detect moon state from exact round penalties in this world (+ root style prior)
    let mut sole_taker: Option<u8> = None;
    let mut takers = 0u8;
    for (i, &p) in state.penalties.iter().enumerate() {
        if p > 0 {
            takers += 1;
            sole_taker = Some(i as u8);
        }
    }
    let we_shooting = (takers == 1
        && sole_taker == Some(seat)
        && (state.penalties[seat as usize] >= 8 || mctx.self_moon_seat == Some(seat)))
        || (takers == 0 && mctx.self_moon_seat == Some(seat));
    let opp_moon_threat = if takers == 1 {
        sole_taker.filter(|&t| {
            t != seat && (state.penalties[t as usize] >= 8 || mctx.moon_threat_opponent == Some(t))
        })
    } else if takers == 0 {
        mctx.moon_threat_opponent.filter(|&t| t != seat)
    } else {
        None
    };

    let my_hand = state.hands[seat as usize];
    let other_hands = state.all_hands_mask() & !my_hand;
    let qs_in_other = (other_hands & QS_MASK) != 0;

    // ------------------------------------------------------------------------
    // Case 1: Leading a new trick
    // ------------------------------------------------------------------------
    if state.trick_len == 0 {
        if we_shooting {
            // Lead our highest card (preferring hearts if legal to drain stoppers)
            let h = legal & HEARTS_MASK;
            if h != 0 {
                return highest_bit(h);
            }
            return highest_rank_across_suits(legal);
        }

        if opp_moon_threat.is_some() {
            // Against an active moon shooter, lead a low heart if legal to let someone else win 1 pt
            let h = legal & HEARTS_MASK;
            if h != 0 {
                return lowest_bit(h);
            }
        }

        // Spade flush: if Q♠ is held by an opponent and we hold no Q♠/K♠/A♠, lead our highest spade below Q♠
        if qs_in_other && (my_hand & (QS_MASK | KS_MASK | AS_MASK)) == 0 {
            let low_spades = legal & SUIT_MASKS[2] & ((1u64 << QUEEN_OF_SPADES_BIT) - 1);
            if low_spades != 0 {
                return highest_bit(low_spades);
            }
        }

        // Otherwise choose the safest low lead across suits (uses only public remaining cards + own hand)
        let mut best_bit = lowest_bit(legal);
        let mut best_score = i32::MIN;
        for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate() {
            let s_legal = legal & suit_mask;
            if s_legal == 0 {
                continue;
            }
            let low_bit = lowest_bit(s_legal);
            let rank = (low_bit % 13) as i32;
            let my_suit_cnt = s_legal.count_ones() as i32;
            let other_suit = other_hands & suit_mask;
            let other_suit_cnt = other_suit.count_ones() as i32;

            let mut score = -rank * 14;
            if suit == 3 {
                // Hearts lead: low hearts are often very safe exits; mid/high hearts are risky
                score -= if rank <= 3 { 4 } else { 28 };
            }
            if suit == 2 && qs_in_other && rank >= 10 {
                // Never lead K♠/A♠ into live Q♠ if avoidable
                score -= 140;
            }
            if low_bit == QUEEN_OF_SPADES_BIT {
                score -= 180;
            }
            // Guaranteed void by all opponents -> we're forced to win and eat sloughs!
            if other_suit_cnt == 0 {
                score -= 110;
            } else {
                let other_hi_rank = (highest_bit(other_suit) % 13) as i32;
                if rank < other_hi_rank {
                    // Safe exit: at least one higher card remains outside our hand
                    score += 28;
                } else {
                    // Guaranteed to win the trick
                    score -= 65;
                }
                // Favor building voids in short minor suits with low cards
                if suit < 2 && my_suit_cnt <= 2 && rank <= 6 && other_suit_cnt >= 4 {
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
    if (legal & SUIT_MASKS[lead_suit as usize]) != 0 {
        let win_bit = lead_suit * 13 + state.trick_win_rank;
        let below = legal & ((1u64 << win_bit) - 1);
        let above = legal & !((1u64 << (win_bit + 1)) - 1);

        if we_shooting {
            return if above != 0 {
                highest_bit(above)
            } else {
                lowest_bit(legal)
            };
        }

        // Moon defense: if an opponent shooting the moon is winning a penalty trick (or a late
        // trick while we hold a heart to lead next), overtake to break their moon!
        if let Some(shooter) = opp_moon_threat
            && state.trick_winner == shooter
            && above != 0
            && (state.trick_pts > 0
                || lead_suit == 3
                || (my_hand.count_ones() <= 6 && (my_hand & HEARTS_MASK) != 0))
        {
            let safe_above = above & !QS_MASK;
            let pool = if safe_above != 0 { safe_above } else { above };
            return if state.trick_len == 3 {
                highest_bit(pool)
            } else {
                lowest_bit(pool)
            };
        }

        // Dump Q♠ immediately under K♠/A♠!
        if lead_suit == 2 && (legal & QS_MASK) != 0 && state.trick_win_rank > 10 {
            return QUEEN_OF_SPADES_BIT;
        }

        // 4th seat: full information about this trick's penalties
        if state.trick_len == 3 {
            if state.trick_pts == 0 {
                // Clean trick: safely burn our highest card (never voluntarily win with Q♠)
                let safe = legal & !QS_MASK;
                return if safe != 0 {
                    highest_bit(safe)
                } else {
                    QUEEN_OF_SPADES_BIT
                };
            }
            // Dirty trick: duck with highest card below winner; if forced to win, burn highest non-Q♠
            if below != 0 {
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

        if below != 0 {
            // Duck with highest card below current winner
            let safe_below = below & !QS_MASK;
            return if safe_below != 0 {
                highest_bit(safe_below)
            } else {
                highest_bit(below)
            };
        }

        // Forced to overtake (above != 0): play lowest non-Q♠ winning card so later seats can overtake
        let safe_above = above & !QS_MASK;
        return if safe_above != 0 {
            lowest_bit(safe_above)
        } else {
            lowest_bit(above)
        };
    }

    // ------------------------------------------------------------------------
    // Case 3: Void in lead suit (Sloughing / Discarding)
    // ------------------------------------------------------------------------
    if we_shooting {
        let non_pen = legal & !PENALTY_MASK;
        return if non_pen != 0 {
            lowest_rank_across_suits(non_pen)
        } else {
            lowest_rank_across_suits(legal)
        };
    }

    // Moon defense: don't feed Q♠ or high hearts to an active moon shooter (whether they are
    // currently winning OR still left to act in this trick!)
    if let Some(shooter) = opp_moon_threat {
        let shooter_played = state
            .trick_cards
            .iter()
            .take(state.trick_len as usize)
            .any(|&(s, _)| s == shooter);
        if state.trick_winner == shooter || !shooter_played {
            let non_pen = legal & !PENALTY_MASK;
            if non_pen != 0 {
                return highest_rank_across_suits(non_pen);
            }
            let hearts = legal & HEARTS_MASK;
            if hearts != 0 {
                return lowest_bit(hearts);
            }
        }
    }

    // Standard sharp Hearts sloughing priority:
    // 1. Dump Q♠
    if (legal & QS_MASK) != 0 {
        return QUEEN_OF_SPADES_BIT;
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
    // 3. Dump high hearts (>= 8♥, rank_idx >= 6) before touching minor suits
    let hearts = legal & HEARTS_MASK;
    if hearts != 0 {
        let hi_h = highest_bit(hearts);
        if (hi_h % 13) >= 6 {
            return hi_h;
        }
    }
    // 4. Dump dangerous high minor honors (Q/K/A) from short suits before burning low heart cushions!
    let mut best_minor_honor = 0u8;
    let mut best_minor_key = -1i32;
    for &suit_mask in SUIT_MASKS.iter().take(2) {
        let s = legal & suit_mask;
        if s == 0 {
            continue;
        }
        let hi = highest_bit(s);
        let rank = (hi % 13) as i32;
        if rank >= 10 {
            let cnt = s.count_ones() as i32;
            let key = rank * 10 + (6 - cnt.min(6)) * 5;
            if key > best_minor_key {
                best_minor_key = key;
                best_minor_honor = hi;
            }
        }
    }
    if best_minor_key >= 0 {
        return best_minor_honor;
    }
    // 5. Dump remaining hearts (mid/low)
    if hearts != 0 {
        return highest_bit(hearts);
    }
    // 6. Dump highest off-suit card (tie-breaking toward shorter suits to create voids)
    let mut best_bit = lowest_bit(legal);
    let mut best_key = -1i32;
    for &suit_mask in SUIT_MASKS.iter().take(3) {
        let s = legal & suit_mask;
        if s == 0 {
            continue;
        }
        let hi = highest_bit(s);
        let rank = (hi % 13) as i32;
        let cnt = s.count_ones() as i32;
        let key = rank * 10 + (6 - cnt.min(6)) * 4;
        if key > best_key {
            best_key = key;
            best_bit = hi;
        }
    }
    best_bit
}

#[inline]
fn highest_rank_across_suits(mask: u64) -> u8 {
    let mut best_bit = lowest_bit(mask);
    let mut best_rank = 0u8;
    for &suit_mask in &SUIT_MASKS {
        let s = mask & suit_mask;
        if s != 0 {
            let hi = highest_bit(s);
            let r = hi % 13;
            if r >= best_rank {
                best_rank = r;
                best_bit = hi;
            }
        }
    }
    best_bit
}

#[inline]
fn lowest_rank_across_suits(mask: u64) -> u8 {
    let mut best_bit = lowest_bit(mask);
    let mut best_rank = 13u8;
    for &suit_mask in &SUIT_MASKS {
        let s = mask & suit_mask;
        if s != 0 {
            let lo = lowest_bit(s);
            let r = lo % 13;
            if r < best_rank {
                best_rank = r;
                best_bit = lo;
            }
        }
    }
    best_bit
}

// ============================================================================
// Full-Round Bitmask Playout (zero horizon effect, zero strategy fusion)
// ============================================================================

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

    let eff = apply_moon_scoring(cur.penalties);
    utility_for_seat(eff, root_seat, mctx)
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

    let start = Instant::now();

    // Fast path: forced single legal move (zero sampling, zero allocations)
    if legal.len() == 1 {
        let c = legal[0];
        return Some(DeepSearchResult {
            best_move: c,
            candidate_scores: vec![(c, 0)],
            base_scores: vec![(c, 0)],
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

    let base_scores = PlayPlanner::explain_candidates(legal, ctx);

    // 1. Exact Double-Dummy PIMC Endgame Solver when hand is small enough
    if endgame_enabled()
        && ctx.hand().len() <= endgame_max_cards(ctx.difficulty)
        && let Some(eg) = EndgameSolver::solve_pimc(legal, ctx, limit)
    {
        let elapsed_ms = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
        return Some(DeepSearchResult {
            best_move: eg.best_move,
            candidate_scores: eg.candidate_scores,
            base_scores,
            nodes_searched: eg.nodes_searched,
            worlds_sampled: eg.worlds_solved,
            depth_reached: ctx.hand().len().min(u8::MAX as usize) as u8,
            elapsed_ms,
            used_endgame_solver: true,
            tt_hits: eg.tt_hits,
        });
    }

    // 2. Whole-Trick Bitmask PIMC Search
    let deterministic = is_deterministic_mode();
    let cap_ms = difficulty_time_cap_ms(ctx);
    let effective_ms = match limit.and_then(|l| l.remaining_millis()) {
        Some(rem) => rem.min(cap_ms),
        None => cap_ms,
    };

    let deadline = if deterministic {
        limit.and_then(|l| l.deadline)
    } else {
        let cap_dl = start + std::time::Duration::from_millis(effective_ms as u64);
        match limit.and_then(|l| l.deadline) {
            Some(ext) => Some(ext.min(cap_dl)),
            None => Some(cap_dl),
        }
    };
    let cancel = limit.and_then(|l| l.cancel);

    let trick_depth = target_trick_depth(ctx);
    let world_count = pimc_world_count(ctx);
    let mctx = MatchEvalContext::from_ctx(ctx);
    let root_seat = ctx.seat.index() as u8;

    let seed = public_position_seed(ctx) ^ 0x9E37_79B9_7F4A_7C15;
    let mut rng = SmallRng::seed_from_u64(seed);

    let legal_bits: Vec<u8> = legal.iter().map(|&c| card_to_bit(c)).collect();
    let legal_mask = cards_to_mask(legal);
    let mut score_sums = vec![0i64; legal.len()];
    let mut world_counts = vec![0usize; legal.len()];
    let mut worlds_sampled = 0usize;
    let mut nodes_searched = 0usize;
    let mut sampler = ctx.tracker.world_sampler(ctx.seat, ctx.round);

    for _ in 0..world_count {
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

        let hands = sampler.sample_masks(&mut rng);
        let root_state = BitState::from_masks_and_round(hands, ctx.round);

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

    // Build uncertainty-scaled PlayPlanner prior once (used both for stage-2 shortlist and final blend)
    let best_base = base_scores.iter().map(|&(_, s)| s).max().unwrap_or(0);
    let hand_len = ctx.hand().len();
    let committed_moon = ctx.tracker.moon_state(ctx.seat) == MoonState::Committed;
    let (prior_div, prior_cap) = if committed_moon {
        (20i32, 90i32)
    } else if hand_len >= 10 {
        (35i32, 110i32)
    } else if hand_len >= 7 {
        (45i32, 65i32)
    } else {
        (80i32, 25i32)
    };
    let priors: Vec<i32> = legal
        .iter()
        .map(|&card| {
            let base = base_scores
                .iter()
                .find(|(c, _)| *c == card)
                .map(|(_, s)| *s)
                .unwrap_or(0);
            (base.saturating_sub(best_base) / prior_div).clamp(-prior_cap, 0)
        })
        .collect();

    // Stage 2 (SearchLookahead): refine top-3 close contenders across additional Common Random Numbers worlds
    let refine_worlds = pimc_refine_world_count(ctx);
    if refine_worlds > 0 && worlds_sampled > 0 && legal.len() >= 2 {
        let mut ranked_idx: Vec<(usize, i32)> = (0..legal.len())
            .map(|idx| {
                let avg = (score_sums[idx] / (world_counts[idx].max(1) as i64)) as i32;
                (idx, avg + priors[idx])
            })
            .collect();
        ranked_idx.sort_by_key(|a| std::cmp::Reverse(a.1));
        let top_score = ranked_idx[0].1;
        let shortlist: Vec<usize> = ranked_idx
            .into_iter()
            .take(3)
            .filter(|&(_, s)| top_score - s <= 350)
            .map(|(i, _)| i)
            .collect();

        if shortlist.len() >= 2 {
            let mut short_mask = 0u64;
            for &idx in &shortlist {
                short_mask |= 1u64 << legal_bits[idx];
            }
            for _ in 0..refine_worlds {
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
                let hands = sampler.sample_masks(&mut rng);
                let root_state = BitState::from_masks_and_round(hands, ctx.round);
                let reps = root_equivalence_reps(short_mask, &root_state);
                let mut rep_scores = [None::<i32>; 52];

                for &idx in &shortlist {
                    let rep = reps[legal_bits[idx] as usize];
                    if rep_scores[rep as usize].is_some() {
                        continue;
                    }
                    let (next_state, _) = root_state.play_card(root_seat, rep);
                    let v =
                        rollout_to_round_end(&next_state, root_seat, &mctx, &mut nodes_searched);
                    rep_scores[rep as usize] = Some(v);
                }

                for &idx in &shortlist {
                    let rep = reps[legal_bits[idx] as usize];
                    score_sums[idx] += rep_scores[rep as usize].unwrap_or(0) as i64;
                    world_counts[idx] += 1;
                }
                worlds_sampled += 1;
            }
        }
    }

    let mut candidates: Vec<(Card, i32)> = Vec::with_capacity(legal.len());
    for (idx, &card) in legal.iter().enumerate() {
        let score = if world_counts[idx] > 0 {
            let avg = (score_sums[idx] / (world_counts[idx] as i64)) as i32;
            avg + priors[idx]
        } else {
            base_scores
                .iter()
                .find(|(c, _)| *c == card)
                .map(|(_, s)| *s)
                .unwrap_or(0)
        };
        candidates.push((card, score));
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
        base_scores,
        nodes_searched,
        worlds_sampled,
        depth_reached: trick_depth,
        elapsed_ms,
        used_endgame_solver: false,
        tt_hits: 0,
    })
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
    use std::sync::atomic::AtomicBool;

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
        unsafe {
            std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
        }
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
        unsafe {
            std::env::remove_var("MDH_HARD_DETERMINISTIC");
        }
    }

    #[test]
    fn choose_explain_and_stats_parity_for_hard_and_search() {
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
}
