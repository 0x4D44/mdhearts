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

fn west_moon_history_6pts() -> Vec<Trick> {
    let t1 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
        ],
    );
    let t2 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
        ],
    );
    vec![t1, t2]
}

// =========================================================================
// 1. bot/play.rs R5 regressions
// =========================================================================

#[test]
fn play_r5_moon_defense_subcase_b1_preserves_boss_stoppers_under_shooter() {
    let history = west_moon_history_6pts();
    let scores = build_scores([15, 15, 15, 15]);

    // Case A: Shooter (West, 6 pts) leads A♥, North plays 7♥, East plays 8♥.
    // South (4th seat) holds [K♥, 2♥] and MUST duck LOW (2♥) to keep boss stopper K♥!
    let mut cur_heart = Trick::new(PlayerPosition::West);
    cur_heart
        .play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Hearts))
        .unwrap();
    cur_heart
        .play(PlayerPosition::North, Card::new(Rank::Seven, Suit::Hearts))
        .unwrap();
    cur_heart
        .play(PlayerPosition::East, Card::new(Rank::Eight, Suit::Hearts))
        .unwrap();
    let hands_heart = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Hearts)]),
    ];
    let round_heart = RoundState::from_hands_with_state(
        hands_heart,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_heart,
        history.clone(),
        true,
    );
    let mut tracker_heart = UnseenTracker::new();
    tracker_heart.reset_for_round(&round_heart);
    let ctx_heart = BotContext::new(
        PlayerPosition::South,
        &round_heart,
        scores,
        PassingDirection::Hold,
        &tracker_heart,
        BotDifficulty::NormalHeuristic,
    );
    let legal_heart = round_heart.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_heart, &ctx_heart),
        Some(Card::new(Rank::Two, Suit::Hearts)),
        "Subcase B1 must duck LOW (2♥) under moon shooter's A♥ to preserve boss stopper K♥"
    );

    // Case B: Shooter (West, 6 pts) leads A♦ (clean trick: immediate_penalties == 0).
    // South holds [K♦, 3♦] -> MUST duck LOW (3♦) to preserve K♦, and 3♦ must retain base_shed_bonus.
    let mut cur_diam = Trick::new(PlayerPosition::West);
    cur_diam
        .play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Diamonds))
        .unwrap();
    cur_diam
        .play(PlayerPosition::North, Card::new(Rank::Four, Suit::Diamonds))
        .unwrap();
    cur_diam
        .play(PlayerPosition::East, Card::new(Rank::Five, Suit::Diamonds))
        .unwrap();
    let hands_diam = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Diamonds)]),
    ];
    let round_diam = RoundState::from_hands_with_state(
        hands_diam,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_diam,
        history.clone(),
        true,
    );
    let mut tracker_diam = UnseenTracker::new();
    tracker_diam.reset_for_round(&round_diam);
    let ctx_diam = BotContext::new(
        PlayerPosition::South,
        &round_diam,
        scores,
        PassingDirection::Hold,
        &tracker_diam,
        BotDifficulty::NormalHeuristic,
    );
    let legal_diam = round_diam.legal_cards(PlayerPosition::South);
    let explained_diam = PlayPlanner::explain_candidates(&legal_diam, &ctx_diam);
    assert_eq!(
        explained_diam[0].0,
        Card::new(Rank::Three, Suit::Diamonds),
        "Subcase B1 must duck LOW (3♦) under shooter's A♦ to preserve boss stopper K♦"
    );
    assert!(
        explained_diam[0].1 > 0,
        "clean duck under shooter must keep positive base_shed_bonus (got {})",
        explained_diam[0].1
    );

    // Case C (contrast): Fellow defender North leads A♥ (guaranteed win -> feeding_moon_shooter == false).
    // South (3rd seat) holds [K♥, 2♥] -> MUST still shed HIGH (K♥) cleanly under ally's A♥!
    let mut cur_ally = Trick::new(PlayerPosition::North);
    cur_ally
        .play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Hearts))
        .unwrap();
    cur_ally
        .play(PlayerPosition::East, Card::new(Rank::Seven, Suit::Hearts))
        .unwrap();
    let hands_ally = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Hearts)]),
    ];
    let round_ally = RoundState::from_hands_with_state(
        hands_ally,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_ally,
        history,
        true,
    );
    let mut tracker_ally = UnseenTracker::new();
    tracker_ally.reset_for_round(&round_ally);
    let ctx_ally = BotContext::new(
        PlayerPosition::South,
        &round_ally,
        scores,
        PassingDirection::Hold,
        &tracker_ally,
        BotDifficulty::NormalHeuristic,
    );
    let legal_ally = round_ally.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal_ally, &ctx_ally),
        Some(Card::new(Rank::King, Suit::Hearts)),
        "when fellow defender wins A♥ (feeding_moon_shooter == false), Subcase B1 must shed K♥ cleanly"
    );
}

