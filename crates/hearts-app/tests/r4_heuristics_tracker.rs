use hearts_app::bot::{
    BotContext, BotDifficulty, BotStyle, PassPlanner, PlayPlanner, UnseenTracker, determine_style,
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

fn build_passing_round(
    seat: PlayerPosition,
    hand_cards: &[Card],
    passing_direction: PassingDirection,
) -> RoundState {
    let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    hands[seat.index()] = Hand::with_cards(hand_cards.to_vec());
    let phase = RoundPhase::Passing(PassingState::new(passing_direction));
    RoundState::from_hands(hands, seat, passing_direction, phase)
}

fn make_trick(leader: PlayerPosition, cards: [Card; 4]) -> Trick {
    let mut trick = Trick::new(leader);
    let mut seat = leader;
    for card in cards {
        trick.play(seat, card).unwrap();
        seat = seat.next();
    }
    trick
}

// =========================================================================
// 1. bot/mod.rs R4 regressions
// =========================================================================

#[test]
fn mod_r4_aceless_hand_not_classified_as_locked_moon() {
    // K-Q-J-10♥ + K-Q-J-10♦ + K-Q-J-10♠ + A♣: missing A♥, A♦, A♠!
    // Previously `higher_out == 1 && suit_len >= 4` gave losers == 0 and triggered
    // the "100%-locked moon" bypass! With `strict_losers` and `has_top_heart`, this
    // hand MUST be Cautious in both Playing and Passing phases.
    let seat = PlayerPosition::South;
    let hand = vec![
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Ten, Suit::Diamonds),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Jack, Suit::Spades),
        Card::new(Rank::Ten, Suit::Spades),
        Card::new(Rank::Ace, Suit::Clubs),
    ];

    let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    hands[seat.index()] = Hand::with_cards(hand.clone());
    let round_play =
        RoundState::from_hands(hands, seat, PassingDirection::Hold, RoundPhase::Playing);
    let mut tracker_play = UnseenTracker::new();
    tracker_play.reset_for_round(&round_play);
    let scores = build_scores([20, 20, 20, 20]);
    let ctx_play = BotContext::new(
        seat,
        &round_play,
        scores,
        PassingDirection::Hold,
        &tracker_play,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_play),
        BotStyle::Cautious,
        "Aceless K-Q-J-10x3 + A♣ must NEVER be classified as a locked moon in Playing"
    );

    // Same hand in Passing phase: no A♥ -> no heart control -> Cautious!
    let round_pass = build_passing_round(seat, &hand, PassingDirection::Left);
    let mut tracker_pass = UnseenTracker::new();
    tracker_pass.reset_for_round(&round_pass);
    let ctx_pass = BotContext::new(
        seat,
        &round_pass,
        scores,
        PassingDirection::Left,
        &tracker_pass,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_pass),
        BotStyle::Cautious,
        "Aceless K-Q-J-10x3 + A♣ must NOT be AggressiveMoon in Passing"
    );

    // Contrast: genuinely unbeatable 0-heart lock on lead (5 tricks left: A-K-Q-J-10♠,
    // all 26 penalty points still in opponents' 15 remaining cards) IS AggressiveMoon!
    let locked_hands = [
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Ten, Suit::Spades),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
        ]),
    ];
    let round_lock = RoundState::from_hands_with_state(
        locked_hands,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![],
        false,
    );
    let mut tracker_lock = UnseenTracker::new();
    tracker_lock.reset_for_round(&round_lock);
    let ctx_lock = BotContext::new(
        PlayerPosition::South,
        &round_lock,
        build_scores([80, 20, 80, 20]),
        PassingDirection::Hold,
        &tracker_lock,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_lock),
        BotStyle::AggressiveMoon,
        "true 0-strict-loser lock on lead captures all 26 pts even with 0 hearts"
    );
}

