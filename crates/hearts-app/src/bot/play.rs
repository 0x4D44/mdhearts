use super::{
    BotContext, BotStyle, DecisionLimit, ScoreSnapshot, card_sort_key, determine_style,
    opponent_moon_threat, snapshot_scores,
};
use crate::debug::debug_enabled;
use hearts_core::model::card::Card;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::suit::Suit;
use std::cmp::Ordering;
use std::sync::OnceLock;

/// Legacy telemetry struct kept for compatibility with `search.rs` and `telemetry.rs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MixHintBiasStats {
    pub snnh_feed_bonus_hits: u32,
    pub snnh_capture_guard_hits: u32,
    pub shsh_feed_bonus_hits: u32,
    pub shsh_capture_guard_hits: u32,
}

pub(crate) fn take_hard_nudge_hits() -> usize {
    0
}

pub(crate) fn take_mix_hint_bias_stats() -> Option<MixHintBiasStats> {
    None
}

#[allow(dead_code)]
pub(crate) fn take_hard_nudge_trace_summary() -> Option<Vec<(String, usize)>> {
    None
}

pub struct PlayPlanner;

impl PlayPlanner {
    pub fn choose(legal: &[Card], ctx: &BotContext<'_>) -> Option<Card> {
        Self::choose_with_limit(legal, ctx, None)
    }

    pub fn choose_with_limit(
        legal: &[Card],
        ctx: &BotContext<'_>,
        limit: Option<&DecisionLimit<'_>>,
    ) -> Option<Card> {
        if legal.is_empty() {
            return None;
        }
        if let Some(limit) = limit
            && limit.expired()
        {
            return None;
        }

        let style = determine_style(ctx);
        let info = PublicTrickInfo::build(ctx);
        let mut best: Option<(Card, i32)> = None;

        for &card in legal {
            if let Some(limit) = limit
                && limit.expired()
            {
                break;
            }
            let score = score_candidate(card, ctx, style, &info);
            match best {
                None => best = Some((card, score)),
                Some((best_card, best_score)) => {
                    if score > best_score
                        || (score == best_score
                            && card_sort_key(card).cmp(&card_sort_key(best_card)) == Ordering::Less)
                    {
                        best = Some((card, score));
                    }
                }
            }
        }

        best.map(|(card, _)| card)
    }

    pub fn explain_candidates(legal: &[Card], ctx: &BotContext<'_>) -> Vec<(Card, i32)> {
        Self::explain_candidates_with_limit(legal, ctx, None)
    }

    pub fn explain_candidates_with_limit(
        legal: &[Card],
        ctx: &BotContext<'_>,
        _limit_ms: Option<u32>,
    ) -> Vec<(Card, i32)> {
        if legal.is_empty() {
            return Vec::new();
        }
        let style = determine_style(ctx);
        let info = PublicTrickInfo::build(ctx);
        let mut out: Vec<(Card, i32)> = legal
            .iter()
            .copied()
            .map(|card| (card, score_candidate(card, ctx, style, &info)))
            .collect();
        out.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| card_sort_key(a.0).cmp(&card_sort_key(b.0)))
        });
        out
    }
}