#[test]
fn play_r5_moon_defense_spade_avoids_jumping_into_unseen_qs() {
    let scores = build_scores([15, 15, 15, 15]);

    // Case A: Shooter West has 6 pts (< 8) and leads 5♠.
    // North (2nd seat) holds [A♠, J♠] with East & South behind and Q♠ unseen.
    // Previously qs_behind_pct injected <= 11 into expected_extra_pen -> capture_value's
    // positive heart-capture band (+5,200..+8,000), making A♠ jump into unseen Q♠!
    // Must prefer J♠ over A♠!
    let mut cur_6 = Trick::new(PlayerPosition::West);
    cur_6
        .play(PlayerPosition::West, Card::new(Rank::Five, Suit::Spades))
        .unwrap();
    let hands_6 = [
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
    ];
    let round_6 = RoundState::from_hands_with_state(
        hands_6,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_6,
        west_moon_history_6pts(),
        true,
    );
    let mut tracker_6 = UnseenTracker::new();
    tracker_6.reset_for_round(&round_6);
    let ctx_6 = BotContext::new(
        PlayerPosition::North,
        &round_6,
        scores,
        PassingDirection::Hold,
        &tracker_6,
        BotDifficulty::NormalHeuristic,
    );
    let legal_6 = round_6.legal_cards(PlayerPosition::North);
    assert_eq!(
        PlayPlanner::choose(&legal_6, &ctx_6),
        Some(Card::new(Rank::Jack, Suit::Spades)),
        "against 6-pt moon shooter with Q♠ unseen behind, North must play J♠ instead of jumping into Q♠ with A♠"
    );

    // Case B: Shooter West has 9 pts (>= 8), ALREADY played a losing 2♠ (North overtook with 9♠).
    // East (3rd seat) holds [A♠, J♠] with fellow defender South behind and Q♠ unseen.
    // Because shooter already played a losing card, East must NOT reward catching Q♠ -> plays J♠!
    let mut history_9 = west_moon_history_6pts();
    history_9.push(make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Diamonds),
        ],
    ));
    let mut cur_9_lost = Trick::new(PlayerPosition::West);
    cur_9_lost
        .play(PlayerPosition::West, Card::new(Rank::Two, Suit::Spades))
        .unwrap();
    cur_9_lost
        .play(PlayerPosition::North, Card::new(Rank::Nine, Suit::Spades))
        .unwrap();
    let hands_9_lost = [
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
    ];
    let round_9_lost = RoundState::from_hands_with_state(
        hands_9_lost,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_9_lost,
        history_9,
        true,
    );
    let mut tracker_9_lost = UnseenTracker::new();
    tracker_9_lost.reset_for_round(&round_9_lost);
    let ctx_9_lost = BotContext::new(
        PlayerPosition::East,
        &round_9_lost,
        scores,
        PassingDirection::Hold,
        &tracker_9_lost,
        BotDifficulty::NormalHeuristic,
    );
    let legal_9_lost = round_9_lost.legal_cards(PlayerPosition::East);
    assert_eq!(
        PlayPlanner::choose(&legal_9_lost, &ctx_9_lost),
        Some(Card::new(Rank::Jack, Suit::Spades)),
        "when shooter already played a losing spade, East must NOT reward catching Q♠ with A♠ over J♠"
    );
}

