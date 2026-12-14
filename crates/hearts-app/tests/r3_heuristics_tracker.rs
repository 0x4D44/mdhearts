use hearts_app::bot::{
    BotContext, BotDifficulty, BotStyle, MoonState, PassPlanner, PlayPlanner, UnseenTracker,
    determine_style,
};
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::{PassingDirection, PassingState};
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;

fn build_scores(values: [u32; 4]) -> ScoreBoard {
    let mut scores = ScoreBoard::new();
    for (idx, value) in values.iter().enumerate() {
        if let Some(pos) = PlayerPosition::from_index(idx) {
            scores.set_score(pos, *value);
        }
    }
    scores
}

fn make_trick(leader: PlayerPosition, cards: [Card; 4]) -> Trick {
    let mut t = Trick::new(leader);
    let mut seat = leader;
    for c in cards {
        t.play(seat, c).unwrap();
        seat = seat.next();
    }
    t
}

fn build_passing_round(
    seat: PlayerPosition,
    hand_cards: &[Card],
    dir: PassingDirection,
) -> RoundState {
    let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    hands[seat.index()] = Hand::with_cards(hand_cards.to_vec());
    RoundState::from_hands(
        hands,
        seat,
        dir,
        RoundPhase::Passing(PassingState::new(dir)),
    )
}

// =========================================================================
// 1. bot/mod.rs regressions
// =========================================================================

#[test]
fn mod_r3_locked_moon_not_aborted_on_trick5_and_3card_lock() {
    // Case A: Trick 5 (20 cards played across 5 clean Club/Diamond tricks, 0 penalties yet),
    // South holds 8-card 100%-locked hand (0 losers + heart control), all 26 penalties still live.
    let history = vec![
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Ace, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::King, Suit::Clubs),
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Clubs),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Queen, Suit::Clubs),
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Ten, Suit::Clubs),
                Card::new(Rank::Jack, Suit::Clubs),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Ace, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Diamonds),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::King, Suit::Diamonds),
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Diamonds),
            ],
        ),
    ];
    let south_hand = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
    ];
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Hearts)]),
        Hand::with_cards(south_hand),
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Hearts)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        history,
        false,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = build_scores([20, 20, 20, 20]);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert!(ctx.cards_played() > 16);
    assert_eq!(
        determine_style(&ctx),
        BotStyle::AggressiveMoon,
        "100%-locked moon cashing side masters must NOT abort after Trick 4"
    );

    // Case B: 3-card locked endgame (winners == 3 < 4, losers == 0, South holds 23 sole pts).
    let endgame_history = vec![
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Ace, Suit::Spades),
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Three, Suit::Spades),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Ace, Suit::Hearts),
                Card::new(Rank::Two, Suit::Hearts),
                Card::new(Rank::Three, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::King, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Queen, Suit::Hearts),
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Ten, Suit::Clubs),
            ],
        ),
    ];
    let hands_3 = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Diamonds)]),
    ];
    let round_3 = RoundState::from_hands_with_state(
        hands_3,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        endgame_history,
        true,
    );
    let mut tracker_3 = UnseenTracker::new();
    tracker_3.reset_for_round(&round_3);
    let ctx_3 = BotContext::new(
        PlayerPosition::South,
        &round_3,
        scores,
        PassingDirection::Hold,
        &tracker_3,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_3),
        BotStyle::AggressiveMoon,
        "3-card locked moon (winners == 3, losers == 0) must remain AggressiveMoon"
    );
}

#[test]
fn mod_r3_moon_aborts_immediately_on_unwinnable_penalty_trick_and_dumps_qs() {
    // South already won 8 sole heart points, holds A♥..10♥ + Q♠ + 5♣.
    // North leads A♦, East sloughs 9♥ (table_penalties == 1!), South is void in Diamonds!
    // South CANNOT win this trick -> moon is already dead -> must abort and dump Q♠!
    let t1 = make_trick(
        PlayerPosition::South,
        [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ],
    );
    let t2 = make_trick(
        PlayerPosition::South,
        [
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
        ],
    );
    let mut current = Trick::new(PlayerPosition::North);
    current
        .play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Diamonds))
        .unwrap();
    current
        .play(PlayerPosition::East, Card::new(Rank::Nine, Suit::Hearts))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Five, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Diamonds)]),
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
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = build_scores([15, 15, 15, 15]);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx),
        BotStyle::Cautious,
        "unwinnable penalty trick must immediately abort moon"
    );
    let legal = round.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::Queen, Suit::Spades)),
        "after aborting dead moon, South must slough Q♠ onto the moon-breaker"
    );
}