#[test]
fn mod_r4_one_loser_moon_continues_past_trick4_and_4card_endgame() {
    // Case A: Trick 5 (20 cards played across 5 clean Club/Diamond tricks, 0 penalties yet),
    // South holds A-K-Q-J-10♥ + A-K♠ + 4♦ (7 winners, 1 loser, >= 3 hearts, boss heart A♥).
    // Must NOT self-abort just because cards_played > 16!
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
                Card::new(Rank::Five, Suit::Diamonds),
                Card::new(Rank::Six, Suit::Diamonds),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::King, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Diamonds),
            ],
        ),
    ];
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Four, Suit::Diamonds), // 1 loser!
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Diamonds)]),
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
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([20, 20, 20, 20]),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert!(ctx.cards_played() > 16);
    assert_eq!(
        determine_style(&ctx),
        BotStyle::AggressiveMoon,
        "1-loser moon with A-K-Q-J-10♥ must continue past Trick 4 after cashing side masters"
    );

    // Case B: 4-card endgame with my_round_penalties == 3 (1..=5), holding A-K-Q♥ + 4♣
    // (3 winners, 1 loser -> previously aborted because winners < 4!).
    // All remaining penalties (10 hearts + Q♠ = 23 pts) fit in 3*4 = 12 opponent cards + our 3 hearts.
    let t_pen = make_trick(
        PlayerPosition::South,
        [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Clubs),
        ],
    );
    let hands_4 = [
        Hand::with_cards(vec![
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Spades),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Clubs),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Five, Suit::Clubs), // 1 loser!
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
    ];
    let round_4 = RoundState::from_hands_with_state(
        hands_4,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t_pen],
        true,
    );
    let mut tracker_4 = UnseenTracker::new();
    tracker_4.reset_for_round(&round_4);
    let ctx_4 = BotContext::new(
        PlayerPosition::South,
        &round_4,
        build_scores([20, 20, 20, 20]),
        PassingDirection::Hold,
        &tracker_4,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_4),
        BotStyle::AggressiveMoon,
        "4-card endgame with 3 sole pts and 3 winners / 1 loser must remain AggressiveMoon"
    );
}

#[test]
fn mod_r4_hunt_leader_inactive_on_tied_first_and_overtime() {
    let seat = PlayerPosition::North;
    let hand = vec![
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Five, Suit::Diamonds),
        Card::new(Rank::Seven, Suit::Spades),
    ];
    let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    hands[seat.index()] = Hand::with_cards(hand);
    let round = RoundState::from_hands(hands, seat, PassingDirection::Hold, RoundPhase::Playing);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);

    // 1) Tied for 1st (North=20, East=20, South=94, West=50): must NOT HuntLeader!
    for diff in [BotDifficulty::NormalHeuristic, BotDifficulty::FutureHard] {
        let ctx_tied = BotContext::new(
            seat,
            &round,
            build_scores([20, 20, 94, 50]),
            PassingDirection::Hold,
            &tracker,
            diff,
        );
        assert_eq!(
            determine_style(&ctx_tied),
            BotStyle::Cautious,
            "diff={diff:?}: tied for 1st must NEVER trigger HuntLeader"
        );
    }

    // 2) Overtime (scores >= 100): must NOT HuntLeader even when North is sole lowest!
    for scores_arr in [[100, 102, 108, 115], [95, 102, 108, 115], [15, 102, 94, 40]] {
        let ctx_ot = BotContext::new(
            seat,
            &round,
            build_scores(scores_arr),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        assert_eq!(
            determine_style(&ctx_ot),
            BotStyle::Cautious,
            "overtime/already-busted scoreboard {scores_arr:?} must NEVER trigger HuntLeader"
        );
    }
}

// =========================================================================
// 2. bot/pass.rs R4 regressions
// =========================================================================

#[test]
fn pass_r4_kingmaker_not_triggered_on_min_player_or_overtime() {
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

    // Case A: North=90 passing Left to East=88 (min_player), South=94, West=96.
    // Busting East (88 + 13 = 101) WINS the match for North (90 < 94, 96)!
    // Must pass Q♠ (NOT treat passing to min_player as kingmaking!).
    let seat = PlayerPosition::North;
    let dir = PassingDirection::Left; // North -> East (88)
    let round = build_passing_round(seat, &hand, dir);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores_win = build_scores([90, 88, 94, 96]);
    for diff in [BotDifficulty::NormalHeuristic, BotDifficulty::FutureHard] {
        let ctx = BotContext::new(seat, &round, scores_win, dir, &tracker, diff);
        let picks = PassPlanner::choose(round.hand(seat), &ctx).unwrap();
        assert!(
            picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
            "diff={diff:?}: North(90) passing to min_player East(88) with South=94/West=96 MUST pass Q♠ to win, got {:?}",
            picks
        );
    }

    // Case B: Overtime scores [104, 100, 108, 112], North passing Across to South (108 >= 100).
    // target_score >= 100 must NOT trigger passing_to_kingmaker_target -> must shed Q♠!
    let dir_ot = PassingDirection::Across;
    let round_ot = build_passing_round(seat, &hand, dir_ot);
    let mut tracker_ot = UnseenTracker::new();
    tracker_ot.reset_for_round(&round_ot);
    let ctx_ot = BotContext::new(
        seat,
        &round_ot,
        build_scores([104, 100, 108, 112]),
        dir_ot,
        &tracker_ot,
        BotDifficulty::NormalHeuristic,
    );
    let picks_ot = PassPlanner::choose(round_ot.hand(seat), &ctx_ot).unwrap();
    assert!(
        picks_ot.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "overtime target_score >= 100 must NOT trigger kingmaker penalty, got {:?}",
        picks_ot
    );
}