#[test]
fn play_r5_all_opponents_void_cards_excluded_from_exit_card_protection() {
    let scores = build_scores([20, 20, 20, 20]);

    // All 12 other Clubs (2..5, 7..A) have been played -> ALL opponents are void in Clubs!
    // South holds singleton 6♣ (poison master: lower_unseen == 0 AND higher_unseen == 0!)
    // plus 8♦, 7♦, 6♦, 5♦ (where 2♦..4♦ are unseen -> lower_unseen > 0).
    // Previously 6♣ was misclassified as our sole exit card (my_low_card_count == 1) and
    // penalized -1,400 in score_slough! Now 6♣ is recognized as NOT an exit card and gets
    // sloughed cleanly on North's A♠!
    let history = vec![
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Clubs),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
                Card::new(Rank::Five, Suit::Clubs),
            ],
        ),
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Nine, Suit::Clubs),
                Card::new(Rank::Ten, Suit::Clubs),
            ],
        ),
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Jack, Suit::Clubs),
                Card::new(Rank::Queen, Suit::Clubs),
                Card::new(Rank::King, Suit::Clubs),
                Card::new(Rank::Ace, Suit::Clubs),
            ],
        ),
    ];
    let mut cur = Trick::new(PlayerPosition::North);
    cur.play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Spades))
        .unwrap();
    cur.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Spades))
        .unwrap();
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Six, Suit::Clubs), // all opponents void -> poison, NOT an exit!
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Diamonds)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        history,
        false,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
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
        Some(Card::new(Rank::Six, Suit::Clubs)),
        "all-opponents-void singleton 6♣ is a poison master (NOT an exit) and must be sloughed"
    );

    // Also verify heart exit protection (`lower_h == 0 && higher_h > 0`):
    // When all other 12 Hearts are revealed (all opponents void in Hearts), sloughing 2♥
    // must NOT receive the -900 ducking-heart discount compared to when A♥ is still unseen.
    let mut cur_h = Trick::new(PlayerPosition::North);
    cur_h
        .play(PlayerPosition::North, Card::new(Rank::Ace, Suit::Spades))
        .unwrap();
    cur_h
        .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Spades))
        .unwrap();
    let hands_h = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Diamonds)]),
    ];
    let round_h = RoundState::from_hands_with_state(
        hands_h,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_h,
        vec![],
        true,
    );
    let mut tracker_with_higher = UnseenTracker::new();
    tracker_with_higher.reset_for_round(&round_h);
    let mut tracker_all_void = tracker_with_higher.clone();
    for rank in Rank::ORDERED {
        if rank != Rank::Two {
            tracker_all_void.note_card_revealed(Card::new(rank, Suit::Hearts));
        }
    }
    let legal_h = round_h.legal_cards(PlayerPosition::South);
    let ctx_with_higher = BotContext::new(
        PlayerPosition::South,
        &round_h,
        scores,
        PassingDirection::Hold,
        &tracker_with_higher,
        BotDifficulty::NormalHeuristic,
    );
    let ctx_all_void = BotContext::new(
        PlayerPosition::South,
        &round_h,
        scores,
        PassingDirection::Hold,
        &tracker_all_void,
        BotDifficulty::NormalHeuristic,
    );
    let score_2h_live_exit = PlayPlanner::explain_candidates(&legal_h, &ctx_with_higher)
        .into_iter()
        .find(|&(c, _)| c == Card::new(Rank::Two, Suit::Hearts))
        .unwrap()
        .1;
    let score_2h_all_void = PlayPlanner::explain_candidates(&legal_h, &ctx_all_void)
        .into_iter()
        .find(|&(c, _)| c == Card::new(Rank::Two, Suit::Hearts))
        .unwrap()
        .1;
    assert_eq!(
        score_2h_all_void - score_2h_live_exit,
        900,
        "all-opponents-void 2♥ must NOT get the -900 ducking-heart exit protection (void={score_2h_all_void}, live={score_2h_live_exit})"
    );
}

