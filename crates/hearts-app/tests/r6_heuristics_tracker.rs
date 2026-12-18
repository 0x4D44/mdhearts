use hearts_app::bot::{
    BotContext, BotDifficulty, BotStyle, MoonState, PassPlanner, PlayPlanner, UnseenTracker,
    determine_style, opponent_moon_threat,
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
    for (idx, &v) in values.iter().enumerate() {
        if let Some(pos) = PlayerPosition::from_index(idx) {
            scores.set_score(pos, v);
        }
    }
    scores
}

fn make_trick(leader: PlayerPosition, cards: [Card; 4]) -> Trick {
    let mut t = Trick::new(leader);
    let mut seat = leader;
    for card in cards {
        t.play(seat, card).unwrap();
        seat = seat.next();
    }
    t
}

/// Completed history where West has won 6 heart points (sole penalty taker -> moon threat).
fn west_moon_history_6pts() -> Vec<Trick> {
    let t1 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
        ],
    );
    let t2 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
        ],
    );
    vec![t1, t2]
}

// =========================================================================
// 1. H1 — Moon-defense score_follow must not leak non-Spade void/scarcity
//    Q♠ risk into +17,500 heart-capture reward.
// =========================================================================

#[test]
fn play_r6_h1_moon_defense_score_follow_never_jumps_over_ally_into_void_or_scarcity() {
    let scores = build_scores([15, 15, 15, 15]);

    // Case A: Known void behind us (South is void in Diamonds).
    // West (moon shooter with 6 pts) played losing 5♦; fellow defender North overtook with Q♦.
    // East (3rd seat) holds [A♦, 4♦] with South void in Diamonds and Q♠ unseen.
    // East must duck with 4♦ instead of jumping over ally North's Q♦ with A♦ into South's void!
    let mut history = west_moon_history_6pts();
    // Make South visibly void in Diamonds on an earlier clean Diamond trick.
    history.push(make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Clubs), // South off-suit -> South void in Diamonds!
            Card::new(Rank::Three, Suit::Diamonds),
        ],
    ));

    let mut cur = Trick::new(PlayerPosition::West);
    cur.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Diamonds))
        .unwrap();
    cur.play(
        PlayerPosition::North,
        Card::new(Rank::Queen, Suit::Diamonds),
    )
    .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Ten, Suit::Clubs)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        history,
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    assert!(tracker.is_void(PlayerPosition::South, Suit::Diamonds));

    let ctx = BotContext::new(
        PlayerPosition::East,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(opponent_moon_threat(&ctx), Some(PlayerPosition::West));
    let legal = round.legal_cards(PlayerPosition::East);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::Four, Suit::Diamonds)),
        "East must duck 4♦ under fellow defender North's winning Q♦ instead of jumping into South's void with A♦"
    );

    // Case B: Hidden-void scarcity (few unseen Diamonds remain, South NOT known void, Q♠ unseen).
    // West already played losing 5♦, North played winning Q♦, East holds [A♦, 4♦].
    let mut scar_history = west_moon_history_6pts();
    scar_history.push(make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
        ],
    ));
    scar_history.push(make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
        ],
    ));
    let mut cur_scar = Trick::new(PlayerPosition::West);
    cur_scar
        .play(PlayerPosition::West, Card::new(Rank::Five, Suit::Diamonds))
        .unwrap();
    cur_scar
        .play(
            PlayerPosition::North,
            Card::new(Rank::Queen, Suit::Diamonds),
        )
        .unwrap();
    let hands_scar = [
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::Ten, Suit::Diamonds)]),
    ];
    let round_scar = RoundState::from_hands_with_state(
        hands_scar,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_scar,
        scar_history,
        true,
    );
    let mut tracker_scar = UnseenTracker::new();
    tracker_scar.reset_for_round(&round_scar);
    let ctx_scar = BotContext::new(
        PlayerPosition::East,
        &round_scar,
        scores,
        PassingDirection::Hold,
        &tracker_scar,
        BotDifficulty::NormalHeuristic,
    );
    let legal_scar = round_scar.legal_cards(PlayerPosition::East);
    assert_eq!(
        PlayPlanner::choose(&legal_scar, &ctx_scar),
        Some(Card::new(Rank::Four, Suit::Diamonds)),
        "East must duck 4♦ under ally Q♦ even with scarce unseen Diamonds and unseen Q♠"
    );

    // Case C: Positive control — shooter West IS winning with Q♥ led; East must overtake with A♥!
    let mut cur_heart = Trick::new(PlayerPosition::West);
    cur_heart
        .play(PlayerPosition::West, Card::new(Rank::Queen, Suit::Hearts))
        .unwrap();
    cur_heart
        .play(PlayerPosition::North, Card::new(Rank::Six, Suit::Hearts))
        .unwrap();
    let hands_heart = [
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Ten, Suit::Clubs)]),
    ];
    let round_heart = RoundState::from_hands_with_state(
        hands_heart,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_heart,
        west_moon_history_6pts(),
        true,
    );
    let mut tracker_heart = UnseenTracker::new();
    tracker_heart.reset_for_round(&round_heart);
    let ctx_heart = BotContext::new(
        PlayerPosition::East,
        &round_heart,
        scores,
        PassingDirection::Hold,
        &tracker_heart,
        BotDifficulty::NormalHeuristic,
    );
    let legal_heart = round_heart.legal_cards(PlayerPosition::East);
    assert_eq!(
        PlayPlanner::choose(&legal_heart, &ctx_heart),
        Some(Card::new(Rank::Ace, Suit::Hearts)),
        "when shooter West is winning a heart trick, East must still overtake with A♥ to break the moon"
    );
}

// =========================================================================
// 2. H2 — score_slough moon-defense stopper protection & guaranteed ally kill
// =========================================================================