#[test]
fn pass_r4_qs_with_as_ks_guards_and_moon_drops_bare_qs_over_4s() {
    // Case A: Q♠ + A♠ + K♠ + 2♠ + 5♠ (2 low guards + A♠ + K♠ = 4 effective guards!)
    // alongside dangerous A♥, K♥, A♦. Must KEEP Q♠+A♠+K♠ and pass A♥, K♥, A♦!
    let seat = PlayerPosition::South;
    let dir = PassingDirection::Left;
    let hand_akq = vec![
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Five, Suit::Spades),
        Card::new(Rank::Two, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Seven, Suit::Clubs),
    ];
    let round_akq = build_passing_round(seat, &hand_akq, dir);
    let mut tracker_akq = UnseenTracker::new();
    tracker_akq.reset_for_round(&round_akq);
    let ctx_akq = BotContext::new(
        seat,
        &round_akq,
        build_scores([0, 0, 0, 0]),
        dir,
        &tracker_akq,
        BotDifficulty::NormalHeuristic,
    );
    let picks_akq = PassPlanner::choose(round_akq.hand(seat), &ctx_akq).unwrap();
    assert!(
        !picks_akq.contains(&Card::new(Rank::Queen, Suit::Spades))
            && !picks_akq.contains(&Card::new(Rank::Ace, Suit::Spades))
            && !picks_akq.contains(&Card::new(Rank::King, Suit::Spades)),
        "A♠+K♠+Q♠+5♠+2♠ (4 effective guards) must be KEPT over shedding A♥/K♥/A♦, got {:?}",
        picks_akq
    );

    // Case B: Moon hand with 9 top winners + [Q♠, 4♠, 2♣, 3♣].
    // Passing 3 cards voids Clubs (2♣, 3♣) and chooses between shedding Q♠ (keeping 4♠) vs
    // shedding 4♠ (hoarding bare unprotected Q♠). Must pass Q♠ and keep 4♠!
    let hand_moon_qs_4s = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Four, Suit::Spades),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
    ];
    let round_moon = build_passing_round(seat, &hand_moon_qs_4s, dir);
    let mut tracker_moon = UnseenTracker::new();
    tracker_moon.reset_for_round(&round_moon);
    let ctx_moon = BotContext::new(
        seat,
        &round_moon,
        build_scores([10, 20, 45, 25]),
        dir,
        &tracker_moon,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_moon), BotStyle::AggressiveMoon);
    let picks_moon = PassPlanner::choose(round_moon.hand(seat), &ctx_moon).unwrap();
    assert!(
        picks_moon.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "score_moon_pass must pass bare Q♠ over 4♠ rather than hoarding bare Q♠, got {:?}",
        picks_moon
    );
    assert!(
        !picks_moon.contains(&Card::new(Rank::Four, Suit::Spades)),
        "score_moon_pass must keep 4♠ instead of bare Q♠, got {:?}",
        picks_moon
    );
}

// =========================================================================
// 3. bot/play.rs R4 regressions
// =========================================================================

#[test]
fn play_r4_moon_defense_sloughs_qs_onto_ally_guaranteed_ace_diamond() {
    // West is the sole penalty taker (6 pts -> moon threat) acting 4th (behind South).
    // North (fellow defender) leads A♦ (higher_unseen == 0 -> North is GUARANTEED to win!).
    // East plays 3♦. South (3rd seat, void in Diamonds) holds [Q♠, 5♣].
    // South MUST slough Q♠ onto North's guaranteed A♦ to break West's moon!
    let t1 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ],
    );
    let t2 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
        ],
    );
    let mut current = Trick::new(PlayerPosition::North);
    current
        .play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Diamonds))
        .unwrap();
    current
        .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Diamonds))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Five, Suit::Clubs),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Clubs),
        ]),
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
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([15, 15, 15, 15]),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let legal = round.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::Queen, Suit::Spades)),
        "defender must slough Q♠ onto fellow defender's guaranteed A♦ even with shooter behind"
    );
}