#[test]
fn play_r5_no_qs_known_holder_double_count_when_already_void_behind() {
    // North leads 4♦. East (2nd seat) holds [A♦, 2♦].
    // East passed Q♠ to West (4th seat, behind East) AND West is ALREADY known void in Diamonds!
    // South (3rd seat, behind East) is NOT void in Diamonds.
    // All 13 Hearts have already been played (unseen_hearts_outside_hand == 0).
    // Compare A♦ score when unseen Diamonds == 2 (<= 4, hidden-void check runs) vs unseen Diamonds == 6
    // (> 4, hidden-void check skipped): because Q♠ is already counted +13 on void West and South
    // cannot hold Q♠ or any Heart, A♦ must have the EXACT SAME score (no double-count!).
    let mut cur = Trick::new(PlayerPosition::North);
    cur.play(PlayerPosition::North, Card::new(Rank::Four, Suit::Diamonds))
        .unwrap();
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Across,
        RoundPhase::Playing,
        cur,
        vec![],
        true,
    );
    let scores = build_scores([20, 20, 20, 20]);

    let make_tracker = |reveal_extra_diamonds: bool| {
        let mut t = UnseenTracker::new();
        t.reset_for_round(&round);
        // Reveal all 13 hearts so unseen_hearts_outside_hand == 0.
        for rank in Rank::ORDERED {
            t.note_card_revealed(Card::new(rank, Suit::Hearts));
        }
        // Reveal 4 diamonds so 6 remain unseen outside East's hand (3,5,6,7,8,9♦), or reveal 4 more so 2 remain.
        for rank in [Rank::King, Rank::Queen, Rank::Jack, Rank::Ten] {
            t.note_card_revealed(Card::new(rank, Suit::Diamonds));
        }
        if reveal_extra_diamonds {
            for rank in [Rank::Nine, Rank::Eight, Rank::Seven, Rank::Six] {
                t.note_card_revealed(Card::new(rank, Suit::Diamonds));
            }
        }
        t.note_void(PlayerPosition::West, Suit::Diamonds);
        t.note_pass_selection(
            PlayerPosition::East,
            PlayerPosition::West,
            [
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Three, Suit::Spades),
            ],
        );
        t
    };

    let t_unseen6 = make_tracker(false);
    let t_unseen2 = make_tracker(true);
    let legal = round.legal_cards(PlayerPosition::East);

    let score_unseen6 = PlayPlanner::explain_candidates(
        &legal,
        &BotContext::new(
            PlayerPosition::East,
            &round,
            scores,
            PassingDirection::Across,
            &t_unseen6,
            BotDifficulty::NormalHeuristic,
        ),
    )
    .into_iter()
    .find(|&(c, _)| c == Card::new(Rank::Ace, Suit::Diamonds))
    .unwrap()
    .1;

    let score_unseen2 = PlayPlanner::explain_candidates(
        &legal,
        &BotContext::new(
            PlayerPosition::East,
            &round,
            scores,
            PassingDirection::Across,
            &t_unseen2,
            BotDifficulty::NormalHeuristic,
        ),
    )
    .into_iter()
    .find(|&(c, _)| c == Card::new(Rank::Ace, Suit::Diamonds))
    .unwrap()
    .1;

    assert_eq!(
        score_unseen2, score_unseen6,
        "known Q♠ holder already void behind us must NOT be double-counted in hidden-void scarcity (unseen2={score_unseen2}, unseen6={score_unseen6})"
    );
}

// =========================================================================
// 2. bot/tracker.rs R5 regressions
// =========================================================================