#[test]
fn mod_r3_passing_trailing_lowers_moon_threshold() {
    // 7 winners (A/K/Q/J♥ + A/K/Q♠) + 6 losers -> effective_losers == 3.
    let hand = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
    ];
    let round = build_passing_round(PlayerPosition::South, &hand, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);

    let ctx_even = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([20, 20, 20, 20]),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_even), BotStyle::Cautious);

    let ctx_trailing = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([10, 25, 45, 30]),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_trailing),
        BotStyle::AggressiveMoon,
        "trailing by >15 must lower passing moon threshold to 7 winners"
    );
}

#[test]
fn mod_r3_hunt_leader_uses_projected_scores_after_eating_qs() {
    // Pre-round: South=20 (1st), North=25 (2nd), East=92, West=50.
    // South eats Q♠ (+13 -> projected 33 > North's 25!).
    // South is NO LONGER in 1st place -> MUST NOT activate HuntLeader!
    let t1 = make_trick(
        PlayerPosition::South,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
        ],
    );
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::King, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Clubs)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t1],
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = build_scores([25, 92, 20, 50]);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx),
        BotStyle::Cautious,
        "eating Q♠ mid-round drops South behind North (33 vs 25) -> must NOT HuntLeader"
    );
}

// =========================================================================
// 2. bot/pass.rs regressions
// =========================================================================

#[test]
fn pass_r3_targeted_penalties_cannot_bypass_four_guard_check() {
    // South is in HuntLeader (10 vs East=94) passing Right -> East (bust target!).
    // South holds Q♠ + 4 low spade guards (2♠, 4♠, 6♠, 8♠) + high hearts/diamonds.
    // Bundling [Q♠, 2♠, A♥] must NOT bypass the orig_spade_guards >= 4 check!
    let seat = PlayerPosition::South;
    let dir = PassingDirection::Right; // target = East (94)
    let hand = vec![
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Two, Suit::Spades),
        Card::new(Rank::Four, Suit::Spades),
        Card::new(Rank::Six, Suit::Spades),
        Card::new(Rank::Eight, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Five, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Six, Suit::Clubs),
    ];
    let round = build_passing_round(seat, &hand, dir);
    let scores = build_scores([40, 94, 10, 50]);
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
    let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
    assert!(
        !picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "4-guarded Q♠ must not be passed via bundling a low spade to bypass targeted_penalties, got {:?}",
        picks
    );
}

#[test]
fn pass_r3_kingmaker_check_catches_second_opponent_near_100_even_on_hard() {
    // North=10 (leader), East=95 (max_player), South=40 (us), West=90 (2nd opponent near 100!).
    // South passing Left -> target is West (90)! Passing Q♠ busts West (103) and hands win to North!
    // Must avoid passing Q♠ on BOTH NormalHeuristic and FutureHard (PIMC disabled for kingmaker!).
    let seat = PlayerPosition::South;
    let dir = PassingDirection::Left; // South.next() == West (90)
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
    let round = build_passing_round(seat, &hand, dir);
    let scores = build_scores([10, 95, 40, 90]);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    for diff in [BotDifficulty::NormalHeuristic, BotDifficulty::FutureHard] {
        let ctx = BotContext::new(seat, &round, scores, dir, &tracker, diff);
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            !picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "diff={diff:?}: South (40) must NOT pass Q♠ to West (90) and kingmake North (10), got {:?}",
            picks
        );
    }
}