#[test]
fn play_r4_subcase_b1_no_qs_under_ks_into_shooter_and_capture_value_8pt_shooter() {
    // Case A: West (4th seat) is a moon threat (6 pts). North leads K♠, East plays 2♠,
    // A♠ is STILL UNSEEN! South (3rd seat) holds [Q♠, 5♠].
    // South MUST play 5♠ and NOT gamble dropping Q♠ under K♠ into West's possible A♠!
    let t1 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ],
    );
    let t2 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
        ],
    );
    let mut current = Trick::new(PlayerPosition::North);
    current
        .play(PlayerPosition::North, Card::new(Rank::King, Suit::Spades))
        .unwrap();
    current
        .play(PlayerPosition::East, Card::new(Rank::Two, Suit::Spades))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Ten, Suit::Clubs),
        ]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current,
        vec![t1.clone(), t2.clone()],
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([15, 15, 15, 15]),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let legal = round.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::Five, Suit::Spades)),
        "Subcase B1 must NOT dump Q♠ under K♠ while A♠ is unseen and moon shooter acts behind"
    );

    // Case B: capture_value at shooter_pts == 8 (below old 10-pt cliff) with Q♠ on table (13 pts).
    // West has 8 sole heart points, leads K♠, North plays 2♠, East drops Q♠ (13 pts on table!),
    // South (4th seat) holds [A♠, 4♠] -> MUST overtake with A♠ to stop West's moon!
    let t3 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
        ],
    );
    let mut cur_8 = Trick::new(PlayerPosition::West);
    cur_8
        .play(PlayerPosition::West, Card::new(Rank::King, Suit::Spades))
        .unwrap();
    cur_8
        .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Spades))
        .unwrap();
    cur_8
        .play(PlayerPosition::East, Card::new(Rank::Queen, Suit::Spades))
        .unwrap();
    let hands_8 = [
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ten, Suit::Clubs)]),
    ];
    let round_8 = RoundState::from_hands_with_state(
        hands_8,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_8,
        vec![t1, t2, t3],
        true,
    );
    let mut tracker_8 = UnseenTracker::new();
    tracker_8.reset_for_round(&round_8);
    let ctx_8 = BotContext::new(
        PlayerPosition::South,
        &round_8,
        build_scores([15, 15, 15, 15]),
        PassingDirection::Hold,
        &tracker_8,
        BotDifficulty::NormalHeuristic,
    );
    let legal_8 = round_8.legal_cards(PlayerPosition::South);
    let explained = PlayPlanner::explain_candidates(&legal_8, &ctx_8);
    let as_score = explained
        .iter()
        .find(|&&(c, _)| c == Card::new(Rank::Ace, Suit::Spades))
        .unwrap()
        .1;
    assert!(
        as_score > 0,
        "at shooter_pts == 8, capturing Q♠ (13 pts) must have positive capture_value (got {as_score})"
    );
    assert_eq!(
        PlayPlanner::choose(&legal_8, &ctx_8),
        Some(Card::new(Rank::Ace, Suit::Spades))
    );
}