#[test]
fn tracker_r5_dynamic_rule6_skips_1trick_qs_victim_clears_on_split_and_overrides_rule2() {
    let ad = Card::new(Rank::Ace, Suit::Diamonds);
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let ah = Card::new(Rank::Ace, Suit::Hearts);

    // Part 1: 1-trick accidental Q♠ victim (13 pts in 1 trick, 0 non-Q♠ pts) MUST NOT trigger Rule 6!
    let mut tracker = UnseenTracker::new();
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::Ace, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Queen, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Three, Suit::Spades)),
        ],
        PlayerPosition::East,
        13,
        true,
        false,
    );
    let w_victim = tracker.card_weight(PlayerPosition::North, PlayerPosition::East, ad);
    assert!(
        (w_victim - 1.0).abs() < 1e-5,
        "1-trick accidental Q♠ victim must NOT trigger dynamic Rule 6 (got {w_victim})"
    );

    // Part 2: East wins a 2nd penalty trick (1 heart -> penalty_tricks_won == 2, sole taker) -> Rule 6 activates!
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::King, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Six, Suit::Clubs)),
        ],
        PlayerPosition::East,
        1,
        true,
        true,
    );
    let w_active = tracker.card_weight(PlayerPosition::North, PlayerPosition::East, ad);
    assert!(
        (w_active - 1.5).abs() < 1e-4,
        "sole taker with 2 penalty tricks must activate dynamic Rule 6 to 1.5 (got {w_active})"
    );

    // Part 3: South takes 1 heart -> taker_count == 2 -> dynamic Rule 6 clears IMMEDIATELY (back to 1.0)!
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::South, Card::new(Rank::Queen, Suit::Hearts)),
            (PlayerPosition::West, Card::new(Rank::Seven, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Eight, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Nine, Suit::Clubs)),
        ],
        PlayerPosition::South,
        1,
        true,
        true,
    );
    let w_cleared = tracker.card_weight(PlayerPosition::North, PlayerPosition::East, ad);
    assert!(
        (w_cleared - 1.0).abs() < 1e-5,
        "dynamic Rule 6 must clear back to 1.0 the instant another seat takes 1 point (got {w_cleared})"
    );

    // Part 4: Secret moon shooter sloughs 2 low losers AFTER winning >= 2 tricks:
    // - Rule 2 is dampened (0.50 / 0.75 instead of 0.12 / 0.40) for low sloughs after >= 2 tricks won.
    // - Once they reach >= 5 non-Q♠ pts as sole taker, dynamic Rule 6 OVERRIDES prior Rule 2
    //   suppression to (w.max(1.0) * 1.5) = 1.5 on Q♠ and A♥!
    let mut t_secret = UnseenTracker::new();
    // West wins 2 clean tricks first (tricks_won[West] == 2).
    for (r_w, r_n, r_e, r_s) in [
        (Rank::Ace, Rank::Two, Rank::Three, Rank::Four),
        (Rank::King, Rank::Five, Rank::Six, Rank::Seven),
    ] {
        t_secret.note_trick_completion_with_pre_broken(
            &[
                (PlayerPosition::West, Card::new(r_w, Suit::Diamonds)),
                (PlayerPosition::North, Card::new(r_n, Suit::Diamonds)),
                (PlayerPosition::East, Card::new(r_e, Suit::Diamonds)),
                (PlayerPosition::South, Card::new(r_s, Suit::Diamonds)),
            ],
            PlayerPosition::West,
            0,
            false,
            false,
        );
    }
    // Trick 3: West (tricks_won == 2) sloughs low loser 3♣; East (tricks_won == 0) sloughs low 4♣.
    t_secret.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Ten, Suit::Diamonds)),
            (PlayerPosition::East, Card::new(Rank::Four, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Nine, Suit::Diamonds)),
            (PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs)),
        ],
        PlayerPosition::North,
        0,
        false,
        false,
    );
    let w_west_qs_damp = t_secret.card_weight(PlayerPosition::North, PlayerPosition::West, qs);
    let w_west_ah_damp = t_secret.card_weight(PlayerPosition::North, PlayerPosition::West, ah);
    let w_east_qs_full = t_secret.card_weight(PlayerPosition::North, PlayerPosition::East, qs);
    let w_east_ah_full = t_secret.card_weight(PlayerPosition::North, PlayerPosition::East, ah);
    assert!(
        (w_west_qs_damp - 0.50).abs() < 1e-4 && (w_west_ah_damp - 0.75).abs() < 1e-4,
        "low slough after >= 2 tricks won must dampen Rule 2 to 0.50/0.75 (got Q♠={w_west_qs_damp}, A♥={w_west_ah_damp})"
    );
    assert!(
        (w_east_qs_full - 0.12).abs() < 1e-4 && (w_east_ah_full - 0.40).abs() < 1e-4,
        "low slough with 0 tricks won must keep full Rule 2 0.12/0.40 (got Q♠={w_east_qs_full}, A♥={w_east_ah_full})"
    );

    // Trick 4: West sloughs a 2nd low loser 5♣ -> Q♠ down to 0.25, A♥ down to 0.5625.
    t_secret.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Jack, Suit::Diamonds)),
            (PlayerPosition::East, Card::new(Rank::Two, Suit::Spades)),
            (
                PlayerPosition::South,
                Card::new(Rank::Queen, Suit::Diamonds),
            ),
            (PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs)),
        ],
        PlayerPosition::South,
        0,
        false,
        false,
    );
    assert!(t_secret.card_weight(PlayerPosition::North, PlayerPosition::West, qs) < 0.30);

    // Tricks 5 & 6: West wins 5 hearts as sole penalty taker -> dynamic Rule 6 overrides Rule 2 to 1.5!
    t_secret.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ten, Suit::Hearts)),
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts)),
            (PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts)),
        ],
        PlayerPosition::West,
        4,
        true,
        true,
    );
    t_secret.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Jack, Suit::Hearts)),
            (PlayerPosition::North, Card::new(Rank::Six, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Seven, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Eight, Suit::Clubs)),
        ],
        PlayerPosition::West,
        1,
        true,
        true,
    );
    let w_west_qs_moon = t_secret.card_weight(PlayerPosition::North, PlayerPosition::West, qs);
    let w_west_ah_moon = t_secret.card_weight(PlayerPosition::North, PlayerPosition::West, ah);
    assert!(
        (w_west_qs_moon - 1.5).abs() < 1e-4 && (w_west_ah_moon - 1.5).abs() < 1e-4,
        "dynamic Rule 6 must override prior Rule 2 suppression to 1.5 on Q♠ and A♥ (got Q♠={w_west_qs_moon}, A♥={w_west_ah_moon})"
    );
}

