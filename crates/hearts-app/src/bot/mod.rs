mod adviser;
mod endgame;
pub mod nn_eval;
mod pass;
pub(crate) mod play;
pub mod search;
pub mod search_deep;
mod tracker;

pub use adviser::play_bias;
pub use pass::PassPlanner;
pub use play::{PlayPlanner, debug_weights_string};
pub use search::{PlayPlannerHard, debug_hard_weights_string};
#[allow(unused_imports)]
pub use tracker::{MoonState, SampledWorld, UnseenTracker};

use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::RoundState;
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use web_time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BotDifficulty {
    EasyLegacy,
    #[default]
    NormalHeuristic,
    FutureHard,
    SearchLookahead,
}

impl BotDifficulty {
    pub fn from_env() -> Self {
        static CACHED: OnceLock<BotDifficulty> = OnceLock::new();
        *CACHED.get_or_init(|| match std::env::var("MDH_BOT_DIFFICULTY") {
            Ok(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "easy" => BotDifficulty::EasyLegacy,
                "legacy" => BotDifficulty::EasyLegacy,
                "normal" => BotDifficulty::NormalHeuristic,
                "default" => BotDifficulty::NormalHeuristic,
                "hard" => BotDifficulty::FutureHard,
                "future" => BotDifficulty::FutureHard,
                "search" => BotDifficulty::SearchLookahead,
                "lookahead" => BotDifficulty::SearchLookahead,
                _ => BotDifficulty::default(),
            },
            Err(_) => BotDifficulty::default(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotStyle {
    Cautious,
    AggressiveMoon,
    HuntLeader,
}

#[derive(Debug, Clone, Copy)]
pub struct ScoreSnapshot {
    pub min_score: u32,
    pub max_score: u32,
    pub min_player: PlayerPosition,
    pub max_player: PlayerPosition,
    #[allow(dead_code)]
    pub leader_gap: u32,
    pub has_strict_leader: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct BotContext<'a> {
    pub seat: PlayerPosition,
    pub round: &'a RoundState,
    pub scores: ScoreBoard,
    pub passing_direction: PassingDirection,
    pub tracker: &'a UnseenTracker,
    pub difficulty: BotDifficulty,
    pub controller_bias_delta: Option<i32>,
}

#[derive(Debug, Clone, Copy)]
pub struct DecisionLimit<'a> {
    pub deadline: Option<Instant>,
    pub cancel: Option<&'a AtomicBool>,
}

impl<'a> DecisionLimit<'a> {
    pub fn expired(&self) -> bool {
        if let Some(cancel) = self.cancel
            && cancel.load(Ordering::Relaxed)
        {
            return true;
        }
        if let Some(deadline) = self.deadline
            && Instant::now() >= deadline
        {
            return true;
        }
        false
    }

    #[allow(dead_code)]
    pub fn remaining_millis(&self) -> Option<u32> {
        self.deadline.map(|deadline| {
            let now = Instant::now();
            if deadline <= now {
                0
            } else {
                (deadline - now).as_millis().min(u32::MAX as u128) as u32
            }
        })
    }
}

impl<'a> BotContext<'a> {
    pub fn new(
        seat: PlayerPosition,
        round: &'a RoundState,
        scores: impl Into<ScoreBoard>,
        passing_direction: PassingDirection,
        tracker: &'a UnseenTracker,
        difficulty: BotDifficulty,
    ) -> Self {
        let scores = scores.into();
        Self {
            seat,
            round,
            scores,
            passing_direction,
            tracker,
            difficulty,
            controller_bias_delta: None,
        }
    }

    pub fn with_controller_bias_delta(mut self, delta: Option<i32>) -> Self {
        self.controller_bias_delta = delta;
        self
    }

    pub fn hand(&self) -> &'a Hand {
        self.round.hand(self.seat)
    }

    pub fn cards_played(&self) -> usize {
        52usize.saturating_sub(self.tracker.unseen_count())
    }
}

pub fn determine_style(ctx: &BotContext<'_>) -> BotStyle {
    let snapshot = snapshot_scores(ctx.scores);
    let my_score = ctx.scores.score(ctx.seat);
    let totals = ctx.round.penalty_totals();
    let others_penalties: u8 = PlayerPosition::LOOP
        .iter()
        .copied()
        .filter(|&seat| seat != ctx.seat)
        .map(|seat| totals[seat.index()])
        .sum();

    // Strictly evaluate moon attempt from our own private hand + public penalties.
    // NEVER blindly trust `tracker.moon_state(ctx.seat)` (which is public opponent inference),
    // otherwise an accidental Q♠ capture or clean tricks can hijack a garbage hand into AggressiveMoon.
    if others_penalties == 0 && should_try_shoot_moon(ctx, my_score, &snapshot) {
        return BotStyle::AggressiveMoon;
    }

    // HuntLeader (pushing an opponent >= 100 to end the match) ONLY makes sense
    // when WE are strictly in sole 1st place (unique lowest PROJECTED score including
    // current-round penalties), nobody has already crossed 100 (no overtime / already-busted
    // match), and an unbusted opponent is within striking distance of 100.
    let mut min_projected = u32::MAX;
    let mut min_count = 0usize;
    let mut max_unbusted_projected = 0u32;
    let mut max_unbusted_player = ctx.seat;
    let mut any_already_busted = false;
    for seat in PlayerPosition::LOOP {
        let p = ctx.scores.score(seat) + totals[seat.index()] as u32;
        if p < min_projected {
            min_projected = p;
            min_count = 1;
        } else if p == min_projected {
            min_count += 1;
        }
        if p >= 100 {
            any_already_busted = true;
        } else if p > max_unbusted_projected {
            max_unbusted_projected = p;
            max_unbusted_player = seat;
        }
    }
    let my_projected = my_score + totals[ctx.seat.index()] as u32;
    let we_are_sole_leader = min_count == 1
        && my_projected == min_projected
        && max_unbusted_projected > min_projected
        && max_unbusted_player != ctx.seat;
    if we_are_sole_leader && !any_already_busted {
        if matches!(
            ctx.difficulty,
            BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
        ) && max_unbusted_projected >= 85
        {
            return BotStyle::HuntLeader;
        }
        if max_unbusted_projected >= 90 {
            return BotStyle::HuntLeader;
        }
    }

    BotStyle::Cautious
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MoonHandEval {
    pub winners: usize,
    pub losers: usize,
    pub strict_losers: usize,
    pub has_heart_control: bool,
    pub heart_count: usize,
}

pub(super) fn evaluate_moon_hand(ctx: &BotContext<'_>) -> MoonHandEval {
    let hand = ctx.hand();
    let mut winners = 0usize;
    let mut losers = 0usize;
    let mut strict_losers = 0usize;
    let mut has_heart_control = false;
    let mut heart_count = 0usize;

    for suit in Suit::ALL {
        let mut suit_cards: Vec<Rank> = hand
            .iter()
            .filter(|c| c.suit == suit)
            .map(|c| c.rank)
            .collect();
        if suit_cards.is_empty() {
            continue;
        }
        suit_cards.sort_by_key(|a| std::cmp::Reverse(a.value()));
        let suit_len = suit_cards.len();
        if suit == Suit::Hearts {
            heart_count = suit_len;
        }

        let unseen_opp_in_suit = Rank::ORDERED
            .iter()
            .copied()
            .filter(|&r| {
                let c = Card::new(r, suit);
                !hand.contains(c) && ctx.tracker.is_unseen(c)
            })
            .count();

        let live_ranks: Vec<Rank> = Rank::ORDERED
            .iter()
            .copied()
            .rev()
            .filter(|&r| {
                let c = Card::new(r, suit);
                hand.contains(c) || ctx.tracker.is_unseen(c)
            })
            .collect();
        // Ensure descending order (Rank::ORDERED is ascending 2..=A, so .rev() is A..=2).
        debug_assert!(live_ranks.windows(2).all(|w| w[0].value() > w[1].value()));
        let top3_gaps = live_ranks
            .iter()
            .take(3)
            .filter(|&&r| !hand.contains(Card::new(r, suit)))
            .count();
        let top4_gaps = live_ranks
            .iter()
            .take(4)
            .filter(|&&r| !hand.contains(Card::new(r, suit)))
            .count();
        let top5_gaps = live_ranks
            .iter()
            .take(5)
            .filter(|&&r| !hand.contains(Card::new(r, suit)))
            .count();

        // Genuine running control in a long suit:
        // - Top 3 live cards solid (e.g. A-K-Q-x-x-x) with length >= 6, OR
        // - At most 1 gap among top 4 live cards with length >= 7 (or at most 1 gap in top 5 with length >= 6).
        // Prevents A-K-5-4-3-2 (missing Q, J, 10) from falsely marking 2..=5 as winners.
        let long_running = suit_len >= 6
            && (top3_gaps == 0 || (top4_gaps <= 1 && (top5_gaps <= 1 || suit_len >= 7)));

        let mut top_solid = 0usize;
        let mut suit_strict_non_top = 0usize;
        let mut seen_one_gap_loser = false;

        for &rank in &suit_cards {
            let higher_out = Rank::ORDERED
                .iter()
                .copied()
                .filter(|&r| {
                    r.value() > rank.value()
                        && !hand.contains(Card::new(r, suit))
                        && ctx.tracker.is_unseen(Card::new(r, suit))
                })
                .count();

            if higher_out == 0 {
                top_solid += 1;
            } else {
                suit_strict_non_top += 1;
            }

            // When `!long_running` and `higher_out == 1 && suit_len >= 4`, the first card
            // loses to the unseen higher card (cap missing-Ace winners to at most `suit_len - 1`).
            let is_winner = if higher_out == 0 || long_running {
                true
            } else if higher_out == 1 && suit_len >= 4 {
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
        }

        if suit == Suit::Hearts && top_solid >= 1 {
            // While >= 6 opponent hearts remain unseen (passing, Trick 1 after 2♣, and early
            // tricks), require >= 3 hearts or >= 2 solid top hearts (e.g. A-K♥) so a bare
            // singleton A♥ never triggers bogus moon control; once few opponent hearts remain,
            // a single live boss heart suffices.
            has_heart_control = if unseen_opp_in_suit >= 6 {
                heart_count >= 3 || (heart_count >= 2 && top_solid >= 2)
            } else {
                true
            };
        }

        // Strict losers: cards that are NOT guaranteed top-contiguous winners (`higher_out > 0`),
        // unless our solid top run is at least as long as ALL remaining opponent cards in `suit`
        // (cashing `top_solid` masters forces every opponent void in `suit`).
        if top_solid < unseen_opp_in_suit {
            strict_losers += suit_strict_non_top;
        }
    }

    MoonHandEval {
        winners,
        losers,
        strict_losers,
        has_heart_control,
        heart_count,
    }
}

fn should_try_shoot_moon(ctx: &BotContext<'_>, my_score: u32, snapshot: &ScoreSnapshot) -> bool {
    let hand = ctx.hand();
    if hand.is_empty() {
        return false;
    }

    let totals = ctx.round.penalty_totals();
    let my_round_penalties = totals[ctx.seat.index()];
    let eval = evaluate_moon_hand(ctx);
    let trailing = my_score > snapshot.min_score + 15;

    let hunt_threshold = if matches!(
        ctx.difficulty,
        BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
    ) {
        85
    } else {
        90
    };
    let sole_leader_with_bustable_opp = snapshot.has_strict_leader
        && snapshot.min_player == ctx.seat
        && snapshot.max_score < 100
        && snapshot.max_score >= hunt_threshold;

    if matches!(
        ctx.round.phase(),
        hearts_core::model::round::RoundPhase::Passing(_)
    ) {
        if !eval.has_heart_control {
            return false;
        }
        // Sole leader with a bustable opponent (< 100, >= hunt_threshold): fall through to
        // HuntLeader instead of gambling a pass-phase moon attempt that risks busting.
        if sole_leader_with_bustable_opp {
            return false;
        }
        // Late-match competitive guard (`my_score >= 75` while still in contention):
        // suppress marginal passing moons to avoid an unnecessary 100-point bust.
        if my_score >= 75 && my_score <= snapshot.min_score + 20 && eval.losers > 2 {
            return false;
        }
        let effective_losers = eval.losers.saturating_sub(3);
        if trailing {
            return eval.winners >= 7 && effective_losers <= 3;
        }
        return eval.winners >= 8 && effective_losers <= 2;
    }

    // If the current trick already carries penalties (or we are void and hold only penalty cards)
    // and we cannot legally overtake the provisional winner, an opponent is guaranteed to take
    // penalties on this trick and break our moon. Abort immediately so `score_slough` sheds Q♠
    // and high hearts onto the moon-breaker instead of hoarding them for a dead moon.
    let trick = ctx.round.current_trick();
    let mut on_lead_or_can_win = true;
    if !trick.plays().is_empty()
        && !trick.plays().iter().any(|p| p.position == ctx.seat)
        && let Some(lead_suit) = trick.lead_suit()
    {
        let prov_rank = trick
            .plays()
            .iter()
            .filter(|p| p.card.suit == lead_suit)
            .map(|p| p.card.rank.value())
            .max()
            .unwrap_or(0);
        let can_win_trick = hand
            .iter()
            .any(|c| c.suit == lead_suit && c.rank.value() > prov_rank);
        on_lead_or_can_win = can_win_trick;
        let must_drop_penalty =
            !hand.iter().any(|c| c.suit == lead_suit) && hand.iter().all(|c| c.penalty_value() > 0);
        if !can_win_trick && (trick.penalty_total() > 0 || must_drop_penalty) {
            return false;
        }
    }

    // Verify all 26 penalty points are still physically attainable (already won by us, on the
    // current trick, in our hand, or playable by opponents within the remaining tricks).
    let on_table = |c: Card| trick.plays().iter().any(|p| p.card == c);
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let mut my_hand_penalties: u32 = 0;
    let mut qs_unseen_in_opp = false;
    if !on_table(qs) {
        if hand.contains(qs) {
            my_hand_penalties += 13;
        } else if ctx.tracker.is_unseen(qs) {
            qs_unseen_in_opp = true;
        }
    }
    let mut unseen_opp_hearts: u32 = 0;
    for rank in Rank::ORDERED {
        let h = Card::new(rank, Suit::Hearts);
        if !on_table(h) {
            if hand.contains(h) {
                my_hand_penalties += 1;
            } else if ctx.tracker.is_unseen(h) {
                unseen_opp_hearts += 1;
            }
        }
    }
    let opp_plays_in_current = trick
        .plays()
        .iter()
        .filter(|p| p.position != ctx.seat)
        .count();
    let opp_cards_to_play = if on_lead_or_can_win {
        (3 * hand.len()).saturating_sub(opp_plays_in_current) as u32
    } else {
        (3 * hand.len().saturating_sub(1)) as u32
    };
    let max_opp_penalties = if qs_unseen_in_opp && opp_cards_to_play > 0 {
        13 + (opp_cards_to_play - 1).min(unseen_opp_hearts)
    } else {
        opp_cards_to_play.min(unseen_opp_hearts)
    };
    let available_penalties: u32 = my_round_penalties as u32
        + trick.penalty_total() as u32
        + my_hand_penalties
        + max_opp_penalties;
    if available_penalties < 26 {
        return false;
    }

    // 100%-locked moon (zero STRICT losers): bypasses `cards_played > 16` and `my_score >= 75`,
    // and never requires `has_heart_control` when on lead or able to win the current trick
    // (winning every remaining trick captures all 26 penalty points even with 0 hearts).
    if eval.strict_losers == 0
        && (on_lead_or_can_win || my_round_penalties > 0 || eval.has_heart_control)
    {
        return true;
    }

    // Mid-round continuation once we already hold substantial sole penalties.
    // Require heart boss control (or zero unseen opponent hearts / zero strict losers) and,
    // in <= 5-card endgames, at most 1 non-winner so accidental Q♠ + 0 hearts + 2 losers
    // never hijacks a normal hand into AggressiveMoon.
    let min_cont_winners = if hand.len() <= 5 {
        hand.len().saturating_sub(1)
    } else {
        hand.len().saturating_sub(2)
    };
    if my_round_penalties >= 6
        && eval.winners > 0
        && eval.losers <= 2
        && eval.winners >= min_cont_winners
        && (eval.has_heart_control || unseen_opp_hearts == 0 || eval.strict_losers == 0)
    {
        return true;
    }

    // Allow a strong 1-loser moon run (holding boss heart control and >= 3 hearts or sole pts)
    // to continue past Trick 4 while cashing clean side masters before running hearts.
    let strong_one_loser_run = eval.losers <= 1
        && eval.has_heart_control
        && eval.winners >= hand.len().saturating_sub(1)
        && (eval.heart_count >= 3 || my_round_penalties > 0);

    if ctx.cards_played() > 16 && my_round_penalties == 0 && !strong_one_loser_run {
        return false;
    }

    // Match-aware late-match gating at my_score >= 75:
    // - When competitive (`my_score <= snapshot.min_score + 20`), suppress marginal moons to
    //   avoid an unnecessary 100-point bust.
    // - When badly trailing (`my_score > snapshot.min_score + 20` and a rival >= 80 or
    //   `min_score <= 55`), allow desperation moons (`winners >= 7 && losers <= 3`).
    let rival_near_bust = PlayerPosition::LOOP
        .iter()
        .copied()
        .any(|s| s != ctx.seat && ctx.scores.score(s) >= 80);
    let desperation_trailing = my_score >= 75
        && my_score > snapshot.min_score + 20
        && (rival_near_bust || snapshot.min_score <= 55);
    if my_round_penalties == 0 && sole_leader_with_bustable_opp {
        return false;
    }

    if my_score >= 75
        && my_round_penalties == 0
        && my_score <= snapshot.min_score + 20
        && (eval.losers > 2 || ctx.cards_played() >= 8)
    {
        return false;
    }

    if !eval.has_heart_control && my_round_penalties == 0 {
        return false;
    }

    let min_endgame_winners = if my_round_penalties > 0 { 2 } else { 4 };
    (eval.winners >= 9 && eval.losers <= 4)
        || (eval.winners >= 8 && eval.losers <= 2)
        || (trailing && eval.winners >= 8 && eval.losers <= 3)
        || (desperation_trailing && eval.winners >= 7 && eval.losers <= 3 && eval.has_heart_control)
        || (hand.len() <= 9
            && eval.losers <= 1
            && eval.winners >= hand.len().saturating_sub(1)
            && eval.winners >= min_endgame_winners)
}

/// Returns `Some(shooter)` if an opponent is actively threatening to shoot the moon:
/// they are the sole penalty taker with >= 5 pts (or >= 4 pts with >= 2 tricks won),
/// or are publicly `MoonState::Committed`, while NO other seat has taken any penalty points.
/// Never panics on `MoonState::Considering` with 0 penalties (e.g. Trick 1 A♣).
pub fn opponent_moon_threat(ctx: &BotContext<'_>) -> Option<PlayerPosition> {
    let totals = ctx.round.penalty_totals();
    let mut sole_taker: Option<PlayerPosition> = None;
    let mut taker_count = 0usize;

    for seat in PlayerPosition::LOOP.iter().copied() {
        if totals[seat.index()] > 0 {
            taker_count += 1;
            sole_taker = Some(seat);
        }
    }

    // Once 2+ seats hold penalties, nobody can shoot the moon.
    if taker_count >= 2 {
        return None;
    }

    if let Some(seat) = sole_taker {
        if seat == ctx.seat {
            return None;
        }
        let pts = totals[seat.index()];
        if pts >= 5 || ctx.tracker.moon_state(seat) == MoonState::Committed {
            return Some(seat);
        }
        if pts >= 4 {
            let tricks_won = ctx
                .round
                .trick_history()
                .iter()
                .filter(|t| t.winner() == Some(seat))
                .count();
            if tricks_won >= 2 {
                return Some(seat);
            }
        }
        return None;
    }

    // 0 penalties taken so far: respect explicit Committed state on an opponent, never Considering.
    PlayerPosition::LOOP
        .iter()
        .copied()
        .find(|&seat| seat != ctx.seat && ctx.tracker.moon_state(seat) == MoonState::Committed)
}

pub(crate) fn snapshot_scores(scores: ScoreBoard) -> ScoreSnapshot {
    let mut min_score = u32::MAX;
    let mut max_score = u32::MIN;
    let mut min_player = PlayerPosition::North;
    let mut max_player = PlayerPosition::North;
    let mut second_highest = 0u32;
    let mut max_unique = true;
    let mut min_unique = true;

    for seat in PlayerPosition::LOOP.iter().copied() {
        let value = scores.score(seat);
        if value < min_score {
            min_score = value;
            min_player = seat;
            min_unique = true;
        } else if value == min_score {
            min_unique = false;
        }

        if value > max_score {
            second_highest = max_score;
            max_score = value;
            max_player = seat;
            max_unique = true;
        } else if value == max_score {
            max_unique = false;
            second_highest = max_score;
        } else if value > second_highest {
            second_highest = value;
        }
    }

    ScoreSnapshot {
        min_score,
        max_score,
        min_player,
        max_player,
        leader_gap: if max_unique {
            max_score.saturating_sub(second_highest)
        } else {
            0
        },
        has_strict_leader: min_score < max_score && min_unique,
    }
}

pub(crate) fn detect_moon_pressure(ctx: &BotContext<'_>, snapshot: &ScoreSnapshot) -> bool {
    if opponent_moon_threat(ctx).is_some() {
        return true;
    }
    let leader_near_moon = snapshot.max_score >= 80;
    let trick_penalty = ctx.round.current_trick().penalty_total() >= 13;
    let others_committed = PlayerPosition::LOOP.iter().copied().any(|seat| {
        seat != ctx.seat
            && matches!(
                ctx.tracker.moon_state(seat),
                MoonState::Considering | MoonState::Committed
            )
    });
    leader_near_moon || trick_penalty || others_committed
}

pub(crate) fn card_sort_key(card: Card) -> (u8, u8) {
    (card.suit as u8, card.rank.value())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::model::round::RoundPhase;

    fn build_round(seat: PlayerPosition, hand_cards: &[Card]) -> RoundState {
        let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        hands[seat.index()] = Hand::with_cards(hand_cards.to_vec());
        RoundState::from_hands(hands, seat, PassingDirection::Hold, RoundPhase::Playing)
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

    fn make_tracker(round: &RoundState) -> UnseenTracker {
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(round);
        tracker
    }

    #[test]
    fn style_moon_threshold() {
        let seat = PlayerPosition::South;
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
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand);
        let scores = build_scores([18, 24, 22, 27]);
        let tracker = make_tracker(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx), BotStyle::AggressiveMoon);
    }

    #[test]
    fn garbage_hand_not_forced_into_moon_by_committed_tracker_state() {
        // Even if public tracker marks a seat Committed (e.g., accidental Q♠ capture),
        // determine_style MUST verify the private hand and NEVER hijack a weak hand into AggressiveMoon.
        let seat = PlayerPosition::South;
        let hand = vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Seven, Suit::Spades),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand);
        let scores = build_scores([30, 38, 22, 27]);
        let mut tracker = make_tracker(&round);
        tracker.set_moon_state(seat, crate::bot::MoonState::Committed);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx), BotStyle::Cautious);
    }