#[test]
fn play_r6_h2_moon_defense_slough_protects_stoppers_under_shooter() {
    let scores = build_scores([20, 20, 20, 20]);
    // West (moon shooter, 6 pts) leads A♣ -> feeding_moon_shooter is TRUE!
    // South is void in Clubs and holds bare A♠, K♠ (with Q♠ unseen!), A♦, K♦, 2♦, 3♦.
    // Must shed low non-winner 2♦ and protect ALL A/K stoppers (including A♠/K♠!).
    let mut cur = Trick::new(PlayerPosition::West);
    cur.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Clubs))
        .unwrap();
    cur.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    cur.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        west_moon_history_6pts(),
        true,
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
        Some(Card::new(Rank::Two, Suit::Diamonds)),
        "under feeding_moon_shooter, South must shed low 2♦ and protect A♠/K♠/A♦/K♦ stoppers"
    );

    // Also verify live master protection: A♦/K♦/Q♦ already played so J♦ is a live master (`higher_s == 0`).
    let mut history_master = west_moon_history_6pts();
    history_master.push(make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ],
    ));
    let mut cur2 = Trick::new(PlayerPosition::West);
    cur2.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Clubs))
        .unwrap();
    cur2.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    cur2.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
        .unwrap();
    let hands2 = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Jack, Suit::Diamonds), // live master!
            Card::new(Rank::Queen, Suit::Spades),  // Q♠ refused
            Card::new(Rank::Ten, Suit::Spades),    // non-master loser
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Spades)]),
    ];
    let round2 = RoundState::from_hands_with_state(
        hands2,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur2,
        history_master,
        true,
    );
    let mut tracker2 = UnseenTracker::new();
    tracker2.reset_for_round(&round2);
    let ctx2 = BotContext::new(
        PlayerPosition::South,
        &round2,
        scores,
        PassingDirection::Hold,
        &tracker2,
        BotDifficulty::NormalHeuristic,
    );
    let legal2 = round2.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal2, &ctx2),
        Some(Card::new(Rank::Ten, Suit::Spades)),
        "under feeding_moon_shooter, South must shed non-master 10♠ over live-master J♦"
    );
}

#[test]
fn play_r6_h2_moon_defense_guaranteed_ally_kill_beats_bare_as_and_kc() {
    let scores = build_scores([20, 20, 20, 20]);
    // Shooter West (6 pts) already played losing 3♦; fellow defender North overtook with LOW 6♦
    // (`prov_certainty_pct = 25` because fellow defender South still plays 4th!).
    // East (3rd seat, void in Diamonds) holds bare singleton A♠ (+19,400 when cards_left >= 8),
    // K♣, and 2♥ (plus 6 filler clubs/spades? Wait: keep A♠ singleton and give 7 Clubs so cards_left = 8!).
    // Every remaining seat is a fellow defender -> 2♥ 100% kills the moon and MUST beat bare A♠ and K♣!
    let mut cur = Trick::new(PlayerPosition::West);
    cur.play(PlayerPosition::West, Card::new(Rank::Three, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::North, Card::new(Rank::Six, Suit::Diamonds))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades), // bare singleton A♠!
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Two, Suit::Hearts), // lowest heart -> still breaks moon!
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Ten, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur.clone(),
        west_moon_history_6pts(),
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::East,
        &round,
        scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let legal = round.legal_cards(PlayerPosition::East);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx),
        Some(Card::new(Rank::Two, Suit::Hearts)),
        "guaranteed fellow-defender moon-kill with 2♥ must beat bare singleton A♠ (+19,400) and K♣ even at prov_certainty_pct=25"
    );

    // Also verify preference order: Q♠ > non-stopper Q♥ > top-stopper K♥ > bare A♠.
    let hands_pref = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Diamonds)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Two, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ten, Suit::Diamonds)]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
    ];
    let round_pref = RoundState::from_hands_with_state(
        hands_pref,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        west_moon_history_6pts(),
        true,
    );
    let mut tracker_pref = UnseenTracker::new();
    tracker_pref.reset_for_round(&round_pref);
    let ctx_pref = BotContext::new(
        PlayerPosition::East,
        &round_pref,
        scores,
        PassingDirection::Hold,
        &tracker_pref,
        BotDifficulty::NormalHeuristic,
    );
    let legal_pref = round_pref.legal_cards(PlayerPosition::East);
    assert_eq!(
        PlayPlanner::choose(&legal_pref, &ctx_pref),
        Some(Card::new(Rank::Queen, Suit::Hearts)),
        "guaranteed moon-kill should prefer non-stopper Q♥ over top heart stopper K♥ and bare A♠"
    );
}

// =========================================================================
// 3. H3 & L2 — Rule 8 (missed Q♠ drop under K♠/A♠) & 4th-seat dirty overtake
// =========================================================================