#[test]
fn play_r4_feed_value_table_penalties_and_projected_min_player() {
    // Case A: table_penalties in feed_value!
    // South (1st at 20, HuntLeader), East is at 98!
    // East leads A♣ (guaranteed win), South is 4th? Make North lead 4♣, East plays A♣,
    // West sloughs 2♥ (table_penalties == 1 -> East is at 99 before our play!).
    // Wait: turn order is North -> East -> South -> West.
    // So let East lead A♣, West isn't before South; let West lead 4♣, North plays 2♥ (slough, 1 pt),
    // East plays A♣ (guaranteed win at 98 + 1 = 99!), South (4th seat, void in Clubs) holds [3♥, A♦].
    // Sloughing 3♥ pushes East from 99 -> 100 (+8,000 immediate match-winning bust)!
    let t0 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
        ],
    );
    let mut cur_bust = Trick::new(PlayerPosition::West);
    cur_bust
        .play(PlayerPosition::West, Card::new(Rank::Four, Suit::Clubs))
        .unwrap();
    cur_bust
        .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts))
        .unwrap();
    cur_bust
        .play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs))
        .unwrap();
    let hands_bust = [
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Diamonds)]),
    ];
    let round_bust = RoundState::from_hands_with_state(
        hands_bust,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_bust,
        vec![t0.clone()],
        true,
    );
    let mut tracker_bust = UnseenTracker::new();
    tracker_bust.reset_for_round(&round_bust);
    let ctx_bust = BotContext::new(
        PlayerPosition::South,
        &round_bust,
        build_scores([40, 98, 20, 50]),
        PassingDirection::Hold,
        &tracker_bust,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_bust), BotStyle::HuntLeader);
    let legal_bust = round_bust.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_bust, &ctx_bust),
        Some(Card::new(Rank::Three, Suit::Hearts)),
        "feed_value must include table_penalties (98 + 1 + 1 = 100) so South sloughs 3♥ for the bust"
    );

    // Case B: Projected min_player in feed_value!
    // Pre-round: North=20 (stale min_player), East=25, South=45 (us), West=55.
    // North eats Q♠ (+13 -> projected 33), so East (25) is NOW the projected leader!
    // Compare sloughing 8♥ onto East's A♣ vs onto North's A♣ -> feeding East MUST score higher!
    let t_north_qs = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
        ],
    );
    let eval_slough_onto = |winner: PlayerPosition| -> i32 {
        let mut cur = Trick::new(winner);
        cur.play(winner, Card::new(Rank::Ace, Suit::Clubs)).unwrap();
        let mut seat = winner.next();
        while seat != PlayerPosition::South {
            let c = if seat == PlayerPosition::North {
                Card::new(Rank::Seven, Suit::Clubs)
            } else if seat == PlayerPosition::East {
                Card::new(Rank::Eight, Suit::Clubs)
            } else {
                Card::new(Rank::Nine, Suit::Clubs)
            };
            cur.play(seat, c).unwrap();
            seat = seat.next();
        }
        let hands = [
            Hand::with_cards(vec![Card::new(Rank::Four, Suit::Diamonds)]),
            Hand::with_cards(vec![Card::new(Rank::Five, Suit::Diamonds)]),
            Hand::with_cards(vec![
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Six, Suit::Diamonds),
            ]),
            Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Diamonds)]),
        ];
        let round = RoundState::from_hands_with_state(
            hands,
            winner,
            PassingDirection::Hold,
            RoundPhase::Playing,
            cur,
            vec![t_north_qs.clone()],
            true,
        );
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let ctx = BotContext::new(
            PlayerPosition::South,
            &round,
            build_scores([20, 25, 45, 55]),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::NormalHeuristic,
        );
        let legal = round.legal_cards(PlayerPosition::South);
        PlayPlanner::explain_candidates(&legal, &ctx)
            .into_iter()
            .find(|&(c, _)| c == Card::new(Rank::Eight, Suit::Hearts))
            .unwrap()
            .1
    };
    let score_onto_east = eval_slough_onto(PlayerPosition::East);
    let score_onto_north = eval_slough_onto(PlayerPosition::North);
    assert!(
        score_onto_east > score_onto_north,
        "after North eats Q♠ (proj 33 vs East 25), feeding projected leader East ({score_onto_east}) must outscore stale leader North ({score_onto_north})"
    );
}