    #[test]
    fn evaluate_moon_hand_rejects_ak5432_false_positive() {
        // A-K-5-4-3-2 of Clubs + A-K-5-4-3-2 of Hearts + 2♠ is NOT a moon hand (many losers!).
        let seat = PlayerPosition::South;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Two, Suit::Spades),
        ];
        let round = build_round(seat, &hand);
        let scores = build_scores([20, 20, 20, 20]);
        let tracker = make_tracker(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let eval = evaluate_moon_hand(&ctx);
        assert_eq!(eval.winners, 4, "only A/K clubs and A/K hearts are winners");
        assert_eq!(eval.losers, 9, "5-4-3-2 in both suits + 2♠ are losers");
        assert_eq!(determine_style(&ctx), BotStyle::Cautious);
    }

    #[test]
    fn opponent_moon_threat_early_reaction_and_no_panic_on_considering() {
        use hearts_core::model::trick::Trick;
        // Trick 1: West wins 5 hearts (sole penalty taker >= 5) -> immediate moon threat!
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
        t2.play(PlayerPosition::West, Card::new(Rank::King, Suit::Hearts))
            .unwrap();
        t2.play(PlayerPosition::North, Card::new(Rank::Five, Suit::Clubs))
            .unwrap();
        t2.play(PlayerPosition::East, Card::new(Rank::Six, Suit::Clubs))
            .unwrap();
        t2.play(PlayerPosition::South, Card::new(Rank::Seven, Suit::Clubs))
            .unwrap();
        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Ten, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Jack, Suit::Clubs)]),
        ];
        let round = RoundState::from_hands_with_state(
            hands.clone(),
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            Trick::new(PlayerPosition::West),
            vec![t1, t2],
            true,
        );
        let tracker = make_tracker(&round);
        let scores = build_scores([10, 10, 10, 10]);
        let ctx = BotContext::new(
            PlayerPosition::South,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(opponent_moon_threat(&ctx), Some(PlayerPosition::West));

        // 0 penalties + MoonState::Considering (e.g. clean A♣ win) must NOT trigger moon threat!
        let round_clean = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            Trick::new(PlayerPosition::West),
            vec![],
            false,
        );
        let mut tracker_clean = make_tracker(&round_clean);
        tracker_clean.set_moon_state(PlayerPosition::West, MoonState::Considering);
        let ctx_clean = BotContext::new(
            PlayerPosition::South,
            &round_clean,
            scores,
            PassingDirection::Hold,
            &tracker_clean,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(opponent_moon_threat(&ctx_clean), None);
    }

    #[test]
    fn style_hunt_leader_normal() {
        let seat = PlayerPosition::South;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Spades),
        ];
        let round = build_round(seat, &hand);
        // South is in 1st place (15) and East is at 94 -> HuntLeader to end the game and win
        let scores = build_scores([20, 94, 15, 18]);
        let tracker = make_tracker(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx), BotStyle::HuntLeader);

        // When North is beating South (North=15, South=20, East=94), South must NOT HuntLeader
        // because pushing East over 100 hands the win to North!
        let scores_behind = build_scores([15, 94, 20, 18]);
        let ctx_behind = BotContext::new(
            seat,
            &round,
            scores_behind,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx_behind), BotStyle::Cautious);
    }

    #[test]
    fn style_futurehard_and_search_bias() {
        let seat = PlayerPosition::East;
        let hand = vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Spades),
        ];
        let round = build_round(seat, &hand);
        // East is in 1st place (40) and South is at 86 (>= 85) -> HuntLeader for both Hard & Search
        let scores = build_scores([50, 40, 86, 60]);
        let tracker = make_tracker(&round);
        for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
            let ctx = BotContext::new(seat, &round, scores, PassingDirection::Hold, &tracker, diff);
            assert_eq!(determine_style(&ctx), BotStyle::HuntLeader);
        }
    }

    #[test]
    fn snapshot_has_strict_leader_handles_ties() {
        let tied_zero = snapshot_scores(build_scores([0, 0, 0, 0]));
        assert!(!tied_zero.has_strict_leader);

        let tied_first = snapshot_scores(build_scores([10, 10, 30, 40]));
        assert!(!tied_first.has_strict_leader);

        let strict = snapshot_scores(build_scores([25, 10, 30, 40]));
        assert!(strict.has_strict_leader);
        assert_eq!(strict.min_player, PlayerPosition::East);
    }

    #[test]
    fn moon_allowed_when_trailing_and_without_seven_hearts() {
        let seat = PlayerPosition::South;
        // Only 4 hearts, 12 top winners across Spades/Hearts/Diamonds, 1 loser
        let hand = vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Ten, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Clubs),
        ];
        let round = build_round(seat, &hand);
        // South is trailing badly (60 vs North's 10)
        let scores = build_scores([10, 35, 60, 40]);
        let tracker = make_tracker(&round);
        let ctx = BotContext::new(
            seat,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx), BotStyle::AggressiveMoon);
    }

    #[test]
    fn opponent_moon_threat_detects_sole_penalty_taker_and_clears_when_broken() {
        use hearts_core::model::trick::Trick;
        let mut t1 = Trick::new(PlayerPosition::West);
        t1.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::North, Card::new(Rank::Queen, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::East, Card::new(Rank::Two, Suit::Spades))
            .unwrap();
        t1.play(PlayerPosition::South, Card::new(Rank::Three, Suit::Spades))
            .unwrap();

        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
            Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
        ];
        let round = RoundState::from_hands_with_state(
            hands.clone(),
            PlayerPosition::West,
            PassingDirection::Hold,
            RoundPhase::Playing,
            Trick::new(PlayerPosition::West),
            vec![t1.clone()],
            true,
        );
        let tracker = make_tracker(&round);
        let scores = build_scores([10, 10, 10, 10]);
        let ctx_south = BotContext::new(
            PlayerPosition::South,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(opponent_moon_threat(&ctx_south), Some(PlayerPosition::West));

        // From West's own perspective, West is NOT an opponent moon threat
        let ctx_west = BotContext::new(
            PlayerPosition::West,
            &round,
            scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(opponent_moon_threat(&ctx_west), None);

        // Once North takes 1 heart, moon threat is broken -> None
        let mut t2 = Trick::new(PlayerPosition::North);
        t2.play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Hearts))
            .unwrap();
        t2.play(PlayerPosition::East, Card::new(Rank::Two, Suit::Diamonds))
            .unwrap();
        t2.play(
            PlayerPosition::South,
            Card::new(Rank::Three, Suit::Diamonds),
        )
        .unwrap();
        t2.play(PlayerPosition::West, Card::new(Rank::Four, Suit::Diamonds))
            .unwrap();
        let round2 = RoundState::from_hands_with_state(
            hands,
            PlayerPosition::North,
            PassingDirection::Hold,
            RoundPhase::Playing,
            Trick::new(PlayerPosition::North),
            vec![t1, t2],
            true,
        );
        let tracker2 = make_tracker(&round2);
        let ctx_south2 = BotContext::new(
            PlayerPosition::South,
            &round2,
            scores,
            PassingDirection::Hold,
            &tracker2,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(opponent_moon_threat(&ctx_south2), None);
    }

    #[test]
    fn moon_aborts_after_penalties() {
        let seat = PlayerPosition::South;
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
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
        ];
        let round = build_round(seat, &hand);
        let mut tracker = make_tracker(&round);
        for rank in Rank::ORDERED.iter().take(10) {
            tracker.note_card_revealed(Card::new(*rank, Suit::Clubs));
        }

        // Competitive late-match position (`my_score = 76 <= min_score + 20`):
        // abort marginal 0-penalty moon after cards_played >= 8 to avoid busting to 100.
        let competitive_scores = build_scores([68, 66, 76, 72]);
        let ctx_competitive = BotContext::new(
            seat,
            &round,
            competitive_scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx_competitive), BotStyle::Cautious);

        // Badly trailing (`my_score = 76` vs leader `18`): allow desperation moon with 9 winners!
        let trailing_scores = build_scores([20, 18, 76, 42]);
        let ctx_trailing = BotContext::new(
            seat,
            &round,
            trailing_scores,
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx_trailing), BotStyle::AggressiveMoon);
    }

    #[test]
    fn style_threshold_boundary() {
        let seat = PlayerPosition::North;
        let hand = vec![Card::new(Rank::Ace, Suit::Clubs)];
        let round = build_round(seat, &hand);
        let tracker = make_tracker(&round);

        let style_89 = {
            let scores = build_scores([10, 20, 30, 89]);
            let ctx = BotContext::new(
                seat,
                &round,
                scores,
                PassingDirection::Hold,
                &tracker,
                BotDifficulty::NormalHeuristic,
            );
            determine_style(&ctx)
        };
        assert_eq!(style_89, BotStyle::Cautious);

        let style_90 = {
            let scores = build_scores([10, 20, 30, 90]);
            let ctx = BotContext::new(
                seat,
                &round,
                scores,
                PassingDirection::Hold,
                &tracker,
                BotDifficulty::NormalHeuristic,
            );
            determine_style(&ctx)
        };
        assert_eq!(style_90, BotStyle::HuntLeader);
    }

    #[test]
    fn r10_passing_phase_moon_guards_sole_leader_hunt_and_late_competitive() {
        let seat = PlayerPosition::North;
        // Strong 13-card passing-phase moon hand: 9 winners (A-K-Q-J-10-9-8♥ + A♠ + K♠), 4 losers (2-3♣, 4-5♦)
        // `effective_losers = 4 - 3 = 1 <= 2`, `has_heart_control = true`.
        let moon_hand = vec![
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
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
        ];
        let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        hands[seat.index()] = Hand::with_cards(moon_hand);
        let round = RoundState::from_hands(
            hands,
            seat,
            PassingDirection::Left,
            RoundPhase::Passing(hearts_core::model::passing::PassingState::new(
                PassingDirection::Left,
            )),
        );
        let tracker = make_tracker(&round);

        // 1. Early round [0, 0, 0, 0]: valid Passing moon -> AggressiveMoon
        let ctx_early = BotContext::new(
            seat,
            &round,
            build_scores([0, 0, 0, 0]),
            PassingDirection::Left,
            &tracker,
            BotDifficulty::SearchLookahead,
        );
        assert_eq!(determine_style(&ctx_early), BotStyle::AggressiveMoon);

        // 2. Exact counterexample [76, 82, 85, 92]: North (76) is sole leader with West (92) bustable.
        //    MUST pick HuntLeader (never gamble AggressiveMoon during Passing)!
        for diff in [
            BotDifficulty::NormalHeuristic,
            BotDifficulty::FutureHard,
            BotDifficulty::SearchLookahead,
        ] {
            let ctx_hunt = BotContext::new(
                seat,
                &round,
                build_scores([76, 82, 85, 92]),
                PassingDirection::Left,
                &tracker,
                diff,
            );
            assert_eq!(
                determine_style(&ctx_hunt),
                BotStyle::HuntLeader,
                "sole leader [76, 82, 85, 92] in Passing must pick HuntLeader for {diff:?}"
            );
        }

        // 3. Late-match competitive [76, 78, 80, 82] (my_score >= 75, close to min_score, nobody >= 85):
        //    suppress marginal 4-loser Passing moon -> Cautious!
        let ctx_comp = BotContext::new(
            seat,
            &round,
            build_scores([76, 78, 80, 82]),
            PassingDirection::Left,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        assert_eq!(determine_style(&ctx_comp), BotStyle::Cautious);

        // 4. Badly trailing [90, 50, 55, 60]: desperation Passing moon still allowed!
        let ctx_desp = BotContext::new(
            seat,
            &round,
            build_scores([90, 50, 55, 60]),
            PassingDirection::Left,
            &tracker,
            BotDifficulty::SearchLookahead,
        );
        assert_eq!(determine_style(&ctx_desp), BotStyle::AggressiveMoon);
    }
}