#[test]
fn tracker_and_play_r6_h3_rule8_missed_qs_drop_and_l2_fourth_seat_dirty_overtake() {
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let js = Card::new(Rank::Jack, Suit::Spades);
    let s5 = Card::new(Rank::Five, Suit::Spades);
    let s3 = Card::new(Rank::Three, Suit::Spades);

    // Completed trick Rule 8: North leads K♠, East follows 4♠ (< Q♠) while Q♠ unseen.
    let mut tracker = UnseenTracker::new();
    tracker.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::King, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Four, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Six, Suit::Spades)),
        ],
        PlayerPosition::North,
        0,
        false,
        false,
    );
    let w_east_qs = tracker.card_weight(PlayerPosition::South, PlayerPosition::East, qs);
    let w_east_js = tracker.card_weight(PlayerPosition::South, PlayerPosition::East, js);
    let w_east_s5 = tracker.card_weight(PlayerPosition::South, PlayerPosition::East, s5);
    let w_east_s3 = tracker.card_weight(PlayerPosition::South, PlayerPosition::East, s3);
    assert!(
        (w_east_qs - 0.08).abs() < 1e-4,
        "Rule 8 must slash East Q♠ weight to 0.08, got {w_east_qs}"
    );
    assert!(
        (w_east_js - 0.35).abs() < 1e-4 && (w_east_s5 - 0.35).abs() < 1e-4,
        "Rule 8 must scale intermediate spades 5♠..=J♠ to 0.35 (got J♠={w_east_js}, 5♠={w_east_s5})"
    );
    assert!(
        (w_east_s3 - 1.0).abs() < 1e-4,
        "spades below played 4♠ must remain 1.0 (got {w_east_s3})"
    );

    // Negative control: if Q♠ was ALREADY revealed before the trick, Rule 8 must NOT fire!
    let mut t_gone = UnseenTracker::new();
    t_gone.note_card_revealed(qs);
    t_gone.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::King, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Four, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Six, Suit::Spades)),
        ],
        PlayerPosition::North,
        0,
        false,
        false,
    );
    assert!(
        (t_gone.card_weight(PlayerPosition::South, PlayerPosition::East, js) - 1.0).abs() < 1e-4,
        "Rule 8 must not fire once Q♠ is already seen"
    );

    // Current-trick PlayPlanner H3: North leads K♠, East follows 4♠ -> South (3rd seat) holding
    // [A♠, 2♠] sees higher Q♠ risk on West behind us than when East didn't skip Q♠!
    let scores = build_scores([10, 10, 10, 10]);
    let mut cur_missed = Trick::new(PlayerPosition::North);
    cur_missed
        .play(PlayerPosition::North, Card::new(Rank::King, Suit::Spades))
        .unwrap();
    cur_missed
        .play(PlayerPosition::East, Card::new(Rank::Four, Suit::Spades))
        .unwrap();

    let mut cur_normal = Trick::new(PlayerPosition::North);
    cur_normal
        .play(PlayerPosition::North, Card::new(Rank::Ten, Suit::Spades))
        .unwrap();
    cur_normal
        .play(PlayerPosition::East, Card::new(Rank::Jack, Suit::Spades))
        .unwrap();

    let hands_sp = [
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
        ]),
        Hand::with_cards(vec![qs]),
    ];
    let round_missed = RoundState::from_hands_with_state(
        hands_sp.clone(),
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_missed,
        vec![],
        false,
    );
    let round_normal = RoundState::from_hands_with_state(
        hands_sp,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur_normal,
        vec![],
        false,
    );
    let mut tr_missed = UnseenTracker::new();
    tr_missed.reset_for_round(&round_missed);
    let mut tr_normal = UnseenTracker::new();
    tr_normal.reset_for_round(&round_normal);

    let ctx_missed = BotContext::new(
        PlayerPosition::South,
        &round_missed,
        scores,
        PassingDirection::Hold,
        &tr_missed,
        BotDifficulty::NormalHeuristic,
    );
    let ctx_normal = BotContext::new(
        PlayerPosition::South,
        &round_normal,
        scores,
        PassingDirection::Hold,
        &tr_normal,
        BotDifficulty::NormalHeuristic,
    );
    let as_card = Card::new(Rank::Ace, Suit::Spades);
    let score_as_missed = PlayPlanner::explain_candidates(
        &round_missed.legal_cards(PlayerPosition::South),
        &ctx_missed,
    )
    .into_iter()
    .find(|&(c, _)| c == as_card)
    .unwrap()
    .1;
    let score_as_normal = PlayPlanner::explain_candidates(
        &round_normal.legal_cards(PlayerPosition::South),
        &ctx_normal,
    )
    .into_iter()
    .find(|&(c, _)| c == as_card)
    .unwrap()
    .1;
    assert!(
        score_as_missed < score_as_normal,
        "after East followed 4♠ under K♠, current-trick Rule 8 must raise West Q♠-behind risk and penalize A♠ more (missed={score_as_missed}, normal={score_as_normal})"
    );
    assert_eq!(
        PlayPlanner::choose(
            &round_missed.legal_cards(PlayerPosition::South),
            &ctx_missed
        ),
        Some(Card::new(Rank::Two, Suit::Spades)),
        "South must duck 2♠ instead of jumping with A♠ into West's Rule-8-boosted Q♠"
    );

    // L2: 4th-seat forced dirty-trick overtake -> downweight `< prev_win` by 0.35!
    let mut t_l2 = UnseenTracker::new();
    t_l2.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Ten, Suit::Diamonds)),
            (PlayerPosition::East, Card::new(Rank::Queen, Suit::Hearts)),
            (
                PlayerPosition::South,
                Card::new(Rank::Eight, Suit::Diamonds),
            ),
            (PlayerPosition::West, Card::new(Rank::Ace, Suit::Diamonds)),
        ],
        PlayerPosition::West,
        1,
        true,
        true,
    );
    let w_west_9d = t_l2.card_weight(
        PlayerPosition::North,
        PlayerPosition::West,
        Card::new(Rank::Nine, Suit::Diamonds),
    );
    let w_west_jd = t_l2.card_weight(
        PlayerPosition::North,
        PlayerPosition::West,
        Card::new(Rank::Jack, Suit::Diamonds),
    );
    assert!(
        (w_west_9d - 0.35).abs() < 1e-4,
        "L2 4th-seat dirty overtake must downweight < 10♦ to 0.35 (got {w_west_9d})"
    );
    assert!(
        (w_west_jd - 1.0).abs() < 1e-4,
        "L2 must not downweight ranks > prev_win (got J♦={w_west_jd})"
    );
}

// =========================================================================
// 4. M1 — Dynamic Rule 6 tightened threshold & preserves Rule 1/3/8 & pass
// =========================================================================

