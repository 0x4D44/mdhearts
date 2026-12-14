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
    MatchEvalContext, PENALTY_MASK, QS_MASK, QUEEN_OF_SPADES_BIT, SUIT_MASKS, TWO_OF_CLUBS_MASK,
    apply_moon_scoring, card_to_bit, cards_to_mask, endgame_enabled, endgame_max_cards,
    hand_to_mask, highest_bit, is_deterministic_mode, lowest_bit, public_position_seed,
    root_equivalence_reps, tracker_known_voids, utility_for_seat,
};
use super::{
    BotContext, BotDifficulty, DecisionLimit, MoonState, PlayPlanner, PlayPlannerHard,
    card_sort_key,
};
use hearts_core::model::card::Card;
use hearts_core::model::player::PlayerPosition;
use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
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
        BotDifficulty::SearchLookahead => 64,
        _ => 40,
    }
}

/// Extra stage-2 CRN worlds evaluated with information-set 2-trick lookahead on the top-3 root
/// contenders for `SearchLookahead` (Stage 1: 64 broad 1-ply CRN worlds; Stage 2: 96 2-trick CRN worlds).
fn pimc_refine_world_count(ctx: &BotContext<'_>) -> usize {
    if std::env::var_os("MDH_SEARCH_BELIEF_SAMPLES").is_some() {
        return 0;
    }
    match ctx.difficulty {
        BotDifficulty::SearchLookahead => 96,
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

/// Count how many cards in `my_hand` beat every remaining opponent card in the same suit.
#[inline]
fn count_top_winners(my_hand: u64, other_hands: u64) -> u32 {
    let mut wins = 0u32;
    for &sm in &SUIT_MASKS {
        let mine = my_hand & sm;
        if mine == 0 {
            continue;
        }
        let other = other_hands & sm;
        if other == 0 {
            wins += mine.count_ones();
        } else {
            let opp_hi = highest_bit(other);
            let above_opp = mine & !(((1u64 << opp_hi) - 1) | (1u64 << opp_hi));
            wins += above_opp.count_ones();
        }
    }
    wins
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

    // Allow strong hands (including opponents!) to play an aggressive moon line when sole taker
    // at >= 8 pts with strong top winners or >= 13 sole pts with boss support.
    let we_shooting = if mctx.self_moon_seat == Some(seat)
        && (takers == 0 || (takers == 1 && sole_taker == Some(seat)))
    {
        true
    } else if takers == 1 && sole_taker == Some(seat) {
        let my_pts = state.penalties[seat as usize];
        if my_pts >= 8 {
            let top_wins = count_top_winners(my_hand, other_hands);
            (top_wins >= 2 && top_wins * 2 >= my_cnt)
                || (my_pts >= 13
                    && (top_wins * 3 >= my_cnt || (my_cnt <= 5 && top_wins + 1 >= my_cnt)))
                || (my_pts >= 18 && top_wins >= 2)
        } else {
            false
        }
    } else {
        false
    };

    let opp_moon_threat = if takers == 1 {
        sole_taker.filter(|&t| {
            t != seat && (state.penalties[t as usize] >= 8 || mctx.moon_threat_opponent == Some(t))
        })
    } else if takers == 0 {
        mctx.moon_threat_opponent.filter(|&t| t != seat)
    } else {
        None
    };

    let sole_opp_5plus = if takers == 1 {
        sole_taker.filter(|&t| t != seat && state.penalties[t as usize] >= 5)
    } else {
        None
    };

    // ------------------------------------------------------------------------
    // Case 1: Leading a new trick
    // ------------------------------------------------------------------------
    if state.trick_len == 0 {
        if we_shooting {
            // Lead our highest heart if legal to drain stoppers, else highest boss/danger card
            let h = legal & HEARTS_MASK;
            if h != 0 {
                return highest_bit(h);
            }
            return highest_danger_across_suits(legal, other_hands);
        }

        if opp_moon_threat.is_some() {
            // Against an active moon shooter, lead a low heart if legal to let someone else win 1 pt
            let h = legal & HEARTS_MASK;
            if h != 0 {
                return lowest_bit(h);
            }
        }

        // Spade flush: NEVER flush Q♠ when opp_moon_threat or a >=5-pt sole taker is active!
        if opp_moon_threat.is_none()
            && sole_opp_5plus.is_none()
            && qs_in_other
            && (my_hand & (QS_MASK | KS_MASK | AS_MASK)) == 0
        {
            let low_spades = legal & SUIT_MASKS[2] & ((1u64 << QUEEN_OF_SPADES_BIT) - 1);
            if low_spades != 0 {
                return highest_bit(low_spades);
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
                // Live-rank heart lead safety: lowest remaining heart is a clean exit
                if guaranteed_duck {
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
            if other_suit_cnt == 0 {
                // Guaranteed void by all opponents -> forced to win and eat sloughs!
                score -= 115;
            } else {
                if higher_out > 0 {
                    score += 28;
                    if guaranteed_duck {
                        score += 18;
                    }
                } else {
                    // Guaranteed to win the trick
                    score -= 65;
                }
                // Heavily penalize leading suits where opponents are publicly known void
                // (unless we hold a guaranteed ducking exit)
                if void_opps > 0 && !guaranteed_duck {
                    if higher_out == 0 {
                        score -= void_opps * 75;
                    } else {
                        score -= void_opps * if qs_in_other && suit != 2 { 45 } else { 32 };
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

        // Moon defense: if an opponent shooting the moon is winning a penalty trick (or a late
        // trick while we hold a heart to lead next), overtake to break their moon!
        if let Some(shooter) = opp_moon_threat
            && state.trick_winner == shooter
            && above != 0
            && (state.trick_pts > 0
                || lead_suit == 3
                || (my_cnt <= 6 && (my_hand & HEARTS_MASK) != 0))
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

        // Blind spot #1: On early fresh minor suits (unseen_suit >= 7, no known voids behind us,
        // clean trick), shed dangerous high honors (A/K/Q) in 2nd/3rd seat instead of ducking low
        // and stranding the Ace/King for a later void!
        if lead_suit < 2
            && state.trick_pts == 0
            && void_behind == 0
            && my_cnt >= 8
            && other_suit.count_ones() >= 7
        {
            let hi = highest_bit(legal);
            let (hi_higher, hi_lower) = higher_lower_out(other_suit, hi);
            if hi_higher <= 2 && hi_lower >= 4 {
                return hi;
            }
        }

        if below != 0 {
            // Duck with highest card below current winner (especially important if void_behind > 0)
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
    let avoid_feed_moon = if let Some(shooter) = opp_moon_threat {
        state.trick_winner == shooter || !seat_played_in_trick(state, shooter)
    } else if let Some(sole) = sole_opp_5plus {
        state.trick_winner == sole || !seat_played_in_trick(state, sole)
    } else {
        takers == 0 && trick_has_qs && state.trick_winner != seat
    };

    if avoid_feed_moon {
        let non_pen = legal & !PENALTY_MASK;
        if non_pen != 0 {
            return highest_danger_across_suits(non_pen, other_hands);
        }
        if hearts != 0 {
            return lowest_bit(hearts);
        }
        return QUEEN_OF_SPADES_BIT;
    }

    // Blind spot #3 (kingmaker & match-leader awareness on 4th-seat sloughs):
    let w = state.trick_winner as usize;
    let feeding_leader = mctx.has_strict_leader
        && mctx.min_player != seat
        && mctx.moon_threat_opponent != Some(mctx.min_player)
        && state.trick_len == 3
        && state.trick_winner == mctx.min_player;

    let (would_kingmake_qs, would_kingmake_heart) = if mctx.bust_relevant
        && mctx.min_player != seat
        && state.trick_len == 3
        && state.trick_winner != seat
        && state.trick_winner != mctx.min_player
    {
        let w_before = mctx.base_scores[w]
            .saturating_add(state.penalties[w] as u32)
            .saturating_add(state.trick_pts as u32);
        let leader_now = mctx.base_scores[mctx.min_player as usize]
            .saturating_add(state.penalties[mctx.min_player as usize] as u32);
        let my_now =
            mctx.base_scores[seat as usize].saturating_add(state.penalties[seat as usize] as u32);
        let leader_ahead = leader_now <= my_now;
        (
            leader_ahead && w_before < 100 && w_before.saturating_add(13) >= 100,
            leader_ahead && w_before == 99,
        )
    } else {
        (false, false)
    };

    // Standard sharp Hearts sloughing priority (live-rank & match-aware):
    // 1. Dump Q♠ (unless it would kingmake a rival's match win and we have alternatives)
    if (legal & QS_MASK) != 0 && (!would_kingmake_qs || legal == QS_MASK) {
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
    // 3. Dump dangerous high hearts (using live relative rank!) or feed match leader
    if hearts != 0 && !would_kingmake_heart {
        let hi_h = highest_bit(hearts);
        let (h_higher, h_lower) = higher_lower_out(other_hands & HEARTS_MASK, hi_h);
        if (feeding_leader && h_lower >= 1)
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
    // 6. Dump highest-danger off-suit card (avoiding kingmaker Q♠ if alternatives exist)
    let fallback_pool = if would_kingmake_qs && (legal & !QS_MASK) != 0 {
        legal & !QS_MASK
    } else {
        legal
    };
    highest_danger_across_suits(fallback_pool, other_hands)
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

/// Per-contender accumulator for Information-Set (Average-Before-Max) 2-Trick Lookahead.
/// Buckets Trick-2 decision states by public observation `obs in 0..6`:
/// - `0`: `root_seat` leads Trick 2 (hearts not broken)
/// - `1`: `root_seat` leads Trick 2 (hearts broken)
/// - `2..6`: opponent leads suit `obs - 2` on Trick 2 and `root_seat` is void (sloughing)
///
/// All other Trick-2 states (routine follow-suit or round already finished) accumulate in
/// `follow_sum` / `follow_cnt` via clean 1-ply rollout.
///
/// Averaging each Trick-2 move across all worlds in `obs` BEFORE taking `max` eliminates
/// per-world strategy fusion / optimism bias while genuinely discovering 2-trick throw-ins,
/// void-and-slough setups, and control retention!
struct InfoSet2TrickAcc {
    follow_sum: i64,
    follow_cnt: usize,
    bucket_cnt: [usize; 6],
    bucket_pol_sum: [i64; 6],
    bucket_legal_mask: [u64; 6],
    bucket_card_sum: [[i64; 52]; 6],
}

impl InfoSet2TrickAcc {
    fn new() -> Self {
        Self {
            follow_sum: 0,
            follow_cnt: 0,
            bucket_cnt: [0; 6],
            bucket_pol_sum: [0; 6],
            bucket_legal_mask: [0; 6],
            bucket_card_sum: [[0; 52]; 6],
        }
    }

    #[inline]
    fn evaluate_world(
        &mut self,
        state_after_root: &BitState,
        root_seat: u8,
        mctx: &MatchEvalContext,
        nodes: &mut usize,
    ) {
        let mut cur = *state_after_root;

        // Step 1: Finish Trick 1 (if not already completed by root_seat playing 4th)
        while cur.trick_len != 0 {
            let to_play = cur.to_play();
            if cur.hands[to_play as usize] == 0 {
                let eff = apply_moon_scoring(cur.penalties);
                self.follow_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.follow_cnt += 1;
                return;
            }
            let legal = cur.legal_mask(to_play);
            if legal == 0 {
                let eff = apply_moon_scoring(cur.penalties);
                self.follow_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.follow_cnt += 1;
                return;
            }
            *nodes += 1;
            let card_bit = choose_policy_card(&cur, to_play, legal, mctx);
            let (next, _) = cur.play_card(to_play, card_bit);
            cur = next;
        }

        // Early exact terminal check at start of Trick 2
        if cur.hands[root_seat as usize] == 0 || cur.remaining_penalty_points() == 0 {
            let eff = apply_moon_scoring(cur.penalties);
            self.follow_sum += utility_for_seat(eff, root_seat, mctx) as i64;
            self.follow_cnt += 1;
            return;
        }

        // Step 2: Advance opponents on Trick 2 until it is root_seat's turn
        while cur.to_play() != root_seat {
            let to_play = cur.to_play();
            if cur.hands[to_play as usize] == 0 {
                let eff = apply_moon_scoring(cur.penalties);
                self.follow_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.follow_cnt += 1;
                return;
            }
            let legal = cur.legal_mask(to_play);
            if legal == 0 {
                let eff = apply_moon_scoring(cur.penalties);
                self.follow_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.follow_cnt += 1;
                return;
            }
            *nodes += 1;
            let card_bit = choose_policy_card(&cur, to_play, legal, mctx);
            let (next, _) = cur.play_card(to_play, card_bit);
            cur = next;
        }

        let legal_t2 = cur.legal_mask(root_seat);
        if legal_t2 == 0 {
            let eff = apply_moon_scoring(cur.penalties);
            self.follow_sum += utility_for_seat(eff, root_seat, mctx) as i64;
            self.follow_cnt += 1;
            return;
        }

        // Determine public observation bucket for Trick 2:
        // - Leading Trick 2 (obs 0 = hearts unbroken, obs 1 = hearts broken)
        // - Sloughing void on Trick 2 (obs 2..6 = opponent led suit)
        // - Following suit on Trick 2 -> clean 1-ply rollout (no per-world max bias)
        let obs: Option<usize> = if cur.trick_len == 0 {
            Some(usize::from(cur.hearts_broken))
        } else if (cur.hands[root_seat as usize] & SUIT_MASKS[cur.trick_lead_suit as usize]) == 0 {
            Some(2 + cur.trick_lead_suit as usize)
        } else {
            None
        };

        let Some(obs) = obs else {
            let u = rollout_to_round_end(&cur, root_seat, mctx, nodes);
            self.follow_sum += u as i64;
            self.follow_cnt += 1;
            return;
        };

        // Branch over equivalence-collapsed Trick-2 moves and accumulate per-card sums in `obs`
        let reps_t2 = root_equivalence_reps(legal_t2, &cur);
        let mut rep_vals = [None::<i32>; 52];
        let mut m = legal_t2;
        while m != 0 {
            let bit = m.trailing_zeros() as u8;
            m &= m - 1;
            let rep = reps_t2[bit as usize];
            if rep_vals[rep as usize].is_none() {
                *nodes += 1;
                let (next, _) = cur.play_card(root_seat, rep);
                let u = rollout_to_round_end(&next, root_seat, mctx, nodes);
                rep_vals[rep as usize] = Some(u);
            }
            self.bucket_card_sum[obs][bit as usize] += rep_vals[rep as usize].unwrap_or(0) as i64;
        }

        let pol_bit = choose_policy_card(&cur, root_seat, legal_t2, mctx);
        let pol_rep = reps_t2[pol_bit as usize];
        let pol_u = rep_vals[pol_rep as usize].unwrap_or(0);
        self.bucket_pol_sum[obs] += pol_u as i64;
        self.bucket_cnt[obs] += 1;
        if self.bucket_cnt[obs] == 1 {
            self.bucket_legal_mask[obs] = legal_t2;
        } else {
            self.bucket_legal_mask[obs] &= legal_t2;
        }
    }

    fn finalize_avg(&self) -> i32 {
        let mut total_val: i64 = self.follow_sum;
        let mut total_cnt: i64 = self.follow_cnt as i64;

        for obs in 0..6 {
            let cnt = self.bucket_cnt[obs];
            if cnt == 0 {
                continue;
            }
            total_cnt += cnt as i64;
            let pol_sum = self.bucket_pol_sum[obs];
            if cnt >= 12 {
                let mut best_card_sum = pol_sum;
                let mut m = self.bucket_legal_mask[obs];
                while m != 0 {
                    let bit = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let csum = self.bucket_card_sum[obs][bit];
                    if csum > best_card_sum {
                        best_card_sum = csum;
                    }
                }
                // Gently shrink small-sample buckets toward policy baseline to prevent winner's curse
                let val = if cnt >= 24 {
                    best_card_sum
                } else {
                    pol_sum + ((best_card_sum - pol_sum) * (cnt as i64)) / 24
                };
                total_val += val;
            } else {
                total_val += pol_sum;
            }
        }

        (total_val / total_cnt.max(1)) as i32
    }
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

    // 1. Exact Double-Dummy PIMC Endgame Solver when hand is small enough
    if endgame_enabled()
        && ctx.hand().len() <= endgame_max_cards(ctx.difficulty)
        && let Some(eg) = EndgameSolver::solve_pimc(legal, ctx, limit)
    {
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

    let base_scores = PlayPlanner::explain_candidates(legal, ctx);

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
    let known_voids = tracker_known_voids(ctx.tracker);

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

    // Calibrated uncertainty-scaled PlayPlanner prior (capped at -45 cp early, -15 cp midgame,
    // 0 endgame so genuine PIMC tactical discoveries are never drowned out by 1-ply heuristics).
    let best_base = base_scores.iter().map(|&(_, s)| s).max().unwrap_or(0);
    let hand_len = ctx.hand().len();
    let committed_moon = ctx.tracker.moon_state(ctx.seat) == MoonState::Committed;
    let (prior_div, prior_cap) = if committed_moon {
        (30i32, 50i32)
    } else if hand_len >= 10 {
        (60i32, 45i32)
    } else if hand_len >= 7 {
        (90i32, 15i32)
    } else {
        (1i32, 0i32)
    };
    let priors: Vec<i32> = legal
        .iter()
        .map(|&card| {
            if prior_cap == 0 {
                return 0;
            }
            let base = base_scores
                .iter()
                .find(|(c, _)| *c == card)
                .map(|(_, s)| *s)
                .unwrap_or(0);
            (base.saturating_sub(best_base) / prior_div).clamp(-prior_cap, 0)
        })
        .collect();

    let stage1_scores: Vec<i32> = (0..legal.len())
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

    // Stage 2 (SearchLookahead): refine top-3 close contenders across CRN worlds using
    // 2-trick bitmask lookahead! Reconcile non-shortlist display scores so frozen Stage-1
    // scores can NEVER beat refined Stage-2 contenders.
    let refine_worlds = pimc_refine_world_count(ctx);
    let mut final_scores = stage1_scores.clone();
    if refine_worlds > 0 && worlds_sampled > 0 && legal.len() >= 2 {
        let mut ranked_idx: Vec<(usize, i32)> = (0..legal.len())
            .map(|idx| (idx, stage1_scores[idx]))
            .collect();
        ranked_idx.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| card_sort_key(legal[a.0]).cmp(&card_sort_key(legal[b.0])))
        });
        let top_score = ranked_idx[0].1;
        let shortlist: Vec<usize> = ranked_idx
            .into_iter()
            .take(3)
            .filter(|&(_, s)| top_score - s <= 400)
            .map(|(i, _)| i)
            .collect();

        if shortlist.len() >= 2 {
            let mut accs: Vec<InfoSet2TrickAcc> = (0..shortlist.len())
                .map(|_| InfoSet2TrickAcc::new())
                .collect();
            let mut s2_worlds = 0usize;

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
                let root_state =
                    BitState::from_masks_round_and_voids(hands, ctx.round, known_voids);

                for (pos, &idx) in shortlist.iter().enumerate() {
                    let (next_state, _) = root_state.play_card(root_seat, legal_bits[idx]);
                    accs[pos].evaluate_world(&next_state, root_seat, &mctx, &mut nodes_searched);
                }
                s2_worlds += 1;
                worlds_sampled += 1;
            }

            if s2_worlds > 0 {
                let shortlist_s2_scores: Vec<i32> = shortlist
                    .iter()
                    .enumerate()
                    .map(|(pos, &idx)| {
                        let s2_avg = accs[pos].finalize_avg();
                        // Combine Stage-1 (1-ply CRN) and Stage-2 (Information-Set 2-trick CRN)
                        // weighted by world count (2x weight on Stage 2) for lowest variance!
                        let s1_n = world_counts[idx] as i64;
                        let s2_n = s2_worlds as i64;
                        let combined = ((score_sums[idx] + 2 * (s2_avg as i64) * s2_n)
                            / (s1_n + 2 * s2_n)) as i32;
                        combined + priors[idx]
                    })
                    .collect();
                final_scores =
                    reconcile_stage2_scores(&stage1_scores, &shortlist, &shortlist_s2_scores);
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

/// Fast bitmask opponent pass heuristic: returns a 3-bit mask of the 3 cards an opponent
/// would typically pass from a 13-card hand (~40ns, zero heap allocations).
#[allow(dead_code)] // Called by choose_pass_pimc (wired from PassPlanner::choose after merge)
#[inline]
fn fast_bitmask_pass(hand: u64) -> u64 {
    let mut suit_cnt = [0i32; 4];
    for (s, &sm) in SUIT_MASKS.iter().enumerate() {
        suit_cnt[s] = (hand & sm).count_ones() as i32;
    }
    let safe_spades = suit_cnt[2] >= 4;

    let mut top_scores = [i32::MIN; 3];
    let mut top_bits = [0u8; 3];

    let mut m = hand;
    while m != 0 {
        let bit = m.trailing_zeros() as u8;
        m &= m - 1;
        let suit = (bit / 13) as usize;
        let rank = (bit % 13) as i32; // 0=2 .. 12=A
        let cnt = suit_cnt[suit];

        let score = if bit == QUEEN_OF_SPADES_BIT {
            if safe_spades { 42 } else { 130 }
        } else if bit == ACE_OF_SPADES_BIT {
            if safe_spades { 38 } else { 112 }
        } else if bit == KING_OF_SPADES_BIT {
            if safe_spades { 34 } else { 100 }
        } else if suit == 3 {
            // Hearts: pass high honors, keep low hearts as cushions
            match rank {
                12 => 78,
                11 => 70,
                10 => 62,
                9 => 50,
                8 => 38,
                _ => rank * 3,
            }
        } else if suit < 2 {
            // Clubs / Diamonds: shed high honors and void short suits (1..=3 cards)
            let void_bonus = if cnt <= 3 { (4 - cnt) * 24 } else { 0 };
            let honor_bonus = match rank {
                12 => 56,
                11 => 46,
                10 => 36,
                9 => 24,
                _ => rank * 2,
            };
            let two_clubs_adj = if bit == 0 && cnt >= 3 { -8 } else { 0 };
            void_bonus + honor_bonus + two_clubs_adj
        } else {
            // Spades below Q♠: keep as guards unless completely short
            if rank >= 9 { 18 } else { rank }
        };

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

    (1u64 << top_bits[0]) | (1u64 << top_bits[1]) | (1u64 << top_bits[2])
}

/// Evaluate candidate pass triples via Common Random Numbers full-round bitmask PIMC rollouts.
/// Strictly fair & deterministic: RNG seed depends ONLY on `ctx.seat`, `ctx.hand()`,
/// `ctx.passing_direction`, and `ctx.scores` — never reads hidden opponent hands.
#[allow(dead_code)] // Wired from PassPlanner::choose by lead after R2-2 + R2-3 merge
pub fn choose_pass_pimc(ctx: &BotContext<'_>, candidates: &[[Card; 3]]) -> Option<[Card; 3]> {
    if candidates.is_empty() {
        return None;
    }
    let our_hand_mask = hand_to_mask(ctx.hand());
    let mut valid: Vec<([Card; 3], u64)> = Vec::with_capacity(candidates.len().min(10));
    for &triple in candidates.iter().take(10) {
        let m = cards_to_mask(&triple);
        if m.count_ones() == 3 && (m & !our_hand_mask) == 0 {
            valid.push((triple, m));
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

    let world_count = match ctx.difficulty {
        BotDifficulty::SearchLookahead => 32usize,
        _ => 16usize,
    };

    let our_seat = ctx.seat.index();
    let our_seat_u8 = our_seat as u8;
    let pass_target = ctx.passing_direction.target(ctx.seat).index();
    let mut opp_seats = [0usize; 3];
    let mut opp_targets = [0usize; 3];
    let mut oi = 0usize;
    for pos in PlayerPosition::LOOP {
        if pos != ctx.seat {
            opp_seats[oi] = pos.index();
            opp_targets[oi] = ctx.passing_direction.target(pos).index();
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

    let mctx = MatchEvalContext::from_ctx(ctx);
    let mut sums = vec![0i64; valid.len()];
    let mut nodes = 0usize;

    for _ in 0..world_count {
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
            opp_passes[k] = fast_bitmask_pass(dealt[opp_seats[k]]);
        }

        // Apply opponent passes once to construct base post-pass hands
        let mut base_hands = dealt;
        for k in 0..3 {
            base_hands[opp_seats[k]] &= !opp_passes[k];
        }
        for k in 0..3 {
            base_hands[opp_targets[k]] |= opp_passes[k];
        }

        // Evaluate every candidate pass triple on the exact same CRN deal
        for (cidx, &(_, cand_mask)) in valid.iter().enumerate() {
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

            let u = rollout_to_round_end(&state, our_seat_u8, &mctx, &mut nodes);
            sums[cidx] += u as i64;
        }
    }

    // Pick highest average match utility with tiny PassPlanner rank tie-break (-3 cp per rank)
    let mut best_idx = 0usize;
    let mut best_score = i32::MIN;
    for (idx, &sum) in sums.iter().enumerate() {
        let avg = (sum / (world_count as i64)) as i32;
        let tie_adj = -((idx as i32) * 3);
        let total = avg.saturating_add(tie_adj);
        if total > best_score {
            best_score = total;
            best_idx = idx;
        }
    }

    Some(valid[best_idx].0)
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
    use std::sync::{Mutex, OnceLock};

    fn unit_env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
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
}