#[test]
fn pass_r3_mid_spade_guards_discounted_and_moon_drops_bare_singleton_qs() {
    // 1) Q♠ + J♠, 10♠, 9♠, 8♠ has only 1 true low guard (<= 8♠): must pass Q♠ rather than
    // treating J-10-9-8 as 4 full safe guards!
    let seat = PlayerPosition::North;
    let dir = PassingDirection::Across;
    let hand_mid_guards = vec![
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Jack, Suit::Spades),
        Card::new(Rank::Ten, Suit::Spades),
        Card::new(Rank::Nine, Suit::Spades),
        Card::new(Rank::Eight, Suit::Spades),
        Card::new(Rank::Ten, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::Nine, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Hearts),
    ];
    let round_mid = build_passing_round(seat, &hand_mid_guards, dir);
    let mut tracker_mid = UnseenTracker::new();
    tracker_mid.reset_for_round(&round_mid);
    let ctx_mid = BotContext::new(
        seat,
        &round_mid,
        build_scores([0, 0, 0, 0]),
        dir,
        &tracker_mid,
        BotDifficulty::NormalHeuristic,
    );
    let picks_mid = PassPlanner::choose(round_mid.hand(seat), &ctx_mid).unwrap();
    assert!(
        picks_mid.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "Q♠ backed only by J-10-9-8♠ (low_spade_guards=1) must be passed, got {:?}",
        picks_mid
    );

    // 2) Moon hand with bare singleton Q♠ (no A♠, no K♠, spades len == 1):
    // must pass bare singleton Q♠ instead of hoarding it!
    let hand_moon_bare_qs = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Ten, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Spades), // bare singleton Q♠!
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
    ];
    let round_moon = build_passing_round(seat, &hand_moon_bare_qs, PassingDirection::Left);
    let mut tracker_moon = UnseenTracker::new();
    tracker_moon.reset_for_round(&round_moon);
    let ctx_moon = BotContext::new(
        seat,
        &round_moon,
        build_scores([40, 10, 20, 25]),
        PassingDirection::Left,
        &tracker_moon,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_moon), BotStyle::AggressiveMoon);
    let picks_moon = PassPlanner::choose(round_moon.hand(seat), &ctx_moon).unwrap();
    assert!(
        picks_moon.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "moon pass must shed bare singleton Q♠ (no A♠/K♠ and spades < 3), got {:?}",
        picks_moon
    );
}

#[test]
fn pass_r3_left_vs_right_three_guarded_qs_nuance() {
    // Q♠ + 3 low guards (2♠, 5♠, 8♠), 4 Diamonds + 4 Clubs + 2♥ (no minor void possible).
    // Passing Left (-1_500) favors keeping Q♠ more than passing Right (-3_500).
    // With Q♣ (-3_000) strictly between -1_500 and -3_500, Left keeps Q♠ and passes [K♦, K♣, Q♣],
    // while Right passes Q♠ and keeps Q♣!
    let seat = PlayerPosition::South;
    let hand = vec![
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Two, Suit::Spades),
        Card::new(Rank::Five, Suit::Spades),
        Card::new(Rank::Eight, Suit::Spades),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::King, Suit::Clubs),
        Card::new(Rank::Queen, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Two, Suit::Hearts),
    ];
    let scores = build_scores([0, 0, 0, 0]);
    let pick_for = |dir| {
        let round = build_passing_round(seat, &hand, dir);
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
    let left_picks = pick_for(PassingDirection::Left);
    let right_picks = pick_for(PassingDirection::Right);
    assert!(
        !left_picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "Left pass should keep 3-guarded Q♠ over passing minor honors, got {:?}",
        left_picks
    );
    assert!(
        right_picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "Right pass should prefer passing 3-guarded Q♠, got {:?}",
        right_picks
    );
}

// =========================================================================
// 3. bot/play.rs regressions
// =========================================================================

#[test]
fn play_r3_moon_defense_third_seat_overtakes_behind_shooter() {
    // West took Q♠ (sole penalty taker -> moon threat!).
    // North leads 6♥, East plays 3♥, South (3rd seat, acting BEFORE West!) holds K♥ and 2♥.
    // South MUST overtake with K♥ rather than ducking 2♥ under 6♥ into West's moon!
    let t1 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
        ],
    );
    let mut current = Trick::new(PlayerPosition::North);
    current
        .play(PlayerPosition::North, Card::new(Rank::Six, Suit::Hearts))
        .unwrap();
    current
        .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
        ]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current,
        vec![t1],
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = build_scores([20, 20, 20, 20]);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let legal = round.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::King, Suit::Hearts)),
        "3rd seat must overtake with K♥ instead of ducking 2♥ under 6♥ into West's moon"
    );
}