#[test]
fn tracker_r6_m1_rule6_no_2pt_false_positive_and_preserves_non_rule2_signals() {
    let ad = Card::new(Rank::Ace, Suit::Diamonds);
    let ac = Card::new(Rank::Ace, Suit::Clubs);
    let ah = Card::new(Rank::Ace, Suit::Hearts);
    let qs = Card::new(Rank::Queen, Suit::Spades);

    // Part A: 2-pt false positive (2 tricks of 1 heart each -> penalties=2 < 4) must NOT trigger Rule 6!
    let mut t_2pt = UnseenTracker::new();
    t_2pt.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::King, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Clubs)),
            (PlayerPosition::West, Card::new(Rank::Three, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Four, Suit::Clubs)),
        ],
        PlayerPosition::East,
        1,
        true,
        true,
    );
    t_2pt.note_trick_completion_with_pre_broken(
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
    assert!(
        (t_2pt.card_weight(PlayerPosition::North, PlayerPosition::East, ad) - 1.0).abs() < 1e-5,
        "2-pt 2-trick sole taker must NOT trigger dynamic Rule 6"
    );

    // Part B: 4-pt 2-trick sole taker (penalties == 4 && penalty_tricks_won == 2) DOES trigger Rule 6!
    t_2pt.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::Jack, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Hearts)),
            (PlayerPosition::West, Card::new(Rank::Eight, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Nine, Suit::Clubs)),
        ],
        PlayerPosition::East,
        2,
        true,
        true,
    );
    assert!(
        (t_2pt.card_weight(PlayerPosition::North, PlayerPosition::East, ad) - 1.5).abs() < 1e-4,
        "4-pt >=2-trick sole taker must activate dynamic Rule 6 to 1.5"
    );

    // Part C: Rule 6 undoes ONLY Rule 2, preserving Rule 1, Rule 3, and private pass-receipt signals!
    let mut t = UnseenTracker::new();
    // Private pass: West passed 3 low Clubs (without Q♠) to North.
    t.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ],
    );
    // Rule 1: West leads 10♠ while Q♠ unseen -> West Q♠ *= 0.15.
    t.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ten, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Three, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Spades)),
        ],
        PlayerPosition::West,
        0,
        false,
        false,
    );
    // Rule 3: West wins clean 9♦ in 4th seat -> West A♦ *= 0.25.
    t.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Diamonds)),
            (PlayerPosition::East, Card::new(Rank::Three, Suit::Diamonds)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Diamonds)),
            (PlayerPosition::West, Card::new(Rank::Nine, Suit::Diamonds)),
        ],
        PlayerPosition::West,
        0,
        false,
        false,
    );
    // Rule 2: West (tricks_won == 2) sloughs low 5♣ on Spades -> Rule 2 scales Q♠ *= 0.50, A♥ *= 0.75.
    t.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Seven, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Eight, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Nine, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs)),
        ],
        PlayerPosition::South,
        0,
        false,
        false,
    );
    // Note: West is now void in Spades from that off-suit play! For testing Rule 1 + Rule 2 on Q♠
    // without voiding Spades, test Q♠ on a separate tracker below; here verify A♥, A♦, and A♣!
    t.note_trick_completion_with_pre_broken(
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
    t.note_trick_completion_with_pre_broken(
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
    let w_ah = t.card_weight(PlayerPosition::North, PlayerPosition::West, ah);
    let w_ad = t.card_weight(PlayerPosition::North, PlayerPosition::West, ad);
    let w_ac = t.card_weight(PlayerPosition::North, PlayerPosition::West, ac);
    assert!(
        (w_ah - 1.5).abs() < 1e-4,
        "Rule 6 must undo Rule 2 on A♥ to 1.5 (got {w_ah})"
    );
    assert!(
        (w_ad - 0.375).abs() < 1e-4,
        "Rule 6 must preserve Rule 3 on A♦: 0.25 * 1.5 = 0.375 (got {w_ad})"
    );
    let expected_ac = 1.5 * 0.55f32.powi(3);
    assert!(
        (w_ac - expected_ac).abs() < 1e-4,
        "Rule 6 must apply pass-receipt AFTER boost on A♣: expected {expected_ac}, got {w_ac}"
    );

    // Part D: Rule 1 + Rule 2 + pass-receipt without_qs on Q♠ (West sloughs on Diamonds, NOT Spades!).
    let mut t_qs = UnseenTracker::new();
    t_qs.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ],
    );
    t_qs.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ten, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Three, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Spades)),
        ],
        PlayerPosition::West,
        0,
        false,
        false,
    );
    t_qs.note_trick_completion_with_pre_broken(
        &[
            (
                PlayerPosition::North,
                Card::new(Rank::Seven, Suit::Diamonds),
            ),
            (PlayerPosition::East, Card::new(Rank::Eight, Suit::Diamonds)),
            (PlayerPosition::South, Card::new(Rank::Nine, Suit::Diamonds)),
            (PlayerPosition::West, Card::new(Rank::Ten, Suit::Clubs)),
        ],
        PlayerPosition::South,
        0,
        false,
        false,
    );
    // West takes 5 non-Q♠ hearts -> Rule 6 triggers.
    t_qs.note_trick_completion_with_pre_broken(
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
    t_qs.note_trick_completion_with_pre_broken(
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
    // Soft weight was 0.15 * 0.12 = 0.018 clamped to 0.02; Rule 2 undo recovers ~0.1667 (vs 0.15 unclamped),
    // then * 1.5 * 0.65 (without_qs) stays well below 0.30 (NEVER wiped to 1.5!).
    let w_qs = t_qs.card_weight(PlayerPosition::North, PlayerPosition::West, qs);
    assert!(
        w_qs < 0.30,
        "Rule 6 must preserve Rule 1 + pass-receipt without_qs on Q♠ instead of wiping to 1.5 (got {w_qs})"
    );
}

// =========================================================================
// 5. M2 — any_already_busted guard in play.rs & pass.rs
// =========================================================================

#[test]
fn play_and_pass_r6_m2_any_already_busted_disables_kingmaker_refusal() {
    // Play side: North is ALREADY >= 100 (104), East=40 beats South=60, West=94 is winning trick.
    // Match is already ending this round -> South MUST dump Q♠ onto West instead of hoarding Q♠!
    let mut cur = Trick::new(PlayerPosition::West);
    cur.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Diamonds))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        vec![],
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let legal = round.legal_cards(PlayerPosition::South);

    // Overtime / already busted: North=104 -> South dumps Q♠ onto West!
    let scores_busted = build_scores([104, 40, 60, 94]);
    let ctx_busted = BotContext::new(
        PlayerPosition::South,
        &round,
        scores_busted,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx_busted),
        Some(Card::new(Rank::Queen, Suit::Spades)),
        "when North is already >= 100, South must dump Q♠ onto West (no kingmaker refusal)"
    );

    // Contrast: nobody >= 100 (North=70) -> kingmaker refusal STILL prevents busting West to hand East the win!
    let scores_live = build_scores([70, 40, 60, 94]);
    let ctx_live = BotContext::new(
        PlayerPosition::South,
        &round,
        scores_live,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx_live),
        Some(Card::new(Rank::Two, Suit::Clubs)),
        "when nobody is >= 100 yet, kingmaker avoidance must still refuse busting West"
    );

    // Pass side: South passing Left to West=90 while North=104 (already busted!) and East=40.
    // South holds bare Q♠ + A♥ + K♥ + low cards -> must pass Q♠ to West instead of triggering kingmaker refusal!
    let south_hand = vec![
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
        Card::new(Rank::Five, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Seven, Suit::Diamonds),
    ];
    let mut pass_hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    pass_hands[PlayerPosition::South.index()] = Hand::with_cards(south_hand);
    let pass_round = RoundState::from_hands(
        pass_hands,
        PlayerPosition::South,
        PassingDirection::Left,
        RoundPhase::Passing(PassingState::new(PassingDirection::Left)),
    );
    let mut pass_tracker = UnseenTracker::new();
    pass_tracker.reset_for_round(&pass_round);
    let pass_ctx = BotContext::new(
        PlayerPosition::South,
        &pass_round,
        scores_busted,
        PassingDirection::Left,
        &pass_tracker,
        BotDifficulty::NormalHeuristic,
    );
    let picks = PassPlanner::choose(pass_round.hand(PlayerPosition::South), &pass_ctx).unwrap();
    assert!(
        picks.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "when North is already >= 100, PassPlanner must pass bare Q♠ to West instead of kingmaker refusal, got {:?}",
        picks
    );
}

// =========================================================================
// 6. M3 helper — reset_for_round_with_hook interleaves per-trick callbacks
// =========================================================================

