mod adviser;
mod endgame;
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

    // Persisted moon attempt (only valid if no opponent has taken penalties)
    if others_penalties == 0 && ctx.tracker.moon_state(ctx.seat) == MoonState::Committed {
        return BotStyle::AggressiveMoon;
    }

    if others_penalties == 0 && should_try_shoot_moon(ctx, my_score, &snapshot) {
        return BotStyle::AggressiveMoon;
    }

    // HuntLeader (pushing max_player >= 100 to end the match) ONLY makes sense
    // when WE are in 1st place (lowest score); otherwise ending the game hands
    // victory to whoever is ahead of us.
    let we_are_leading = my_score == snapshot.min_score && snapshot.max_player != ctx.seat;
    if we_are_leading {
        if matches!(
            ctx.difficulty,
            BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
        ) && snapshot.max_score >= 85
        {
            return BotStyle::HuntLeader;
        }
        if snapshot.max_score >= 90 {
            return BotStyle::HuntLeader;
        }
    }

    BotStyle::Cautious
}

fn evaluate_moon_hand(ctx: &BotContext<'_>) -> (usize, usize, bool) {
    let hand = ctx.hand();
    let mut winners = 0usize;
    let mut losers = 0usize;
    let mut has_heart_control = false;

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

        let has_ace = suit_cards.contains(&Rank::Ace);
        let has_king = suit_cards.contains(&Rank::King);
        let has_queen = suit_cards.contains(&Rank::Queen);
        let long_running = suit_len >= 6 && has_ace && (has_king || has_queen);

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

            let is_winner = higher_out == 0 || (higher_out == 1 && suit_len >= 4) || long_running;
            if is_winner {
                winners += 1;
                if suit == Suit::Hearts {
                    has_heart_control = true;
                }
            } else {
                losers += 1;
            }
        }
    }

    (winners, losers, has_heart_control)
}

fn should_try_shoot_moon(ctx: &BotContext<'_>, my_score: u32, snapshot: &ScoreSnapshot) -> bool {
    let hand = ctx.hand();
    if hand.is_empty() {
        return false;
    }

    let totals = ctx.round.penalty_totals();
    let my_round_penalties = totals[ctx.seat.index()];
    let (winners, losers, has_heart_control) = evaluate_moon_hand(ctx);
    let trailing = my_score > snapshot.min_score + 15;

    if matches!(
        ctx.round.phase(),
        hearts_core::model::round::RoundPhase::Passing(_)
    ) {
        if !has_heart_control {
            return false;
        }
        let effective_losers = losers.saturating_sub(3);
        if trailing {
            return (winners >= 8 && effective_losers <= 2)
                || (winners >= 7 && effective_losers <= 1);
        }
        return winners >= 8 && effective_losers <= 2;
    }

    // Mid-round continuation once we already hold substantial sole penalties
    if my_round_penalties >= 6 && losers <= 2 && winners >= hand.len().saturating_sub(2) {
        return true;
    }

    if ctx.cards_played() > 16 && my_round_penalties == 0 {
        return false;
    }

    // Avoid risking an immediate 100-point bust late in the match unless near-lock
    if my_score >= 75 && my_round_penalties == 0 && (losers > 2 || ctx.cards_played() >= 8) {
        return false;
    }

    if !has_heart_control && my_round_penalties == 0 {
        return false;
    }

    if (winners >= 9 && losers <= 4)
        || (winners >= 8 && losers <= 2)
        || (trailing && winners >= 8 && losers <= 3)
        || (hand.len() <= 9
            && losers <= 1
            && winners >= hand.len().saturating_sub(1)
            && winners >= 4)
    {
        return true;
    }

    false
}

/// Returns `Some(shooter)` if an opponent is actively threatening to shoot the moon:
/// they have taken >= 8 penalty points (or are `MoonState::Committed`) while NO other
/// seat has taken any penalty points yet this round.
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
        if totals[seat.index()] >= 8 || ctx.tracker.moon_state(seat) == MoonState::Committed {
            return Some(seat);
        }
        return None;
    }

    // 0 penalties taken so far: respect explicit Committed state on an opponent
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
    fn style_forced_by_committed_moon_state() {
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
        assert_eq!(determine_style(&ctx), BotStyle::AggressiveMoon);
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
        let scores = build_scores([20, 18, 76, 42]);
        let mut tracker = make_tracker(&round);
        for rank in Rank::ORDERED.iter().take(10) {
            tracker.note_card_revealed(Card::new(*rank, Suit::Clubs));
        }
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
}