#[test]
fn play_r3_moon_defense_leads_low_heart_when_shooter_void_in_hearts() {
    // West took Q♠ (moon threat) AND is known void in Hearts.
    // South on lead holds 4♥, K♥, 5♦, 6♣ (with A♥ unseen) -> MUST lead 4♥ to break the moon!
    let t1 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
        ],
    );
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Diamonds)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t1],
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    tracker.note_void(PlayerPosition::West, Suit::Hearts);
    let scores = build_scores([20, 20, 20, 20]);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let legal = round.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::Four, Suit::Hearts)),
        "when moon shooter is void in Hearts, defender must lead a low Heart to break the moon"
    );
}

#[test]
fn play_r3_fourth_seat_clean_win_sheds_ace_spades_and_trick1_sheds_king_clubs() {
    // Case A: 4th seat clean Spade trick (9♠, 3♠, 10♠), Q♠ unseen outside hand.
    // West holds A♠, 8♠, 2♠ (2 guards) -> MUST shed A♠ cleanly, NOT duck 8♠ and strand A♠!
    let t0 = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    );
    let mut current_spades = Trick::new(PlayerPosition::North);
    current_spades
        .play(PlayerPosition::North, Card::new(Rank::Nine, Suit::Spades))
        .unwrap();
    current_spades
        .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Spades))
        .unwrap();
    current_spades
        .play(PlayerPosition::South, Card::new(Rank::Ten, Suit::Spades))
        .unwrap();

    let hands_a = [
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
    ];
    let round_a = RoundState::from_hands_with_state(
        hands_a,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_spades,
        vec![t0],
        false,
    );
    let mut tracker_a = UnseenTracker::new();
    tracker_a.reset_for_round(&round_a);
    let scores = build_scores([10, 10, 10, 10]);
    let ctx_a = BotContext::new(
        PlayerPosition::West,
        &round_a,
        scores,
        PassingDirection::Hold,
        &tracker_a,
        BotDifficulty::NormalHeuristic,
    );
    let legal_a = round_a.legal_cards(PlayerPosition::West);
    assert_eq!(
        PlayPlanner::choose(&legal_a, &ctx_a),
        Some(Card::new(Rank::Ace, Suit::Spades)),
        "4th seat clean Spade trick must shed A♠ cleanly instead of ducking 8♠"
    );

    // Case B: Trick 1 Clubs (2♣, J♣), South (3rd seat) holds K♣, 10♣, 4♣ -> MUST shed K♣!
    let mut current_t1 = Trick::new(PlayerPosition::North);
    current_t1
        .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    current_t1
        .play(PlayerPosition::East, Card::new(Rank::Jack, Suit::Clubs))
        .unwrap();
    let hands_b = [
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Ten, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Clubs)]),
    ];
    let round_b = RoundState::from_hands_with_state(
        hands_b,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_t1,
        vec![],
        false,
    );
    let mut tracker_b = UnseenTracker::new();
    tracker_b.reset_for_round(&round_b);
    let ctx_b = BotContext::new(
        PlayerPosition::South,
        &round_b,
        scores,
        PassingDirection::Hold,
        &tracker_b,
        BotDifficulty::NormalHeuristic,
    );
    let legal_b = round_b.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_b, &ctx_b),
        Some(Card::new(Rank::King, Suit::Clubs)),
        "Trick 1 penalty-free Clubs must shed K♣ instead of ducking 10♣"
    );
}