#[test]
fn tracker_r6_m3_reset_for_round_with_hook_interleaves_moon_state() {
    // Trick 1: West takes 2 hearts (not enough for automatic moon_defense_active).
    // Trick 2: West wins clean 9♦ in 4th seat.
    // Without hook: Rule 3 fires on Trick 2 -> West A♦ weight drops to 0.25.
    // With hook marking West Committed after Trick 1: Rule 3 is skipped -> West A♦ stays 1.0!
    let t1 = make_trick(
        PlayerPosition::West,
        [
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ],
    );
    let t2 = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
        ],
    );
    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Five, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Diamonds)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::West),
        vec![t1, t2],
        true,
    );
    let ad = Card::new(Rank::Ace, Suit::Diamonds);

    let mut plain = UnseenTracker::new();
    plain.reset_for_round(&round);
    assert!(
        (plain.card_weight(PlayerPosition::North, PlayerPosition::West, ad) - 0.25).abs() < 1e-4,
        "plain reset_for_round must apply Rule 3 on Trick 2"
    );

    let mut hooked = UnseenTracker::new();
    let mut calls = 0usize;
    hooked.reset_for_round_with_hook(&round, |tr, _trick, winner| {
        calls += 1;
        if winner == PlayerPosition::West {
            tr.set_moon_state(winner, MoonState::Committed);
        }
    });
    assert_eq!(calls, 2, "hook must fire once per completed trick");
    assert_eq!(
        hooked.moon_state(PlayerPosition::West),
        MoonState::Committed
    );
    assert!(
        (hooked.card_weight(PlayerPosition::North, PlayerPosition::West, ad) - 1.0).abs() < 1e-4,
        "interleaved MoonState::Committed from hook must suppress Rule 3 on Trick 2"
    );
}

// =========================================================================
// 7. M4 — score_lead prices p_win-scaled heart risk & tightens HuntLeader
// =========================================================================

#[test]
fn play_r6_m4_score_lead_prices_heart_self_capture_risk_and_tightens_hunt_leader() {
    // 4 completed tricks (16 cards played -> early_hearts_lead_caution no longer applies),
    // leaving 5 unseen Diamonds (above/below 10♦) and 5 unseen Hearts (above/below 9♥) so
    // unseen_suit < 6 (no +900 safe-suit bonus) and p_win is comparable (~45%).
    // Cautious South must lead clean 10♦ instead of risky 9♥!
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
            PlayerPosition::West,
            [
                Card::new(Rank::Two, Suit::Hearts),
                Card::new(Rank::Three, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
            ],
        ),
        make_trick(
            PlayerPosition::South,
            [
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
                Card::new(Rank::Eight, Suit::Hearts),
                Card::new(Rank::Six, Suit::Diamonds),
            ],
        ),
        make_trick(
            PlayerPosition::East,
            [
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Diamonds),
            ],
        ),
    ];
    // Remaining Diamonds unseen outside South: 7♦, 8♦, 9♦, J♦, Q♦, K♦, A♦ (wait: also remove 7♦, 8♦ in trick 5
    // so exactly 5 unseen Diamonds: 9♦, J♦, Q♦, K♦, A♦, and 5 unseen Hearts: 10♥, J♥, Q♥, K♥, A♥ ->
    // wait: give 9♥ 3 higher unseen (Q♥, K♥, A♥) and 2 lower (7♥, 8♥) out of 5 unseen!).
    let mut hist5 = history;
    hist5.push(make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Ten, Suit::Spades),
        ],
    ));

    // Wait: let's build a super clean exact setup where South holds [9♥, 10♦, A♣, K♣] and
    // unseen Hearts = {6♥, 7♥, 8♥, J♥, Q♥, K♥, A♥} (4 higher out of 7 -> p_win ≈ 46%)
    // and unseen Diamonds = {6♦, 7♦, 8♦, J♦, Q♦, K♦} (3 higher out of 6) — let's use exact revealed cards!
    let hands = [
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Diamonds),
        ]),
    ];
    // Use 4 completed tricks with no voids on Diamonds or Hearts.
    let clean_hist = vec![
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
                Card::new(Rank::Two, Suit::Spades),
                Card::new(Rank::Three, Suit::Spades),
                Card::new(Rank::Four, Suit::Spades),
                Card::new(Rank::Five, Suit::Spades),
            ],
        ),
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Hearts),
                Card::new(Rank::Three, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
            ],
        ),
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Three, Suit::Diamonds),
                Card::new(Rank::Four, Suit::Diamonds),
                Card::new(Rank::Five, Suit::Diamonds),
            ],
        ),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        clean_hist,
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    // Reveal 6♦, 7♦, 8♦ so Diamonds has 5 unseen (9♦, J♦, Q♦, K♦, A♦) — same scarcity as Hearts!
    tracker.note_card_revealed(Card::new(Rank::Six, Suit::Diamonds));
    tracker.note_card_revealed(Card::new(Rank::Seven, Suit::Diamonds));
    tracker.note_card_revealed(Card::new(Rank::Eight, Suit::Diamonds));
    // Reveal 10♥ so Hearts has 7 unseen (6♥, 7♥, 8♥, J♥, Q♥, K♥, A♥ -> 4 higher out of 7, p_win ~ 40%).
    tracker.note_card_revealed(Card::new(Rank::Ten, Suit::Hearts));

    let scores_cautious = build_scores([20, 20, 20, 20]);
    let ctx_cautious = BotContext::new(
        PlayerPosition::South,
        &round,
        scores_cautious,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_cautious), BotStyle::Cautious);
    let legal = round.legal_cards(PlayerPosition::South);
    assert_eq!(
        PlayPlanner::choose(&legal, &ctx_cautious),
        Some(Card::new(Rank::Ten, Suit::Diamonds)),
        "Cautious must prefer clean 10♦ lead over risky 9♥ lead once heart self-capture risk is priced"
    );

    // HuntLeader: South is sole leader (10) while West is at 92 -> HuntLeader!
    // Risky 9♥ (p_win > 25%) must NOT receive the +1,500 HuntLeader heart-lead bonus!
    let scores_hunt = build_scores([50, 60, 10, 92]);
    let ctx_hunt = BotContext::new(
        PlayerPosition::South,
        &round,
        scores_hunt,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_hunt), BotStyle::HuntLeader);
    let explained_hunt = PlayPlanner::explain_candidates(&legal, &ctx_hunt);
    let s_9h = explained_hunt
        .iter()
        .find(|&&(c, _)| c == Card::new(Rank::Nine, Suit::Hearts))
        .unwrap()
        .1;
    let s_10d = explained_hunt
        .iter()
        .find(|&&(c, _)| c == Card::new(Rank::Ten, Suit::Diamonds))
        .unwrap()
        .1;
    assert!(
        s_10d > s_9h,
        "HuntLeader must NOT give +1,500 bonus to risky 9♥ at p_win > 25 (9♥={s_9h}, 10♦={s_10d})"
    );
}

