use super::{
    BotContext, BotStyle, DecisionLimit, ScoreSnapshot, card_sort_key, determine_style,
    opponent_moon_threat, snapshot_scores,
};
use crate::debug::debug_enabled;
use hearts_core::model::card::Card;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::score::ScoreBoard;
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
    projected_snapshot: ScoreSnapshot,
    max_projected_player: PlayerPosition,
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
    passed_high_rank_by_suit: [u8; 4],
    passed_count_by_suit: [usize; 4],
    passed_target: Option<PlayerPosition>,
    cards_left: usize,
}

impl PublicTrickInfo {
    fn build(ctx: &BotContext<'_>) -> Self {
        let round_penalties = ctx.round.penalty_totals();
        let mut projected_scores = ScoreBoard::new();
        for seat in PlayerPosition::LOOP {
            let proj = ctx.scores.score(seat) + round_penalties[seat.index()] as u32;
            projected_scores.set_score(seat, proj);
        }
        let projected_snapshot = snapshot_scores(projected_scores);
        let max_projected_player = projected_snapshot.max_player;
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

        for &card in hand.iter() {
            let s_idx = suit_index(card.suit);
            let r = card.rank.value();
            my_suit_counts[s_idx] += 1;
            my_min_rank_by_suit[s_idx] = my_min_rank_by_suit[s_idx].min(r);
            my_max_rank_by_suit[s_idx] = my_max_rank_by_suit[s_idx].max(r);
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

        // True exit cards: cards with zero lower unseen opponent cards in their suit
        // AND at least one higher unseen opponent card (all-opponents-void masters are
        // poison cards, never exit cards).
        let mut my_low_card_count = 0usize;
        for &card in hand.iter() {
            if card.is_queen_of_spades() {
                continue;
            }
            let mask = unseen_mask_by_suit[suit_index(card.suit)];
            let low_mask = (1u16 << card.rank.value()).saturating_sub(1);
            let high_mask = !((1u16 << (card.rank.value() + 1)) - 1);
            if (mask & low_mask) == 0 && (mask & high_mask) != 0 {
                my_low_card_count += 1;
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

        let mut passed_high_rank_by_suit = [0u8; 4];
        let mut passed_count_by_suit = [0usize; 4];
        let mut passed_target = None;
        for target in PlayerPosition::LOOP {
            if target == ctx.seat {
                continue;
            }
            for &c in ctx.tracker.known_passed_cards_to(ctx.seat, target) {
                if ctx.tracker.is_unseen(c)
                    && !hand.contains(c)
                    && !ctx.tracker.is_void(target, c.suit)
                {
                    let s_idx = suit_index(c.suit);
                    passed_count_by_suit[s_idx] += 1;
                    passed_high_rank_by_suit[s_idx] =
                        passed_high_rank_by_suit[s_idx].max(c.rank.value());
                    passed_target = Some(target);
                }
            }
        }

        Self {
            projected_snapshot,
            max_projected_player,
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
            passed_high_rank_by_suit,
            passed_count_by_suit,
            passed_target,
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
    fn lower_unseen(&self, suit: Suit, rank_val: u8) -> usize {
        let mask = self.unseen_mask_by_suit[suit_index(suit)];
        let low_mask = (1u16 << rank_val).saturating_sub(1);
        (mask & low_mask).count_ones() as usize
    }

    #[inline]
    fn void_after_us(&self, ctx: &BotContext<'_>, suit: Suit) -> usize {
        if self.unseen_by_suit[suit_index(suit)] == 0 {
            return self.after_count;
        }
        self.seats_after[..self.after_count]
            .iter()
            .filter(|&&s| ctx.tracker.is_void(s, suit))
            .count()
    }

    #[inline]
    fn non_void_opponents_total(&self, ctx: &BotContext<'_>, suit: Suit) -> usize {
        if self.unseen_by_suit[suit_index(suit)] == 0 {
            return 0;
        }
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

    #[inline]
    fn is_feeding_moon_shooter(&self, ctx: &BotContext<'_>, lead: Suit) -> bool {
        self.moon_threat.is_some_and(|shooter| {
            self.prov_winner == Some(shooter)
                || (self.is_seat_after_us(shooter)
                    && !ctx.tracker.is_void(shooter, lead)
                    && self.higher_unseen(lead, self.prov_rank) > 0)
        })
    }
}

/// Probability (0..=100) that a card of `suit` with `higher_unseen` higher opponent cards
/// will remain the highest card after `non_void_after` non-void opponents play,
/// accounting for Hearts ducking (opponents with any lower card usually duck under high cards).
fn prob_win_trick(
    higher_unseen: usize,
    unseen_in_suit: usize,
    non_void_after: usize,
    total_non_void_opponents: usize,
) -> i32 {
    if higher_unseen == 0 || non_void_after == 0 || unseen_in_suit == 0 {
        return 100;
    }
    if unseen_in_suit < total_non_void_opponents && non_void_after < total_non_void_opponents {
        let p_miss = (1.0 - non_void_after as f64 / total_non_void_opponents as f64)
            .powi(higher_unseen as i32);
        return (p_miss.clamp(0.0, 1.0) * 100.0).round() as i32;
    }
    if higher_unseen >= unseen_in_suit {
        return if non_void_after >= total_non_void_opponents {
            0
        } else {
            ((1.0 - non_void_after as f64 / total_non_void_opponents as f64)
                .powi(higher_unseen as i32)
                * 100.0)
                .round() as i32
        };
    }
    let avg_len = (unseen_in_suit as f64 / total_non_void_opponents.max(1) as f64).clamp(1.0, 5.0);
    let eff_len = (1.0 + (avg_len - 1.0) * 0.35).clamp(1.0, 2.0);
    let frac_higher = higher_unseen as f64 / unseen_in_suit as f64;
    // Blend forced-overtake probability (all of an opponent's cards in suit are higher)
    // with occasional voluntary overtake / length variance. Reduces to exact `frac_higher`
    // in 1-card endgames (`avg_len == 1.0`).
    let p_opp_beats = (0.65 * frac_higher.powf(eff_len) + 0.35 * frac_higher).clamp(0.0, 0.98);
    let p_win = (1.0 - p_opp_beats).powi(non_void_after as i32);
    (p_win.clamp(0.05, 0.98) * 100.0).round() as i32
}

/// Returns true if our hand (excluding `played`) still contains at least one safe exit lead
/// that is legally playable next trick and reasonably likely to duck.
fn has_safe_exit_after(ctx: &BotContext<'_>, info: &PublicTrickInfo, played: Card) -> bool {
    let remaining_all_hearts = ctx
        .hand()
        .iter()
        .filter(|&&c| c != played)
        .all(|c| c.suit == Suit::Hearts);

    for &c in ctx.hand().iter() {
        if c == played || c.is_queen_of_spades() {
            continue;
        }
        if c.suit == Suit::Hearts && !ctx.round.hearts_broken() && !remaining_all_hearts {
            continue;
        }
        if c.suit == Suit::Spades
            && info.qs_unseen_outside_hand
            && matches!(c.rank, Rank::Ace | Rank::King)
        {
            continue;
        }
        let higher = info.higher_unseen(c.suit, c.rank.value());
        let non_void = info.non_void_opponents_total(ctx, c.suit);
        if higher == 0 || non_void == 0 {
            continue;
        }
        let unseen = info.unseen_by_suit[suit_index(c.suit)];
        let p_win = prob_win_trick(higher, unseen, non_void, non_void);
        if p_win <= 45 || (c.suit == Suit::Hearts && higher >= 2) {
            return true;
        }
    }
    false
}

/// Returns true if giving `points` (on top of `table_penalties`) to `winner` pushes `winner`
/// from `< 100` to `>= 100` while another seat has a strictly lower projected score than us
/// (kingmaking that other seat).
fn is_kingmaker_bust(
    winner: PlayerPosition,
    points: i32,
    ctx: &BotContext<'_>,
    table_penalties: u8,
) -> bool {
    if points <= 0 {
        return false;
    }
    let round_penalties = ctx.round.penalty_totals();
    let any_already_busted = PlayerPosition::LOOP
        .iter()
        .any(|&s| ctx.scores.score(s) + round_penalties[s.index()] as u32 >= 100);
    if any_already_busted {
        return false;
    }
    let winner_before =
        ctx.scores.score(winner) + round_penalties[winner.index()] as u32 + table_penalties as u32;
    let winner_after = winner_before + points as u32;
    if !(winner_before < 100 && winner_after >= 100) {
        return false;
    }
    let my_projected = ctx.scores.score(ctx.seat) + round_penalties[ctx.seat.index()] as u32;
    let best_other_projected = PlayerPosition::LOOP
        .iter()
        .copied()
        .filter(|&s| s != ctx.seat)
        .map(|s| {
            ctx.scores.score(s)
                + round_penalties[s.index()] as u32
                + if s == winner {
                    table_penalties as u32 + points as u32
                } else {
                    0
                }
        })
        .min()
        .unwrap_or(u32::MAX);
    my_projected > best_other_projected
}

/// Bayesian probability (0..=100) that `Q♠` sits on a seat acting after us, scaled using
/// `UnseenTracker::card_weight` (plus current-trick low-spade flush awareness) when `Q♠` is
/// unseen and its holder is not known from passing.
fn qs_behind_risk_pct(ctx: &BotContext<'_>, info: &PublicTrickInfo, non_void_after: usize) -> i32 {
    if let Some(holder) = info.qs_known_holder {
        return if info.is_seat_after_us(holder) {
            100
        } else {
            0
        };
    }
    if non_void_after == 0 {
        return 0;
    }
    let qs = queen_of_spades();
    let cur_plays = ctx.round.current_trick().plays();
    let flush_leader = if info.moon_threat.is_none() {
        cur_plays.first().and_then(|p| {
            if p.card.suit == Suit::Spades
                && p.card.rank <= Rank::Jack
                && ctx.tracker.moon_state(p.position) == super::MoonState::Inactive
            {
                Some(p.position)
            } else {
                None
            }
        })
    } else {
        None
    };
    // Current-trick Rule 8: an inactive opponent who already followed `< Q♠` under `K♠`/`A♠`
    // on this trick while `Q♠` was still unseen is very unlikely to hold `Q♠`.
    let mut missed_qs_drop = [false; 4];
    if info.moon_threat.is_none()
        && let Some(first) = cur_plays.first()
        && first.card.suit == Suit::Spades
    {
        let mut prev_win = first.card.rank.value();
        let mut qs_seen = first.card == qs;
        for p in cur_plays.iter().skip(1) {
            if p.card.suit == Suit::Spades {
                if !qs_seen
                    && prev_win >= Rank::King.value()
                    && p.card.rank < Rank::Queen
                    && ctx.tracker.moon_state(p.position) == super::MoonState::Inactive
                {
                    missed_qs_drop[p.position.index()] = true;
                }
                if p.card.rank.value() > prev_win {
                    prev_win = p.card.rank.value();
                }
            }
            if p.card == qs {
                qs_seen = true;
            }
        }
    }
    let mut w_behind = 0.0f32;
    let mut w_total = 0.0f32;
    for seat in PlayerPosition::LOOP {
        if seat == ctx.seat {
            continue;
        }
        let mut w = ctx.tracker.card_weight(ctx.seat, seat, qs);
        if flush_leader == Some(seat) && w > 0.0 {
            w = (w * 0.15).max(0.01);
        }
        if missed_qs_drop[seat.index()] && w > 0.0 {
            w = (w * 0.08).max(0.01);
        }
        w_total += w;
        if info.is_seat_after_us(seat) {
            w_behind += w;
        }
    }
    if w_total <= 0.0 {
        100
    } else {
        ((w_behind / w_total) * 100.0).round().clamp(0.0, 100.0) as i32
    }
}

/// Value of feeding `points` penalty points to an opponent `winner != ctx.seat`,
/// on top of `already_on_table` penalty points that `winner` is already taking on this trick.
fn feed_value(
    winner: PlayerPosition,
    points: i32,
    already_on_table: u8,
    ctx: &BotContext<'_>,
    style: BotStyle,
    info: &PublicTrickInfo,
) -> i32 {
    if points <= 0 {
        return 0;
    }
    let w = weights();
    if style == BotStyle::AggressiveMoon {
        // Any penalty going to an opponent immediately kills our moon run!
        return -(points * w.moon_shed_perpen + 8_000);
    }
    if let Some(shooter) = info.moon_threat {
        if winner == shooter {
            return -(points * 4_000 + 6_000);
        }
        // Giving even 1 penalty point to someone other than the shooter breaks the moon!
        return points * 1_500 + 8_000;
    }

    let my_score = ctx.scores.score(ctx.seat);
    let round_penalties = ctx.round.penalty_totals();
    let winner_before =
        ctx.scores.score(winner) + round_penalties[winner.index()] as u32 + already_on_table as u32;
    let winner_after = winner_before + points as u32;
    let my_projected = my_score + round_penalties[ctx.seat.index()] as u32;

    if is_kingmaker_bust(winner, points, ctx, already_on_table) {
        // Kingmaker avoidance: don't bust `winner` >= 100 when someone else beats us
        // (skipped automatically when any seat is already >= 100).
        return -(22_000 + points * 1_500);
    }

    let mut val = points * w.base_shed_perpen.max(800);

    if style == BotStyle::HuntLeader {
        // We are in 1st place and an opponent is near 100: push them over 100 to win!
        if winner == info.max_projected_player || winner_before >= 85 {
            val += points * w.hunt_feed_perpen.max(1_000);
            if winner_before < 100 && winner_after >= 100 {
                // Immediate match-winning bust!
                val += 8_000;
            }
        }
    } else if info.projected_snapshot.has_strict_leader
        && info.projected_snapshot.min_player != ctx.seat
    {
        // Target the ACTUAL current projected match leader (`min_player`, lowest projected score)!
        let gap_units = (my_projected
            .saturating_sub(info.projected_snapshot.min_score)
            .min(40)
            / 10) as i32;
        if winner == info.projected_snapshot.min_player {
            val += points * (w.leader_feed_base + gap_units * w.leader_feed_gap_per10);
        } else if info
            .projected_snapshot
            .max_score
            .saturating_sub(info.projected_snapshot.min_score)
            >= 15
        {
            val -= points * w.nonleader_feed_perpen;
        }
    }

    if my_projected >= 85 {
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
        if points <= 12 {
            // Capturing 5..=12 pts always beats eating 26 from an active moon threat!
            return 10_000 - points * 400;
        }
        if shooter_pts >= 8 {
            return 4_000;
        }
        return -points * 600;
    }

    if points == 0 {
        return 0;
    }

    let w = weights();
    let my_projected =
        ctx.scores.score(ctx.seat) + ctx.round.penalty_totals()[ctx.seat.index()] as u32;
    let mut val = -(w.base_capture_penalty.min(3_000) + points * w.base_capture_perpen.max(1_600));

    if my_projected >= 85 {
        val -= w.near100_self_capture_base + points * 800;
    }
    if my_projected + (points as u32) >= 100 {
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

    let feeding_moon_shooter = info.is_feeding_moon_shooter(ctx, lead);

    let mut hunt_match_bust = false;

    // 1. Target feed adjustment (for non-shooter-feed penalties; moon-defense shooter refusal
    //    and kingmaker bust refusal are applied flat below so low `prov_certainty_pct` can
    //    never dilute them below Q♠'s +22,000 danger).
    if !feeding_moon_shooter
        && let Some(pw) = info.prov_winner
        && card_pen > 0
    {
        if is_kingmaker_bust(pw, card_pen, ctx, info.table_penalties) {
            // Kingmaker bust refusal (scaled by `card_pen` so singleton Q♠ drops strictly below
            // every safe 1-pt heart even on Tricks 1-7 with +2,800 void bonus AND below 2♥ when
            // `pw` is at 99).
            score -= 25_000 + card_pen * 2_200;
        } else if info.moon_threat.is_some() {
            // Guaranteed fellow-defender moon-kill: every remaining non-void seat is a fellow
            // defender, so never dilute by `prov_certainty_pct`, and enforce a +20,000 floor so
            // any moon-breaking penalty slough ALWAYS beats dumping bare A♠/K♠ (+18,600) or K♣!
            let fv = feed_value(pw, card_pen, info.table_penalties, ctx, style, info);
            score += fv.max(20_000);
        } else {
            let fv = feed_value(pw, card_pen, info.table_penalties, ctx, style, info);
            let scaled_fv = (fv * prov_certainty_pct) / 100;
            let round_penalties = ctx.round.penalty_totals();
            let winner_before = ctx.scores.score(pw)
                + round_penalties[pw.index()] as u32
                + info.table_penalties as u32;
            let winner_after = winner_before + card_pen as u32;
            if style == BotStyle::HuntLeader
                && winner_before < 100
                && winner_after >= 100
                && prov_certainty_pct >= 70
            {
                // Immediate match-winning bust floor: never discard bare A♠ (+19,400) over a
                // match-clinching heart slough!
                hunt_match_bust = true;
                let bust_floor = (28_000 * prov_certainty_pct) / 100;
                score += scaled_fv.max(bust_floor);
            } else {
                score += scaled_fv;
            }
        }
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
        if feeding_moon_shooter {
            // Flat non-scaled refusal: NEVER dump Q♠ onto a moon shooter!
            score -= 35_000;
        } else {
            score += 22_000;
        }
    } else if card.suit == Suit::Hearts {
        if feeding_moon_shooter {
            // Flat non-scaled refusal: NEVER feed Hearts to a moon shooter!
            // If forced to slough a heart, shed lowest heart first to preserve high stoppers.
            score -= 16_000 + rank_val * 100;
        } else {
            // Dump high hearts first, while keeping low ducking hearts (2♥..=5♥) strictly below
            // dangerous minor Aces/Kings (3_900..4_800) regardless of my_max_heart_rank
            // (except when busting max_player to win immediately, already boosted in feed_value).
            let heart_base = match card.rank {
                Rank::Two => 200,
                Rank::Three => 450,
                Rank::Four => 700,
                Rank::Five => 1_000,
                Rank::Six => 2_200,
                Rank::Seven => 3_400,
                Rank::Eight => 4_800,
                Rank::Nine => 6_200,
                Rank::Ten => 7_800,
                Rank::Jack => 9_200,
                Rank::Queen => 10_600,
                Rank::King => 12_000,
                Rank::Ace => 13_400,
            };
            score += heart_base;
            let higher_h = info.higher_unseen(Suit::Hearts, card.rank.value());
            let lower_h = info.lower_unseen(Suit::Hearts, card.rank.value());
            if higher_h == 0 && lower_h > 0 {
                // Live master heart: guaranteed to capture a trick if led/followed!
                score += 2_600;
            } else if higher_h == 1 && lower_h >= 2 {
                score += 700;
            }
            if info.moon_threat.is_none() && !hunt_match_bust {
                if lower_h == 0 && higher_h > 0 && card.rank <= Rank::Nine {
                    // Guaranteed live ducking heart: preserve it over risky mid/high cards.
                    score -= 900;
                }
                if card.rank <= Rank::Five && info.my_max_heart_rank >= Rank::Ten.value() {
                    score -= 1_200;
                }
            }
        }
    } else if feeding_moon_shooter {
        // Under feeding_moon_shooter, invert non-penalty sloughing: shed low non-winners,
        // protect live masters and A/K stoppers (including A♠/K♠!), and suppress exit-card
        // penalties on low garbage cards.
        score -= rank_val * 250;
        let higher_s = info.higher_unseen(card.suit, card.rank.value());
        if higher_s == 0 {
            score -= 5_000;
        }
        if matches!(card.rank, Rank::Ace | Rank::King) {
            score -= 3_500;
        }
    } else if card.suit == Suit::Spades
        && info.qs_unseen_outside_hand
        && matches!(card.rank, Rank::Ace | Rank::King)
    {
        // Scale A♠/K♠ slough urgency sharply by how many low spade guards we hold.
        let guard_base = match info.my_spade_guards {
            0 | 1 => 16_000,
            2 => 13_000,
            3 => 6_500,
            _ => 3_000,
        };
        let ace_tiebreak = if card.rank == Rank::Ace { 600 } else { 0 };
        score += guard_base + ace_tiebreak;
    } else {
        // Dangerous minor honors (and spades after Q♠ is gone): A > K > Q > J > 10 > low,
        // blended with live rank (higher_unseen / lower_unseen) so live masters like 9♦
        // when 10♦..A♦ are gone are shed before duckable honors.
        let honor_val = match card.rank {
            Rank::Ace => 4_800,
            Rank::King => 3_900,
            Rank::Queen => 3_000,
            Rank::Jack => 2_100,
            Rank::Ten => 1_300,
            _ => rank_val * 90,
        };
        score += honor_val;

        let higher_s = info.higher_unseen(card.suit, card.rank.value());
        let lower_s = info.lower_unseen(card.suit, card.rank.value());
        if higher_s == 0 && lower_s > 0 {
            score += 2_600;
        } else if higher_s == 1 && lower_s >= 2 {
            score += 700;
        }

        // Extra urgency to dump an unguarded high card when our lowest card in suit isn't a true exit.
        if card.rank >= Rank::Ten
            && info.lower_unseen(card.suit, info.my_min_rank_by_suit[s_idx]) > 0
            && info.my_min_rank_by_suit[s_idx] >= Rank::Eight.value()
        {
            score += 1_200;
        }
        // Protect true exit cards (`lower_unseen == 0 && higher_unseen > 0`) when we hold a high card in the same suit.
        if lower_s == 0
            && higher_s > 0
            && suit_count >= 2
            && info.my_max_rank_by_suit[s_idx] >= Rank::Jack.value()
        {
            score -= 1_600;
        }
    }

    // 4. Void creation bonus (tapered in endgame so we don't discard our last exit card),
    //    and protect our last singleton low exit card (`cards_left <= 6`, `my_low_card_count == 1`).
    //    Skipped under `feeding_moon_shooter` so singleton stoppers (Q♦/J♦) never get a void bonus!
    if suit_count == 1 && card.suit != Suit::Hearts && !feeding_moon_shooter {
        if info.cards_left <= 6
            && info.my_low_card_count == 1
            && !card.is_queen_of_spades()
            && info.lower_unseen(card.suit, card.rank.value()) == 0
            && info.higher_unseen(card.suit, card.rank.value()) > 0
        {
            score -= 1_400;
        } else {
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
        let feeding_moon_shooter = info.is_feeding_moon_shooter(ctx, lead);

        // Dropping Q♠ under an already-played K♠ or A♠ is a jackpot play (unless feeding a shooter!).
        if card.is_queen_of_spades() && style != BotStyle::AggressiveMoon && !feeding_moon_shooter {
            score += 24_000;
        }

        // Duck with the HIGHEST safe card below current winning rank (K♦ under A♦, J♠ under Q♠),
        // EXCEPT when shooting the moon or ducking under a moon shooter (duck LOW to preserve
        // boss stoppers like K♥ under A♥ or K♦ under A♦!).
        if style == BotStyle::AggressiveMoon || feeding_moon_shooter {
            score -= rank_val * 120;
            if style != BotStyle::AggressiveMoon && immediate_penalties == 0 {
                score += weights().base_shed_bonus.max(1_200);
            }
        } else {
            score += rank_val * weights().follow_high_rank_multiplier;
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
                if let Some(shooter) = info.moon_threat
                    && pw != shooter
                    && info.is_seat_after_us(shooter)
                    && !ctx.tracker.is_void(shooter, lead)
                    && info.higher_unseen(lead, info.prov_rank) > 0
                {
                    // Shooter acts after us and can overtake `pw`'s provisional card!
                    // Blend the risk of feeding the shooter vs a fellow defender winning.
                    let higher_than_prov = info.higher_unseen(lead, info.prov_rank);
                    let non_void_total = info.non_void_opponents_total(ctx, lead).max(1) as f64;
                    let p_shooter_wins = ((1.0
                        - (1.0 - 1.0 / non_void_total).powi(higher_than_prov as i32))
                        * 100.0)
                        .round()
                        .clamp(10.0, 100.0) as i32;
                    let fv_shooter = feed_value(shooter, immediate_penalties, 0, ctx, style, info);
                    let fv_pw = feed_value(pw, immediate_penalties, 0, ctx, style, info);
                    score += (p_shooter_wins * fv_shooter + (100 - p_shooter_wins) * fv_pw) / 100;
                } else {
                    let fv = feed_value(pw, immediate_penalties, 0, ctx, style, info);
                    score += (fv * certainty) / 100;
                }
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
            score += rank_val * weights().clean_trick_rank_multiplier;

            // Bonus for cleanly shedding dangerous A♠/K♠ in 4th seat while Q♠ is still unseen,
            // so we never duck a low guard and strand A♠/K♠.
            if lead == Suit::Spades
                && info.qs_unseen_outside_hand
                && matches!(card.rank, Rank::Ace | Rank::King)
            {
                if info.my_spade_guards <= 2 {
                    score += 5_500;
                } else if info.my_spade_guards == 3 {
                    score += 2_500;
                }
            } else if matches!(lead, Suit::Clubs | Suit::Diamonds)
                && matches!(card.rank, Rank::Ace | Rank::King)
                && info.my_suit_counts[suit_index(lead)] <= 2
                && has_safe_exit_after(ctx, info, card)
            {
                // Cleanly shed bare/doubleton A♦/K♦/A♣/K♣ when we have a safe exit afterward.
                score += 1_200;
            } else if ctx.round.is_first_trick() && card.rank >= Rank::Queen {
                // Trick 1 is penalty-free: shed dangerous high Clubs cleanly.
                score += 1_200;
            }

            if let Some(shooter) = info.moon_threat {
                // Overtaking a shooter's clean side-suit lead strips their lead and denies tempo!
                if info.prov_winner == Some(shooter) {
                    score += 3_500;
                }
            } else {
                // Never overtake cleanly in Spades < Q♠ when holding Q♠ with <= 2 low guards.
                if lead == Suit::Spades
                    && info.my_has_qs
                    && info.my_spade_guards <= 2
                    && card.rank < Rank::Queen
                {
                    score -= 4_500;
                }
                // 4th-seat endgame throw-in protection: penalize winning cleanly when we have
                // no safe exit lead next trick or when opponents are all-void in `lead` while
                // we still hold another card in `lead`.
                if info.unseen_hearts_outside_hand > 0 || info.qs_unseen_outside_hand {
                    if info.cards_left <= 5
                        && info.cards_left >= 2
                        && !has_safe_exit_after(ctx, info, card)
                    {
                        score -= 6_000;
                    }
                    if info.unseen_by_suit[suit_index(lead)] == 0
                        && info.my_suit_counts[suit_index(lead)] >= 2
                    {
                        score -= 2_000;
                    }
                }
            }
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

    let qs_behind_pct =
        if lead == Suit::Spades && info.qs_unseen_outside_hand && card.rank > Rank::Queen {
            qs_behind_risk_pct(ctx, info, non_void_after)
        } else {
            0
        };

    // Estimate expected additional penalties dumped by seats acting after us.
    let expected_extra_pen: i32 = if ctx.round.is_first_trick() {
        0
    } else if lead == Suit::Hearts {
        let mut extra = non_void_after as i32;
        if void_after > 0 {
            let qs_void_behind = info
                .qs_known_holder
                .is_some_and(|h| info.is_seat_after_us(h) && ctx.tracker.is_void(h, Suit::Hearts));
            if qs_void_behind {
                extra += 13;
            } else if info.qs_unseen_outside_hand && info.qs_known_holder.is_none() {
                extra += (void_after as i32) * 5;
            }
        }
        extra
    } else {
        let mut extra = 0i32;

        // Playing A♠/K♠ in 2nd/3rd seat while Q♠ is unseen behind us is lethal;
        // scale risk by Bayesian Q♠ probability on seats behind us.
        // In moon defense, Q♠ risk is priced separately via `capture_value(immediate_penalties + 13)`
        // below so a scaled `qs_behind_pct` (<= 11) never lands in the `points <= 12` heart-capture reward.
        if qs_behind_pct > 0 && info.moon_threat.is_none() {
            extra += (11 * qs_behind_pct + 50) / 100;
        }

        // Known-void opponents acting behind us will slough!
        // Note: a Spade-void opponent CANNOT hold Q♠, so guard Q♠ slough risk with `lead != Suit::Spades`.
        if void_after > 0 {
            let qs_void_behind = lead != Suit::Spades
                && info
                    .qs_known_holder
                    .is_some_and(|h| info.is_seat_after_us(h) && ctx.tracker.is_void(h, lead));
            if qs_void_behind {
                extra += 13;
            } else if lead != Suit::Spades
                && info.qs_unseen_outside_hand
                && info.qs_known_holder.is_none()
            {
                extra += (void_after as i32) * 5;
            } else if info.unseen_hearts_outside_hand > 0 {
                extra += void_after as i32;
            }
        }

        // Hidden-void danger on round 2/3 of a minor suit when few unseen cards remain.
        if lead != Suit::Spades && unseen_suit <= 4 && non_void_after > 0 {
            let scarcity = (5 - unseen_suit as i32).max(1);
            let qs_could_be_behind = info.qs_unseen_outside_hand
                && info
                    .qs_known_holder
                    .is_none_or(|h| info.is_seat_after_us(h) && !ctx.tracker.is_void(h, lead));
            if qs_could_be_behind {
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

    if let Some(shooter) = info.moon_threat {
        let shooter_in_trick = info.prov_winner == Some(shooter)
            || (info.is_seat_after_us(shooter) && !ctx.tracker.is_void(shooter, lead));
        let real_pen = immediate_penalties
            + if lead == Suit::Hearts {
                non_void_after as i32
            } else {
                0
            };
        let mut win_val = if shooter_in_trick {
            capture_value(real_pen, ctx, style, info)
        } else {
            -(real_pen * 600)
        };
        if qs_behind_pct > 0 {
            let qs_pen = immediate_penalties + 13;
            let qs_val = if shooter_in_trick {
                capture_value(qs_pen, ctx, style, info)
            } else {
                -(qs_pen * 600)
            };
            win_val = ((100 - qs_behind_pct) * win_val + qs_behind_pct * qs_val) / 100;
        }
        // Price non-Spade void/scarcity Q♠ slough risk separately from real heart capture so
        // speculative minor-suit void Q♠ risk never leaks into `+17,500` heart-capture reward.
        if !ctx.round.is_first_trick() && lead != Suit::Spades {
            let mut qs_void_pct = 0i32;
            if void_after > 0 {
                let qs_void_behind = info
                    .qs_known_holder
                    .is_some_and(|h| info.is_seat_after_us(h) && ctx.tracker.is_void(h, lead));
                if qs_void_behind {
                    qs_void_pct = 100;
                } else if info.qs_unseen_outside_hand && info.qs_known_holder.is_none() {
                    qs_void_pct = ((void_after as i32) * 35).min(85);
                }
            }
            if qs_void_pct < 100 && unseen_suit <= 4 && non_void_after > 0 {
                let qs_could_be_behind = info.qs_unseen_outside_hand
                    && info
                        .qs_known_holder
                        .is_none_or(|h| info.is_seat_after_us(h) && !ctx.tracker.is_void(h, lead));
                if qs_could_be_behind {
                    let scarcity = (5 - unseen_suit as i32).max(1);
                    let scarcity_pct = (scarcity * (non_void_after as i32) * 8).min(50);
                    qs_void_pct = (qs_void_pct + scarcity_pct).min(100);
                }
            }
            if qs_void_pct > 0 {
                let qs_pen = immediate_penalties + 13;
                let qs_val = if shooter_in_trick {
                    capture_value(qs_pen, ctx, style, info)
                } else {
                    -(qs_pen * 600)
                };
                win_val = ((100 - qs_void_pct) * win_val + qs_void_pct * qs_val) / 100;
            } else if !shooter_in_trick
                && lead != Suit::Hearts
                && void_after > 0
                && info.unseen_hearts_outside_hand > 0
            {
                win_val -= (void_after as i32) * 600;
            }
        }
        if info.prov_winner == Some(shooter) && immediate_penalties == 0 {
            // Overtaking the shooter's clean side-suit lead strips their lead and denies tempo!
            win_val += 3_500;
        }
        // Because `will_beat_current == true`, if we lose this trick (`100 - p_win`), someone
        // acting AFTER us overtook us. When `prov_winner == Some(shooter)` (shooter already played),
        // anyone overtaking us behind us is a FELLOW DEFENDER breaking the moon or stripping lead!
        let lose_val = if info.prov_winner == Some(shooter) {
            if immediate_penalties > 0 {
                12_000
            } else {
                2_500
            }
        } else if info.is_seat_after_us(shooter) && !ctx.tracker.is_void(shooter, lead) {
            if real_pen > 0 {
                -(real_pen * 2_500)
            } else {
                -1_500
            }
        } else if immediate_penalties > 0 {
            10_000
        } else {
            0
        };
        return (p_win * win_val + (100 - p_win) * lose_val) / 100;
    }

    // Standard Cautious / HuntLeader 2nd/3rd seat overtaking:
    let mut score = (p_win * capture_value(expected_total_pen, ctx, style, info)) / 100;

    // Explicit extra penalty for throwing A♠/K♠ into unseen Q♠ behind us,
    // scaled by Bayesian Q♠ likelihood on seats acting after us.
    if qs_behind_pct > 0 {
        score -= (10_000 * qs_behind_pct) / 100;
    }

    if ctx.round.is_first_trick() {
        // Trick 1 is penalty-free: shedding high clubs (A♣/K♣/Q♣) cleanly beats ducking mid clubs!
        score += rank_val * 180;
        if card.rank >= Rank::Queen {
            score += 1_200;
        }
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

    // 1. AggressiveMoon leading: run master side suits before tipping off defenders with hearts,
    //    or duck a single unavoidable clean side-suit loser early before defenders void out!
    if style == BotStyle::AggressiveMoon {
        if !ctx.round.hearts_broken()
            && info.cards_left > 3
            && card.suit != Suit::Hearts
            && !card.is_queen_of_spades()
            && !(card.suit == Suit::Spades && info.qs_unseen_outside_hand)
            && higher_unseen > 0
            && !(higher_unseen == 1 && suit_count >= 4)
            && !(suit_count >= 6 && info.my_max_rank_by_suit[s_idx] >= Rank::King.value())
            && void_opps == 0
            && unseen_suit >= 5
        {
            let moon_eval = super::evaluate_moon_hand(ctx);
            if moon_eval.losers == 1 {
                return 24_000 - rank_val * 80;
            }
        }
        let mut score: i32 = 0;
        if higher_unseen == 0 {
            score += 12_000 + rank_val * 250;
            if card.suit != Suit::Hearts {
                // Cash master side suits first so defenders aren't tipped off early.
                score += 4_500;
            } else {
                score += weights().moon_lead_hearts_bonus;
            }
        } else {
            score -= (higher_unseen as i32) * 1_100 + rank_val * 80;
            // If forced to duck a loser, duck in a non-heart suit (0 penalties).
            if card.suit == Suit::Hearts {
                score -= 6_000;
            }
        }
        score += (suit_count as i32) * 550;
        return score;
    }

    // 2. Moon defense leading: force shooter to lose control; win a heart trick if guaranteed!
    if let Some(shooter) = info.moon_threat {
        let mut score: i32 = 0;
        if card.is_queen_of_spades() {
            // Never lead Q♠ into a moon threat!
            return -25_000;
        }
        if card.suit == Suit::Hearts {
            if ctx.tracker.is_void(shooter, Suit::Hearts) {
                // Shooter is known void in Hearts: leading ANY Heart guarantees a defender
                // takes penalties and breaks the moon! Prefer a low Heart to stay safe.
                return 14_000 + (15 - rank_val) * 100;
            }
            if higher_unseen == 0 {
                // Guaranteed to capture a heart trick ourselves and break the moon!
                return 14_000 + rank_val * 100;
            }
            // Penalize leading non-master Hearts (risks handing points straight to the shooter).
            score -= 8_000;
            if card.rank >= Rank::Ten {
                // Extra penalty to preserve high heart stoppers until guaranteed to win.
                score -= 3_000;
            }
        }
        if ctx.tracker.is_void(shooter, card.suit) {
            // Don't give the shooter a free discard!
            score -= 7_500;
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
    } else if card.suit == Suit::Spades && info.my_has_qs && card.rank < Rank::Queen {
        // Leading a low spade strips our own guards protecting Q♠ (stranding bare Q♠)!
        score -= if info.my_spade_guards <= 2 {
            5_000
        } else if info.my_spade_guards == 3 {
            2_500
        } else {
            800
        };
    }

    // (b) Guaranteed self-capture (`higher_unseen == 0` or all opponents void)
    let qs_void_danger = card.suit != Suit::Spades && info.qs_unseen_outside_hand;
    if higher_unseen == 0 || non_void_opps == 0 {
        if card.suit == Suit::Hearts {
            // Never lead a guaranteed-winning Heart (fixes HuntLeader A♥ suicide lead!).
            score -= 11_000 + rank_val * 100;
        } else if void_opps > 0 && (qs_void_danger || info.unseen_hearts_outside_hand > 0) {
            let per_void = if qs_void_danger { 7_000 } else { 2_600 };
            score -= (void_opps as i32) * per_void;
        } else if unseen_suit <= 3 && (qs_void_danger || info.unseen_hearts_outside_hand > 0) {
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
            score -= rank_val * weights().lead_rank_bias_multiplier;
        }

        // Known-void opponents can dump Q♠/hearts if we accidentally win our lead!
        if void_opps > 0 && p_win > 20 && (qs_void_danger || info.unseen_hearts_outside_hand > 0) {
            let mult = if qs_void_danger { 55 } else { 22 };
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

        // Non-Q♠ pass memory exploitation: if we passed an unseen high card (A/K) in `card.suit`,
        // leading strictly below it guarantees a non-void opponent holds a higher card (safe duck!).
        // Even passing a lower still-unseen card confirms at least one opponent isn't void in suit.
        let safe_to_lead_spade =
            card.suit != Suit::Spades || (!info.my_has_qs && !info.my_has_as && !info.my_has_ks);
        let passed_high = info.passed_high_rank_by_suit[s_idx];
        let passed_cnt = info.passed_count_by_suit[s_idx];
        if safe_to_lead_spade && passed_cnt > 0 {
            if passed_high >= Rank::King.value() && card.rank.value() < passed_high {
                if card.suit != Suit::Hearts {
                    score += 400;
                } else if ctx.round.hearts_broken() {
                    score += 200;
                    if let Some(target) = info.passed_target
                        && ((style == BotStyle::HuntLeader && target == info.max_projected_player)
                            || (info.projected_snapshot.has_strict_leader
                                && target == info.projected_snapshot.min_player))
                    {
                        score += 250;
                    }
                }
            } else if card.suit != Suit::Hearts && unseen_suit <= 5 && p_win <= 40 {
                score += 150;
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
        if (style == BotStyle::Cautious || p_win > 25) && higher_unseen > 0 && non_void_opps > 0 {
            // Price p_win-scaled heart self-capture risk so risky mid-high hearts (e.g. 9♥ at
            // p_win = 46%) don't outscore clean side-suit leads like 10♦ (including in HuntLeader!).
            score -= p_win * 45;
        }
        if style == BotStyle::HuntLeader && higher_unseen >= 1 && p_win <= 25 {
            // Safe duckable heart lead in HuntLeader puts points in play without self-capture!
            score += weights().hunt_leader_lead_base;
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

    // Endgame exit-card preservation (`cards_left <= 5`): avoid burning our only true exit card
    // (`lower_unseen == 0`) when we still have stranded high honors or live masters (in this suit
    // or any other suit) to escape later.
    if info.cards_left <= 5
        && info.lower_unseen(card.suit, card.rank.value()) == 0
        && higher_unseen > 0
        && info.my_low_card_count == 1
    {
        let has_stranded_danger = ctx.hand().iter().any(|&other| {
            other != card
                && (other.rank >= Rank::Jack
                    || (info.higher_unseen(other.suit, other.rank.value()) == 0
                        && info.lower_unseen(other.suit, other.rank.value()) > 0))
        });
        if has_stranded_danger {
            score -= 900;
        }
    }

    score
}

struct Weights {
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
    moon_lead_hearts_bonus: i32,
    base_capture_penalty: i32,
    base_capture_perpen: i32,
    base_shed_bonus: i32,
    base_shed_perpen: i32,
    clean_trick_rank_multiplier: i32,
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
        moon_lead_hearts_bonus: parse_env_i32("MDH_W_MOON_LEAD_HEARTS_BONUS").unwrap_or(1300),
        base_capture_penalty: parse_env_i32("MDH_W_BASE_CAPTURE_PENALTY").unwrap_or(2500),
        base_capture_perpen: parse_env_i32("MDH_W_BASE_CAPTURE_PERPEN").unwrap_or(1800),
        base_shed_bonus: parse_env_i32("MDH_W_BASE_SHED_BONUS").unwrap_or(1200),
        base_shed_perpen: parse_env_i32("MDH_W_BASE_SHED_PERPEN").unwrap_or(900),
        clean_trick_rank_multiplier: parse_env_i32("MDH_W_CLEAN_TRICK_RANK_MULT").unwrap_or(160),
        moon_capture_bonus: parse_env_i32("MDH_W_MOON_CAPTURE_BONUS").unwrap_or(6000),
        moon_capture_perpen: parse_env_i32("MDH_W_MOON_CAPTURE_PERPEN").unwrap_or(1800),
        moon_shed_perpen: parse_env_i32("MDH_W_MOON_SHED_PERPEN").unwrap_or(4500),
    })
}

pub fn debug_weights_string() -> String {
    let w = weights();
    format!(
        "early_hearts_lead_caution={} near100_self_capture_base={} near100_shed_perpen={} hunt_feed_perpen={} leader_feed_base={} nonleader_feed_perpen={} leader_feed_gap_per10={} endgame_feed_cap_perpen={} void_creation_bonus={} follow_high_rank_mult={} lead_rank_bias_mult={} lead_unbroken_hearts={} hunt_leader_lead_base={} moon_lead_hearts_bonus={} base_capture_penalty={} base_capture_perpen={} base_shed_bonus={} base_shed_perpen={} clean_trick_rank_mult={} moon_capture_bonus={} moon_capture_perpen={} moon_shed_perpen={}",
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
        w.moon_lead_hearts_bonus,
        w.base_capture_penalty,
        w.base_capture_perpen,
        w.base_shed_bonus,
        w.base_shed_perpen,
        w.clean_trick_rank_multiplier,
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
        // Public Committed tracker state on our own weak hand must NOT force AggressiveMoon!
        let mut t2 = tracker.clone();
        t2.set_moon_state(seat, MoonState::Committed);
        let ctx2 = make_ctx(seat, &round, &scores, &t2, BotDifficulty::NormalHeuristic);
        assert_eq!(determine_style(&ctx2), BotStyle::Cautious);
    }

    #[test]
    fn moon_defense_refuses_to_dump_kh_or_qs_onto_shooter_lead() {
        // West has already taken Q♠? No, West took 6 hearts (sole penalty taker -> moon threat).
        // West leads 8♦ (low prov_certainty_pct=25) or A♦; South is void in Diamonds and holds K♥, Q♠, 5♣.
        let mut t1 = Trick::new(PlayerPosition::West);
        t1.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        t1.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts))
            .unwrap();
        t1.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts))
            .unwrap();
        t1.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts))
            .unwrap();

        let mut t2 = Trick::new(PlayerPosition::West);
        t2.play(PlayerPosition::West, Card::new(Rank::Queen, Suit::Hearts))
            .unwrap();
        t2.play(PlayerPosition::North, Card::new(Rank::Five, Suit::Hearts))
            .unwrap();
        t2.play(PlayerPosition::East, Card::new(Rank::Six, Suit::Clubs))
            .unwrap();
        t2.play(PlayerPosition::South, Card::new(Rank::Seven, Suit::Clubs))
            .unwrap();

        for lead_rank in [Rank::Eight, Rank::Ace] {
            let mut current = Trick::new(PlayerPosition::West);
            current
                .play(PlayerPosition::West, Card::new(lead_rank, Suit::Diamonds))
                .unwrap();
            current
                .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Diamonds))
                .unwrap();
            current
                .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Diamonds))
                .unwrap();

            let hands = [
                Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
                Hand::with_cards(vec![Card::new(Rank::Five, Suit::Diamonds)]),
                Hand::with_cards(vec![
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Five, Suit::Clubs),
                ]),
                Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Diamonds)]),
            ];
            let round = RoundState::from_hands_with_state(
                hands,
                PlayerPosition::West,
                PassingDirection::Hold,
                RoundPhase::Playing,
                current,
                vec![t1.clone(), t2.clone()],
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
                Some(Card::new(Rank::Five, Suit::Clubs)),
                "moon defense must NEVER dump K♥ or Q♠ onto shooter's {:?}♦",
                lead_rank
            );
        }
    }

    #[test]
    fn moon_defense_overtakes_shooter_clean_lead_and_b2_lose_val_prefers_ally_overtake() {
        // West has taken 13 pts (Q♠) -> moon threat.
        let mut t1 = Trick::new(PlayerPosition::West);
        t1.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::North, Card::new(Rank::Queen, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::East, Card::new(Rank::Two, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::South, Card::new(Rank::Three, Suit::Spades))
            .unwrap();

        // Case 1: West leads clean 9♦; South (4th seat) holds K♦ and 4♦ -> overtake with K♦ to strip lead!
        let mut current_clean = Trick::new(PlayerPosition::West);
        current_clean
            .play(PlayerPosition::West, Card::new(Rank::Nine, Suit::Diamonds))
            .unwrap();
        current_clean
            .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Diamonds))
            .unwrap();
        current_clean
            .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Diamonds))
            .unwrap();
        let hands_clean = [
            Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
            Hand::with_cards(vec![
                Card::new(Rank::King, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Diamonds),
            ]),
            Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
        ];
        let round_clean = RoundState::from_hands_with_state(
            hands_clean,
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current_clean,
            vec![t1.clone()],
            true,
        );
        let scores = build_scores([20, 20, 20, 20]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round_clean);
        let ctx = make_ctx(
            PlayerPosition::South,
            &round_clean,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = legal_moves_for(&round_clean, PlayerPosition::South);
        assert_eq!(
            PlayPlanner::choose(&legal, &ctx),
            Some(Card::new(Rank::King, Suit::Diamonds)),
            "moon defense should overtake shooter's clean side-suit lead to strip tempo"
        );

        // Case 2: Subcase B2 in 2nd seat! West leads 8♥; North (2nd seat) holds J♥ and 2♥,
        // with K♥/A♥ still unseen behind North (held by fellow defenders East/South).
        // Playing J♥ beats West AND if East/South overtakes with K♥/A♥ that's GOOD (+12_000)!
        let mut current_hearts = Trick::new(PlayerPosition::West);
        current_hearts
            .play(PlayerPosition::West, Card::new(Rank::Eight, Suit::Hearts))
            .unwrap();
        let hands_hearts = [
            Hand::with_cards(vec![
                Card::new(Rank::Jack, Suit::Hearts),
                Card::new(Rank::Two, Suit::Hearts),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Ace, Suit::Hearts),
                Card::new(Rank::King, Suit::Hearts),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::Ten, Suit::Hearts),
            ]),
            Hand::with_cards(vec![
                Card::new(Rank::Five, Suit::Clubs),
                Card::new(Rank::Six, Suit::Clubs),
            ]),
        ];
        let round_hearts = RoundState::from_hands_with_state(
            hands_hearts,
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            current_hearts,
            vec![t1],
            true,
        );
        let mut tracker2 = UnseenTracker::new();
        tracker2.reset_for_round(&round_hearts);
        let ctx2 = make_ctx(
            PlayerPosition::North,
            &round_hearts,
            &scores,
            &tracker2,
            BotDifficulty::NormalHeuristic,
        );
        let legal2 = legal_moves_for(&round_hearts, PlayerPosition::North);
        assert_eq!(
            PlayPlanner::choose(&legal2, &ctx2),
            Some(Card::new(Rank::Jack, Suit::Hearts)),
            "Subcase B2 must overtake shooter's heart when fellow defenders act behind us"
        );
    }