#[test]
fn play_r3_unscaled_kingmaker_slough_and_live_master_slough() {
    // Case A: Low-certainty provisional winner (8♣, prov_certainty_pct == 25%) at score 94!
    // North=10, East=94, South=40, West=50. South (3rd seat, void in Clubs) holds Q♠ & 5♦.
    // Kingmaker refusal MUST NOT be diluted by 25% below Q♠'s +22,000 danger!
    let t0 = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    );
    let mut current_km = Trick::new(PlayerPosition::North);
    current_km
        .play(PlayerPosition::North, Card::new(Rank::Seven, Suit::Clubs))
        .unwrap();
    current_km
        .play(PlayerPosition::East, Card::new(Rank::Eight, Suit::Clubs))
        .unwrap();
    let hands_km = [
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Ten, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Five, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Clubs)]),
    ];
    let round_km = RoundState::from_hands_with_state(
        hands_km,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_km,
        vec![t0.clone()],
        true,
    );
    let mut tracker_km = UnseenTracker::new();
    tracker_km.reset_for_round(&round_km);
    let ctx_km = BotContext::new(
        PlayerPosition::South,
        &round_km,
        build_scores([10, 94, 40, 50]),
        PassingDirection::Hold,
        &tracker_km,
        BotDifficulty::NormalHeuristic,
    );
    let legal_km = round_km.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_km, &ctx_km),
        Some(Card::new(Rank::Five, Suit::Diamonds)),
        "unscaled kingmaker refusal must prevent dumping Q♠ onto East(94) even at low prov_certainty"
    );

    // Case B: Live-master slough: A♦..10♦ all played -> 9♦ is live master of Diamonds,
    // while Q♣ has A♣/K♣ still unseen -> sloughing prefers live master 9♦ over duckable Q♣!
    let mut current_sl = Trick::new(PlayerPosition::North);
    current_sl
        .play(PlayerPosition::North, Card::new(Rank::Four, Suit::Spades))
        .unwrap();
    current_sl
        .play(PlayerPosition::East, Card::new(Rank::Ten, Suit::Spades))
        .unwrap();
    let hands_sl = [
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::Two, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Three, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
    ];
    let round_sl = RoundState::from_hands_with_state(
        hands_sl,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_sl,
        vec![t0],
        false,
    );
    let mut tracker_sl = UnseenTracker::new();
    tracker_sl.reset_for_round(&round_sl);
    for r in [Rank::Ace, Rank::King, Rank::Queen, Rank::Jack, Rank::Ten] {
        tracker_sl.note_card_revealed(Card::new(r, Suit::Diamonds));
    }
    let ctx_sl = BotContext::new(
        PlayerPosition::South,
        &round_sl,
        build_scores([10, 10, 10, 10]),
        PassingDirection::Hold,
        &tracker_sl,
        BotDifficulty::NormalHeuristic,
    );
    let legal_sl = round_sl.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_sl, &ctx_sl),
        Some(Card::new(Rank::Nine, Suit::Diamonds)),
        "live master 9♦ (higher_unseen==0, lower_unseen>0) must be sloughed over duckable Q♣"
    );
}