#[test]
fn tracker_r5_moon_defense_active_aligns_with_4pts_2tricks_and_clears_when_split() {
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let ah = Card::new(Rank::Ace, Suit::Hearts);

    // West wins 1 clean trick + 1 trick with 4 hearts (4 pts, 2 tricks won -> opponent_moon_threat active!).
    let mut tracker = UnseenTracker::new();
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ace, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Three, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Four, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Five, Suit::Clubs)),
        ],
        PlayerPosition::West,
        0,
        false,
        false,
    );
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::King, Suit::Hearts)),
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts)),
            (PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts)),
        ],
        PlayerPosition::West,
        4,
        true,
        true,
    );
    // Trick 3: East sloughs 7♦ (defender refusing to feed West!) -> moon_defense_active MUST suppress Rule 2!
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Seven, Suit::Diamonds)),
            (PlayerPosition::South, Card::new(Rank::Three, Suit::Spades)),
        ],
        PlayerPosition::West,
        0,
        true,
        true,
    );
    assert!(
        (tracker.card_weight(PlayerPosition::North, PlayerPosition::East, ah) - 1.0).abs() < 1e-5,
        "moon_defense_active at 4 pts + 2 tricks won must suppress Rule 2 on fellow defender East"
    );

    // Once North takes 1 heart (2 penalty takers), even a stale MoonState::Committed on West
    // must NOT keep moon_defense_active stuck true -> Rule 2 resumes on South's non-penalty slough!
    tracker.set_moon_state(PlayerPosition::West, MoonState::Committed);
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Five, Suit::Hearts)),
            (PlayerPosition::East, Card::new(Rank::Six, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Seven, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Eight, Suit::Clubs)),
        ],
        PlayerPosition::North,
        1,
        true,
        true,
    );
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Nine, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Ten, Suit::Clubs)),
            (
                PlayerPosition::South,
                Card::new(Rank::Eight, Suit::Diamonds),
            ),
            (PlayerPosition::West, Card::new(Rank::Jack, Suit::Clubs)),
        ],
        PlayerPosition::West,
        0,
        true,
        true,
    );
    assert!(
        tracker.card_weight(PlayerPosition::North, PlayerPosition::South, qs) < 0.20,
        "with 2 penalty takers, Rule 2 must resume despite stale MoonState::Committed"
    );
}