#[test]
fn play_r4_moon_no_spade_duck_with_qs_unseen_and_slough_protects_last_singleton_exit() {
    // Case A: AggressiveMoon on lead, hearts unbroken, Q♠ unseen outside hand, 1 loser = 4♠.
    // Must NOT duck 4♠ (risking Q♠ drop onto a defender!), must cash a master instead!
    let t0 = make_trick(
        PlayerPosition::South,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    );
    let hands_moon = [
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::King, Suit::Spades)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Four, Suit::Spades), // lone loser in Spades while Q♠ unseen!
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Spades)]),
    ];
    let round_moon = RoundState::from_hands_with_state(
        hands_moon,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t0],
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
    assert_ne!(
        PlayPlanner::choose(&legal_moon, &ctx_moon),
        Some(Card::new(Rank::Four, Suit::Spades)),
        "AggressiveMoon must NOT duck a lone spade loser while Q♠ is unseen outside hand"
    );

    // Case B: score_slough protects our last singleton low exit (cards_left == 5, my_low_card_count == 1).
    // South (void in Spades) holds singleton 2♣ (only exit card!) + 8♦, 9♦, 7♥? Use 8♦, 9♦, 6♦, 7♦
    // (where 2♦..5♦ are unseen, so only 2♣ has lower_unseen == 0).
    let t_s = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    );
    let mut cur_slough = Trick::new(PlayerPosition::North);
    cur_slough
        .play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Spades))
        .unwrap();
    cur_slough
        .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Spades))
        .unwrap();
    let hands_exit = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Six, Suit::Clubs), // lowest unseen club (2..5♣ played!) -> ONLY true exit!
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Diamonds)]),
    ];
    let round_exit = RoundState::from_hands_with_state(
        hands_exit,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_slough,
        vec![t_s],
        false,
    );
    let mut tracker_exit = UnseenTracker::new();
    tracker_exit.reset_for_round(&round_exit);
    let ctx_exit = BotContext::new(
        PlayerPosition::South,
        &round_exit,
        build_scores([20, 20, 20, 20]),
        PassingDirection::Hold,
        &tracker_exit,
        BotDifficulty::NormalHeuristic,
    );
    let legal_exit = round_exit.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_exit, &ctx_exit),
        Some(Card::new(Rank::Nine, Suit::Diamonds)),
        "score_slough must protect our last singleton exit 6♣ instead of discarding it for void bonus"
    );
}

#[test]
fn play_r4_no_phantom_qs_risk_after_known_holder_played_and_non_qs_pass_memory() {
    // Case A: Phantom Q♠ risk!
    // South passed Q♠ to North (qs_known_holder == Some(North)).
    // North ALREADY led 4♦; East played 5♦; West (4th seat) is known void in Diamonds!
    // Compare South's score for overtaking with K♦ when Q♠ holder is known=North (already played!)
    // vs when Q♠ holder is unknown -> known=North must have strictly less penalty risk (higher score)!
    let t0 = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    );
    let mut cur = Trick::new(PlayerPosition::North);
    cur.play(PlayerPosition::North, Card::new(Rank::Four, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::East, Card::new(Rank::Five, Suit::Diamonds))
        .unwrap();
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Across,
        RoundPhase::Playing,
        cur,
        vec![t0],
        true,
    );
    let scores = build_scores([20, 20, 20, 20]);

    let mut tracker_unknown = UnseenTracker::new();
    tracker_unknown.reset_for_round(&round);
    tracker_unknown.note_void(PlayerPosition::West, Suit::Diamonds);

    let mut tracker_known = tracker_unknown.clone();
    tracker_known.note_pass_selection(
        PlayerPosition::South,
        PlayerPosition::North,
        [
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
        ],
    );

    let legal = round.legal_cards(PlayerPosition::South);
    let ctx_unknown = BotContext::new(
        PlayerPosition::South,
        &round,
        scores,
        PassingDirection::Across,
        &tracker_unknown,
        BotDifficulty::NormalHeuristic,
    );
    let ctx_known = BotContext::new(
        PlayerPosition::South,
        &round,
        scores,
        PassingDirection::Across,
        &tracker_known,
        BotDifficulty::NormalHeuristic,
    );
    let kd_unknown = PlayPlanner::explain_candidates(&legal, &ctx_unknown)
        .into_iter()
        .find(|&(c, _)| c == Card::new(Rank::King, Suit::Diamonds))
        .unwrap()
        .1;
    let kd_known = PlayPlanner::explain_candidates(&legal, &ctx_known)
        .into_iter()
        .find(|&(c, _)| c == Card::new(Rank::King, Suit::Diamonds))
        .unwrap()
        .1;
    assert!(
        kd_known > kd_unknown + 5_000,
        "when known Q♠ holder (North) already played, void West behind us cannot slough Q♠ (known={kd_known} vs unknown={kd_unknown})"
    );

    // Case B: Non-Q♠ pass memory in score_lead!
    // South passed A♦ (still unseen) to West. Hand is completely symmetric between Clubs and Diamonds
    // (`6♣, 7♣, 6♦, 7♦`) after Trick 1 revealed equal Clubs and Diamonds? Actually Trick 1 played 4 clubs,
    // so play 1 trick of Spades as history so Clubs and Diamonds have IDENTICAL unseen counts (11 each)!
    let t_sym = make_trick(
        PlayerPosition::South,
        [
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
        ],
    );
    let hands_sym = [
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::King, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Diamonds)]),
    ];
    let round_sym = RoundState::from_hands_with_state(
        hands_sym,
        PlayerPosition::South,
        PassingDirection::Left,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t_sym],
        false,
    );
    let mut tracker_sym = UnseenTracker::new();
    tracker_sym.reset_for_round(&round_sym);
    tracker_sym.note_pass_selection(
        PlayerPosition::South,
        PlayerPosition::West,
        [
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
        ],
    );
    let ctx_sym = BotContext::new(
        PlayerPosition::South,
        &round_sym,
        scores,
        PassingDirection::Left,
        &tracker_sym,
        BotDifficulty::NormalHeuristic,
    );
    let legal_sym = round_sym.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_sym, &ctx_sym),
        Some(Card::new(Rank::Six, Suit::Diamonds)),
        "when South passed unseen A♦ to West, symmetric lead must prefer 6♦ over 6♣"
    );
}