    #[test]
    fn protects_qs_guards_on_lead() {
        // South holds Q♠ + single guard 2♠ alongside safe 6♦ -> must NOT lead 2♠ and strand bare Q♠!
        let seat = PlayerPosition::South;
        let round = build_round(
            seat,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::King, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::Seven, Suit::Clubs),
                ],
                vec![
                    Card::new(Rank::Nine, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Diamonds),
                ],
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
        let choice = PlayPlanner::choose(&legal, &ctx).unwrap();
        assert_ne!(
            choice,
            Card::new(Rank::Two, Suit::Spades),
            "must protect Q♠ guard 2♠ on lead"
        );
        assert_ne!(choice, Card::new(Rank::Queen, Suit::Spades));
    }

    #[test]
    fn implicit_all_void_and_spade_void_qs_guard() {
        // Construct a state where all remaining Diamonds are in South's hand (unseen_by_suit[Diamonds] == 0).
        let seat = PlayerPosition::South;
        let round = build_round(
            seat,
            [
                vec![Card::new(Rank::Two, Suit::Hearts)],
                vec![Card::new(Rank::Three, Suit::Hearts)],
                vec![
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Clubs),
                ],
                vec![Card::new(Rank::Four, Suit::Hearts)],
            ],
            &[],
            true,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        // Mark every other Diamond revealed so unseen_by_suit[Diamonds] == 0.
        for r in Rank::ORDERED {
            let c = Card::new(r, Suit::Diamonds);
            if c != Card::new(Rank::Two, Suit::Diamonds) {
                tracker.note_card_revealed(c);
            }
        }
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let info = PublicTrickInfo::build(&ctx);
        assert_eq!(info.unseen_by_suit[suit_index(Suit::Diamonds)], 0);
        assert_eq!(info.void_opponents_total(&ctx, Suit::Diamonds), 3);
        assert_eq!(info.void_after_us(&ctx, Suit::Diamonds), 3);
    }

    #[test]
    fn avoids_kingmaker_qs_dump_onto_max_player_at_94() {
        // North leads at 10, East is at 94 (max_player), South (us) is 2nd at 40, West at 50.
        // East is winning the Club trick cleanly with A♣ (4th seat South is void in Clubs).
        // Dumping Q♠ onto East pushes East to 107 >= 100 and hands immediate victory to North (10)!
        let seat = PlayerPosition::South;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![Card::new(Rank::Four, Suit::Clubs)],
                vec![Card::new(Rank::Five, Suit::Clubs)],
                vec![
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Diamonds),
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
        let scores = build_scores([10, 94, 40, 50]);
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
        assert_ne!(
            choice,
            Card::new(Rank::Queen, Suit::Spades),
            "South (40) must NOT dump Q♠ onto East (94) and kingmake North (10)"
        );
    }

    #[test]
    fn fourth_seat_avoids_endgame_throw_in_when_no_safe_exit_remains() {
        // 4th seat West holds A♦, 4♦, A♥, K♥ (4 cards left). All other diamonds are played
        // or lower; winning with A♦ forces West to lead A♥/K♥ into unseen hearts!
        // Ducking with 4♦ lets South (7♦) win and lead next trick!
        let seat = PlayerPosition::West;
        let round = build_round(
            PlayerPosition::North,
            [
                vec![
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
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
            true,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        // Mark all other diamonds, clubs, and spades revealed (genuine endgame with 4 cards left!).
        for r in Rank::ORDERED {
            let d = Card::new(r, Suit::Diamonds);
            if d != Card::new(Rank::Ace, Suit::Diamonds)
                && d != Card::new(Rank::Four, Suit::Diamonds)
            {
                tracker.note_card_revealed(d);
            }
            tracker.note_card_revealed(Card::new(r, Suit::Clubs));
            tracker.note_card_revealed(Card::new(r, Suit::Spades));
        }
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
            Some(Card::new(Rank::Four, Suit::Diamonds)),
            "4th seat must duck with 4♦ to avoid being thrown in with A♥/K♥"
        );
    }

    #[test]
    fn prob_win_trick_models_hearts_ducking_for_high_cards() {
        // K♥ with 1 higher unseen (A♥) out of 9 unseen cards across 3 opponents, 2 acting after us
        // should win ~70-90% in Hearts (opponents duck!), not 11-35%.
        let p_kh = prob_win_trick(1, 9, 2, 3);
        let p_qd = prob_win_trick(2, 9, 2, 3);
        assert!(
            (70..=95).contains(&p_kh),
            "expected K♥ p_win in 70..=95, got {p_kh}"
        );
        assert!(
            (65..=85).contains(&p_qd),
            "expected Q♦ p_win in 65..=85, got {p_qd}"
        );
    }

    #[test]
    fn prob_win_trick_is_monotonic_at_full_higher_unseen() {
        assert_eq!(prob_win_trick(4, 4, 2, 2), 0);
        assert_eq!(prob_win_trick(4, 4, 1, 2), 6);
        let mut prev = 100;
        for higher in 0..=6 {
            let p = prob_win_trick(higher, 6, 2, 2);
            assert!(
                p <= prev,
                "prob_win_trick must be monotonic: higher={higher} gave {p} > prev {prev}"
            );
            prev = p;
        }
    }

    #[test]
    fn has_safe_exit_after_skips_unbroken_hearts_and_high_win_prob_honors() {
        let seat = PlayerPosition::South;
        // South holds A♦, K♦ (only A♦ played), 2♥ (hearts unbroken!), 4♣ (all other clubs played).
        let round = build_round(
            seat,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Diamonds),
                ],
            ],
            &[],
            false, // hearts NOT broken!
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
        let info = PublicTrickInfo::build(&ctx);
        // After playing Q♣, remaining hand is [K♦, 2♥].
        // 2♥ cannot be led (hearts unbroken and K♦ is non-Heart), and K♦ has p_win > 45!
        assert!(
            !has_safe_exit_after(&ctx, &info, Card::new(Rank::Queen, Suit::Clubs)),
            "unbroken 2♥ and high-p_win K♦ must not count as safe exits"
        );
    }

    #[test]
    fn endgame_preserves_singleton_exit_when_stranded_master_in_other_suit() {
        // 4 cards left: [2♣ (sole true exit!), 7♦ (duckable), A♦ (stranded master), 9♥].
        let seat = PlayerPosition::South;
        let round = build_round(
            seat,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Ten, Suit::Diamonds),
                ],
            ],
            &[],
            true,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        // Mark 2♦..4♦ revealed so 7♦ is NOT a true exit (5♦, 6♦ still unseen), only 2♣ is!
        for r in [Rank::Two, Rank::Three, Rank::Four] {
            tracker.note_card_revealed(Card::new(r, Suit::Diamonds));
        }
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let info = PublicTrickInfo::build(&ctx);
        assert_eq!(info.my_low_card_count, 1);
        let s_2c = score_candidate(
            Card::new(Rank::Two, Suit::Clubs),
            &ctx,
            BotStyle::Cautious,
            &info,
        );
        // Build identical hand WITHOUT stranded A♦ (replace A♦ with 8♦ so no Jack+ / live master)
        let round_no_master = build_round(
            seat,
            [
                vec![
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                ],
                vec![
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Seven, Suit::Diamonds),
                    Card::new(Rank::Eight, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Queen, Suit::Clubs),
                    Card::new(Rank::Jack, Suit::Diamonds),
                    Card::new(Rank::Ten, Suit::Diamonds),
                ],
            ],
            &[],
            true,
        );
        let mut tracker2 = UnseenTracker::new();
        tracker2.reset_for_round(&round_no_master);
        for r in [Rank::Two, Rank::Three, Rank::Four] {
            tracker2.note_card_revealed(Card::new(r, Suit::Diamonds));
        }
        let ctx2 = make_ctx(
            seat,
            &round_no_master,
            &scores,
            &tracker2,
            BotDifficulty::NormalHeuristic,
        );
        let info2 = PublicTrickInfo::build(&ctx2);
        let s_2c_no_master = score_candidate(
            Card::new(Rank::Two, Suit::Clubs),
            &ctx2,
            BotStyle::Cautious,
            &info2,
        );
        assert!(
            s_2c <= s_2c_no_master - 900,
            "singleton 2♣ exit must be penalized by -900 when stranded A♦ sits in another suit (got {s_2c} vs {s_2c_no_master})"
        );
    }

    #[test]
    fn prob_win_trick_scarce_suit_does_not_collapse_to_four_percent() {
        // 1 unseen card in suit (and it's higher), 1 non-void seat after us, 3 non-void opponents total:
        // P(that 1 card is NOT in the 1 seat after us) = (1 - 1/3)^1 = 67%!
        assert_eq!(prob_win_trick(1, 1, 1, 3), 67);
        assert_eq!(prob_win_trick(1, 1, 2, 3), 33);
        assert_eq!(prob_win_trick(2, 2, 1, 3), 44);
        assert_eq!(prob_win_trick(1, 2, 1, 3), 67);
        assert_eq!(prob_win_trick(1, 1, 1, 2), 50);
        // When all non-void opponents act after us, whoever holds the higher card MUST beat us -> 0%.
        assert_eq!(prob_win_trick(1, 1, 3, 3), 0);
    }

    #[test]
    fn r10_hunt_leader_match_bust_heart_slough_beats_bare_ace_spades() {
        // Exact [20, 99, 50, 50] counterexample:
        // North (us, 20) is sole leader; East (99) is winning a Diamonds trick with A♦ (100% certain).
        // North is void in Diamonds and holds bare A♠ (with Q♠ unseen -> +19,400 w/ void bonus),
        // 2♥ (lowest unseen heart, with K♥ in hand -> previously penalized -900/-1,200), and K♥.
        // Sloughing a heart busts East from 99 -> 100 and CLINCHES THE MATCH immediately!
        let seat = PlayerPosition::North;
        let round = build_round(
            PlayerPosition::East,
            [
                // North (8 cards so void bonus +2,800 is active on bare A♠!)
                vec![
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                    Card::new(Rank::Two, Suit::Clubs),
                    Card::new(Rank::Three, Suit::Clubs),
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Five, Suit::Clubs),
                    Card::new(Rank::Six, Suit::Clubs),
                ],
                // East (7 cards remaining after leading A♦)
                vec![
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Clubs),
                    Card::new(Rank::Nine, Suit::Clubs),
                    Card::new(Rank::Ten, Suit::Clubs),
                ],
                // South (7 cards remaining after following 4♦)
                vec![
                    Card::new(Rank::Two, Suit::Spades),
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Clubs),
                    Card::new(Rank::Queen, Suit::Clubs),
                ],
                // West (7 cards remaining after following 5♦)
                vec![
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Hearts),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::King, Suit::Clubs),
                    Card::new(Rank::Ace, Suit::Clubs),
                ],
            ],
            &[
                (PlayerPosition::East, Card::new(Rank::Ace, Suit::Diamonds)),
                (PlayerPosition::South, Card::new(Rank::Four, Suit::Diamonds)),
                (PlayerPosition::West, Card::new(Rank::Five, Suit::Diamonds)),
            ],
            true,
        );
        let scores = build_scores([20, 99, 50, 50]);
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

        // Even if North only holds bare A♠ and 2♥ (+ non-heart fillers), 2♥ MUST beat bare A♠!
        let info = PublicTrickInfo::build(&ctx);
        let s_2h = score_candidate(
            Card::new(Rank::Two, Suit::Hearts),
            &ctx,
            BotStyle::HuntLeader,
            &info,
        );
        let s_as = score_candidate(
            Card::new(Rank::Ace, Suit::Spades),
            &ctx,
            BotStyle::HuntLeader,
            &info,
        );
        assert!(
            s_2h > s_as,
            "match-clinching 2♥ ({s_2h}) must strictly beat bare A♠ ({s_as}) in HuntLeader [20, 99, 50, 50]"
        );
        let chosen = PlayPlanner::choose(&round.legal_cards(seat), &ctx).unwrap();
        assert_eq!(
            chosen.suit,
            Suit::Hearts,
            "PlayPlanner must slough a match-clinching Heart over bare A♠, got {chosen}"
        );
    }

    #[test]
    fn r10_moon_defense_slough_does_not_give_void_bonus_to_singleton_stopper() {
        // West is a moon shooter (committed) winning a Clubs trick with A♣.
        // North (us) is void in Clubs with 8 cards: singleton Q♦ stopper vs multi-card low 3♠/4♠.
        // Under feeding_moon_shooter, Q♦ must NOT get a +2,800 void-creation bonus!
        let seat = PlayerPosition::North;
        let round = build_round(
            PlayerPosition::West,
            [
                vec![
                    Card::new(Rank::Queen, Suit::Diamonds), // singleton stopper!
                    Card::new(Rank::Three, Suit::Spades),
                    Card::new(Rank::Four, Suit::Spades),
                    Card::new(Rank::Five, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                    Card::new(Rank::Three, Suit::Hearts),
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Spades),
                    Card::new(Rank::Seven, Suit::Spades),
                    Card::new(Rank::Eight, Suit::Spades),
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                    Card::new(Rank::Eight, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Diamonds),
                    Card::new(Rank::Nine, Suit::Spades),
                    Card::new(Rank::Ten, Suit::Spades),
                    Card::new(Rank::Jack, Suit::Spades),
                    Card::new(Rank::Nine, Suit::Hearts),
                    Card::new(Rank::Ten, Suit::Hearts),
                    Card::new(Rank::Jack, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Four, Suit::Diamonds),
                    Card::new(Rank::Five, Suit::Diamonds),
                    Card::new(Rank::Six, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Spades),
                    Card::new(Rank::Ace, Suit::Spades),
                    Card::new(Rank::Queen, Suit::Hearts),
                    Card::new(Rank::King, Suit::Hearts),
                ],
            ],
            &[(PlayerPosition::West, Card::new(Rank::Ace, Suit::Clubs))],
            true,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        // Mark West as committed moon shooter with sole penalties via trick history simulation:
        // Directly construct a round with West having taken 6 pts in trick history.
        let mut trick_hist = Trick::new(PlayerPosition::West);
        trick_hist
            .play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        trick_hist
            .play(PlayerPosition::North, Card::new(Rank::Six, Suit::Hearts))
            .unwrap();
        trick_hist
            .play(PlayerPosition::East, Card::new(Rank::Seven, Suit::Hearts))
            .unwrap();
        trick_hist
            .play(PlayerPosition::South, Card::new(Rank::Eight, Suit::Hearts))
            .unwrap();
        let mut trick_hist2 = Trick::new(PlayerPosition::West);
        trick_hist2
            .play(PlayerPosition::West, Card::new(Rank::King, Suit::Hearts))
            .unwrap();
        trick_hist2
            .play(PlayerPosition::North, Card::new(Rank::Nine, Suit::Hearts))
            .unwrap();
        trick_hist2
            .play(PlayerPosition::East, Card::new(Rank::Ten, Suit::Hearts))
            .unwrap();
        trick_hist2
            .play(PlayerPosition::South, Card::new(Rank::Jack, Suit::Hearts))
            .unwrap();
        let mut cur = Trick::new(PlayerPosition::West);
        cur.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Clubs))
            .unwrap();
        let round_moon = RoundState::from_hands_with_state(
            [
                round.hand(PlayerPosition::North).clone(),
                round.hand(PlayerPosition::East).clone(),
                round.hand(PlayerPosition::South).clone(),
                round.hand(PlayerPosition::West).clone(),
            ],
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur,
            vec![trick_hist, trick_hist2],
            true,
        );
        tracker.reset_for_round(&round_moon);
        let ctx = make_ctx(
            seat,
            &round_moon,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let info = PublicTrickInfo::build(&ctx);
        assert_eq!(info.moon_threat, Some(PlayerPosition::West));
        assert!(info.is_feeding_moon_shooter(&ctx, Suit::Clubs));
        let s_qd = score_candidate(
            Card::new(Rank::Queen, Suit::Diamonds),
            &ctx,
            BotStyle::Cautious,
            &info,
        );
        let s_3s = score_candidate(
            Card::new(Rank::Three, Suit::Spades),
            &ctx,
            BotStyle::Cautious,
            &info,
        );
        assert!(
            s_3s > s_qd,
            "under feeding_moon_shooter, low garbage 3♠ ({s_3s}) must beat singleton stopper Q♦ ({s_qd})"
        );
    }

    #[test]
    fn r10_moon_defense_lead_penalizes_shooter_void_suit_strongly() {
        // West is moon shooter (8 pts sole taker) and is KNOWN VOID in Diamonds, NOT void in Clubs.
        // North (us) is on lead holding 2♦ (low, shooter void) and K♣ (high, p_win=100, shooter must follow).
        // With -7,500 void penalty, North MUST lead K♣ to force West to follow rather than giving
        // West a free discard on 2♦!
        let seat = PlayerPosition::North;
        let mut hist1 = Trick::new(PlayerPosition::West);
        hist1
            .play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        hist1
            .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts))
            .unwrap();
        hist1
            .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts))
            .unwrap();
        hist1
            .play(PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts))
            .unwrap();
        let mut hist2 = Trick::new(PlayerPosition::West);
        hist2
            .play(PlayerPosition::West, Card::new(Rank::King, Suit::Hearts))
            .unwrap();
        hist2
            .play(PlayerPosition::North, Card::new(Rank::Five, Suit::Hearts))
            .unwrap();
        hist2
            .play(PlayerPosition::East, Card::new(Rank::Six, Suit::Hearts))
            .unwrap();
        hist2
            .play(PlayerPosition::South, Card::new(Rank::Seven, Suit::Hearts))
            .unwrap();
        let round = RoundState::from_hands_with_state(
            [
                Hand::with_cards(vec![
                    Card::new(Rank::Two, Suit::Diamonds),
                    Card::new(Rank::King, Suit::Clubs),
                ]),
                Hand::with_cards(vec![
                    Card::new(Rank::Ace, Suit::Diamonds),
                    Card::new(Rank::Two, Suit::Clubs),
                ]),
                Hand::with_cards(vec![
                    Card::new(Rank::King, Suit::Diamonds),
                    Card::new(Rank::Three, Suit::Clubs),
                ]),
                Hand::with_cards(vec![
                    Card::new(Rank::Four, Suit::Clubs),
                    Card::new(Rank::Eight, Suit::Hearts),
                ]),
            ],
            seat,
            PassingDirection::Hold,
            RoundPhase::Playing,
            Trick::new(seat),
            vec![hist1, hist2],
            true,
        );
        let scores = build_scores([10, 10, 10, 10]);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        tracker.note_void(PlayerPosition::West, Suit::Diamonds);
        let ctx = make_ctx(
            seat,
            &round,
            &scores,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let info = PublicTrickInfo::build(&ctx);
        assert_eq!(info.moon_threat, Some(PlayerPosition::West));
        let s_2d = score_candidate(
            Card::new(Rank::Two, Suit::Diamonds),
            &ctx,
            BotStyle::Cautious,
            &info,
        );
        let s_kc = score_candidate(
            Card::new(Rank::King, Suit::Clubs),
            &ctx,
            BotStyle::Cautious,
            &info,
        );
        assert!(
            s_kc > s_2d,
            "moon defense lead must force shooter to follow K♣ ({s_kc}) rather than leading shooter-void 2♦ ({s_2d})"
        );
    }

    #[test]
    fn r10_prob_win_trick_is_continuous_at_higher_unseen_2_vs_3() {
        // Previously `higher_unseen >= unseen_in_suit` collapsed from 33%/44% straight to 4%!
        let p_2_of_3 = prob_win_trick(2, 3, 1, 3);
        let p_3_of_3 = prob_win_trick(3, 3, 1, 3);
        let p_2_of_2 = prob_win_trick(2, 2, 1, 3);
        assert_eq!(p_2_of_2, 44);
        assert_eq!(p_2_of_3, 33);
        assert_eq!(p_3_of_3, 30); // (2/3)^3 = 29.6% -> 30% (no 11x cliff to 4%!)
        assert!(
            p_3_of_3 <= p_2_of_3 && p_2_of_3 - p_3_of_3 <= 10,
            "expected smooth monotonicity between higher=2 ({p_2_of_3}) and higher=3 ({p_3_of_3})"
        );
        // Also monotonic for `after = 1, total = 2` across all `higher <= unseen`
        let mut prev = 100;
        for higher in 0..=4 {
            let p = prob_win_trick(higher, 4, 1, 2);
            assert!(
                p <= prev,
                "prob_win_trick(higher={higher}, 4, 1, 2) = {p} > prev {prev}"
            );
            prev = p;
        }
    }
}