// =========================================================================
// 3. bot/pass.rs & bot/mod.rs R5 regressions
// =========================================================================

#[test]
fn pass_r5_orig_spade_guards_never_gift_wraps_as_ks_qs_to_leader_or_bust_target() {
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let as_card = Card::new(Rank::Ace, Suit::Spades);
    let ks_card = Card::new(Rank::King, Suit::Spades);

    // Case A: 4 effective original guards (A♠+K♠+Q♠+5♠+2♠).
    // South (20, sole leader -> HuntLeader!) passing Left to West (90 -> bust target!).
    // Must KEEP A♠+K♠+Q♠ and pass A♥/K♥/A♦ instead of gift-wrapping A♠+K♠+Q♠!
    let seat = PlayerPosition::South;
    let dir = PassingDirection::Left; // South -> West
    let hand_4guards = vec![
        as_card,
        ks_card,
        qs,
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
    let round_bust = build_passing_round(seat, &hand_4guards, dir);
    let mut tracker_bust = UnseenTracker::new();
    tracker_bust.reset_for_round(&round_bust);
    let ctx_bust = BotContext::new(
        seat,
        &round_bust,
        build_scores([40, 50, 20, 90]),
        dir,
        &tracker_bust,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_bust), BotStyle::HuntLeader);
    let picks_bust = PassPlanner::choose(round_bust.hand(seat), &ctx_bust).unwrap();
    assert!(
        !picks_bust.contains(&qs)
            && !picks_bust.contains(&as_card)
            && !picks_bust.contains(&ks_card),
        "with A♠+K♠+Q♠+5♠+2♠ (4 orig guards), passing to bust target must KEEP A♠+K♠+Q♠, got {:?}",
        picks_bust
    );

    // Case B: 3 effective original guards (A♠+K♠+Q♠+5♠), passing Left to strict match leader West (10 vs South 50).
    // Zeroing targeted_penalties when passed_spade_honors == 2 ensures we NEVER gift-wrap [A♠, K♠, Q♠]!
    let hand_3guards = vec![
        as_card,
        ks_card,
        qs,
        Card::new(Rank::Five, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Eight, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Seven, Suit::Clubs),
    ];
    let round_leader = build_passing_round(seat, &hand_3guards, dir);
    let mut tracker_leader = UnseenTracker::new();
    tracker_leader.reset_for_round(&round_leader);
    let ctx_leader = BotContext::new(
        seat,
        &round_leader,
        build_scores([40, 45, 50, 10]),
        dir,
        &tracker_leader,
        BotDifficulty::NormalHeuristic,
    );
    let picks_leader = PassPlanner::choose(round_leader.hand(seat), &ctx_leader).unwrap();
    assert!(
        !(picks_leader.contains(&qs)
            && picks_leader.contains(&as_card)
            && picks_leader.contains(&ks_card)),
        "PassPlanner must NEVER gift-wrap A♠+K♠+Q♠ to the match leader, got {:?}",
        picks_leader
    );
}