#[test]
fn play_r3_moon_early_loser_duck_and_bayesian_qs_weight() {
    // 1) AggressiveMoon on lead, hearts unbroken, 12 cards left, 1 clean side loser (4♣):
    // must duck 4♣ early before defenders void out!
    let t0 = make_trick(
        PlayerPosition::South,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
        ],
    );
    let hands_moon = [
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::King, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Clubs), // lone unavoidable clean loser!
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Clubs)]),
    ];
    let round_moon = RoundState::from_hands_with_state(
        hands_moon,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t0.clone()],
        false,
    );
    let mut tracker_moon = UnseenTracker::new();
    tracker_moon.reset_for_round(&round_moon);
    let ctx_moon = BotContext::new(
        PlayerPosition::South,
        &round_moon,
        build_scores([20, 20, 20, 20]),
        PassingDirection::Hold,
        &tracker_moon,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_moon), BotStyle::AggressiveMoon);
    let legal_moon = round_moon.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_moon, &ctx_moon),
        Some(Card::new(Rank::Four, Suit::Clubs)),
        "AggressiveMoon with 1 clean side loser and unbroken hearts must duck 4♣ early"
    );

    // 2) Bayesian Q♠ weight scales 3rd-seat A♠ risk:
    // North led 4♠, East played 8♠, South (3rd seat) evaluates A♠ with West behind.
    // Compare A♠ score when West has full weight vs when West previously sloughed a non-penalty card!
    let mut current_sp = Trick::new(PlayerPosition::North);
    current_sp
        .play(PlayerPosition::North, Card::new(Rank::Four, Suit::Spades))
        .unwrap();
    current_sp
        .play(PlayerPosition::East, Card::new(Rank::Eight, Suit::Spades))
        .unwrap();
    let hands_sp = [
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Spades)]),
    ];
    let round_sp = RoundState::from_hands_with_state(
        hands_sp,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_sp,
        vec![t0],
        false,
    );
    let scores = build_scores([10, 10, 10, 10]);
    let mut tracker_uniform = UnseenTracker::new();
    tracker_uniform.reset_for_round(&round_sp);
    let mut tracker_west_unlikely = tracker_uniform.clone();
    // West previously sloughed 7♦ on a non-first-trick Club trick -> slashes West's Q♠ weight!
    tracker_west_unlikely.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Nine, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Ten, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Jack, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Seven, Suit::Diamonds)),
        ],
        PlayerPosition::South,
        0,
        false,
        false,
    );
    let ctx_u = BotContext::new(
        PlayerPosition::South,
        &round_sp,
        scores,
        PassingDirection::Hold,
        &tracker_uniform,
        BotDifficulty::NormalHeuristic,
    );
    let ctx_w = BotContext::new(
        PlayerPosition::South,
        &round_sp,
        scores,
        PassingDirection::Hold,
        &tracker_west_unlikely,
        BotDifficulty::NormalHeuristic,
    );
    let legal_sp = round_sp.legal_cards(PlayerPosition::South);
    let as_score_u = PlayPlanner::explain_candidates(&legal_sp, &ctx_u)
        .into_iter()
        .find(|(c, _)| *c == Card::new(Rank::Ace, Suit::Spades))
        .unwrap()
        .1;
    let as_score_w = PlayPlanner::explain_candidates(&legal_sp, &ctx_w)
        .into_iter()
        .find(|(c, _)| *c == Card::new(Rank::Ace, Suit::Spades))
        .unwrap()
        .1;
    assert!(
        as_score_w > as_score_u + 5_000,
        "A♠ risk must drop sharply when behind seat's Bayesian Q♠ weight is low ({as_score_w} vs {as_score_u})"
    );
}

// =========================================================================
// 4. bot/tracker.rs regressions
// =========================================================================

#[test]
fn tracker_r3_rule3_skips_qs_and_moon_contexts() {
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let ks = Card::new(Rank::King, Suit::Spades);
    let as_card = Card::new(Rank::Ace, Suit::Spades);

    // 4th seat (West) wins clean Spade trick with J♠:
    // Must downweight K♠ and A♠, but NEVER downweight Q♠!
    let mut tracker = UnseenTracker::new();
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Three, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Five, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Eight, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Jack, Suit::Spades)),
        ],
        PlayerPosition::West,
        0,
        false,
        false,
    );
    assert!(
        (tracker.card_weight(PlayerPosition::North, PlayerPosition::West, qs) - 1.0).abs() < 1e-5,
        "Rule 3 must NEVER downweight Q♠ when 4th seat wins cleanly with J♠"
    );
    assert!(
        tracker.card_weight(PlayerPosition::North, PlayerPosition::West, ks) < 0.30,
        "Rule 3 still downweights K♠ above J♠"
    );
    assert!(
        tracker.card_weight(PlayerPosition::North, PlayerPosition::West, as_card) < 0.30,
        "Rule 3 still downweights A♠ above J♠"
    );

    // During moon defense (or when winner is Committed), Rule 3 must NOT fire at all!
    let mut tracker_moon = UnseenTracker::new();
    tracker_moon.set_moon_state(PlayerPosition::West, MoonState::Committed);
    tracker_moon.note_trick_completion_with_pre_broken(
        &[
            (
                PlayerPosition::North,
                Card::new(Rank::Three, Suit::Diamonds),
            ),
            (PlayerPosition::East, Card::new(Rank::Five, Suit::Diamonds)),
            (
                PlayerPosition::South,
                Card::new(Rank::Eight, Suit::Diamonds),
            ),
            (PlayerPosition::West, Card::new(Rank::Ten, Suit::Diamonds)),
        ],
        PlayerPosition::West,
        0,
        false,
        false,
    );
    assert!(
        (tracker_moon.card_weight(
            PlayerPosition::North,
            PlayerPosition::West,
            Card::new(Rank::Ace, Suit::Diamonds)
        ) - 1.0)
            .abs()
            < 1e-5,
        "Rule 3 must not fire when winner has MoonState::Committed"
    );
}