#[cfg(test)]
pub(crate) fn score_candidate_for_tests(card: Card, ctx: &BotContext<'_>, style: BotStyle) -> i32 {
    let info = PublicTrickInfo::build(ctx);
    score_candidate(card, ctx, style, &info)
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

#[inline]
fn queen_of_spades() -> Card {
    Card::new(Rank::Queen, Suit::Spades)
}

/// Strictly public game state + our own hand + our own pass memory.
/// NEVER inspects `ctx.round.hand(other)` for any opponent.
struct PublicTrickInfo {
    snapshot: ScoreSnapshot,
    moon_threat: Option<PlayerPosition>,
    lead_suit: Option<Suit>,
    table_penalties: u8,
    prov_winner: Option<PlayerPosition>,
    prov_rank: u8,
    seats_after: [PlayerPosition; 3],
    after_count: usize,
    unseen_by_suit: [usize; 4],
    unseen_mask_by_suit: [u16; 4],
    qs_unseen_outside_hand: bool,
    qs_known_holder: Option<PlayerPosition>,
    unseen_hearts_outside_hand: usize,
    my_suit_counts: [usize; 4],
    my_spade_guards: usize,
    my_has_qs: bool,
    my_has_as: bool,
    my_has_ks: bool,
    my_max_heart_rank: u8,
    my_min_rank_by_suit: [u8; 4],
    my_max_rank_by_suit: [u8; 4],
    my_low_card_count: usize,
    cards_left: usize,
}

impl PublicTrickInfo {
    fn build(ctx: &BotContext<'_>) -> Self {
        let snapshot = snapshot_scores(ctx.scores);
        let moon_threat = opponent_moon_threat(ctx);
        let trick = ctx.round.current_trick();
        let lead_suit = trick.lead_suit();
        let plays = trick.plays();

        let table_penalties: u8 = plays.iter().map(|p| p.card.penalty_value()).sum();
        let (prov_winner, prov_rank) = if let Some(lead) = lead_suit {
            plays
                .iter()
                .filter(|p| p.card.suit == lead)
                .max_by_key(|p| p.card.rank.value())
                .map(|p| (Some(p.position), p.card.rank.value()))
                .unwrap_or((None, 0))
        } else {
            (None, 0)
        };

        let after_count = 3usize.saturating_sub(plays.len());
        let mut seats_after = [ctx.seat; 3];
        let mut cur = ctx.seat.next();
        for slot in seats_after.iter_mut().take(after_count) {
            *slot = cur;
            cur = cur.next();
        }

        let hand = ctx.hand();
        let mut my_suit_counts = [0usize; 4];
        let mut my_spade_guards = 0usize;
        let mut my_has_qs = false;
        let mut my_has_as = false;
        let mut my_has_ks = false;
        let mut my_max_heart_rank = 0u8;
        let mut my_min_rank_by_suit = [u8::MAX; 4];
        let mut my_max_rank_by_suit = [0u8; 4];
        let mut my_low_card_count = 0usize;

        for &card in hand.iter() {
            let s_idx = suit_index(card.suit);
            let r = card.rank.value();
            my_suit_counts[s_idx] += 1;
            my_min_rank_by_suit[s_idx] = my_min_rank_by_suit[s_idx].min(r);
            my_max_rank_by_suit[s_idx] = my_max_rank_by_suit[s_idx].max(r);
            if card.rank <= Rank::Five {
                my_low_card_count += 1;
            }
            if card.suit == Suit::Spades {
                match card.rank {
                    Rank::Queen => my_has_qs = true,
                    Rank::Ace => my_has_as = true,
                    Rank::King => my_has_ks = true,
                    _ => my_spade_guards += 1,
                }
            } else if card.suit == Suit::Hearts {
                my_max_heart_rank = my_max_heart_rank.max(r);
            }
        }

        let mut unseen_by_suit = [0usize; 4];
        let mut unseen_mask_by_suit = [0u16; 4];
        for suit in Suit::ALL {
            let s_idx = suit_index(suit);
            for rank in Rank::ORDERED {
                let card = Card::new(rank, suit);
                if ctx.tracker.is_unseen(card) && !hand.contains(card) {
                    unseen_by_suit[s_idx] += 1;
                    unseen_mask_by_suit[s_idx] |= 1u16 << rank.value();
                }
            }
        }

        let qs = queen_of_spades();
        let qs_unseen_outside_hand = ctx.tracker.is_unseen(qs) && !my_has_qs;
        let qs_known_holder = if qs_unseen_outside_hand {
            ctx.tracker.known_holder(ctx.seat, qs)
        } else {
            None
        };
        let unseen_hearts_outside_hand = unseen_by_suit[suit_index(Suit::Hearts)];

        Self {
            snapshot,
            moon_threat,
            lead_suit,
            table_penalties,
            prov_winner,
            prov_rank,
            seats_after,
            after_count,
            unseen_by_suit,
            unseen_mask_by_suit,
            qs_unseen_outside_hand,
            qs_known_holder,
            unseen_hearts_outside_hand,
            my_suit_counts,
            my_spade_guards,
            my_has_qs,
            my_has_as,
            my_has_ks,
            my_max_heart_rank,
            my_min_rank_by_suit,
            my_max_rank_by_suit,
            my_low_card_count,
            cards_left: hand.len(),
        }
    }

    #[inline]
    fn higher_unseen(&self, suit: Suit, rank_val: u8) -> usize {
        let mask = self.unseen_mask_by_suit[suit_index(suit)];
        let high_mask = !((1u16 << (rank_val + 1)) - 1);
        (mask & high_mask).count_ones() as usize
    }

    #[inline]
    fn void_after_us(&self, ctx: &BotContext<'_>, suit: Suit) -> usize {
        self.seats_after[..self.after_count]
            .iter()
            .filter(|&&s| ctx.tracker.is_void(s, suit))
            .count()
    }

    #[inline]
    fn non_void_opponents_total(&self, ctx: &BotContext<'_>, suit: Suit) -> usize {
        PlayerPosition::LOOP
            .iter()
            .filter(|&&s| s != ctx.seat && !ctx.tracker.is_void(s, suit))
            .count()
    }

    #[inline]
    fn void_opponents_total(&self, ctx: &BotContext<'_>, suit: Suit) -> usize {
        3usize.saturating_sub(self.non_void_opponents_total(ctx, suit))
    }

    #[inline]
    fn is_seat_after_us(&self, seat: PlayerPosition) -> bool {
        self.seats_after[..self.after_count].contains(&seat)
    }
}

/// Probability (0..=100) that a card of `suit` with `higher_unseen` higher opponent cards
/// will remain the highest card after `non_void_after` non-void opponents play.
fn prob_win_trick(
    higher_unseen: usize,
    unseen_in_suit: usize,
    non_void_after: usize,
    total_non_void_opponents: usize,
) -> i32 {
    if higher_unseen == 0 || non_void_after == 0 {
        return 100;
    }
    if unseen_in_suit == 0 || higher_unseen >= unseen_in_suit {
        return 8;
    }
    let avg_len = (unseen_in_suit as f64 / total_non_void_opponents.max(1) as f64).clamp(1.0, 5.0);
    let frac_lower = (unseen_in_suit - higher_unseen) as f64 / unseen_in_suit as f64;
    let p = frac_lower.powf(avg_len * non_void_after as f64);
    (p.clamp(0.05, 0.98) * 100.0).round() as i32
}

/// Value of feeding `points` penalty points to an opponent `winner != ctx.seat`.
fn feed_value(
    winner: PlayerPosition,
    points: i32,
    ctx: &BotContext<'_>,
    style: BotStyle,
    info: &PublicTrickInfo,
) -> i32 {
    if points <= 0 {
        return 0;
    }
    if style == BotStyle::AggressiveMoon {
        // Any penalty going to an opponent immediately kills our moon run!
        return -(points * 4_500 + 8_000);
    }
    if let Some(shooter) = info.moon_threat {
        if winner == shooter {
            return -(points * 4_000 + 6_000);
        }
        // Giving even 1 penalty point to someone other than the shooter breaks the moon!
        return points * 1_500 + 8_000;
    }

    let w = weights();
    let mut val = points * w.base_shed_perpen.max(800);

    if style == BotStyle::HuntLeader {
        // We are in 1st place and max_player is near 100: push max_player over 100 to win!
        if winner == info.snapshot.max_player {
            val += points * w.hunt_feed_perpen.max(1_000);
        }
    } else if info.snapshot.has_strict_leader && info.snapshot.min_player != ctx.seat {
        // Target the ACTUAL match leader (`min_player`, lowest score)!
        let my_score = ctx.scores.score(ctx.seat);
        let gap_units = (my_score.saturating_sub(info.snapshot.min_score).min(40) / 10) as i32;
        if winner == info.snapshot.min_player {
            val += points * (450 + gap_units * 150);
        } else if info
            .snapshot
            .max_score
            .saturating_sub(info.snapshot.min_score)
            >= 15
        {
            val -= points * 120;
        }
    }

    if ctx.scores.score(ctx.seat) >= 85 {
        val += points * w.near100_shed_perpen.max(300);
    }

    val
}

/// Value (usually negative, unless mooning or stopping a moon) of capturing `points` ourselves.
fn capture_value(
    points: i32,
    ctx: &BotContext<'_>,
    style: BotStyle,
    info: &PublicTrickInfo,
) -> i32 {
    if style == BotStyle::AggressiveMoon {
        return weights().moon_capture_bonus + points * weights().moon_capture_perpen.max(1_600);
    }

    if let Some(shooter) = info.moon_threat {
        let shooter_pts = ctx.round.penalty_totals()[shooter.index()];
        if points == 0 {
            return 300;
        }
        if points <= 4 {
            // Capturing 1..=4 hearts breaks a 26-point moon run!
            return 18_000 - points * 500;
        }
        if points <= 12 && shooter_pts >= 10 {
            return 10_000 - points * 400;
        }
        if points >= 13 && shooter_pts >= 10 {
            return 4_000;
        }
        return -points * 600;
    }

    if points == 0 {
        return 0;
    }

    let w = weights();
    let my_score = ctx.scores.score(ctx.seat);
    let mut val = -(w.base_capture_penalty.min(3_000) + points * w.base_capture_perpen.max(1_600));

    if my_score >= 85 {
        val -= w.near100_self_capture_base + points * 800;
    }
    if my_score + (points as u32) >= 100 {
        val -= 8_000;
    }
    if style == BotStyle::HuntLeader {
        val -= 1_000;
    }

    val
}

fn score_candidate(
    card: Card,
    ctx: &BotContext<'_>,
    style: BotStyle,
    info: &PublicTrickInfo,
) -> i32 {
    let score = match info.lead_suit {
        None => score_lead(card, ctx, style, info),
        Some(lead) if card.suit == lead => score_follow(card, lead, ctx, style, info),
        Some(lead) => score_slough(card, lead, ctx, style, info),
    };

    if debug_enabled() {
        eprintln!(
            "mdhearts: play cand={} style={:?} lead={:?} score={}",
            card, style, info.lead_suit, score
        );
    }

    score
}

/// Situation A: Sloughing off-suit (`card.suit != lead`). We are guaranteed NOT to win.
fn score_slough(
    card: Card,
    lead: Suit,
    ctx: &BotContext<'_>,
    style: BotStyle,
    info: &PublicTrickInfo,
) -> i32 {
    let rank_val = card.rank.value() as i32;
    let s_idx = suit_index(card.suit);
    let suit_count = info.my_suit_counts[s_idx];
    let card_pen = card.penalty_value() as i32;

    // Moon offense: keep winners/hearts/Q♠, dump lowest non-heart loser, NEVER dump penalties!
    if style == BotStyle::AggressiveMoon {
        let mut score = -(rank_val * 500);
        if card_pen > 0 {
            score -= 14_000 + card_pen * 2_000;
        }
        if card.rank >= Rank::Queen {
            score -= 5_000;
        }
        if suit_count == 1 && card.suit != Suit::Hearts && card.rank <= Rank::Nine {
            score += 1_500;
        }
        return score;
    }

    let mut score: i32 = 0;

    // Estimate certainty that `prov_winner` wins the trick.
    let prov_certainty_pct = if info.after_count == 0
        || info.higher_unseen(lead, info.prov_rank) == 0
        || info.void_after_us(ctx, lead) == info.after_count
    {
        100
    } else if info.prov_rank >= Rank::Queen.value() {
        70
    } else if info.prov_rank >= Rank::Nine.value() {
        45
    } else {
        25
    };

    // 1. Target feed adjustment (includes moon-defense refusal to feed shooter!).
    if let Some(pw) = info.prov_winner
        && card_pen > 0
    {
        let fv = feed_value(pw, card_pen, ctx, style, info);
        score += (fv * prov_certainty_pct) / 100;
    }

    // 2. Moon defense stopper protection: keep our highest heart when stopping a shooter.
    if info.moon_threat.is_some()
        && card.suit == Suit::Hearts
        && card.rank.value() == info.my_max_heart_rank
        && card.rank >= Rank::Ten
    {
        score -= 4_000;
    }

    // 3. Base card danger value (what we MOST want to shed off-suit):
    if card.is_queen_of_spades() {
        // Dump Q♠ urgently (unless moon-defense feeding shooter, already heavily penalized above!)
        score += 22_000;
    } else if card.suit == Suit::Spades
        && info.qs_unseen_outside_hand
        && matches!(card.rank, Rank::Ace | Rank::King)
    {
        // Dumping A♠/K♠ when Q♠ is still unseen is critical!
        let base = if card.rank == Rank::Ace {
            14_800
        } else {
            13_800
        };
        let guard_urgency = if info.my_spade_guards <= 2 { 2_400 } else { 0 };
        score += base + guard_urgency;
    } else if card.suit == Suit::Hearts {
        // Always dump HIGHEST hearts first (A♥ > K♥ > Q♥ > ... > 2♥).
        score += 2_000 + rank_val * 650;
        // Preserve low escape hearts (2♥..=5♥) when we also hold high hearts.
        if card.rank <= Rank::Five && info.my_max_heart_rank >= Rank::Ten.value() {
            score -= 1_600;
        }
    } else {
        // Dangerous minor honors (and spades after Q♠ is gone): A > K > Q > J > 10 > low.
        let honor_val = match card.rank {
            Rank::Ace => 4_800,
            Rank::King => 3_900,
            Rank::Queen => 3_000,
            Rank::Jack => 2_100,
            Rank::Ten => 1_300,
            _ => rank_val * 90,
        };
        score += honor_val;

        // Extra urgency to dump an unguarded high card with no low escape card in that suit.
        if card.rank >= Rank::Ten && info.my_min_rank_by_suit[s_idx] >= Rank::Nine.value() {
            score += 1_200;
        }
        // Protect low escape cards when we hold a high card in the same suit.
        if card.rank <= Rank::Five
            && suit_count >= 2
            && info.my_max_rank_by_suit[s_idx] >= Rank::Jack.value()
        {
            score -= 1_600;
        }
    }

    // 4. Void creation bonus (tapered in endgame so we don't discard our last exit card).
    if suit_count == 1 && card.suit != Suit::Hearts {
        let void_bonus = if info.cards_left >= 8 {
            2_800
        } else if info.cards_left >= 6 {
            2_000
        } else if info.cards_left >= 4 {
            600
        } else {
            0
        };
        score += void_bonus;
    }

    score
}

/// Situation B: Following suit (`card.suit == lead`).
fn score_follow(
    card: Card,
    lead: Suit,
    ctx: &BotContext<'_>,
    style: BotStyle,
    info: &PublicTrickInfo,
) -> i32 {
    let rank_val = card.rank.value() as i32;
    let will_beat_current = card.rank.value() > info.prov_rank;
    let immediate_penalties = (info.table_penalties + card.penalty_value()) as i32;

    // Subcase B1: Ducking (`!will_beat_current`) — guaranteed NOT to win the trick!
    if !will_beat_current {
        let mut score: i32 = 0;

        // Dropping Q♠ under an already-played K♠ or A♠ is a jackpot play!
        if card.is_queen_of_spades() && style != BotStyle::AggressiveMoon {
            score += 24_000;
        }

        // Duck with the HIGHEST safe card below current winning rank (K♦ under A♦, J♠ under Q♠)!
        if style == BotStyle::AggressiveMoon {
            // In moon mode, if forced to duck, shed lowest card to preserve winners.
            score -= rank_val * 120;
        } else {
            score += rank_val * 140;
            if immediate_penalties == 0 {
                score += weights().base_shed_bonus.max(1_200);
            }
        }

        if let Some(pw) = info.prov_winner {
            let certainty = if info.after_count == 0
                || info.higher_unseen(lead, info.prov_rank) == 0
                || info.void_after_us(ctx, lead) == info.after_count
            {
                100
            } else {
                65
            };
            if immediate_penalties > 0 {
                let fv = feed_value(pw, immediate_penalties, ctx, style, info);
                score += (fv * certainty) / 100;
            } else if style == BotStyle::AggressiveMoon {
                // Losing a trick while mooning costs control.
                score -= 2_000;
            }
        }

        return score;
    }

    // Subcase B2: Taking the lead on the trick (`will_beat_current`).
    // 4th seat (`after_count == 0`): 100% deterministic capture!
    if info.after_count == 0 {
        let mut score = capture_value(immediate_penalties, ctx, style, info);

        if style == BotStyle::AggressiveMoon {
            // Save highest stoppers when a lower winning card suffices in 4th seat.
            score -= rank_val * 30;
        } else if immediate_penalties == 0 {
            // Clean 4th-seat win: win with our HIGHEST card (A♦ over 8♦, A♠ over 8♠ when Q♠ isn't on table)
            // to safely eliminate future losers!
            score += rank_val * 160;
        } else {
            // Forced to eat penalties in 4th seat: still shed our HIGHEST card in suit (except never
            // voluntarily play Q♠ when another spade wins cleanly — already handled by `immediate_penalties`).
            score += rank_val * 120;
        }

        return score;
    }

    // 2nd or 3rd seat (`after_count == 1` or `2`): opponents act behind us!
    let void_after = info.void_after_us(ctx, lead);
    let non_void_after = info.after_count.saturating_sub(void_after);
    let higher_unseen = info.higher_unseen(lead, card.rank.value());
    let unseen_suit = info.unseen_by_suit[suit_index(lead)];
    let total_non_void = info.non_void_opponents_total(ctx, lead);

    let p_win = prob_win_trick(higher_unseen, unseen_suit, non_void_after, total_non_void);

    // Estimate expected additional penalties dumped by seats acting after us.
    let expected_extra_pen: i32 = if ctx.round.is_first_trick() {
        0
    } else if lead == Suit::Hearts {
        non_void_after as i32
    } else {
        let mut extra = 0i32;

        // Playing A♠/K♠ in 2nd/3rd seat while Q♠ is unseen behind us is lethal!
        if lead == Suit::Spades && info.qs_unseen_outside_hand && card.rank > Rank::Queen {
            let qs_behind = match info.qs_known_holder {
                Some(holder) => info.is_seat_after_us(holder),
                None => non_void_after > 0,
            };
            if qs_behind {
                extra += 11;
            }
        }

        // Known-void opponents acting behind us will slough!
        if void_after > 0 {
            let qs_void_behind = info
                .qs_known_holder
                .is_some_and(|h| info.is_seat_after_us(h) && ctx.tracker.is_void(h, lead));
            if qs_void_behind {
                extra += 13;
            } else if info.qs_unseen_outside_hand {
                extra += (void_after as i32) * 5;
            } else if info.unseen_hearts_outside_hand > 0 {
                extra += void_after as i32;
            }
        }

        // Hidden-void danger on round 2/3 of a minor suit when few unseen cards remain.
        if lead != Suit::Spades && unseen_suit <= 4 && non_void_after > 0 {
            let scarcity = (5 - unseen_suit as i32).max(1);
            if info.qs_unseen_outside_hand {
                extra += (scarcity * (non_void_after as i32) + 1) / 2;
            } else if info.unseen_hearts_outside_hand > 0 {
                extra += (scarcity * (non_void_after as i32)) / 3;
            }
        }

        extra
    };

    let expected_total_pen = immediate_penalties + expected_extra_pen;

    if style == BotStyle::AggressiveMoon {
        let win_val = capture_value(expected_total_pen, ctx, style, info);
        let lose_val = if expected_total_pen > 0 {
            -(expected_total_pen * 3_500 + 6_000)
        } else {
            -1_800
        };
        return (p_win * win_val + (100 - p_win) * lose_val) / 100 + rank_val * 50;
    }

    if info.moon_threat.is_some() {
        let win_val = capture_value(expected_total_pen, ctx, style, info);
        let lose_val = if let Some(shooter) = info.moon_threat
            && info.prov_winner == Some(shooter)
            && immediate_penalties > 0
        {
            -(immediate_penalties * 3_500)
        } else {
            0
        };
        return (p_win * win_val + (100 - p_win) * lose_val) / 100;
    }

    // Standard Cautious / HuntLeader 2nd/3rd seat overtaking:
    let mut score = (p_win * capture_value(expected_total_pen, ctx, style, info)) / 100;

    // Explicit extra penalty for throwing A♠/K♠ into unseen Q♠ behind us.
    if lead == Suit::Spades && info.qs_unseen_outside_hand && card.rank > Rank::Queen {
        let qs_behind = match info.qs_known_holder {
            Some(holder) => info.is_seat_after_us(holder),
            None => non_void_after > 0,
        };
        if qs_behind {
            score -= 10_000;
        }
    }

    if ctx.round.is_first_trick() {
        // Trick 1 is penalty-free: shedding high clubs (A♣/K♣) cleanly is strong!
        score += rank_val * 180;
    } else if expected_total_pen == 0 {
        // Clean mid-trick play: avoid casually taking the lead with a middle card when
        // opponents act behind us, especially if void danger looms.
        score -= p_win * 14;
        if void_after > 0 {
            score -= (void_after as i32) * 1_200;
        }
        // When overtaking in 2nd/3rd seat on a clean trick, prefer either safely shedding a
        // high honor on round 1 (plenty of unseen cards, no known voids) or staying low.
        if unseen_suit >= 7 && void_after == 0 && card.rank >= Rank::Queen && lead != Suit::Spades {
            score += rank_val * 60;
        } else {
            score -= rank_val * 40;
        }
    } else {
        // Risky penalty trick: prefer playing lower if forced to overtake so someone behind can cover us!
        score -= rank_val * 80;
    }

    score
}

/// Situation C: Leading a trick (`lead_suit == None`). All 3 opponents act after us.
fn score_lead(card: Card, ctx: &BotContext<'_>, style: BotStyle, info: &PublicTrickInfo) -> i32 {
    let rank_val = card.rank.value() as i32;
    let s_idx = suit_index(card.suit);
    let suit_count = info.my_suit_counts[s_idx];
    let higher_unseen = info.higher_unseen(card.suit, card.rank.value());
    let unseen_suit = info.unseen_by_suit[s_idx];
    let void_opps = info.void_opponents_total(ctx, card.suit);
    let non_void_opps = 3usize.saturating_sub(void_opps);
    let p_win = prob_win_trick(higher_unseen, unseen_suit, non_void_opps, non_void_opps);

    // 1. AggressiveMoon leading: run master winners, draw hearts, avoid losing control!
    if style == BotStyle::AggressiveMoon {
        let mut score: i32 = 0;
        if higher_unseen == 0 {
            score += 12_000 + rank_val * 250;
        } else {
            score -= (higher_unseen as i32) * 1_100 + rank_val * 80;
            // If forced to duck a loser, duck in a non-heart suit (0 penalties).
            if card.suit == Suit::Hearts {
                score -= 6_000;
            }
        }
        score += (suit_count as i32) * 550;
        if card.suit == Suit::Hearts {
            score += weights().moon_lead_hearts_bonus;
        }
        return score;
    }

    // 2. Moon defense leading: force shooter to lose control; win a heart trick if guaranteed!
    if let Some(shooter) = info.moon_threat {
        let mut score: i32 = 0;
        if card.suit == Suit::Hearts && higher_unseen == 0 {
            // Guaranteed to capture a heart trick ourselves and break the moon!
            return 14_000 + rank_val * 100;
        }
        if ctx.tracker.is_void(shooter, card.suit) {
            // Don't give the shooter a free discard!
            score -= 4_000;
        }
        if card.suit == Suit::Hearts && card.rank >= Rank::Ten {
            // Keep high heart stoppers unless guaranteed to win.
            score -= 3_000;
        }
        // Lead a low card in a suit where shooter must follow to test/strip their winners.
        score += (100 - p_win) * 35 - rank_val * 80;
        return score;
    }

    // 3. Standard Cautious / HuntLeader leading:
    let mut score: i32 = 0;

    // (a) Q♠ flushing & spade lead safety
    if card.is_queen_of_spades() {
        // Leading Q♠ is almost always terrible: if A♠/K♠ are out they can duck, if gone we eat Q♠!
        return if higher_unseen == 0 { -25_000 } else { -16_000 };
    }

    if card.suit == Suit::Spades && info.qs_unseen_outside_hand {
        if matches!(card.rank, Rank::Ace | Rank::King) {
            // Leading A♠/K♠ into unseen Q♠ is catastrophic!
            return -17_000;
        }
        if !info.my_has_as && !info.my_has_ks && !info.my_has_qs {
            // Classic Hearts Q♠ flush: we hold none of {Q♠, K♠, A♠}, so lead our HIGHEST spade <= J♠!
            // High-mid spades (9♠..J♠) actively flush Q♠; very low spades (2♠..7♠) barely apply pressure.
            let qs_holder_void = info
                .qs_known_holder
                .is_some_and(|h| ctx.tracker.is_void(h, Suit::Spades));
            if !qs_holder_void && void_opps <= 1 {
                let flush_bonus = match card.rank {
                    Rank::Jack => 2_800,
                    Rank::Ten => 2_200,
                    Rank::Nine => 1_600,
                    Rank::Eight => 900,
                    _ => 200,
                };
                score += flush_bonus;
                if info.qs_known_holder.is_some() && card.rank >= Rank::Eight {
                    score += 900;
                }
                if void_opps == 1 && card.rank >= Rank::Eight {
                    score -= 900;
                }
            }
        } else if info.my_has_as || info.my_has_ks {
            // Leading a low spade strips our own guards for A♠/K♠!
            score -= if info.my_spade_guards <= 2 {
                3_600
            } else {
                900
            };
        }
    }

    // (b) Guaranteed self-capture (`higher_unseen == 0` or all opponents void)
    if higher_unseen == 0 || non_void_opps == 0 {
        if card.suit == Suit::Hearts {
            // Never lead a guaranteed-winning Heart (fixes HuntLeader A♥ suicide lead!).
            score -= 11_000 + rank_val * 100;
        } else if void_opps > 0
            && (info.qs_unseen_outside_hand || info.unseen_hearts_outside_hand > 0)
        {
            let per_void = if info.qs_unseen_outside_hand {
                7_000
            } else {
                2_600
            };
            score -= (void_opps as i32) * per_void;
        } else if unseen_suit <= 3
            && (info.qs_unseen_outside_hand || info.unseen_hearts_outside_hand > 0)
        {
            score -= 4_500;
        } else {
            score -= 1_800 + rank_val * 50;
        }
    } else {
        // Duckable lead (`higher_unseen > 0`): reward low probability of winning!
        score += (100 - p_win) * 45;

        // General low-lead preference (skipped for Q♠-flushing spades 8♠..=J♠ which want J♠ over 8♠!)
        let is_qs_flush = card.suit == Suit::Spades
            && info.qs_unseen_outside_hand
            && !info.my_has_as
            && !info.my_has_ks
            && !info.my_has_qs
            && card.rank >= Rank::Eight
            && card.rank <= Rank::Jack;
        if !is_qs_flush {
            score -= rank_val * 110;
        }

        // Known-void opponents can dump Q♠/hearts if we accidentally win our lead!
        if void_opps > 0
            && p_win > 20
            && (info.qs_unseen_outside_hand || info.unseen_hearts_outside_hand > 0)
        {
            let mult = if info.qs_unseen_outside_hand { 55 } else { 22 };
            score -= p_win * (void_opps as i32) * mult;
        }

        // Suit safety: prefer leading suits with plenty of unseen cards remaining (lower hidden-void risk).
        if card.suit != Suit::Hearts {
            if unseen_suit >= 6 && void_opps == 0 {
                score += 900;
            } else if unseen_suit <= 3 && p_win > 25 {
                score -= 1_500;
            }
        }
    }

    // (c) Heart lead specifics
    if card.suit == Suit::Hearts {
        if !ctx.round.hearts_broken() && style != BotStyle::HuntLeader {
            score -= weights().lead_unbroken_hearts_penalty;
        }
        if style == BotStyle::Cautious && ctx.round.hearts_broken() && ctx.cards_played() < 16 {
            score -= weights().early_hearts_lead_caution;
        }
        if style == BotStyle::HuntLeader && higher_unseen >= 1 && p_win <= 45 {
            // Safe duckable heart lead in HuntLeader puts points in play without self-capture!
            score += 1_500;
        }
    }

    // (d) Void creation on lead (tapered in endgame) + exit-card preservation
    if suit_count == 1 && card.suit != Suit::Hearts && p_win <= 40 {
        let void_bonus = if info.cards_left >= 5 {
            weights().void_creation_bonus
        } else if info.cards_left == 4 {
            300
        } else {
            0
        };
        score += void_bonus;
    }

    // Endgame exit-card preservation (`cards_left <= 5`): avoid burning our only low exit card
    // when we still have stranded high honors to escape later.
    if info.cards_left <= 5
        && card.rank <= Rank::Five
        && info.my_low_card_count == 1
        && suit_count >= 2
        && info.my_max_rank_by_suit[s_idx] >= Rank::Jack.value()
    {
        score -= 900;
    }

    score
}

struct Weights {
    off_suit_dump_bonus: i32,
    cards_played_bias: i32,
    early_hearts_lead_caution: i32,
    near100_self_capture_base: i32,
    near100_shed_perpen: i32,
    hunt_feed_perpen: i32,
    leader_feed_base: i32,
    nonleader_feed_perpen: i32,
    leader_feed_gap_per10: i32,
    endgame_feed_cap_perpen: i32,
    void_creation_bonus: i32,
    follow_high_rank_multiplier: i32,
    lead_rank_bias_multiplier: i32,
    lead_unbroken_hearts_penalty: i32,
    hunt_leader_lead_base: i32,
    hunt_leader_lead_perpen: i32,
    moon_lead_hearts_bonus: i32,
    base_capture_penalty: i32,
    base_capture_perpen: i32,
    base_shed_bonus: i32,
    base_shed_perpen: i32,
    clean_trick_rank_multiplier: i32,
    off_suit_play_bonus: i32,
    moon_capture_bonus: i32,
    moon_capture_perpen: i32,
    moon_shed_perpen: i32,
}

fn parse_env_i32(key: &str) -> Option<i32> {
    std::env::var(key).ok().and_then(|s| s.parse::<i32>().ok())
}

fn weights() -> &'static Weights {
    static CACHED: OnceLock<Weights> = OnceLock::new();
    CACHED.get_or_init(|| Weights {
        off_suit_dump_bonus: parse_env_i32("MDH_W_OFFSUIT_BONUS").unwrap_or(650),
        cards_played_bias: parse_env_i32("MDH_W_CARDS_PLAYED").unwrap_or(0),
        early_hearts_lead_caution: parse_env_i32("MDH_W_EARLY_HEARTS_LEAD").unwrap_or(700),
        near100_self_capture_base: parse_env_i32("MDH_W_NEAR100_SELF_CAPTURE_BASE").unwrap_or(1500),
        near100_shed_perpen: parse_env_i32("MDH_W_NEAR100_SHED_PERPEN").unwrap_or(350),
        hunt_feed_perpen: parse_env_i32("MDH_W_HUNT_FEED_PERPEN").unwrap_or(1100),
        leader_feed_base: parse_env_i32("MDH_W_LEADER_FEED_BASE").unwrap_or(450),
        nonleader_feed_perpen: parse_env_i32("MDH_W_NONLEADER_FEED_PERPEN").unwrap_or(120),
        leader_feed_gap_per10: parse_env_i32("MDH_W_LEADER_FEED_GAP_PER10").unwrap_or(150),
        endgame_feed_cap_perpen: parse_env_i32("MDH_W_ENDGAME_FEED_CAP").unwrap_or(0),
        void_creation_bonus: parse_env_i32("MDH_W_VOID_CREATION_BONUS").unwrap_or(900),
        follow_high_rank_multiplier: parse_env_i32("MDH_W_FOLLOW_HIGH_RANK_MULT").unwrap_or(140),
        lead_rank_bias_multiplier: parse_env_i32("MDH_W_LEAD_RANK_BIAS_MULT").unwrap_or(110),
        lead_unbroken_hearts_penalty: parse_env_i32("MDH_W_LEAD_UNBROKEN_HEARTS").unwrap_or(1200),
        hunt_leader_lead_base: parse_env_i32("MDH_W_HUNT_LEADER_LEAD_BASE").unwrap_or(1500),
        hunt_leader_lead_perpen: parse_env_i32("MDH_W_HUNT_LEADER_LEAD_PERPEN").unwrap_or(0),
        moon_lead_hearts_bonus: parse_env_i32("MDH_W_MOON_LEAD_HEARTS_BONUS").unwrap_or(1300),
        base_capture_penalty: parse_env_i32("MDH_W_BASE_CAPTURE_PENALTY").unwrap_or(2500),
        base_capture_perpen: parse_env_i32("MDH_W_BASE_CAPTURE_PERPEN").unwrap_or(1800),
        base_shed_bonus: parse_env_i32("MDH_W_BASE_SHED_BONUS").unwrap_or(1200),
        base_shed_perpen: parse_env_i32("MDH_W_BASE_SHED_PERPEN").unwrap_or(900),
        clean_trick_rank_multiplier: parse_env_i32("MDH_W_CLEAN_TRICK_RANK_MULT").unwrap_or(160),
        off_suit_play_bonus: parse_env_i32("MDH_W_OFF_SUIT_PLAY_BONUS").unwrap_or(200),
        moon_capture_bonus: parse_env_i32("MDH_W_MOON_CAPTURE_BONUS").unwrap_or(6000),
        moon_capture_perpen: parse_env_i32("MDH_W_MOON_CAPTURE_PERPEN").unwrap_or(1800),
        moon_shed_perpen: parse_env_i32("MDH_W_MOON_SHED_PERPEN").unwrap_or(4500),
    })
}