#[test]
fn mod_r5_available_penalties_second_seat_pigeonhole_aborts_impossible_moon() {
    // 2-card endgame (hand.len() == 2). South already won 10 sole heart points (3 tricks).
    // Still unseen in opponents' hands: Q♠ (13) + 3 hearts (J♥, Q♥, K♥) = 16 pts (4 opponent cards!).
    // North leads A♣ (0 penalties on table). South (2nd seat) holds [2♣, A♦] -> CANNOT overtake A♣!
    // Because opponents cannot play penalties on THIS trick without breaking South's moon, only
    // 3 * (2 - 1) = 3 opponent cards remain in the final trick -> at most Q♠ + 2 hearts = 15 pts
    // -> max 10 + 15 = 25 < 26! South MUST abort to Cautious!
    let history = vec![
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
                Card::new(Rank::Ten, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Nine, Suit::Hearts),
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Three, Suit::Clubs),
                Card::new(Rank::Four, Suit::Clubs),
            ],
        ),
    ];

    // East leads A♣ so South is 2nd seat (`North -> East -> South -> West`).
    // South holds [2♣, A♦] -> cannot overtake A♣ (`!on_lead_or_can_win`).
    let mut cur_2nd = Trick::new(PlayerPosition::East);
    cur_2nd
        .play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Clubs))
        .unwrap();
    let hands_2nd = [
        Hand::with_cards(vec![
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Hearts),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Spades),
        ]),
    ];
    let round_2nd = RoundState::from_hands_with_state(
        hands_2nd,
        PlayerPosition::East,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_2nd,
        history.clone(),
        true,
    );
    let mut tracker_2nd = UnseenTracker::new();
    tracker_2nd.reset_for_round(&round_2nd);
    // Reveal all other cards except the 7 cards in the 4 hands so unseen_opp_hearts == 3 and Q♠ unseen.
    let kept: Vec<Card> = PlayerPosition::LOOP
        .iter()
        .flat_map(|&s| round_2nd.hand(s).iter().copied())
        .collect();
    for suit in Suit::ALL {
        for rank in Rank::ORDERED {
            let c = Card::new(rank, suit);
            if !kept.contains(&c) {
                tracker_2nd.note_card_revealed(c);
            }
        }
    }
    let ctx_2nd = BotContext::new(
        PlayerPosition::South,
        &round_2nd,
        build_scores([20, 20, 20, 20]),
        PassingDirection::Hold,
        &tracker_2nd,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_2nd),
        BotStyle::Cautious,
        "in 2nd seat unable to win current trick with 2 cards left, only 3 opp cards remain for future tricks (max 25 < 26) -> must abort moon"
    );

    // Contrast: East leads 5♣ instead of A♣ and South holds [A♣, A♦] (CAN win current trick!).
    // Now opp_cards_to_play == 3 * 2 - 1 == 5 -> all 4 opponent penalty cards (16 pts) fit -> AggressiveMoon!
    let mut cur_can_win = Trick::new(PlayerPosition::East);
    cur_can_win
        .play(PlayerPosition::East, Card::new(Rank::Five, Suit::Clubs))
        .unwrap();
    let hands_can_win = [
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Hearts),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Spades),
        ]),
    ];
    let round_can_win = RoundState::from_hands_with_state(
        hands_can_win,
        PlayerPosition::East,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_can_win,
        history,
        true,
    );
    let mut tracker_can_win = UnseenTracker::new();
    tracker_can_win.reset_for_round(&round_can_win);
    let kept_w: Vec<Card> = PlayerPosition::LOOP
        .iter()
        .flat_map(|&s| round_can_win.hand(s).iter().copied())
        .collect();
    for suit in Suit::ALL {
        for rank in Rank::ORDERED {
            let c = Card::new(rank, suit);
            if !kept_w.contains(&c) {
                tracker_can_win.note_card_revealed(c);
            }
        }
    }
    let ctx_can_win = BotContext::new(
        PlayerPosition::South,
        &round_can_win,
        build_scores([20, 20, 20, 20]),
        PassingDirection::Hold,
        &tracker_can_win,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_can_win),
        BotStyle::AggressiveMoon,
        "when South CAN win the current 2nd-seat trick, all 5 remaining opp cards can contribute penalties -> stays AggressiveMoon"
    );
}