#[test]
fn tracker_r3_rule2_spade_honors_and_rule4_early_minor_and_moon_defense() {
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let ah = Card::new(Rank::Ace, Suit::Hearts);

    // Rule 2: sloughing A♠ or K♠ downweights Q♠ ONLY, NOT J♥..A♥!
    let mut tracker = UnseenTracker::new();
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Nine, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Ten, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Ace, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs)),
        ],
        PlayerPosition::East,
        0,
        false,
        false,
    );
    assert!(
        tracker.card_weight(PlayerPosition::North, PlayerPosition::South, qs) < 0.20,
        "sloughing A♠ still downweights Q♠"
    );
    assert!(
        (tracker.card_weight(PlayerPosition::North, PlayerPosition::South, ah) - 1.0).abs() < 1e-5,
        "sloughing A♠ must NOT downweight high hearts J♥..A♥"
    );

    // Rule 4: early minor-suit honor shed (A♦ on round 1 with >= 7 unseen Diamonds) must NOT slash lower Diamonds!
    let mut tracker4 = UnseenTracker::new();
    tracker4.note_trick_completion_with_pre_broken(
        &[
            (
                PlayerPosition::North,
                Card::new(Rank::Eight, Suit::Diamonds),
            ),
            (PlayerPosition::East, Card::new(Rank::Ace, Suit::Diamonds)),
            (
                PlayerPosition::South,
                Card::new(Rank::Three, Suit::Diamonds),
            ),
            (PlayerPosition::West, Card::new(Rank::Four, Suit::Diamonds)),
        ],
        PlayerPosition::East,
        0,
        false,
        false,
    );
    assert!(
        (tracker4.card_weight(
            PlayerPosition::North,
            PlayerPosition::East,
            Card::new(Rank::Two, Suit::Diamonds)
        ) - 1.0)
            .abs()
            < 1e-5,
        "Rule 4 must skip early minor-suit Q/K/A honor sheds"
    );

    // Rule 4 must also be skipped during moon_defense_active!
    let mut tracker_md = UnseenTracker::new();
    tracker_md.set_moon_state(PlayerPosition::North, MoonState::Committed);
    tracker_md.note_trick_completion_with_pre_broken(
        &[
            (
                PlayerPosition::North,
                Card::new(Rank::Eight, Suit::Diamonds),
            ),
            (PlayerPosition::East, Card::new(Rank::Nine, Suit::Diamonds)),
            (
                PlayerPosition::South,
                Card::new(Rank::Three, Suit::Diamonds),
            ),
            (PlayerPosition::West, Card::new(Rank::Four, Suit::Diamonds)),
        ],
        PlayerPosition::East,
        0,
        false,
        false,
    );
    assert!(
        (tracker_md.card_weight(
            PlayerPosition::North,
            PlayerPosition::East,
            Card::new(Rank::Two, Suit::Diamonds)
        ) - 1.0)
            .abs()
            < 1e-5,
        "Rule 4 must not fire during moon defense"
    );
}

#[test]
fn tracker_r3_belief_cache_revision_invalidation_and_clone_isolation() {
    let deck = hearts_core::model::deck::Deck::standard();
    let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    let mut parent = UnseenTracker::new();
    parent.reset_for_round(&round);

    let snap1 = parent.snapshot_beliefs_for_round(&round);
    let ah = Card::new(Rank::Ace, Suit::Hearts);
    assert!(snap1[PlayerPosition::East.index()].card_probability(ah) > 0.0);

    // Clone and mutate clone: MUST NOT pollute parent's cache!
    let mut child = parent.clone();
    child.note_void(PlayerPosition::East, Suit::Hearts);
    let child_snap = child.snapshot_beliefs_for_round(&round);
    assert_eq!(
        child_snap[PlayerPosition::East.index()].card_probability(ah),
        0.0
    );

    let parent_snap_after_child = parent.snapshot_beliefs_for_round(&round);
    assert!(
        parent_snap_after_child[PlayerPosition::East.index()].card_probability(ah) > 0.0,
        "mutating a cloned tracker must NEVER pollute parent's BeliefCache"
    );

    // Now mutate parent directly on the same RoundState: revision bump must invalidate stale cache!
    parent.note_void(PlayerPosition::East, Suit::Hearts);
    let snap2 = parent.snapshot_beliefs_for_round(&round);
    assert_eq!(
        snap2[PlayerPosition::East.index()].card_probability(ah),
        0.0,
        "mutating tracker must bump revision and invalidate stale BeliefCache entry"
    );
}