pub fn debug_weights_string() -> String {
    let w = weights();
    format!(
        "off_suit_dump_bonus={} cards_played_bias={} early_hearts_lead_caution={} near100_self_capture_base={} near100_shed_perpen={} hunt_feed_perpen={} leader_feed_base={} nonleader_feed_perpen={} leader_feed_gap_per10={} endgame_feed_cap_perpen={} void_creation_bonus={} follow_high_rank_mult={} lead_rank_bias_mult={} lead_unbroken_hearts={} hunt_leader_lead_base={} hunt_leader_lead_perpen={} moon_lead_hearts_bonus={} base_capture_penalty={} base_capture_perpen={} base_shed_bonus={} base_shed_perpen={} clean_trick_rank_mult={} off_suit_play_bonus={} moon_capture_bonus={} moon_capture_perpen={} moon_shed_perpen={}",
        w.off_suit_dump_bonus,
        w.cards_played_bias,
        w.early_hearts_lead_caution,
        w.near100_self_capture_base,
        w.near100_shed_perpen,
        w.hunt_feed_perpen,
        w.leader_feed_base,
        w.nonleader_feed_perpen,
        w.leader_feed_gap_per10,
        w.endgame_feed_cap_perpen,
        w.void_creation_bonus,
        w.follow_high_rank_multiplier,
        w.lead_rank_bias_multiplier,
        w.lead_unbroken_hearts_penalty,
        w.hunt_leader_lead_base,
        w.hunt_leader_lead_perpen,
        w.moon_lead_hearts_bonus,
        w.base_capture_penalty,
        w.base_capture_perpen,
        w.base_shed_bonus,
        w.base_shed_perpen,
        w.clean_trick_rank_multiplier,
        w.off_suit_play_bonus,
        w.moon_capture_bonus,
        w.moon_capture_perpen,
        w.moon_shed_perpen
    )
}

