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
            t != seat && (state.penalties[t as usize] >= 5 || mctx.moon_threat_opponent == Some(t))
        })
    } else if takers == 0 {
        mctx.moon_threat_opponent.filter(|&t| t != seat)
    } else {
        None
    };

    // Lightweight MET match awareness: self-bust caution (`my_proj >= 82`) and sole-leader
    // `bust_target` (opponent projected `>= 85` when we are dynamically sole match leader).
    let my_proj =
        mctx.base_scores[seat as usize].saturating_add(state.penalties[seat as usize] as u32);
    let self_bust_caution = mctx.is_match_round() && my_proj >= 82;
    let bust_target: Option<u8> = if mctx.is_match_round() {
        let mut i_am_sole_leader = true;
        let mut best_target: Option<(u32, u8)> = None;
        for o in 0..4u8 {
            if o == seat {
                continue;
            }
            let o_now =
                mctx.base_scores[o as usize].saturating_add(state.penalties[o as usize] as u32);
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
        if i_am_sole_leader {
            best_target.map(|(_, o)| o)
        } else {
            None
        }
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

        // Dump Q♠ immediately under K♠/A♠ unless the current winner is a moon threat OR a moon
        // threat sits behind us and could still overtake K♠ with A♠!
        let winner_is_moon_risk = opp_moon_threat == Some(state.trick_winner);
        let shooter_behind_can_overtake = state.trick_win_rank < 12
            && opp_moon_threat.is_some_and(|sh| !seat_played_in_trick(state, sh));
        if lead_suit == 2
            && (legal & QS_MASK) != 0
            && state.trick_win_rank > 10
            && !winner_is_moon_risk
            && !shooter_behind_can_overtake
        {
            return QUEEN_OF_SPADES_BIT;
        }

        // 4th seat: full information about this trick's penalties
        if state.trick_len == 3 {
            if state.trick_pts == 0 {
                // Clean trick: normally burn highest non-Q♠ card, EXCEPT in endgame (`<= 5` cards)
                // if winning forces us to lead into stranded high cards with no safe exit left.
                let safe = legal & !QS_MASK;
                if safe == 0 {
                    return QUEEN_OF_SPADES_BIT;
                }
                let hi = highest_bit(safe);
                let safe_below = below & !QS_MASK;
                let exit_check_cards = if self_bust_caution { 7 } else { 5 };
                if my_cnt <= exit_check_cards
                    && (hi % 13) > state.trick_win_rank
                    && safe_below != 0
                    && state.remaining_penalty_points() > 0
                {
                    let rem_after_win = my_hand & !(1u64 << hi);
                    let mut has_safe_exit = false;
                    let mut has_stranded_high = false;
                    for (suit, &sm) in SUIT_MASKS.iter().enumerate() {
                        let rem_s = rem_after_win & sm;
                        if rem_s == 0 {
                            continue;
                        }
                        let other_s = other_hands & sm;
                        let lo_r = lowest_bit(rem_s);
                        let (lo_hi, lo_lo) = higher_lower_out(other_s, lo_r);
                        let heart_lead_ok =
                            state.hearts_broken || (rem_after_win & !HEARTS_MASK) == 0;
                        if other_s != 0
                            && lo_hi > 0
                            && lo_lo <= 1
                            && (suit != 3 || (lo_lo == 0 && heart_lead_ok))
                        {
                            has_safe_exit = true;
                        }
                        if other_s == 0
                            || lo_hi == 0
                            || (suit == 3 && lo_lo > 0)
                            || (rem_s & QS_MASK) != 0
                        {
                            has_stranded_high = true;
                        }
                    }
                    if !has_safe_exit && has_stranded_high {
                        return highest_bit(safe_below);
                    }
                }
                return hi;
            }
            // Dirty trick: duck with highest card below winner (avoiding Q♠ onto moon risk);
            // if forced to win, burn highest non-Q♠
            if below != 0 {
                if winner_is_moon_risk && (below & !QS_MASK) != 0 {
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

        // Blind spot #1: On early fresh minor suits (unseen_suit >= 7, no known voids behind us,
        // clean trick, <= 3 cards in suit, and either 3rd seat or Q♠ already gone), shed dangerous
        // high honors (A/K/Q) instead of ducking low and stranding the Ace/King for a later void!
        if lead_suit < 2
            && state.trick_pts == 0
            && void_behind == 0
            && my_cnt >= 8
            && other_suit.count_ones() >= 7
            && legal.count_ones() <= 3
            && !(self_bust_caution && my_proj + 13 >= 100 && qs_in_other)
            && (state.trick_len == 2
                || !qs_in_other
                || (legal.count_ones() <= 2 && other_suit.count_ones() >= 8))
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

    let feeding_leader = mctx.has_strict_leader
        && mctx.min_player != seat
        && mctx.moon_threat_opponent != Some(mctx.min_player)
        && state.trick_len == 3
        && state.trick_winner == mctx.min_player;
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

// Unified Information-Set buckets for Tactical-Policy-Arm 2-Trick Lookahead:
// - 0..2: Lead IS (`0` = hearts unbroken, `1` = hearts broken)
// - 2..6: Slough IS (`2` = normal no penalties, `3` = normal/leader has penalties,
//                    `4` = `avoid_feed_moon`, `5` = moon-kill onto fellow defender)
// - 6..9: Follow IS (`6` = clean non-4th, `7` = clean 4th, `8` = dirty or heart-led)
const NUM_IS_BUCKETS: usize = 9;
const NUM_IS_ARMS: usize = 4; // Arm 0 is always Policy (`choose_policy_card`)

/// Classify Trick-2 sloughing context into one of the 4 Slough IS buckets (`2..=5`):
/// - `4`: `avoid_feed_moon` (active moon shooter winning or behind, or Q♠ on table with 0 takers)
/// - `5`: moon-kill slough (active moon shooter already played and fellow defender is winning)
/// - `3`: normal slough (or 4th-seat strict leader), has penalties in hand
/// - `2`: normal slough, no penalties in hand
#[inline]
fn classify_slough_bucket(
    state: &BitState,
    root_seat: u8,
    legal: u64,
    mctx: &MatchEvalContext,
) -> usize {
    let mut takers = 0u8;
    let mut sole_taker: Option<u8> = None;
    for (i, &p) in state.penalties.iter().enumerate() {
        if p > 0 {
            takers += 1;
            sole_taker = Some(i as u8);
        }
    }
    let opp_moon_threat = if takers == 1 {
        sole_taker.filter(|&t| {
            t != root_seat
                && (state.penalties[t as usize] >= 5 || mctx.moon_threat_opponent == Some(t))
        })
    } else if takers == 0 {
        mctx.moon_threat_opponent.filter(|&t| t != root_seat)
    } else {
        None
    };

    let other_hands = state.all_hands_mask() & !state.hands[root_seat as usize];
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
        takers == 0 && state.trick_pts >= 13 && state.trick_winner != root_seat
    };

    if avoid_feed_moon {
        4
    } else if opp_moon_threat.is_some() && state.trick_winner != root_seat {
        5
    } else if (legal & PENALTY_MASK) != 0 {
        3
    } else {
        2
    }
}

/// Four world-adaptive tactical macro-policy arms when leading Trick 2:
/// `{0: Policy, 1: SafeLowExitLead, 2: SpadeFlushOrHighExit, 3: ShortMinorVoidLead}`.
#[inline]
fn tactical_lead_arms(state: &BitState, seat: u8, legal: u64, pol_bit: u8) -> [u8; NUM_IS_ARMS] {
    let my_hand = state.hands[seat as usize];
    let other_hands = state.all_hands_mask() & !my_hand;
    let qs_in_other = (other_hands & QS_MASK) != 0;

    // Arm 1: SafeLowExitLead (lowest card in safest ducking suit)
    let mut safe_low_bit = pol_bit;
    let mut safe_low_score = i32::MIN;
    for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate() {
        let s_legal = legal & suit_mask;
        if s_legal == 0 {
            continue;
        }
        let lo = lowest_bit(s_legal);
        let other_suit = other_hands & suit_mask;
        let (higher_out, lower_out) = higher_lower_out(other_suit, lo);
        let suit_bit = 1u8 << (suit as u8);
        let mut void_opps = 0i32;
        for opp in 0..4u8 {
            if opp != seat && (state.known_voids[opp as usize] & suit_bit) != 0 {
                void_opps += 1;
            }
        }
        let guaranteed_duck = higher_out > 0 && lower_out == 0;
        let mut sc = -(lower_out as i32) * 20 + (higher_out as i32) * 4;
        if other_suit == 0 {
            sc -= 140;
        } else if guaranteed_duck {
            sc += 60;
        } else if higher_out == 0 {
            sc -= 80;
        }
        if void_opps > 0 && !guaranteed_duck {
            sc -= void_opps * if higher_out == 0 { 80 } else { 40 };
        }
        if suit == 2 && qs_in_other && lo >= QUEEN_OF_SPADES_BIT {
            sc -= 160;
        }
        if lo == QUEEN_OF_SPADES_BIT {
            sc -= 180;
        }
        if suit == 3 && !guaranteed_duck {
            sc -= 18;
        }
        if sc > safe_low_score {
            safe_low_score = sc;
            safe_low_bit = lo;
        }
    }

    // Arm 2: SpadeFlushOrHighExit (flush Q♠ if safe, else cash moon boss / shed highest safe exit)
    let flush_or_high_bit = {
        let low_spades = legal & SUIT_MASKS[2] & ((1u64 << QUEEN_OF_SPADES_BIT) - 1);
        if qs_in_other && (my_hand & (QS_MASK | KS_MASK | AS_MASK)) == 0 && low_spades != 0 {
            highest_bit(low_spades)
        } else {
            let sole_self = state.penalties[seat as usize] >= 8
                && state
                    .penalties
                    .iter()
                    .enumerate()
                    .all(|(i, &p)| i == seat as usize || p == 0);
            let mut boss_pick: Option<(i32, u8)> = None;
            if sole_self {
                for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate() {
                    let s_legal = legal & suit_mask;
                    if s_legal == 0 {
                        continue;
                    }
                    let hi = highest_bit(s_legal);
                    let other_suit = other_hands & suit_mask;
                    let (higher_out, _) = higher_lower_out(other_suit, hi);
                    if higher_out == 0 {
                        let key = if other_suit != 0 && suit == 3 {
                            220
                        } else if other_suit != 0 {
                            200
                        } else {
                            120
                        } + (s_legal.count_ones() as i32) * 8;
                        if boss_pick.is_none_or(|(bk, _)| key > bk) {
                            boss_pick = Some((key, hi));
                        }
                    }
                }
            }
            if let Some((_, b)) = boss_pick {
                b
            } else {
                // Shed highest non-Q♠ exit (avoiding K♠/A♠ into live Q♠ when alternatives exist)
                let mut pool = legal & !QS_MASK;
                if qs_in_other && (pool & !(AS_MASK | KS_MASK)) != 0 {
                    pool &= !(AS_MASK | KS_MASK);
                }
                if pool == 0 {
                    pol_bit
                } else {
                    let mut best_bit = pol_bit;
                    let mut best_key = i32::MIN;
                    for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate() {
                        let s = pool & suit_mask;
                        if s == 0 {
                            continue;
                        }
                        let hi = highest_bit(s);
                        let other_suit = other_hands & suit_mask;
                        if other_suit == 0 {
                            continue;
                        }
                        let (higher_out, lower_out) = higher_lower_out(other_suit, hi);
                        let suit_bit = 1u8 << (suit as u8);
                        let mut void_opps = 0i32;
                        for opp in 0..4u8 {
                            if opp != seat && (state.known_voids[opp as usize] & suit_bit) != 0 {
                                void_opps += 1;
                            }
                        }
                        // Prefer bleeding a high honor that can still lose (`higher_out >= 1`)
                        // in a live suit without known voids
                        let lose_bonus = if higher_out >= 1 { 45 } else { -60 };
                        let heart_pen = if suit == 3 { -25 } else { 0 };
                        let key = lose_bonus + heart_pen + (lower_out as i32) * 10
                            - (higher_out as i32) * 4
                            - void_opps * 35;
                        if key > best_key {
                            best_key = key;
                            best_bit = hi;
                        }
                    }
                    if best_key > i32::MIN {
                        best_bit
                    } else {
                        highest_danger_across_suits(pool, other_hands)
                    }
                }
            }
        }
    };

    // Arm 3: ShortMinorVoidLead (lowest card in shortest non-void minor suit)
    let mut void_lead_bit = pol_bit;
    let mut best_minor_key = i32::MAX;
    for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate().take(2) {
        let s_legal = legal & suit_mask;
        if s_legal == 0 {
            continue;
        }
        let lo = lowest_bit(s_legal);
        let cnt = s_legal.count_ones() as i32;
        let other_suit = other_hands & suit_mask;
        let (higher_out, lower_out) = higher_lower_out(other_suit, lo);
        let suit_bit = 1u8 << (suit as u8);
        let mut void_opps = 0i32;
        for opp in 0..4u8 {
            if opp != seat && (state.known_voids[opp as usize] & suit_bit) != 0 {
                void_opps += 1;
            }
        }
        let dead_pen = if other_suit == 0 { 2000 } else { 0 };
        let key = dead_pen + cnt * 200 + void_opps * 40 + (lower_out as i32) * 8
            - (higher_out as i32) * 2;
        if key < best_minor_key {
            best_minor_key = key;
            void_lead_bit = lo;
        }
    }
    if best_minor_key == i32::MAX {
        let mut best_any_key = i32::MAX;
        for &suit_mask in SUIT_MASKS.iter().skip(2) {
            let s_legal = legal & suit_mask;
            if s_legal == 0 {
                continue;
            }
            let lo = lowest_bit(s_legal);
            let cnt = s_legal.count_ones() as i32;
            let qs_pen = if lo == QUEEN_OF_SPADES_BIT { 500 } else { 0 };
            let key = qs_pen + cnt * 100 + (lo % 13) as i32;
            if key < best_any_key {
                best_any_key = key;
                void_lead_bit = lo;
            }
        }
    }

    [pol_bit, safe_low_bit, flush_or_high_bit, void_lead_bit]
}

/// Four world-adaptive tactical macro-policy arms when sloughing (void in lead suit) on Trick 2:
/// `{0: Policy, 1: DumpPenaltiesFirst, 2: DumpHighMinorHonor, 3: ProtectStoppersAndVoid}`.
/// When `avoid_feed_moon` (bucket `4`), Arm 3 clears the shortest non-heart, non-Q♠ suit using a
/// non-A/K card (preserving A/K stoppers while building a void), and Arm 1 stays penalty-safe
/// unless `allow_feed_moon_win` (letting the moon shooter succeed clinches our match win).
#[inline]
fn tactical_slough_arms(
    state: &BitState,
    seat: u8,
    legal: u64,
    pol_bit: u8,
    avoid_feed_moon: bool,
    allow_feed_moon_win: bool,
) -> [u8; NUM_IS_ARMS] {
    let my_hand = state.hands[seat as usize];
    let other_hands = state.all_hands_mask() & !my_hand;
    let qs_in_other = (other_hands & QS_MASK) != 0;

    // Arm 1: DumpPenaltiesFirst (Q♠ or highest heart) — EXCEPT under `avoid_feed_moon` when
    // letting the moon shooter succeed does NOT clinch our match win, keep Arm 1 penalty-safe so
    // bucket 4 never overfits feeding Q♠/hearts to a live moon shooter!
    let dump_pen = if avoid_feed_moon && !allow_feed_moon_win {
        let non_pen = legal & !PENALTY_MASK;
        if non_pen != 0 {
            pol_bit
        } else if (legal & HEARTS_MASK) != 0 {
            lowest_bit(legal & HEARTS_MASK)
        } else {
            pol_bit
        }
    } else if (legal & QS_MASK) != 0 {
        QUEEN_OF_SPADES_BIT
    } else if (legal & HEARTS_MASK) != 0 {
        highest_bit(legal & HEARTS_MASK)
    } else {
        pol_bit
    };

    // Arm 2: DumpHighMinorHonor (A♠/K♠ while Q♠ out, or highest-danger Club/Diamond honor)
    let dump_honor = {
        let high_spades = if qs_in_other {
            legal & (AS_MASK | KS_MASK)
        } else {
            0
        };
        let minors = legal & (SUIT_MASKS[0] | SUIT_MASKS[1]);
        if high_spades != 0 {
            highest_bit(high_spades)
        } else if minors != 0 {
            highest_danger_across_suits(minors, other_hands)
        } else {
            let non_pen = legal & !PENALTY_MASK;
            if non_pen != 0 {
                highest_danger_across_suits(non_pen, other_hands)
            } else {
                pol_bit
            }
        }
    };

    // Arm 3: ProtectStoppersAndVoid
    // - Under `avoid_feed_moon`: distinct from Arm 0 (`lowest_danger_across_suits`) — clear the
    //   shortest non-heart, non-Q♠ suit using a non-Ace/King card so A/K stoppers stay intact
    //   while building a void!
    // - Otherwise: clear shortest non-heart, non-Q♠ suit; keep heart stoppers.
    let protect_void = if avoid_feed_moon {
        let mut best_bit = None;
        let mut best_key = i32::MAX;
        for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate().take(3) {
            let full_s = legal & suit_mask & !QS_MASK;
            if full_s == 0 {
                continue;
            }
            if suit == 2 && (my_hand & QS_MASK) != 0 {
                continue;
            }
            // Preserve Ace & King stoppers (ranks 11, 12) while clearing a short non-heart suit
            let ak_mask = (1u64 << (suit * 13 + 11)) | (1u64 << (suit * 13 + 12));
            let non_ak = full_s & !ak_mask;
            if non_ak == 0 {
                continue;
            }
            let cnt = full_s.count_ones() as i32;
            let pick = highest_bit(non_ak);
            let spade_bias = if suit == 2 { 15 } else { 0 };
            let key = cnt * 100 + spade_bias - (pick % 13) as i32;
            if key < best_key {
                best_key = key;
                best_bit = Some(pick);
            }
        }
        if let Some(b) = best_bit {
            b
        } else if (legal & !PENALTY_MASK) != 0 {
            lowest_danger_across_suits(legal & !PENALTY_MASK, other_hands)
        } else if (legal & HEARTS_MASK) != 0 {
            lowest_bit(legal & HEARTS_MASK)
        } else {
            pol_bit
        }
    } else {
        let mut best_bit = None;
        let mut best_key = i32::MAX;
        for (suit, &suit_mask) in SUIT_MASKS.iter().enumerate().take(3) {
            let s = legal & suit_mask & !QS_MASK;
            if s == 0 {
                continue;
            }
            if suit == 2 && (my_hand & QS_MASK) != 0 {
                continue;
            }
            let cnt = s.count_ones() as i32;
            let hi = highest_bit(s);
            let spade_bias = if suit == 2 { 15 } else { 0 };
            let key = cnt * 100 + spade_bias - (hi % 13) as i32;
            if key < best_key {
                best_key = key;
                best_bit = Some(hi);
            }
        }
        if let Some(b) = best_bit {
            b
        } else if (legal & HEARTS_MASK) != 0 {
            lowest_bit(legal & HEARTS_MASK)
        } else {
            pol_bit
        }
    };

    [pol_bit, dump_pen, dump_honor, protect_void]
}

/// Four world-adaptive tactical macro-policy arms when following suit on Trick 2:
/// `{0: Policy, 1: HighestBelow, 2: LowestAbove, 3: HighestAll}`.
#[inline]
fn tactical_follow_arms(state: &BitState, legal: u64, pol_bit: u8) -> [u8; NUM_IS_ARMS] {
    let win_bit = state.trick_lead_suit * 13 + state.trick_win_rank;
    let below = legal & ((1u64 << win_bit) - 1);
    let above = legal & !(((1u64 << win_bit) - 1) | (1u64 << win_bit));

    let highest_below = if below != 0 {
        let safe = below & !QS_MASK;
        if safe != 0 {
            highest_bit(safe)
        } else {
            highest_bit(below)
        }
    } else {
        pol_bit
    };
    let lowest_above = if above != 0 {
        let safe = above & !QS_MASK;
        if safe != 0 {
            lowest_bit(safe)
        } else {
            lowest_bit(above)
        }
    } else {
        pol_bit
    };
    let highest_all = {
        let safe = legal & !QS_MASK;
        if safe != 0 {
            highest_bit(safe)
        } else {
            highest_bit(legal)
        }
    };

    [pol_bit, highest_below, lowest_above, highest_all]
}

/// Per-contender accumulator for Tactical-Policy-Arm Information-Set (Double Estimator +
/// Decision-Theoretic `pol_sum` Floor + Empirical-Bayes Shrinkage) 2-Trick Lookahead.
///
/// Buckets Trick-2 decision states into 9 public information sets, each with 4 compact
/// world-adaptive tactical macro-policy arms (Arm 0 = `Policy`):
/// - `0..2`: Lead IS (`hearts unbroken` / `hearts broken`)
/// - `2..6`: Slough IS (`normal no pen` / `normal or leader has pen` / `avoid_feed_moon` / `moon_kill`)
/// - `6..9`: Follow IS (`clean non-4th` / `clean 4th` / `dirty or heart-led`)
///
/// Key invariants:
/// 1. Per-bucket alternating parity (`half = (c0 + c1) & 1`) guarantees `|c0 - c1| <= 1`.
/// 2. Unweighted natural CRN sum `de_sum = best0_eval1 + best1_eval0` matches `pol_sum` exactly
///    when `best0_arm == best1_arm == 0` (zero parity-imbalance distortion).
/// 3. Decision-theoretic floor `gain = (de_sum - pol_sum).max(0)` guarantees `V* >= V^pol`.
/// 4. Empirical-Bayes shrinkage `gain * cnt / (cnt + k)` (`k = 16` if halves agree, `36` else)
///    with minimum `c0 >= 8 && c1 >= 8` eliminates noise while capturing real tactical gains.
struct InfoSet2TrickAcc {
    term_sum: i64,
    term_cnt: usize,
    bucket_cnt: [[usize; 2]; NUM_IS_BUCKETS],
    bucket_arm_sum: [[[i64; NUM_IS_ARMS]; 2]; NUM_IS_BUCKETS],
}

impl InfoSet2TrickAcc {
    fn new() -> Self {
        Self {
            term_sum: 0,
            term_cnt: 0,
            bucket_cnt: [[0; 2]; NUM_IS_BUCKETS],
            bucket_arm_sum: [[[0; NUM_IS_ARMS]; 2]; NUM_IS_BUCKETS],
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
                self.term_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.term_cnt += 1;
                return;
            }
            let legal = cur.legal_mask(to_play);
            if legal == 0 {
                let eff = apply_moon_scoring(cur.penalties);
                self.term_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.term_cnt += 1;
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
            self.term_sum += utility_for_seat(eff, root_seat, mctx) as i64;
            self.term_cnt += 1;
            return;
        }

        // Step 2: Advance opponents on Trick 2 until it is root_seat's turn
        while cur.to_play() != root_seat {
            let to_play = cur.to_play();
            if cur.hands[to_play as usize] == 0 {
                let eff = apply_moon_scoring(cur.penalties);
                self.term_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.term_cnt += 1;
                return;
            }
            let legal = cur.legal_mask(to_play);
            if legal == 0 {
                let eff = apply_moon_scoring(cur.penalties);
                self.term_sum += utility_for_seat(eff, root_seat, mctx) as i64;
                self.term_cnt += 1;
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
            self.term_sum += utility_for_seat(eff, root_seat, mctx) as i64;
            self.term_cnt += 1;
            return;
        }

        let pol_bit = choose_policy_card(&cur, root_seat, legal_t2, mctx);

        // Classify Trick-2 public observation bucket & compute 4 world-adaptive tactical arms
        let (obs, arms) = if cur.trick_len == 0 {
            let obs = usize::from(cur.hearts_broken);
            (obs, tactical_lead_arms(&cur, root_seat, legal_t2, pol_bit))
        } else if (cur.hands[root_seat as usize] & SUIT_MASKS[cur.trick_lead_suit as usize]) == 0 {
            let obs = classify_slough_bucket(&cur, root_seat, legal_t2, mctx);
            let allow_feed_moon_win = obs == 4
                && mctx
                    .moon_threat_opponent
                    .is_some_and(|sh| shooter_moon_clinches_for_seat(mctx, sh, root_seat));
            (
                obs,
                tactical_slough_arms(
                    &cur,
                    root_seat,
                    legal_t2,
                    pol_bit,
                    obs == 4,
                    allow_feed_moon_win,
                ),
            )
        } else {
            let fobs = if cur.trick_pts > 0 || cur.trick_lead_suit == 3 {
                2
            } else if cur.trick_len == 3 {
                1
            } else {
                0
            };
            (6 + fobs, tactical_follow_arms(&cur, legal_t2, pol_bit))
        };

        // Deduplicate the 4 tactical-arm card choices via equivalence classes.
        // If all 4 arms collapse to the SAME equivalence class, route this non-informative
        // single-choice world to `term_sum`/`term_cnt` so `bucket_cnt` stays strictly informative!
        let reps_t2 = root_equivalence_reps(legal_t2, &cur);
        let rep0 = reps_t2[arms[0] as usize];
        if arms[1..].iter().all(|&b| reps_t2[b as usize] == rep0) {
            *nodes += 1;
            let (next, _) = cur.play_card(root_seat, rep0);
            let v = rollout_to_round_end(&next, root_seat, mctx, nodes);
            self.term_sum += v as i64;
            self.term_cnt += 1;
            return;
        }

        // Per-bucket alternating parity guarantees |c0 - c1| <= 1 inside every bucket
        let half = (self.bucket_cnt[obs][0] + self.bucket_cnt[obs][1]) & 1;

        let mut rep_vals = [None::<i32>; 52];

        for (a_idx, &bit) in arms.iter().enumerate() {
            let rep = reps_t2[bit as usize];
            let u = if let Some(v) = rep_vals[rep as usize] {
                v
            } else {
                *nodes += 1;
                let (next, _) = cur.play_card(root_seat, rep);
                let v = rollout_to_round_end(&next, root_seat, mctx, nodes);
                rep_vals[rep as usize] = Some(v);
                v
            };
            self.bucket_arm_sum[obs][half][a_idx] += u as i64;
        }
        self.bucket_cnt[obs][half] += 1;
    }

    fn finalize_avg(&self) -> i32 {
        let mut total_val: i64 = self.term_sum;
        let mut total_cnt: i64 = self.term_cnt as i64;

        for obs in 0..NUM_IS_BUCKETS {
            let c0 = self.bucket_cnt[obs][0];
            let c1 = self.bucket_cnt[obs][1];
            let cnt = c0 + c1;
            if cnt == 0 {
                continue;
            }
            total_cnt += cnt as i64;
            let pol_sum = self.bucket_arm_sum[obs][0][0] + self.bucket_arm_sum[obs][1][0];
            if c0 >= 8 && c1 >= 8 {
                let mut best0_arm = 0usize;
                let mut best0_score = self.bucket_arm_sum[obs][0][0];
                let mut best0_eval1 = self.bucket_arm_sum[obs][1][0];

                let mut best1_arm = 0usize;
                let mut best1_score = self.bucket_arm_sum[obs][1][0];
                let mut best1_eval0 = self.bucket_arm_sum[obs][0][0];

                for a in 1..NUM_IS_ARMS {
                    let s0 = self.bucket_arm_sum[obs][0][a];
                    let s1 = self.bucket_arm_sum[obs][1][a];
                    if s0 > best0_score {
                        best0_score = s0;
                        best0_eval1 = s1;
                        best0_arm = a;
                    }
                    if s1 > best1_score {
                        best1_score = s1;
                        best1_eval0 = s0;
                        best1_arm = a;
                    }
                }

                // Exact unweighted natural CRN sum + decision-theoretic floor V* >= V^pol
                // + Empirical-Bayes shrinkage
                let de_sum = best0_eval1 + best1_eval0;
                let gain = (de_sum - pol_sum).max(0);
                let k: i64 = if best0_arm == best1_arm { 16 } else { 36 };
                let cnt_i = cnt as i64;
                let shrunk_gain = (gain * cnt_i) / (cnt_i + k);
                total_val += pol_sum + shrunk_gain;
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

    // Warm up the one-time MET OnceLock BEFORE starting the per-move wall-clock timer so table
    // init never eats into the very first match-round move's endgame or Stage-1 think budget.
    let mctx = MatchEvalContext::from_ctx(ctx);
    warm_up_met(&mctx);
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
        let eg_limit_val;
        let eg_limit = if !deterministic {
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
            let dl = match ext_deadline {
                Some(ext) => Some(ext.min(eg_dl)),
                None => Some(eg_dl),
            };
            eg_limit_val = DecisionLimit {
                deadline: dl,
                cancel,
            };
            Some(&eg_limit_val)
        } else {
            limit
        };

        if let Some(eg) = EndgameSolver::solve_pimc(legal, ctx, eg_limit) {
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
    // Compute Stage-1's deadline from `Instant::now()` AFTER any endgame attempt, with a
    // guaranteed minimum fallback budget (>= 15ms and >= 16 rollout worlds unless external
    // `limit` expires/cancels) so Stage 1 NEVER runs 0 worlds!
    let now = Instant::now();
    let world_count = pimc_world_count(ctx);
    let min_fallback_worlds = if tried_endgame {
        world_count.min(16)
    } else {
        1
    };
    let stage1_ms = if tried_endgame {
        let elapsed_so_far = start.elapsed().as_millis().min(u32::MAX as u128) as u32;
        cap_ms.saturating_sub(elapsed_so_far).max(15)
    } else {
        cap_ms
    };
    let cap_deadline = if deterministic {
        None
    } else {
        Some(now + std::time::Duration::from_millis(stage1_ms as u64))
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
            && let Some(cap_dl) = cap_deadline
            && Instant::now() >= cap_dl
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
    let refine_worlds = pimc_refine_world_count(ctx);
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
        let base_gap = match ctx.difficulty {
            BotDifficulty::SearchLookahead => 260,
            _ => 250,
        };
        let close_gap = if !mctx.is_match_round() {
            base_gap
        } else {
            let scaled = (base_gap * bp_per_pt) / 100;
            let min_gap = if mctx.bust_relevant { 550 } else { 80 };
            scaled.clamp(min_gap, 2_500)
        };
        let mut shortlist_reps: Vec<usize> = Vec::with_capacity(3);
        let mut shortlist_pub_reps: Vec<u8> = Vec::with_capacity(3);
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
            if shortlist_reps.len() == 3 {
                break;
            }
        }

        if shortlist_reps.len() >= 2 {
            let use_tactical_is = matches!(ctx.difficulty, BotDifficulty::SearchLookahead);
            let mut s2_worlds = 0usize;

            if use_tactical_is {
                let mut accs: Vec<InfoSet2TrickAcc> = (0..shortlist_reps.len())
                    .map(|_| InfoSet2TrickAcc::new())
                    .collect();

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
                        let (next_state, _) = root_state.play_card(root_seat, legal_bits[idx]);
                        accs[pos].evaluate_world(
                            &next_state,
                            root_seat,
                            &mctx,
                            &mut nodes_searched,
                        );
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
                        let s2_avg = accs[pos].finalize_avg();
                        // Combine Stage-1 (1-ply CRN) and Stage-2 (Tactical-Arm Information-Set
                        // 2-trick CRN) with exact 1x natural world-count weighting.
                        let s1_n = world_counts[rep_idx] as i64;
                        let combined_base =
                            ((score_sums[rep_idx] + (s2_avg as i64) * s2_n) / (s1_n + s2_n)) as i32;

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
                // 2x as many CRN worlds as 4-arm lookahead at lower latency and strictly lower variance.
                let mut s2_sums = vec![0i64; shortlist_reps.len()];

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
                        let (next_state, _) = root_state.play_card(root_seat, legal_bits[idx]);
                        let v = rollout_to_round_end(
                            &next_state,
                            root_seat,
                            &mctx,
                            &mut nodes_searched,
                        );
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

/// Fast bitmask opponent pass heuristic: returns a 3-bit mask of the 3 cards an opponent
/// would typically pass from a 13-card hand (~60ns, zero heap allocations).
/// Direction-aware (`Left`/`Right`/`Across`), counts LOW spade guards (`< Q♠`), penalizes
/// doubleton minor honors (`A♦ 5♦`), checks complete voiding of 2/3-card minor suits (`115`/`135`),
/// and detects monster moon hands (8+ top honors + boss heart) to keep winners and pass losers.
#[inline]
fn fast_bitmask_pass(hand: u64, direction: PassingDirection) -> u64 {
    let mut suit_cnt = [0i32; 4];
    for (s, &sm) in SUIT_MASKS.iter().enumerate() {
        suit_cnt[s] = (hand & sm).count_ones() as i32;
    }

    // Basic moon-pass detection: 8+ top honors (A/K/Q across all suits) + A♥ with heart depth
    const TOP_HONORS_MASK: u64 =
        (0x1C00u64) | (0x1C00u64 << 13) | (0x1C00u64 << 26) | (0x1C00u64 << 39);
    const ACE_OF_HEARTS_MASK: u64 = 1u64 << (3 * 13 + 12);
    const KING_OF_HEARTS_MASK: u64 = 1u64 << (3 * 13 + 11);
    let top_honors = (hand & TOP_HONORS_MASK).count_ones();
    let has_boss_heart_support = (hand & ACE_OF_HEARTS_MASK) != 0
        && (suit_cnt[3] >= 4 || ((hand & KING_OF_HEARTS_MASK) != 0 && suit_cnt[3] >= 3));
    if top_honors >= 8 && has_boss_heart_support {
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
    let safe_qs = low_spade_guards >= 4;
    let safe_high_spade = low_spade_guards >= 3;

    // Direction-aware spade guard nuance (aligned with `pass.rs`):
    // - Passing Left: keeping 3-guard Q♠ is preferred over passing it to Left (who acts after us),
    //   while unguarded A♠/K♠ (<= 2 guards) are riskier to hold.
    // - Passing Right: passing 3-guard Q♠ to Right (who acts before us) is safer than keeping it,
    //   while guarded A♠/K♠ are slightly safer to hold.
    let (qs_dir_adj, hi_spade_dir_adj) = match direction {
        PassingDirection::Left => (if low_spade_guards == 3 { -6i32 } else { 4i32 }, 4i32),
        PassingDirection::Right => (if low_spade_guards == 3 { 6i32 } else { 2i32 }, -2i32),
        PassingDirection::Across | PassingDirection::Hold => (0, 0),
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
            if safe_qs { 40 } else { 132 + qs_dir_adj }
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
/// Ensures Safe pass alternatives that dump hearts/honors roll out as Safe (`None`), while true
/// Moon pass alternatives roll out as Moon iff the resulting 13-card hand actually supports it.
#[inline]
fn post_pass_hand_supports_moon(hand: u64, mctx: &MatchEvalContext, seat: u8) -> bool {
    const ACE_H: u64 = 1u64 << (3 * 13 + 12);
    const KING_H: u64 = 1u64 << (3 * 13 + 11);
    const QUEEN_H: u64 = 1u64 << (3 * 13 + 10);

    let hearts = hand & HEARTS_MASK;
    let heart_cnt = hearts.count_ones();
    if heart_cnt < 3 {
        return false;
    }
    let has_boss_heart = (hearts & ACE_H) != 0
        || ((hearts & KING_H) != 0 && (hearts & QUEEN_H) != 0 && heart_cnt >= 4);
    if !has_boss_heart {
        return false;
    }

    let mut top_winners = 0u32;
    let mut losers = 0u32;
    for (suit, &sm) in SUIT_MASKS.iter().enumerate() {
        let s = (hand & sm) >> (suit * 13);
        if s == 0 {
            continue;
        }
        let cnt = s.count_ones();
        let mut suit_top = 0u32;
        let mut holes = 0u32;
        let mut r = 12i32;
        while r >= 0 {
            if (s & (1u64 << r)) != 0 {
                if holes == 0 || (holes == 1 && cnt >= 3) {
                    suit_top += 1;
                } else {
                    break;
                }
            } else {
                holes += 1;
                if holes >= 2 {
                    break;
                }
            }
            r -= 1;
        }
        top_winners += suit_top;
        // Long suit (>= 5) headed by A-K runs out opponents after ~4 tricks
        let run_winners = if cnt >= 5 && (s & (1u64 << 12)) != 0 && (s & (1u64 << 11)) != 0 {
            suit_top.max(cnt.saturating_sub(1))
        } else {
            suit_top
        };
        losers += cnt.saturating_sub(run_winners);
    }

    let trailing_by_over_15 = if mctx.is_match_round() {
        let min_s = mctx.base_scores.into_iter().min().unwrap_or(0);
        mctx.base_scores[seat as usize].saturating_sub(min_s) > 15
    } else {
        false
    };

    (top_winners >= 8 && losers <= 3)
        || (top_winners >= 7 && losers <= 2)
        || (trailing_by_over_15 && top_winners >= 7 && losers <= 3)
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
    const PASS_PIMC_CAP_MS: u64 = 40;
    #[cfg(not(target_arch = "wasm32"))]
    const PASS_PIMC_CAP_MS: u64 = 80;

    let deadline = if deterministic {
        limit.and_then(|l| l.deadline)
    } else {
        let cap_dl = Instant::now() + std::time::Duration::from_millis(PASS_PIMC_CAP_MS);
        match limit.and_then(|l| l.deadline) {
            Some(ext) => Some(ext.min(cap_dl)),
            None => Some(cap_dl),
        }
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
            opp_passes[k] = fast_bitmask_pass(dealt[opp_seats[k]], pass_dir);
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

        let mut cand_mctx = mctx;
        cand_mctx.self_moon_seat =
            post_pass_hand_supports_moon(hands[our_seat], &mctx, our_seat_u8)
                .then_some(our_seat_u8);
        rollout_to_round_end(&state, our_seat_u8, &cand_mctx, nodes)
    };

    // Stage 1: evaluate all <= 16 candidates on the exact same CRN deals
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

        let base_hands = sample_post_pass_base(&mut rng, &mut unseen);
        for (cidx, &(_, cand_mask, _)) in valid.iter().enumerate() {
            let u = eval_cand_on_base(base_hands, cand_mask, &mut nodes);
            sums[cidx] += u as i64;
            counts[cidx] += 1;
        }
        s1_done += 1;
    }

    // Min-world guard: never decide from fewer than `min(stage1_worlds, 16)` worlds
    if s1_done < stage1_worlds.min(16) {
        return None;
    }

    // Calibrated PassPlanner score-delta prior (scaled proportionally on match rounds so
    // non-MET heuristic scores never drown out compressed MET equity when trailing)
    let best_planner_score = valid.iter().map(|&(_, _, s)| s).max().unwrap_or(0);
    let pass_prior_cap = if !mctx.is_match_round() {
        60i32
    } else {
        ((60 * bp_per_pt) / 100).clamp(10, 200)
    };
    let priors: Vec<i32> = valid
        .iter()
        .map(|&(_, _, pscore)| {
            let delta = pscore.saturating_sub(best_planner_score) as i64;
            let scaled = if !mctx.is_match_round() {
                delta / 80
            } else {
                (delta * (bp_per_pt as i64)) / 8_000
            };
            (scaled as i32).clamp(-pass_prior_cap, 0)
        })
        .collect();

    let scale_pass_gap = |base_gap: i32| -> i32 {
        if !mctx.is_match_round() {
            return base_gap;
        }
        let scaled = (base_gap * bp_per_pt) / 100;
        let floor = if mctx.bust_relevant {
            (base_gap * 2).min(450)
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

    let run_crn_stage = |finalists: &[usize],
                         worlds: usize,
                         rng: &mut SmallRng,
                         unseen: &mut [u8; 39],
                         sums: &mut [i64],
                         counts: &mut [usize],
                         nodes: &mut usize|
     -> usize {
        let mut done = 0usize;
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
            for &cidx in finalists {
                let u = eval_cand_on_base(base_hands, valid[cidx].1, nodes);
                sums[cidx] += u as i64;
                counts[cidx] += 1;
            }
            done += 1;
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
    fn double_estimator_eliminates_winners_curse_and_recovers_signal() {
        // Test 1: Pure zero-mean noise across 4 tactical arms (true mean = -200 cp).
        // Naive max over 4 noisy arms suffers positive winner's curse; Tactical-Arm Double Estimator
        // with `pol_sum` floor + EB shrinkage stays tightly anchored to true_mean (and >= pol_sum).
        let mut rng = SmallRng::seed_from_u64(0x1234_5678_9ABC_DEF0);
        let trials = 200usize;
        let worlds = 64usize;
        let true_mean = -200i64;
        let mut naive_sum = 0i64;
        let mut double_sum = 0i64;

        for _ in 0..trials {
            let mut acc = InfoSet2TrickAcc::new();
            for _ in 0..worlds {
                let half = (acc.bucket_cnt[0][0] + acc.bucket_cnt[0][1]) & 1;
                acc.bucket_cnt[0][half] += 1;
                for slot in acc.bucket_arm_sum[0][half].iter_mut() {
                    let noise: i64 = rng.gen_range(-300..=300);
                    *slot += true_mean + noise;
                }
            }
            let pol_avg =
                (acc.bucket_arm_sum[0][0][0] + acc.bucket_arm_sum[0][1][0]) / (worlds as i64);
            let double_est = acc.finalize_avg() as i64;
            assert!(
                double_est >= pol_avg,
                "decision-theoretic floor must guarantee finalize_avg ({double_est}) >= pol_avg ({pol_avg})"
            );
            double_sum += double_est;

            let mut best_naive = acc.bucket_arm_sum[0][0][0] + acc.bucket_arm_sum[0][1][0];
            for a in 1..NUM_IS_ARMS {
                let s = acc.bucket_arm_sum[0][0][a] + acc.bucket_arm_sum[0][1][a];
                if s > best_naive {
                    best_naive = s;
                }
            }
            naive_sum += best_naive / (worlds as i64);
        }

        let avg_naive = naive_sum / (trials as i64);
        let avg_double = double_sum / (trials as i64);
        let naive_bias = avg_naive - true_mean;
        let double_bias = (avg_double - true_mean).abs();
        assert!(
            naive_bias > 15,
            "expected naive max to exhibit positive winner's curse bias, got {naive_bias}"
        );
        assert!(
            double_bias < 15,
            "Shrunk Double Estimator must keep bias small (got avg={avg_double}, true={true_mean}, bias={double_bias})"
        );

        // Test 2: Genuine +250 cp superior arm (arm 2) is recovered with EB shrinkage cnt/(cnt+16)
        let mut acc = InfoSet2TrickAcc::new();
        for _ in 0..64usize {
            let half = (acc.bucket_cnt[0][0] + acc.bucket_cnt[0][1]) & 1;
            acc.bucket_cnt[0][half] += 1;
            for (a, slot) in acc.bucket_arm_sum[0][half].iter_mut().enumerate() {
                let v = if a == 2 { 50 } else { -200 };
                *slot += v;
            }
        }
        // pol_sum = -12800, gain = +16000, shrunk = 16000 * 64 / 80 = 12800 -> total = 0 -> avg = 0
        assert_eq!(acc.finalize_avg(), 0);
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
        let pass1 = fast_bitmask_pass(dangerous_spades, PassingDirection::Left);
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
        let pass2 = fast_bitmask_pass(guarded_qs, PassingDirection::Left);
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
        let pass3 = fast_bitmask_pass(void_diamonds, PassingDirection::Left);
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
            let p = fast_bitmask_pass(h, PassingDirection::Left);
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
    fn r4_infoset_per_bucket_parity_exact_crn_and_pol_floor_asymmetric() {
        // 1. Exact CRN sum when a0 == a1 == pol, even with odd total count (c0 = 11, c1 = 10):
        let mut acc = InfoSet2TrickAcc::new();
        for i in 0..21usize {
            let half = (acc.bucket_cnt[0][0] + acc.bucket_cnt[0][1]) & 1;
            acc.bucket_cnt[0][half] += 1;
            // Make half 0 and half 1 have VERY different base levels to catch any c0/c1 scaling distortion!
            let base = if half == 0 { -100i64 } else { -400i64 };
            let pol_v = base + (i as i64);
            acc.bucket_arm_sum[0][half][0] += pol_v;
            acc.bucket_arm_sum[0][half][1] += pol_v - 50;
            acc.bucket_arm_sum[0][half][2] += pol_v - 80;
            acc.bucket_arm_sum[0][half][3] += pol_v - 120;
        }
        assert_eq!(acc.bucket_cnt[0][0], 11);
        assert_eq!(acc.bucket_cnt[0][1], 10);
        let expected_pol_avg =
            ((acc.bucket_arm_sum[0][0][0] + acc.bucket_arm_sum[0][1][0]) / 21) as i32;
        assert_eq!(
            acc.finalize_avg(),
            expected_pol_avg,
            "when a0 == a1 == pol, finalize_avg must equal exact pol_sum / cnt with zero parity distortion"
        );

        // 2. Minimum threshold c0 >= 8 && c1 >= 8: with 15 worlds (c0=8, c1=7), must return pure pol_sum!
        let mut acc_small = InfoSet2TrickAcc::new();
        for _ in 0..15usize {
            let half = (acc_small.bucket_cnt[1][0] + acc_small.bucket_cnt[1][1]) & 1;
            acc_small.bucket_cnt[1][half] += 1;
            acc_small.bucket_arm_sum[1][half][0] += -300;
            acc_small.bucket_arm_sum[1][half][1] += 0; // huge gain, but c1 = 7 < 8!
        }
        assert_eq!(acc_small.bucket_cnt[1], [8, 7]);
        assert_eq!(
            acc_small.finalize_avg(),
            -300,
            "buckets with c1 < 8 must fall back strictly to pol_sum"
        );

        // 3. EB shrinkage: agree (k=16) vs disagree (k=36)
        let mut acc_agree = InfoSet2TrickAcc::new();
        let mut acc_disagree = InfoSet2TrickAcc::new();
        for _ in 0..32usize {
            let h = (acc_agree.bucket_cnt[0][0] + acc_agree.bucket_cnt[0][1]) & 1;
            acc_agree.bucket_cnt[0][h] += 1;
            acc_agree.bucket_arm_sum[0][h][0] += -200;
            acc_agree.bucket_arm_sum[0][h][1] += 0; // arm 1 wins both halves (+200/world)
            acc_agree.bucket_arm_sum[0][h][2] += -250;
            acc_agree.bucket_arm_sum[0][h][3] += -250;

            acc_disagree.bucket_cnt[0][h] += 1;
            acc_disagree.bucket_arm_sum[0][h][0] += -200;
            // Half 0 prefers arm 1 (eval1 = 0), Half 1 prefers arm 2 (eval0 = 0) -> same de_sum, disagree!
            acc_disagree.bucket_arm_sum[0][h][1] += if h == 0 { 10 } else { 0 };
            acc_disagree.bucket_arm_sum[0][h][2] += if h == 0 { 0 } else { 10 };
            acc_disagree.bucket_arm_sum[0][h][3] += -250;
        }
        // agree: pol = -6400, gain = 6400, shrunk = 6400*32/48 = 4266 -> (-6400+4266)/32 = -66
        // disagree: pol = -6400, gain = 6400, shrunk = 6400*32/68 = 3011 -> (-6400+3011)/32 = -105
        assert_eq!(acc_agree.finalize_avg(), -66);
        assert_eq!(acc_disagree.finalize_avg(), -105);
        assert!(acc_agree.finalize_avg() > acc_disagree.finalize_avg());

        // 4. Realistic asymmetric arms: Policy strong (-100), other arms worse (-140, -180, -220)
        //    with heavy noise (±350 cp). Every single trial must satisfy finalize_avg >= pol_avg
        //    (ZERO negative bias!).
        let mut rng = SmallRng::seed_from_u64(0xDEAD_BEEF_1234_5678);
        let trials = 200usize;
        let worlds = 64usize;
        let means = [-100i64, -140, -180, -220];
        let mut pol_total = 0i64;
        let mut est_total = 0i64;
        for _ in 0..trials {
            let mut a = InfoSet2TrickAcc::new();
            for _ in 0..worlds {
                let half = (a.bucket_cnt[2][0] + a.bucket_cnt[2][1]) & 1;
                a.bucket_cnt[2][half] += 1;
                for (arm, &mu) in means.iter().enumerate() {
                    let noise: i64 = rng.gen_range(-350..=350);
                    a.bucket_arm_sum[2][half][arm] += mu + noise;
                }
            }
            let pol_avg =
                ((a.bucket_arm_sum[2][0][0] + a.bucket_arm_sum[2][1][0]) / (worlds as i64)) as i32;
            let est = a.finalize_avg();
            assert!(
                est >= pol_avg,
                "asymmetric pol-strong trial must never dip below pol_avg ({est} < {pol_avg})"
            );
            pol_total += pol_avg as i64;
            est_total += est as i64;
        }
        let avg_diff = (est_total - pol_total) as f64 / (trials as f64);
        assert!(
            (0.0..=15.0).contains(&avg_diff),
            "asymmetric pol-strong bias must be >= 0 and tightly bounded, got {avg_diff:.2}"
        );
    }

    #[test]
    fn r4_tactical_arm_dedup_and_per_bucket_parity_in_evaluate_world() {
        // Construct a post-Trick-1 state where North wins Trick 1 and leads Trick 2 holding
        // adjacent equivalent cards (6♣, 7♣, 8♣) + 2♦. Verify evaluate_world populates Lead bucket
        // with alternating per-bucket parity (|c0 - c1| <= 1) and deduplicates identical arm reps.
        let mctx = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
        };
        let st_lead = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Diamonds),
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
        let mut acc = InfoSet2TrickAcc::new();
        let mut nodes = 0usize;
        for _ in 0..17 {
            acc.evaluate_world(&st_lead, 0, &mctx, &mut nodes);
        }
        assert_eq!(acc.bucket_cnt[1][0], 9);
        assert_eq!(acc.bucket_cnt[1][1], 8);
        assert!(
            acc.bucket_cnt[1][0].abs_diff(acc.bucket_cnt[1][1]) <= 1,
            "per-bucket parity must enforce |c0 - c1| <= 1"
        );
        // Verify tactical arms always produce legal cards
        let legal = st_lead.legal_mask(0);
        let pol = choose_policy_card(&st_lead, 0, legal, &mctx);
        for &arm_bit in &tactical_lead_arms(&st_lead, 0, legal, pol) {
            assert_ne!(legal & (1u64 << arm_bit), 0);
        }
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
    fn r5_slough_is_buckets_and_stopper_preserving_arm3() {
        let mctx_leader = MatchEvalContext {
            base_scores: [50, 10, 40, 45],
            min_player: 1,
            has_strict_leader: true,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
        };

        let base_trick = [
            (1, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
            (2, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
            (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
            (0, 0),
        ];

        // Bucket 2: normal slough, no penalties in hand
        let st_b2 = BitState {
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
            trick_winner: 1, // East (strict leader, NOT a moon threat)
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0], // Moon dead
            known_voids: [0; 4],
        };
        assert_eq!(
            classify_slough_bucket(&st_b2, 0, st_b2.legal_mask(0), &mctx_leader),
            2
        );

        // Bucket 3: normal/leader slough, has penalties in hand
        let mut st_b3 = st_b2;
        st_b3.hands[0] |= 1u64 << card_to_bit(Card::new(Rank::Five, Suit::Hearts));
        assert_eq!(
            classify_slough_bucket(&st_b3, 0, st_b3.legal_mask(0), &mctx_leader),
            3
        );

        // Bucket 4: `avoid_feed_moon` (East sole shooter at 10 pts is winning)
        let mut st_b4 = st_b3;
        st_b4.penalties = [0, 10, 0, 0];
        assert_eq!(
            classify_slough_bucket(&st_b4, 0, st_b4.legal_mask(0), &mctx_leader),
            4
        );
        // Under bucket 4 (`avoid_feed_moon == true`), Arm 3 (`ProtectStoppersAndVoid`) must use
        // `lowest_danger_across_suits` and keep A♦ (discarding 3♦)!
        let legal_b4 = st_b4.legal_mask(0);
        let pol_b4 = choose_policy_card(&st_b4, 0, legal_b4, &mctx_leader);
        let arms_b4 = tactical_slough_arms(&st_b4, 0, legal_b4, pol_b4, true, false);
        assert_eq!(
            arms_b4[3],
            card_to_bit(Card::new(Rank::Three, Suit::Diamonds)),
            "Arm 3 under avoid_feed_moon must preserve A♦ stopper and pick 3♦"
        );

        // Bucket 5: moon-kill slough (East sole shooter already played, South fellow defender winning!)
        let mut st_b5 = st_b4;
        st_b5.trick_cards = [
            (1, card_to_bit(Card::new(Rank::Two, Suit::Clubs))),
            (2, card_to_bit(Card::new(Rank::Ace, Suit::Clubs))),
            (3, card_to_bit(Card::new(Rank::Three, Suit::Clubs))),
            (0, 0),
        ];
        st_b5.trick_winner = 2; // Fellow defender South winning!
        assert_eq!(
            classify_slough_bucket(&st_b5, 0, st_b5.legal_mask(0), &mctx_leader),
            5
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
        assert_eq!(
            classify_slough_bucket(&st_kill_2nd, 0, st_kill_2nd.legal_mask(0), &mctx_plain),
            5,
            "bucket classification must agree this is a moon-kill slough (bucket 5)"
        );
    }

    #[test]
    fn r6_infoset_identical_arm_term_routing_and_bucket4_arm3_dedup() {
        let mctx_plain = MatchEvalContext {
            base_scores: [10, 10, 10, 10],
            min_player: 0,
            has_strict_leader: false,
            bust_relevant: false,
            moon_threat_opponent: None,
            self_moon_seat: None,
        };

        // 1. Identical-arm routing: North has a single forced card on Trick 2 -> all 4 arms map
        //    to the exact same equivalence rep -> MUST route to `term_sum`/`term_cnt`, leaving
        //    every `bucket_cnt` at 0!
        let st_forced_t2 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (0, card_to_bit(Card::new(Rank::Ten, Suit::Diamonds))),
                (0, 0),
                (0, 0),
                (0, 0),
            ],
            trick_len: 1,
            trick_leader: 0,
            trick_lead_suit: 1,
            trick_winner: 0,
            trick_win_rank: 8,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [1, 1, 0, 0],
            known_voids: [0; 4],
        };
        // Give East, South, West diamonds to finish Trick 1 cleanly so East wins and leads A♣ ->
        // North is forced to follow single club 2♣ on Trick 2!
        let mut st_t1 = st_forced_t2;
        st_t1.hands[1] |= 1u64 << card_to_bit(Card::new(Rank::Ace, Suit::Diamonds));
        st_t1.hands[2] |= 1u64 << card_to_bit(Card::new(Rank::Two, Suit::Diamonds));
        st_t1.hands[3] |= 1u64 << card_to_bit(Card::new(Rank::Three, Suit::Diamonds));

        let mut acc = InfoSet2TrickAcc::new();
        let mut nodes = 0usize;
        acc.evaluate_world(&st_t1, 0, &mctx_plain, &mut nodes);
        assert_eq!(
            acc.term_cnt, 1,
            "identical-arm Trick 2 must route to term_cnt"
        );
        let total_bucket_cnt: usize = acc.bucket_cnt.iter().map(|c| c[0] + c[1]).sum();
        assert_eq!(
            total_bucket_cnt, 0,
            "identical-arm Trick 2 must not inflate bucket_cnt"
        );

        // 2. Bucket 4 (`avoid_feed_moon`) Arm 3 distinct from Arm 0:
        //    North holds `{A♦, 6♦, 2♣, 3♣, 4♣, 5♥}` (2 diamonds vs 3 clubs).
        //    Arm 0 (`pol_bit`) discards lowest-danger `2♣`, while Arm 3 discards `6♦` (short-suit
        //    voiding in Diamonds while preserving A♦ stopper!).
        let st_b4 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Hearts),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Nine, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Hearts),
                ]),
            ],
            trick_cards: [
                (1, card_to_bit(Card::new(Rank::Ace, Suit::Spades))),
                (2, card_to_bit(Card::new(Rank::Two, Suit::Spades))),
                (3, card_to_bit(Card::new(Rank::Three, Suit::Spades))),
                (0, 0),
            ],
            trick_len: 3,
            trick_leader: 1,
            trick_lead_suit: 2,
            trick_winner: 1, // East (shooter at 10 pts) winning!
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 10, 0, 0],
            known_voids: [0; 4],
        };
        let leg = st_b4.legal_mask(0);
        let pol = choose_policy_card(&st_b4, 0, leg, &mctx_plain);
        let arms = tactical_slough_arms(&st_b4, 0, leg, pol, true, false);
        assert_eq!(arms[0], card_to_bit(Card::new(Rank::Two, Suit::Clubs)));
        assert_eq!(
            arms[3],
            card_to_bit(Card::new(Rank::Six, Suit::Diamonds)),
            "Bucket 4 Arm 3 must test distinct short-suit voiding (6♦) while keeping A♦ stopper"
        );
        assert_ne!(arms[0], arms[3]);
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
        let mp = fast_bitmask_pass(moon_hand, PassingDirection::Left);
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

        // 5. Bucket-4 (`avoid_feed_moon`) Arm 1 stays penalty-safe unless allow_feed_moon_win
        let st_arm1 = BitState {
            hands: [
                cards_to_mask(&[
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Six, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Diamonds),
                ]),
                cards_to_mask(&[
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Diamonds),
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
            trick_winner: 1, // East shooter winning
            trick_win_rank: 12,
            trick_pts: 0,
            hearts_broken: true,
            is_first_trick: false,
            penalties: [0, 12, 0, 0],
            known_voids: [0; 4],
        };
        let leg1 = st_arm1.legal_mask(0);
        let pol1 = choose_policy_card(&st_arm1, 0, leg1, &mctx_plain);
        let arms_safe = tactical_slough_arms(&st_arm1, 0, leg1, pol1, true, false);
        assert!(
            (PENALTY_MASK & (1u64 << arms_safe[1])) == 0,
            "Bucket-4 Arm 1 must NOT dump Q♠/hearts onto moon shooter when not clinching match"
        );
        let arms_clinch = tactical_slough_arms(&st_arm1, 0, leg1, pol1, true, true);
        assert_eq!(
            arms_clinch[1], QUEEN_OF_SPADES_BIT,
            "Bucket-4 Arm 1 may feed Q♠ when shooter's moon clinches our match win"
        );

        // 6. MET-aware sloughing: sole leader feeds bust_target at 99 (98+1) immediately (even before A♠!),
        //    and 2nd-seat kingmaker check avoids dumping Q♠ onto 92-pt opp winning with A♣!
        let mctx_bust_target = MatchEvalContext {
            base_scores: [50, 98, 75, 80],
            min_player: 0,
            has_strict_leader: true,
            bust_relevant: true,
            moon_threat_opponent: None,
            self_moon_seat: None,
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
}