// =========================================================================
// 8. L3 — Exclude Q♠ from my_low_card_count
// =========================================================================

#[test]
fn play_r6_l3_qs_excluded_from_my_low_card_count() {
    let scores = build_scores([20, 20, 20, 20]);
    // 4 cards left: South holds [Q♠, 2♦, 8♦, A♣]. All spades 2♠..=J♠ are already played,
    // leaving only A♠ and K♠ unseen (so Q♠ has lower_unseen == 0 && higher_unseen == 2!).
    // 2♦ is South's ONLY true exit card (`my_low_card_count == 1`).
    // Compare 2♦'s lead score with Q♠ in hand vs with 2♠ (a real exit card!) in hand:
    // with Q♠ excluded from my_low_card_count, 2♦ gets the -900 last-exit preservation penalty!
    let hands_qs = [
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::King, Suit::Spades)]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Diamonds)]),
    ];
    let hands_2s = [
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Spades)]),
        Hand::with_cards(vec![Card::new(Rank::King, Suit::Spades)]),
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Diamonds)]),
    ];
    let dummy_t1 = make_trick(
        PlayerPosition::North,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ],
    );
    let round_qs = RoundState::from_hands_with_state(
        hands_qs,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![dummy_t1.clone()],
        true,
    );
    let round_2s = RoundState::from_hands_with_state(
        hands_2s,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![dummy_t1],
        true,
    );
    let mut tr_qs = UnseenTracker::new();
    tr_qs.reset_for_round(&round_qs);
    let mut tr_2s = UnseenTracker::new();
    tr_2s.reset_for_round(&round_2s);
    // Reveal 3♠..=J♠ (and 2♠ for tr_qs) so Q♠ has zero lower unseen spades!
    for r in [
        Rank::Three,
        Rank::Four,
        Rank::Five,
        Rank::Six,
        Rank::Seven,
        Rank::Eight,
        Rank::Nine,
        Rank::Ten,
        Rank::Jack,
    ] {
        tr_qs.note_card_revealed(Card::new(r, Suit::Spades));
        tr_2s.note_card_revealed(Card::new(r, Suit::Spades));
    }
    tr_qs.note_card_revealed(Card::new(Rank::Two, Suit::Spades));
    tr_2s.note_card_revealed(Card::new(Rank::Queen, Suit::Spades));

    let ctx_qs = BotContext::new(
        PlayerPosition::South,
        &round_qs,
        scores,
        PassingDirection::Hold,
        &tr_qs,
        BotDifficulty::NormalHeuristic,
    );
    let ctx_2s = BotContext::new(
        PlayerPosition::South,
        &round_2s,
        scores,
        PassingDirection::Hold,
        &tr_2s,
        BotDifficulty::NormalHeuristic,
    );
    let d2 = Card::new(Rank::Two, Suit::Diamonds);
    let score_d2_with_qs =
        PlayPlanner::explain_candidates(&round_qs.legal_cards(PlayerPosition::South), &ctx_qs)
            .into_iter()
            .find(|&(c, _)| c == d2)
            .unwrap()
            .1;
    let score_d2_with_2s =
        PlayPlanner::explain_candidates(&round_2s.legal_cards(PlayerPosition::South), &ctx_2s)
            .into_iter()
            .find(|&(c, _)| c == d2)
            .unwrap()
            .1;
    assert_eq!(
        score_d2_with_2s - score_d2_with_qs,
        900,
        "Q♠ must NOT be counted in my_low_card_count, so 2♦ keeps its -900 last-exit preservation penalty (with_qs={score_d2_with_qs}, with_2s={score_d2_with_2s})"
    );
}

// =========================================================================
// 9. M5 & P2 — Accidental Q♠ non-moon & Desperation moons when badly trailing
// =========================================================================

#[test]
fn mod_r6_m5_accidental_qs_zero_hearts_two_losers_stays_cautious() {
    // South accidentally captured Q♠ (13 pts >= 6 sole penalties) and has 5 cards left:
    // [A♣, K♣, A♦, 3♦, 4♠] -> 0 hearts (unseen opp hearts > 0), 3 winners, 2 losers!
    // Must stay Cautious, NEVER enter AggressiveMoon!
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
        Hand::with_cards(vec![Card::new(Rank::Ace, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::King, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Hearts)]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t1.clone()],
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
    assert_eq!(
        determine_style(&ctx),
        BotStyle::Cautious,
        "accidental Q♠ + 0 hearts + 2 losers must NOT enter AggressiveMoon"
    );

    // Even WITH heart control (A♥), a 5-card hand with 2 losers (winners = 3 < 5 - 1 = 4) must stay Cautious!
    let hands_5_two_losers = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Hearts)]),
    ];
    let round_5_two_losers = RoundState::from_hands_with_state(
        hands_5_two_losers,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t1.clone()],
        true,
    );
    let mut tr2 = UnseenTracker::new();
    tr2.reset_for_round(&round_5_two_losers);
    let ctx2 = BotContext::new(
        PlayerPosition::South,
        &round_5_two_losers,
        scores,
        PassingDirection::Hold,
        &tr2,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx2),
        BotStyle::Cautious,
        "5-card hand with 2 losers (winners=3 < 4) must stay Cautious even with A♥ and Q♠"
    );

    // Positive control: 5-card hand with A♥ + 3 more winners + 1 loser (winners=4 >= 4) -> AggressiveMoon!
    let hands_5_one_loser = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Hearts)]),
    ];
    let round_5_one_loser = RoundState::from_hands_with_state(
        hands_5_one_loser,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t1],
        true,
    );
    let mut tr3 = UnseenTracker::new();
    tr3.reset_for_round(&round_5_one_loser);
    let ctx3 = BotContext::new(
        PlayerPosition::South,
        &round_5_one_loser,
        scores,
        PassingDirection::Hold,
        &tr3,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx3),
        BotStyle::AggressiveMoon,
        "5-card hand with Q♠ + heart control + 4 winners (1 loser) must continue AggressiveMoon"
    );
}