#[test]
fn play_r3_projected_score_midround_lead_flip_and_hearts_void_behind_qs() {
    // Case A: Pre-round North=30 (min_score), South=35 (us), East=94, West=50.
    // North ALREADY ate Q♠ (+13 -> projected 43), South is at projected 35 (NOW winning!).
    // East is winning Club trick with A♣; South (void in Clubs) holds 10♥ and 5♦.
    // Wait: East is at 94, 10♥ only brings East to 95; put East at 99 so 10♥ busts East to 100!
    // South MUST dump 10♥ onto East to bust East and WIN the match (not falsely treat as kingmaking)!
    let t_north_qs = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
        ],
    );
    let mut current_bust = Trick::new(PlayerPosition::North);
    current_bust
        .play(PlayerPosition::North, Card::new(Rank::King, Suit::Clubs))
        .unwrap();
    current_bust
        .play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs))
        .unwrap();
    let hands_bust = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Five, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
    ];
    let round_bust = RoundState::from_hands_with_state(
        hands_bust,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_bust,
        vec![t_north_qs],
        true,
    );
    let mut tracker_bust = UnseenTracker::new();
    tracker_bust.reset_for_round(&round_bust);
    let ctx_bust = BotContext::new(
        PlayerPosition::South,
        &round_bust,
        build_scores([30, 99, 35, 50]),
        PassingDirection::Hold,
        &tracker_bust,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_bust), BotStyle::HuntLeader);
    let legal_bust = round_bust.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_bust, &ctx_bust),
        Some(Card::new(Rank::Ten, Suit::Hearts)),
        "after North eats Q♠ (proj 43 vs South 35), South must bust East(99) to win!"
    );

    // Case B: Hearts lead where seat behind us is known void in Hearts and Q♠ is unseen!
    // Overtaking in 3rd seat with K♥ must see extra Q♠-slough risk from void West behind us.
    let t0 = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    );
    let mut current_h = Trick::new(PlayerPosition::North);
    current_h
        .play(PlayerPosition::North, Card::new(Rank::Four, Suit::Hearts))
        .unwrap();
    current_h
        .play(PlayerPosition::East, Card::new(Rank::Five, Suit::Hearts))
        .unwrap();
    let hands_h = [
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
    ];
    let round_h = RoundState::from_hands_with_state(
        hands_h,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current_h,
        vec![t0],
        true,
    );
    let scores = build_scores([10, 10, 10, 10]);
    let mut tracker_no_void = UnseenTracker::new();
    tracker_no_void.reset_for_round(&round_h);
    let mut tracker_void = tracker_no_void.clone();
    tracker_void.note_void(PlayerPosition::West, Suit::Hearts);

    let ctx_nv = BotContext::new(
        PlayerPosition::South,
        &round_h,
        scores,
        PassingDirection::Hold,
        &tracker_no_void,
        BotDifficulty::NormalHeuristic,
    );
    let ctx_v = BotContext::new(
        PlayerPosition::South,
        &round_h,
        scores,
        PassingDirection::Hold,
        &tracker_void,
        BotDifficulty::NormalHeuristic,
    );
    let legal_h = round_h.legal_cards(PlayerPosition::South);
    let kh_nv = PlayPlanner::explain_candidates(&legal_h, &ctx_nv)
        .into_iter()
        .find(|(c, _)| *c == Card::new(Rank::King, Suit::Hearts))
        .unwrap()
        .1;
    let kh_v = PlayPlanner::explain_candidates(&legal_h, &ctx_v)
        .into_iter()
        .find(|(c, _)| *c == Card::new(Rank::King, Suit::Hearts))
        .unwrap()
        .1;
    assert!(
        kh_v < kh_nv - 5_000,
        "Hearts follow with void seat behind us and unseen Q♠ must sharply penalize winning ({kh_v} vs {kh_nv})"
    );
}