// =========================================================================
// 4. bot/tracker.rs R4 regressions
// =========================================================================

#[test]
fn tracker_r4_heart_rule4_dirty_rule5_and_moon_rule6() {
    // Heart-led trick: North leads 6♥, East (2nd) overtakes with K♥, South (3rd) ducks 7♥,
    // West (4th) ducks 4♥!
    // - Rule 4 on Heart trick: East overtook 6♥ -> downweights 2♥..=5♥ (~0.35)!
    // - Rule 5 (dirty-trick ducking upper-bound):
    //   * South played 7♥ under K♥ -> downweights 8♥..=Q♥ (~0.25), leaves 2♥..=6♥ untouched (1.0)!
    //   * West played 4♥ under K♥ -> downweights 5♥..=Q♥ (~0.25), leaves 2♥, 3♥ untouched (1.0)!
    let mut tracker = UnseenTracker::new();
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Six, Suit::Hearts)),
            (PlayerPosition::East, Card::new(Rank::King, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Seven, Suit::Hearts)),
            (PlayerPosition::West, Card::new(Rank::Four, Suit::Hearts)),
        ],
        PlayerPosition::East,
        4,
        true,
        true,
    );

    // Heart Rule 4 check on East:
    assert!(
        tracker.card_weight(
            PlayerPosition::North,
            PlayerPosition::East,
            Card::new(Rank::Five, Suit::Hearts)
        ) < 0.40,
        "Heart Rule 4 must downweight lower hearts (< 6♥) when East overtakes 6♥ with K♥"
    );
    assert!(
        (tracker.card_weight(
            PlayerPosition::North,
            PlayerPosition::East,
            Card::new(Rank::Ace, Suit::Hearts)
        ) - 1.0)
            .abs()
            < 1e-5,
        "Heart Rule 4 must NOT downweight A♥ (> prev_win)"
    );

    // Rule 5 check on South (ducked 7♥ under K♥):
    assert!(
        tracker.card_weight(
            PlayerPosition::North,
            PlayerPosition::South,
            Card::new(Rank::Queen, Suit::Hearts)
        ) < 0.30,
        "Rule 5 must downweight Q♥ strictly between 7♥ and K♥"
    );
    assert!(
        (tracker.card_weight(
            PlayerPosition::North,
            PlayerPosition::South,
            Card::new(Rank::Three, Suit::Hearts)
        ) - 1.0)
            .abs()
            < 1e-5,
        "Rule 5 must NOT downweight 3♥ (< 7♥)"
    );

    // Rule 5 check on West (4th seat ducked 4♥ under K♥):
    assert!(
        tracker.card_weight(
            PlayerPosition::North,
            PlayerPosition::West,
            Card::new(Rank::Ten, Suit::Hearts)
        ) < 0.30,
        "Rule 5 must downweight 10♥ strictly between 4♥ and K♥ for 4th seat"
    );
    assert!(
        (tracker.card_weight(
            PlayerPosition::North,
            PlayerPosition::West,
            Card::new(Rank::Two, Suit::Hearts)
        ) - 1.0)
            .abs()
            < 1e-5,
        "Rule 5 must NOT downweight 2♥ (< 4♥)"
    );

    // Rule 6 (moon-shooter A/K/Q conditioning, fires ONCE when sole taker reaches >= 5 pts):
    // East currently has 4 pts (no conditioning yet -> A♦ weight is 1.0).
    let ad = Card::new(Rank::Ace, Suit::Diamonds);
    assert!(
        (tracker.card_weight(PlayerPosition::North, PlayerPosition::East, ad) - 1.0).abs() < 1e-5,
        "Rule 6 must NOT fire at 4 pts"
    );
    // East wins 1 more heart (total 5 sole pts, others == 0) -> Rule 6 fires ONCE!
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::Ace, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Four, Suit::Clubs)),
        ],
        PlayerPosition::East,
        1,
        true,
        true,
    );
    let w_after_5 = tracker.card_weight(PlayerPosition::North, PlayerPosition::East, ad);
    assert!(
        (w_after_5 - 1.5).abs() < 1e-4,
        "Rule 6 must upweight sole moon-taker's unseen A/K/Q by 1.5x at >= 5 pts (got {w_after_5})"
    );
    // East wins another heart trick (total 6 sole pts) -> MUST NOT compound again!
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::Queen, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Five, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Six, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Seven, Suit::Clubs)),
        ],
        PlayerPosition::East,
        1,
        true,
        true,
    );
    let w_after_6 = tracker.card_weight(PlayerPosition::North, PlayerPosition::East, ad);
    assert!(
        (w_after_6 - w_after_5).abs() < 1e-4,
        "Rule 6 must fire at most ONCE per round (no compounding: {w_after_5} vs {w_after_6})"
    );
}