#[test]
fn mod_r6_p2_desperation_moon_when_down_80_25_vs_competitive_suppression() {
    // 10 cards left (3 clean tricks played -> cards_played = 12 >= 8, my_round_penalties = 0).
    // South holds 7 winners (A♥, K♥, Q♥, J♥, 10♥, A♠, K♠) + 3 losers (2♣, 3♣, 4♦) + heart control.
    let history = vec![
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Six, Suit::Clubs),
                Card::new(Rank::Seven, Suit::Clubs),
                Card::new(Rank::Eight, Suit::Clubs),
                Card::new(Rank::Nine, Suit::Clubs),
            ],
        ),
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Six, Suit::Diamonds),
                Card::new(Rank::Seven, Suit::Diamonds),
                Card::new(Rank::Eight, Suit::Diamonds),
                Card::new(Rank::Nine, Suit::Diamonds),
            ],
        ),
        make_trick(
            PlayerPosition::North,
            [
                Card::new(Rank::Six, Suit::Spades),
                Card::new(Rank::Seven, Suit::Spades),
                Card::new(Rank::Eight, Suit::Spades),
                Card::new(Rank::Nine, Suit::Spades),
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
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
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

    // Down 80–25: desperation moon MUST trigger!
    let scores_down = build_scores([25, 45, 80, 50]);
    let ctx_down = BotContext::new(
        PlayerPosition::South,
        &round,
        scores_down,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_down),
        BotStyle::AggressiveMoon,
        "badly trailing 80-25 with 7 winners, 3 losers, and heart control must allow desperation moon"
    );

    // Competitive 80–65 (`80 <= 65 + 20`): suppress marginal 0-penalty moon!
    let scores_close = build_scores([65, 70, 80, 72]);
    let ctx_close = BotContext::new(
        PlayerPosition::South,
        &round,
        scores_close,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_close),
        BotStyle::Cautious,
        "competitive 80-65 must still suppress marginal 0-penalty moon after cards_played >= 8"
    );
}

// =========================================================================
// 10. P2 + L1 — pass.rs tie symmetry, Right-pass nuance, 12-cand diversity
// =========================================================================

#[test]
fn pass_r6_p2_tie_symmetry_and_right_pass_nuance() {
    // Part A: Tie symmetry — North=20, East=20 (tied for lowest score!), South=45, West=50.
    // South passes Across to North=20 and Right to East=20: both targets are co-leaders (score == min_score).
    // Hand with borderline Q♠ (3 guards, no void -> Q♠ alone scores -2,500 on Across and -3,500 on Right,
    // plus leader targeting on Q♠ boosts passing Q♠!). Check symmetric score behavior when two seats tie.
    let tied_scores = build_scores([20, 20, 45, 50]);
    let hand_tie = vec![
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Eight, Suit::Spades),
        Card::new(Rank::Six, Suit::Spades),
        Card::new(Rank::Four, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Two, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Clubs),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Diamonds),
    ];
    // Test South passing Right to East (tied at 20, NOT min_player=North!) vs North=20, East=45 (East NOT leader):
    let mut h_r = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    h_r[PlayerPosition::South.index()] = Hand::with_cards(hand_tie.clone());
    let round_r = RoundState::from_hands(
        h_r,
        PlayerPosition::South,
        PassingDirection::Right,
        RoundPhase::Passing(PassingState::new(PassingDirection::Right)),
    );
    let mut tr_r = UnseenTracker::new();
    tr_r.reset_for_round(&round_r);
    // With East tied at 20 (min_score), passing Right to East targets East as leader!
    let picks_tied_east = PassPlanner::choose(
        round_r.hand(PlayerPosition::South),
        &BotContext::new(
            PlayerPosition::South,
            &round_r,
            tied_scores,
            PassingDirection::Right,
            &tr_r,
            BotDifficulty::NormalHeuristic,
        ),
    )
    .unwrap();
    assert!(
        picks_tied_east.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "passing Right to tied co-leader East=20 must target East with Q♠, got {:?}",
        picks_tied_east
    );

    // Part B: Right-pass nuance — holding A♠ + Q♠ + 1 low guard (4♠) plus doubleton A♦/K♦:
    // - On Left pass (`-6_000` passed_qs + `-2_000` Left penalty on A♠), South MUST pass A♠
    //   alongside Q♠ (`[Q♠, A♠, A♦]`) because LHO will act AFTER us on Spades.
    // - On Right pass (penalty halved to `-2_500`, no Left penalty), voiding Diamonds with
    //   `[Q♠, A♦, K♦]` while keeping `A♠ + 4♠` beats passing `A♠` because RHO acts BEFORE us!
    let hand_right = vec![
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Four, Suit::Spades),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Hearts),
        Card::new(Rank::Three, Suit::Hearts),
        Card::new(Rank::Four, Suit::Hearts),
        Card::new(Rank::Five, Suit::Hearts),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
    ];
    let even_scores = build_scores([10, 10, 10, 10]);

    let mut h_left = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    h_left[PlayerPosition::South.index()] = Hand::with_cards(hand_right.clone());
    let round_left = RoundState::from_hands(
        h_left,
        PlayerPosition::South,
        PassingDirection::Left,
        RoundPhase::Passing(PassingState::new(PassingDirection::Left)),
    );
    let mut tr_left = UnseenTracker::new();
    tr_left.reset_for_round(&round_left);
    let picks_left = PassPlanner::choose(
        round_left.hand(PlayerPosition::South),
        &BotContext::new(
            PlayerPosition::South,
            &round_left,
            even_scores,
            PassingDirection::Left,
            &tr_left,
            BotDifficulty::NormalHeuristic,
        ),
    )
    .unwrap();
    assert!(
        picks_left.contains(&Card::new(Rank::Ace, Suit::Spades))
            && picks_left.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "on Left pass, South must pass A♠ alongside Q♠ (LHO acts after us), got {:?}",
        picks_left
    );

    let mut h_right = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    h_right[PlayerPosition::South.index()] = Hand::with_cards(hand_right);
    let round_right = RoundState::from_hands(
        h_right,
        PlayerPosition::South,
        PassingDirection::Right,
        RoundPhase::Passing(PassingState::new(PassingDirection::Right)),
    );
    let mut tr_right = UnseenTracker::new();
    tr_right.reset_for_round(&round_right);
    let picks_right = PassPlanner::choose(
        round_right.hand(PlayerPosition::South),
        &BotContext::new(
            PlayerPosition::South,
            &round_right,
            even_scores,
            PassingDirection::Right,
            &tr_right,
            BotDifficulty::NormalHeuristic,
        ),
    )
    .unwrap();
    assert!(
        picks_right.contains(&Card::new(Rank::Queen, Suit::Spades))
            && picks_right.contains(&Card::new(Rank::Ace, Suit::Diamonds))
            && picks_right.contains(&Card::new(Rank::King, Suit::Diamonds))
            && !picks_right.contains(&Card::new(Rank::Ace, Suit::Spades)),
        "on Right pass, halved A♠ penalty lets South pass Q♠+A♦+K♦ (Diamond void) and keep A♠+4♠, got {:?}",
        picks_right
    );
}