#[cfg(test)]
fn legal_moves_for(
    round: &hearts_core::model::round::RoundState,
    seat: PlayerPosition,
) -> Vec<Card> {
    round.legal_cards(seat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::tracker::{MoonState, UnseenTracker};
    use crate::bot::{BotContext, BotDifficulty};
    use hearts_core::model::card::Card;
    use hearts_core::model::hand::Hand;
    use hearts_core::model::passing::PassingDirection;
    use hearts_core::model::player::PlayerPosition;
    use hearts_core::model::rank::Rank;
    use hearts_core::model::round::{RoundPhase, RoundState};
    use hearts_core::model::score::ScoreBoard;
    use hearts_core::model::suit::Suit;
    use hearts_core::model::trick::Trick;

    fn build_round(
        starting: PlayerPosition,
        hands_vec: [Vec<Card>; 4],
        plays: &[(PlayerPosition, Card)],
        hearts_broken: bool,
    ) -> RoundState {
        let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        for (idx, cards) in hands_vec.into_iter().enumerate() {
            hands[idx] = Hand::with_cards(cards);
        }
        let mut used: Vec<Card> = Vec::new();
        for h in &hands {
            used.extend(h.iter().copied());
        }
        for &(_, card) in plays.iter() {
            used.push(card);
        }
        let mut candidates: Vec<Card> = Vec::new();
        for &s in &[Suit::Clubs, Suit::Diamonds, Suit::Hearts, Suit::Spades] {
            for &r in &Rank::ORDERED {
                let c = Card::new(r, s);
                if !used.contains(&c) {
                    candidates.push(c);
                }
            }
        }
        let mut seed_trick = Trick::new(starting);
        let mut seat_iter = starting;
        for &card in candidates.iter().take(4) {
            seed_trick.play(seat_iter, card).unwrap();
            seat_iter = seat_iter.next();
        }
        let mut current_trick = Trick::new(starting);
        for &(seat, card) in plays {
            current_trick.play(seat, card).unwrap();
        }
        RoundState::from_hands_with_state(
            hands,
            starting,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current_trick,
            vec![seed_trick],
            hearts_broken,
        )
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

    fn make_ctx<'a>(
        seat: PlayerPosition,
        round: &'a RoundState,
        scores: &'a ScoreBoard,
        tracker: &'a UnseenTracker,
        difficulty: BotDifficulty,
    ) -> BotContext<'a> {
        BotContext::new(
            seat,
            round,
            scores,
            PassingDirection::Hold,
            tracker,
            difficulty,
        )
    }

    #[test]
    fn slough_prefers_ace_hearts_over_two_hearts() {
        let seat = PlayerPosition::South;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Four, Suit::Clubs)],
                vec![Card::new(Rank::Five, Suit::Clubs)],
                vec![
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Diamonds),
                ],
                vec![Card::new(Rank::Six, Suit::Clubs)],
            ],
            &[
                (PlayerPosition::North, Card::new(Rank::King, Suit::Clubs)),
                (PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs)),
            ],
            true,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::Ace, Suit::Hearts))
        );
    }

    #[test]
    fn slough_prefers_ace_spades_over_two_diamonds_when_qs_unseen() {
        let seat = PlayerPosition::South;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Four, Suit::Clubs)],
                vec![Card::new(Rank::Five, Suit::Clubs)],
                vec![
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Spades),
                ],
                vec![Card::new(Rank::Six, Suit::Clubs)],
            ],
            &[
                (PlayerPosition::North, Card::new(Rank::King, Suit::Clubs)),
                (PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs)),
            ],
            false,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::Ace, Suit::Spades))
        );
    }

    #[test]
    fn follow_ducks_king_diamonds_under_ace_diamonds() {
        let seat = PlayerPosition::South;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Four, Suit::Clubs)],
                vec![Card::new(Rank::Five, Suit::Clubs)],
                vec![
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                ],
                vec![Card::new(Rank::Six, Suit::Clubs)],
            ],
            &[
                (PlayerPosition::North, Card::new(Rank::Ace, Suit::Diamonds)),
                (PlayerPosition::East, Card::new(Rank::Four, Suit::Diamonds)),
            ],
            false,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::King, Suit::Diamonds))
        );
    }

    #[test]
    fn fourth_seat_clean_win_uses_ace_diamonds_over_eight_diamonds() {
        let seat = PlayerPosition::West;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Four, Suit::Clubs)],
                vec![Card::new(Rank::Five, Suit::Clubs)],
                vec![Card::new(Rank::Six, Suit::Clubs)],
                vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Eight, Suit::Diamonds),
                ],
            ],
            &[
                (
                    PlayerPosition::North,
                    Card::new(Rank::Three, Suit::Diamonds),
                ),
                (PlayerPosition::East, Card::new(Rank::Five, Suit::Diamonds)),
                (
                    PlayerPosition::South,
                    Card::new(Rank::Seven, Suit::Diamonds),
                ),
            ],
            false,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::Ace, Suit::Diamonds))
        );
    }

    #[test]
    fn leads_jack_spades_to_flush_unseen_qs() {
        let seat = PlayerPosition::South;
        let round = build_round(
            seat,
            [
                vec![Card::new(Rank::Ace, Suit::Spades)],
                vec![Card::new(Rank::Queen, Suit::Spades)],
                vec![
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Clubs),
                ],
                vec![Card::new(Rank::King, Suit::Spades)],
            ],
            &[],
            false,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::Jack, Suit::Spades))
        );
    }

    #[test]
    fn avoids_leading_ace_or_king_spades_when_qs_unseen() {
        let seat = PlayerPosition::South;
        let round = build_round(
            seat,
            [
                vec![Card::new(Rank::Two, Suit::Spades)],
                vec![Card::new(Rank::Queen, Suit::Spades)],
                vec![
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::Six, Suit::Diamonds),
                ],
                vec![Card::new(Rank::Three, Suit::Spades)],
            ],
            &[],
            false,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::Six, Suit::Diamonds))
        );
    }

    #[test]
    fn moon_offense_captures_qs_and_hearts_after_six_points() {
        // South has already taken 6 sole heart points across two tricks, holds A♠/2♠ and master hearts
        let mut t1 = Trick::new(PlayerPosition::South);
        t1.play(PlayerPosition::South, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        t1.play(PlayerPosition::West, Card::new(Rank::Two, Suit::Hearts))
            .unwrap();
        t1.play(PlayerPosition::North, Card::new(Rank::Three, Suit::Hearts))
            .unwrap();
        t1.play(PlayerPosition::East, Card::new(Rank::Four, Suit::Hearts))
            .unwrap();

        let mut t2 = Trick::new(PlayerPosition::South);
        t2.play(PlayerPosition::South, Card::new(Rank::King, Suit::Hearts))
            .unwrap();
        t2.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Hearts))
            .unwrap();
        t2.play(PlayerPosition::North, Card::new(Rank::Six, Suit::Clubs))
            .unwrap();
        t2.play(PlayerPosition::East, Card::new(Rank::Seven, Suit::Clubs))
            .unwrap();

        let mut current = Trick::new(PlayerPosition::North);
        current
            .play(PlayerPosition::North, Card::new(Rank::Ten, Suit::Spades))
            .unwrap();
        current
            .play(PlayerPosition::East, Card::new(Rank::Queen, Suit::Spades))
            .unwrap();

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Two, Suit::Diamonds)]),
            Hand::with_cards(vec![Card::new(Rank::Three, Suit::Diamonds)]),
            Hand::with_cards(vec![
                Card::new(Rank::Ace, Suit::Spades),
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::Jack, Suit::Hearts),
                Card::new(Rank::Ten, Suit::Hearts),
            ]),
            Hand::with_cards(vec![Card::new(Rank::Four, Suit::Spades)]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current,
            vec![t1, t2],
            true,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            PlayerPosition::South,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx), BotStyle::AggressiveMoon);
        let legal = legal_moves_for(&round, PlayerPosition::South);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::Ace, Suit::Spades)),
            "moon offense must capture Q♠ after 6 sole points"
        );
    }

    #[test]
    fn moon_defense_captures_heart_to_stop_shooter() {
        // West has already taken Q♠ (13 pts), no one else has any points -> moon threat!
        let mut t1 = Trick::new(PlayerPosition::West);
        t1.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::North, Card::new(Rank::Queen, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::East, Card::new(Rank::Two, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::South, Card::new(Rank::Three, Suit::Spades))
            .unwrap();

        let mut current = Trick::new(PlayerPosition::West);
        current
            .play(PlayerPosition::West, Card::new(Rank::Ten, Suit::Hearts))
            .unwrap();
        current
            .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts))
            .unwrap();
        current
            .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts))
            .unwrap();

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
            Hand::with_cards(vec![
                Card::new(Rank::King, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
            ]),
            Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current,
            vec![t1],
            true,
        );
        let scores = build_scores([20, 20, 20, 20]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            PlayerPosition::South,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, PlayerPosition::South);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::King, Suit::Hearts)),
            "moon defense must capture heart trick to break West's moon run"
        );
    }

    #[test]
    fn non_cheating_invariance_swapping_hidden_opponent_hands() {
        // World A vs World B: identical public trick history, voids, scores, and South's hand,
        // but North/East/West hidden cards are completely swapped!
        let south_hand = vec![
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Four, Suit::Clubs),
        ];

        let round_a = build_round(
            PlayerPosition::South,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                ],
                vec![
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Clubs),
                ],
                south_hand.clone(),
                vec![
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Clubs),
                ],
            ],
            &[],
            true,
        );

        let round_b = build_round(
            PlayerPosition::South,
            [
                vec![
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Clubs),
                ],
                vec![
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Clubs),
                ],
                south_hand,
                vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                ],
            ],
            &[],
            true,
        );

        let scores = build_scores([12, 30, 22, 45]);
        let mut tracker_a = UnseenTracker::new();
        tracker_a.reset_for_round(&round_a);
        let mut tracker_b = UnseenTracker::new();
        tracker_b.reset_for_round(&round_b);

        let ctx_a = make_ctx(
            PlayerPosition::South,
            &round_a,
            &scores,
            &tracker_a,
            BotDifficulty::NormalHeuristic,
        );
        let ctx_b = make_ctx(
            PlayerPosition::South,
            &round_b,
            &scores,
            &tracker_b,
            BotDifficulty::NormalHeuristic,
        );
        let legal_a = legal_moves_for(&round_a, PlayerPosition::South);
        let legal_b = legal_moves_for(&round_b, PlayerPosition::South);

        assert_eq!(
            PlayPlanner::choose(&legal_a, &ctx_a),
            PlayPlanner::choose(&legal_b, &ctx_b)
        );
        assert_eq!(
            PlayPlanner::explain_candidates(&legal_a, &ctx_a),
            PlayPlanner::explain_candidates(&legal_b, &ctx_b)
        );
    }

    #[test]
    fn rotational_seat_invariance_picks_identical_card() {
        let base_hands = [
            vec![
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
                Card::new(Rank::Ace, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Spades),
            ],
            vec![
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Spades),
                Card::new(Rank::Six, Suit::Spades),
            ],
            vec![
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Spades),
                Card::new(Rank::Eight, Suit::Spades),
            ],
            vec![
                Card::new(Rank::Nine, Suit::Diamonds),
                Card::new(Rank::Ten, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Spades),
                Card::new(Rank::Ten, Suit::Spades),
            ],
        ];
        let base_scores = [25u32, 10, 40, 30];

        let mut choices = Vec::new();
        for rot in 0..4usize {
            let mut rot_hands: [Vec<Card>; 4] = [vec![], vec![], vec![], vec![]];
            let mut rot_scores = [0u32; 4];
            for i in 0..4 {
                let dst = (i + rot) % 4;
                rot_hands[dst] = base_hands[i].clone();
                rot_scores[dst] = base_scores[i];
            }
            let leader = PlayerPosition::from_index((2 + rot) % 4).unwrap();
            let seat = PlayerPosition::from_index(rot).unwrap();
            let plays = [
                (leader, Card::new(Rank::Ten, Suit::Clubs)),
                (leader.next(), Card::new(Rank::King, Suit::Clubs)),
            ];
            let round = build_round(leader, rot_hands, &plays, true);
            let scores = build_scores(rot_scores);
            let mut tracker = UnseenTracker::new();
            tracker.reset_for_round(&round);
            let ctx = make_ctx(
                seat,
                &round,
                &scores,
                &tracker,
                BotDifficulty::NormalHeuristic,
            );
            let legal = legal_moves_for(&round, seat);
            let chosen = PlayPlanner::choose(&legal, &ctx).unwrap();
            // Also verify explain_candidates parity with choose
            let explained = PlayPlanner::explain_candidates(&legal, &ctx);
            assert_eq!(explained[0].0, chosen);
            choices.push(chosen);
        }

        assert!(
            choices.iter().all(|&c| c == choices[0]),
            "expected identical choice across all 4 seat rotations, got {:?}",
            choices
        );
    }

    #[test]
    fn cautious_dumps_points_when_safe() {
        let seat = PlayerPosition::South;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::King, Suit::Clubs)],
                vec![Card::new(Rank::Ace, Suit::Clubs)],
                vec![
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Spades),
                ],
                vec![Card::new(Rank::Two, Suit::Clubs)],
            ],
            &[
                (PlayerPosition::North, Card::new(Rank::King, Suit::Clubs)),
                (PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs)),
            ],
            false,
        );

        let scores = build_scores([20, 18, 22, 19]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);

        let choice = PlayPlanner::choose(&legal, &ctx).unwrap();
        assert_eq!(choice, Card::new(Rank::Queen, Suit::Hearts));
    }

    #[test]
    fn cautious_avoids_capturing_points_when_possible() {
        let seat = PlayerPosition::South;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Ten, Suit::Hearts)],
                vec![Card::new(Rank::Queen, Suit::Hearts)],
                vec![
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Diamonds),
                ],
                vec![Card::new(Rank::Three, Suit::Hearts)],
            ],
            &[
                (PlayerPosition::North, Card::new(Rank::Ten, Suit::Hearts)),
                (PlayerPosition::East, Card::new(Rank::Queen, Suit::Hearts)),
            ],
            false,
        );

        let scores = build_scores([14, 25, 20, 22]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);

        let choice = PlayPlanner::choose(&legal, &ctx).unwrap();
        assert_eq!(choice, Card::new(Rank::Two, Suit::Hearts));
    }

    #[test]
    fn avoid_capture_when_we_are_near_100() {
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Ten, Suit::Hearts)],
                vec![Card::new(Rank::Nine, Suit::Clubs)],
                vec![
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Hearts),
                ],
                vec![Card::new(Rank::Three, Suit::Clubs)],
            ],
            &[
                (PlayerPosition::North, Card::new(Rank::Ten, Suit::Hearts)),
                (PlayerPosition::East, Card::new(Rank::Nine, Suit::Clubs)),
            ],
            true,
        );

        let scores = build_scores([40, 95, 92, 70]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            PlayerPosition::South,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, PlayerPosition::South);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::Two, Suit::Hearts))
        );
    }

    #[test]
    fn aggressive_player_grabs_trick_for_moon_attempt() {
        let seat = PlayerPosition::South;
        let round = build_round(
            PlayerPosition::West,
            [
                vec![Card::new(Rank::Six, Suit::Hearts)],
                vec![Card::new(Rank::Four, Suit::Hearts)],
                vec![
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::King, Suit::Spades),
                ],
                vec![Card::new(Rank::Three, Suit::Hearts)],
            ],
            &[
                (PlayerPosition::West, Card::new(Rank::Three, Suit::Hearts)),
                (PlayerPosition::North, Card::new(Rank::Six, Suit::Hearts)),
                (PlayerPosition::East, Card::new(Rank::Four, Suit::Hearts)),
            ],
            false,
        );

        let scores = build_scores([32, 34, 38, 35]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round, seat);

        let choice = PlayPlanner::choose(&legal, &ctx).unwrap();
        assert_eq!(choice.suit, Suit::Hearts);
        assert!(choice.rank.value() > Rank::Six.value());
    }

    #[test]
    fn play_lead_unbroken_hearts_and_early_caution() {
        let seat = PlayerPosition::South;
        for broken in [false, true] {
            let round = build_round(
                seat,
                [
                    vec![Card::new(Rank::Two, Suit::Clubs)],
                    vec![Card::new(Rank::Three, Suit::Diamonds)],
                    vec![
                        Card::new(Rank::Queen, Suit::Hearts),
                        Card::new(Rank::Four, Suit::Clubs),
                    ],
                    vec![Card::new(Rank::Six, Suit::Spades)],
                ],
                &[],
                broken,
            );
            let scores = build_scores([20, 18, 24, 19]);
            let mut tracker = UnseenTracker::new();
            tracker.reset_for_round(&round);
            let ctx = make_ctx(
                seat,
                &round,
                &scores,
                &tracker,
                BotDifficulty::NormalHeuristic,
            );
            let legal = legal_moves_for(&round, seat);
            let choice = PlayPlanner::choose(&legal, &ctx).unwrap();
            assert_ne!(choice.suit, Suit::Hearts);
        }
    }

    #[test]
    fn hunt_leader_does_not_suicide_lead_ace_hearts() {
        let seat = PlayerPosition::East;
        let round = build_round(
            seat,
            [
                vec![Card::new(Rank::Two, Suit::Hearts)],
                vec![
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Clubs),
                ],
                vec![Card::new(Rank::Ten, Suit::Hearts)],
                vec![Card::new(Rank::Five, Suit::Hearts)],
            ],
            &[],
            true,
        );
        // East is in 1st place (20) and North is at 95 -> HuntLeader!
        let scores = build_scores([95, 20, 45, 60]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx), BotStyle::HuntLeader);
        let legal = legal_moves_for(&round, seat);
        let choice = PlayPlanner::choose(&legal, &ctx).unwrap();
        assert_ne!(
            choice,
            Card::new(Rank::Ace, Suit::Hearts),
            "HuntLeader must never suicide-lead A♥ when it captures the trick itself"
        );
    }

    #[test]
    fn score_candidate_for_tests_matches_explain() {
        let seat = PlayerPosition::South;
        let round = build_round(
            seat,
            [
                vec![Card::new(Rank::Two, Suit::Clubs)],
                vec![Card::new(Rank::Three, Suit::Diamonds)],
                vec![
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Clubs),
                ],
                vec![Card::new(Rank::Six, Suit::Spades)],
            ],
            &[],
            true,
        );
        let scores = build_scores([20, 18, 24, 19]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let style = determine_style(&ctx);
        let legal = legal_moves_for(&round, seat);
        let explained = PlayPlanner::explain_candidates(&legal, &ctx);
        for (card, score) in explained {
            assert_eq!(score_candidate_for_tests(card, &ctx, style), score);
        }
        // Keep MoonState import tested
        let mut t2 = tracker.clone();
        t2.set_moon_state(seat, MoonState::Committed);
        let ctx2 = make_ctx(seat, &round, &scores, &t2, BotDifficulty::NormalHeuristic);
        assert_eq!(determine_style(&ctx2), BotStyle::AggressiveMoon);
    }
}