#[test]
fn tracker_r4_spade_pass_receipt_excludes_qs_ks_as_and_revision_bumps_on_penalties() {
    // 1) Receiving [Q♠, K♠, A♠] from North must NOT discount North's remaining unseen Spades!
    let mut tracker_honors = UnseenTracker::new();
    tracker_honors.note_pass_selection(
        PlayerPosition::North,
        PlayerPosition::East,
        [
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Ace, Suit::Spades),
        ],
    );
    let w_spade_after_honors = tracker_honors.card_weight(
        PlayerPosition::East,
        PlayerPosition::North,
        Card::new(Rank::Five, Suit::Spades),
    );
    assert!(
        (w_spade_after_honors - 1.0).abs() < 1e-5,
        "receiving Q♠/K♠/A♠ danger sheds must NOT discount passer's remaining spades (got {w_spade_after_honors})"
    );

    // Contrast: receiving low spades [2♠, 5♠, 8♠] DOES discount passer's remaining spades!
    let mut tracker_low = UnseenTracker::new();
    tracker_low.note_pass_selection(
        PlayerPosition::North,
        PlayerPosition::East,
        [
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
        ],
    );
    let w_spade_after_low = tracker_low.card_weight(
        PlayerPosition::East,
        PlayerPosition::North,
        Card::new(Rank::Nine, Suit::Spades),
    );
    assert!(
        w_spade_after_low < 0.25,
        "receiving 3 low spades must still strongly discount passer's remaining spades (got {w_spade_after_low})"
    );

    // 2) BeliefCache revision bump when penalties > 0 even without soft weight changes!
    let deck = hearts_core::model::deck::Deck::standard();
    let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    let mut tracker_cache = UnseenTracker::new();
    tracker_cache.reset_for_round(&round);
    let snap_before = tracker_cache.snapshot_beliefs_for_round(&round);
    assert_eq!(
        snap_before[PlayerPosition::East.index()].moon_likelihood(),
        0.0
    );

    // Complete a trick with penalties > 0 and no soft-weight rules firing (all seats follow suit
    // with 1st-trick flag? Use 4th-seat overtake on clean lead with Q♠ already on 2♣? No, simply
    // East leads 2♣ and wins Q♠? Even simpler: empty plays slice with penalties == 13 or
    // 1st-trick with penalties == 13 where is_first_trick skips Rules 2, 4, 5 and penalties > 0 skips Rule 3!).
    tracker_cache.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::Two, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Three, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Four, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Five, Suit::Clubs)),
        ],
        PlayerPosition::East,
        4,
        true,
        false,
    );
    let snap_after = tracker_cache.snapshot_beliefs_for_round(&round);
    assert!(
        snap_after[PlayerPosition::East.index()].moon_likelihood() > 0.0,
        "penalties > 0 must bump revision so BeliefCache does not serve stale moon_likelihood"
    );
}