#[test]
fn pass_r6_l1_widened_12_candidates_spade_void_and_moon_arbitration() {
    let scores = build_scores([10, 10, 10, 10]);

    // Case A1: 3-Spade hand (A♠, K♠, 7♠) without monstrous A♥/K♥ -> Spade-void triple sits
    // within DIVERSE_WINDOW (5,000) and must be injected into the PIMC pool!
    let hand_spade_void = vec![
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Seven, Suit::Spades),
        Card::new(Rank::Two, Suit::Hearts),
        Card::new(Rank::Three, Suit::Hearts),
        Card::new(Rank::Four, Suit::Hearts),
        Card::new(Rank::Five, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Nine, Suit::Diamonds),
        Card::new(Rank::Eight, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Clubs),
        Card::new(Rank::Nine, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
    ];
    let mut h_a = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    h_a[PlayerPosition::South.index()] = Hand::with_cards(hand_spade_void);
    let round_a = RoundState::from_hands(
        h_a,
        PlayerPosition::South,
        PassingDirection::Left,
        RoundPhase::Passing(PassingState::new(PassingDirection::Left)),
    );
    let mut tr_a = UnseenTracker::new();
    tr_a.reset_for_round(&round_a);
    let ctx_a = BotContext::new(
        PlayerPosition::South,
        &round_a,
        scores,
        PassingDirection::Left,
        &tr_a,
        BotDifficulty::SearchLookahead,
    );
    let cands_a = PassPlanner::pimc_candidates(round_a.hand(PlayerPosition::South), &ctx_a);
    assert!(
        cands_a
            .iter()
            .any(|(t, _)| t.iter().all(|c| c.suit == Suit::Spades)),
        "3-Spade hand with A♠/K♠/7♠ must include the Spade-void triple in PIMC candidates, got {:?}",
        cands_a
    );

    // Case A2: Balanced close hand with many comparable mid-high honors -> widened pool exceeds
    // the old cap of 6 (up to 12 diverse triples)!
    let hand_wide = vec![
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::Four, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Ten, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Clubs),
        Card::new(Rank::Jack, Suit::Clubs),
        Card::new(Rank::Ten, Suit::Clubs),
        Card::new(Rank::Six, Suit::Clubs),
        Card::new(Rank::Eight, Suit::Spades),
    ];
    let mut h_w = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    h_w[PlayerPosition::South.index()] = Hand::with_cards(hand_wide);
    let round_w = RoundState::from_hands(
        h_w,
        PlayerPosition::South,
        PassingDirection::Left,
        RoundPhase::Passing(PassingState::new(PassingDirection::Left)),
    );
    let mut tr_w = UnseenTracker::new();
    tr_w.reset_for_round(&round_w);
    let ctx_w = BotContext::new(
        PlayerPosition::South,
        &round_w,
        scores,
        PassingDirection::Left,
        &tr_w,
        BotDifficulty::SearchLookahead,
    );
    let cands_w = PassPlanner::pimc_candidates(round_w.hand(PlayerPosition::South), &ctx_w);
    assert!(
        cands_w.len() > 6 && cands_w.len() <= 12,
        "widened PIMC pass candidate pool must exceed old cap 6 (up to 12), got {}",
        cands_w.len()
    );

    // Case B: Borderline strong Cautious hand with moon_eval.winners >= 6 (not quite AggressiveMoon)
    // must inject top-2 score_moon_pass triples (shedding low side losers instead of high hearts)!
    let hand_borderline_moon = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
    ];
    let mut h_b = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    h_b[PlayerPosition::South.index()] = Hand::with_cards(hand_borderline_moon);
    let round_b = RoundState::from_hands(
        h_b,
        PlayerPosition::South,
        PassingDirection::Left,
        RoundPhase::Passing(PassingState::new(PassingDirection::Left)),
    );
    let mut tr_b = UnseenTracker::new();
    tr_b.reset_for_round(&round_b);
    let ctx_b = BotContext::new(
        PlayerPosition::South,
        &round_b,
        scores,
        PassingDirection::Left,
        &tr_b,
        BotDifficulty::FutureHard,
    );
    assert_eq!(determine_style(&ctx_b), BotStyle::Cautious);
    let cands_b = PassPlanner::pimc_candidates(round_b.hand(PlayerPosition::South), &ctx_b);
    assert!(
        cands_b.len() >= 2,
        "borderline 7-winner hand must build PIMC pool for Moon vs Safe arbitration"
    );
    // A moon pass sheds 3 low minor losers (2..=4♣/♦) rather than A♥/K♥/A♠!
    assert!(
        cands_b
            .iter()
            .any(|(t, _)| t.iter().all(|c| c.rank <= Rank::Four)),
        "Cautious hand with winners >= 6 must inject low-loser score_moon_pass candidates, got {:?}",
        cands_b
    );

    // Case C: AggressiveMoon hand under FutureHard/SearchLookahead now enables use_pimc_pass and
    // includes BOTH moon pass candidates AND safe pass candidates (shedding high hearts/spades)!
    let hand_moon = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::Nine, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Diamonds),
        Card::new(Rank::Five, Suit::Diamonds),
    ];
    let mut h_c = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    h_c[PlayerPosition::South.index()] = Hand::with_cards(hand_moon);
    let round_c = RoundState::from_hands(
        h_c,
        PlayerPosition::South,
        PassingDirection::Left,
        RoundPhase::Passing(PassingState::new(PassingDirection::Left)),
    );
    let mut tr_c = UnseenTracker::new();
    tr_c.reset_for_round(&round_c);
    let ctx_c = BotContext::new(
        PlayerPosition::South,
        &round_c,
        scores,
        PassingDirection::Left,
        &tr_c,
        BotDifficulty::FutureHard,
    );
    assert_eq!(determine_style(&ctx_c), BotStyle::AggressiveMoon);
    let cands_c = PassPlanner::pimc_candidates(round_c.hand(PlayerPosition::South), &ctx_c);
    assert!(
        cands_c.len() >= 2,
        "AggressiveMoon under FutureHard must enable PIMC arbitration pool"
    );
    assert!(
        cands_c
            .iter()
            .any(|(t, _)| t.iter().all(|c| c.rank <= Rank::Five)),
        "AggressiveMoon pool must include moon pass shedding low losers"
    );
    assert!(
        cands_c
            .iter()
            .any(|(t, _)| t.iter().any(|c| c.rank >= Rank::King)),
        "AggressiveMoon pool must also inject safe pass shedding high honors for PIMC arbitration"
    );
}
