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
    dir: PassingDirection,
) -> RoundState {
    let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    hands[seat.index()] = Hand::with_cards(hand_cards.to_vec());
    let phase = RoundPhase::Passing(PassingState::new(dir));
    RoundState::from_hands(hands, seat, dir, phase)
}

fn build_playing_round(seat: PlayerPosition, hand_cards: &[Card]) -> RoundState {
    let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    hands[seat.index()] = Hand::with_cards(hand_cards.to_vec());
    RoundState::from_hands(hands, seat, PassingDirection::Hold, RoundPhase::Playing)
}

// =========================================================================
// 1. P0 #5 — is_dynamic_moon_shooter for 1-trick Q♠ committed shooters
// =========================================================================

#[test]
fn r7_p0_5_dynamic_moon_shooter_one_trick_qs_committed_and_accidental_victim_excluded() {
    let ad = Card::new(Rank::Ace, Suit::Diamonds);

    // Case A: Accidental 1-trick Q♠ victim (tricks_won == 1, non_qs == 0) -> MUST NOT trigger!
    let mut t_victim = UnseenTracker::new();
    t_victim.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Queen, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Three, Suit::Spades)),
        ],
        PlayerPosition::West,
        13,
        true,
        false,
    );
    assert!(
        (t_victim.card_weight(PlayerPosition::North, PlayerPosition::West, ad) - 1.0).abs() < 1e-5,
        "1-trick accidental Q♠ victim must NOT trigger dynamic moon shooter"
    );

    // Still excluded at tricks_won == 2 (1 clean trick + 1 Q♠ trick, non_qs == 0).
    t_victim.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ace, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs)),
        ],
        PlayerPosition::West,
        0,
        true,
        true,
    );
    assert!(
        (t_victim.card_weight(PlayerPosition::North, PlayerPosition::West, ad) - 1.0).abs() < 1e-5,
        "2-trick Q♠-only holder must still remain excluded from dynamic moon shooter"
    );

    // At tricks_won == 3 (penalties >= 13 && tricks_won >= 3) -> DOES trigger dynamic moon shooter!
    t_victim.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::King, Suit::Clubs)),
            (PlayerPosition::North, Card::new(Rank::Five, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Six, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Seven, Suit::Clubs)),
        ],
        PlayerPosition::West,
        0,
        true,
        true,
    );
    assert!(
        (t_victim.card_weight(PlayerPosition::North, PlayerPosition::West, ad) - 1.5).abs() < 1e-4,
        "sole taker with Q♠ (13 pts) and >= 3 tricks won MUST activate dynamic moon shooter"
    );

    // Case B: 1 trick with Q♠ + 2 hearts (penalties == 15, non_qs == 2, tricks_won == 1) -> triggers!
    let mut t_qs_hearts = UnseenTracker::new();
    t_qs_hearts.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Queen, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Ten, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Nine, Suit::Hearts)),
        ],
        PlayerPosition::West,
        15,
        true,
        false,
    );
    assert!(
        (t_qs_hearts.card_weight(PlayerPosition::North, PlayerPosition::West, ad) - 1.5).abs()
            < 1e-4,
        "sole taker with Q♠ + >= 2 hearts on 1 trick MUST activate dynamic moon shooter"
    );
}

// =========================================================================
// 2. P1 #6 — Completed-trick Rule 1 moon-defense & moon-shooter guards
// =========================================================================

#[test]
fn r7_p1_6_completed_trick_rule1_guards_moon_defense_and_moon_shooter() {
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let ks = Card::new(Rank::King, Suit::Spades);

    // Case A: Leader is MoonState::Committed -> leading low spade must NOT trigger Rule 1.
    let mut t_committed = UnseenTracker::new();
    t_committed.set_moon_state(PlayerPosition::East, MoonState::Committed);
    t_committed.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::Ten, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Three, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Four, Suit::Spades)),
        ],
        PlayerPosition::East,
        0,
        false,
        false,
    );
    assert!(
        (t_committed.card_weight(PlayerPosition::North, PlayerPosition::East, qs) - 1.0).abs()
            < 1e-5,
        "Rule 1 must not slash Q♠ for a MoonState::Committed leader"
    );
    assert!(
        (t_committed.card_weight(PlayerPosition::North, PlayerPosition::East, ks) - 1.0).abs()
            < 1e-5,
        "Rule 1 must not slash K♠ for a MoonState::Committed leader"
    );

    // Case B: Another seat is a dynamic moon shooter (moon_defense_active == true) ->
    // defender leading low spade must NOT trigger Rule 1.
    let mut t_def = UnseenTracker::new();
    t_def.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::Ace, Suit::Hearts)),
            (PlayerPosition::North, Card::new(Rank::Two, Suit::Hearts)),
            (PlayerPosition::East, Card::new(Rank::Three, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Four, Suit::Hearts)),
        ],
        PlayerPosition::West,
        4,
        true,
        true,
    );
    t_def.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::West, Card::new(Rank::King, Suit::Hearts)),
            (PlayerPosition::North, Card::new(Rank::Five, Suit::Hearts)),
            (PlayerPosition::East, Card::new(Rank::Six, Suit::Hearts)),
            (PlayerPosition::South, Card::new(Rank::Seven, Suit::Hearts)),
        ],
        PlayerPosition::West,
        4,
        true,
        true,
    );
    // Now moon_defense_active is true (West has 8 sole pts). East leads 9♠.
    t_def.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::East, Card::new(Rank::Nine, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Three, Suit::Spades)),
            (PlayerPosition::North, Card::new(Rank::Four, Suit::Spades)),
        ],
        PlayerPosition::East,
        0,
        true,
        true,
    );
    assert!(
        (t_def.card_weight(PlayerPosition::North, PlayerPosition::East, qs) - 1.0).abs() < 1e-5,
        "Rule 1 must be guarded when moon_defense_active is true"
    );
}

// =========================================================================
// 3. P3 M1 — Clean multiplicative Rule 2 (J♥ restore & no Rule-8 clamp drift)
// =========================================================================

#[test]
fn r7_p3_m1_multiplicative_rule2_restores_jh_and_preserves_rule8_without_clamp_drift() {
    let qs = Card::new(Rank::Queen, Suit::Spades);
    let jh = Card::new(Rank::Jack, Suit::Hearts);
    let ah = Card::new(Rank::Ace, Suit::Hearts);

    let mut t = UnseenTracker::new();
    // 1. Rule 8 on West: North leads K♠, West follows 4♠ while Q♠ unseen -> West Q♠ soft_weight = 0.08.
    t.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::King, Suit::Spades)),
            (PlayerPosition::East, Card::new(Rank::Two, Suit::Spades)),
            (PlayerPosition::South, Card::new(Rank::Three, Suit::Spades)),
            (PlayerPosition::West, Card::new(Rank::Four, Suit::Spades)),
        ],
        PlayerPosition::North,
        0,
        false,
        false,
    );
    assert!((t.card_weight(PlayerPosition::North, PlayerPosition::West, qs) - 0.08).abs() < 1e-4);

    // 2. Three consecutive Rule-2 non-penalty sloughs by West (would previously hit 0.02 clamp vs 1e-4!).
    for (c_lead, c_slough) in [
        (
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Diamonds),
        ),
        (
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Diamonds),
        ),
        (
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Ten, Suit::Diamonds),
        ),
    ] {
        t.note_trick_completion_with_pre_broken(
            &[
                (PlayerPosition::North, c_lead),
                (PlayerPosition::East, Card::new(Rank::Five, Suit::Clubs)),
                (PlayerPosition::South, Card::new(Rank::Six, Suit::Clubs)),
                (PlayerPosition::West, c_slough),
            ],
            PlayerPosition::North,
            0,
            false,
            false,
        );
    }

    // Before dynamic moon shooter activates: J♥ is suppressed by Rule 2 (0.40^3 = 0.064).
    let w_jh_before = t.card_weight(PlayerPosition::North, PlayerPosition::West, jh);
    assert!(
        w_jh_before < 0.10,
        "Rule 2 must suppress J♥ before moon shooter triggers (got {w_jh_before})"
    );

    // 3. West now takes 5 sole non-Q♠ hearts -> dynamic moon shooter activates!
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
            (PlayerPosition::West, Card::new(Rank::Nine, Suit::Hearts)),
            (PlayerPosition::North, Card::new(Rank::Ten, Suit::Clubs)),
            (PlayerPosition::East, Card::new(Rank::Jack, Suit::Clubs)),
            (PlayerPosition::South, Card::new(Rank::Queen, Suit::Clubs)),
        ],
        PlayerPosition::West,
        1,
        true,
        true,
    );

    // J♥ must cleanly restore to 1.0 (not stuck at 0.064!), A♥ must restore to 1.5,
    // and Q♠ must be EXACTLY 0.08 * 1.5 = 0.12 (Rule 8 strictly preserved, zero clamp drift!).
    let w_jh_after = t.card_weight(PlayerPosition::North, PlayerPosition::West, jh);
    let w_ah_after = t.card_weight(PlayerPosition::North, PlayerPosition::West, ah);
    let w_qs_after = t.card_weight(PlayerPosition::North, PlayerPosition::West, qs);
    assert!(
        (w_jh_after - 1.0).abs() < 1e-4,
        "Dynamic Rule 6 must cleanly skip Rule 2 on J♥ -> 1.0 (got {w_jh_after})"
    );
    assert!(
        (w_ah_after - 1.5).abs() < 1e-4,
        "Dynamic Rule 6 must restore A♥ to 1.5 (got {w_ah_after})"
    );
    assert!(
        (w_qs_after - 0.12).abs() < 1e-4,
        "Dynamic Rule 6 must preserve Rule 8 (0.08 * 1.5 = 0.12) without clamp drift (got {w_qs_after})"
    );
}

// =========================================================================
// 4. P2 #1 — Passed A♠/K♠ without Q♠ & Rule 9 clean-trick 2nd/3rd-seat duck
// =========================================================================

#[test]
fn r7_p2_1_passed_as_ks_without_qs_and_rule9_clean_duck() {
    let qs = Card::new(Rank::Queen, Suit::Spades);

    // Part A: Passing A♠ without Q♠ gives strong 0.20 Q♠ suppression (private to receiver).
    let mut t_as = UnseenTracker::new();
    t_as.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Diamonds),
        ],
    );
    let w_qs_receiver = t_as.card_weight(PlayerPosition::North, PlayerPosition::West, qs);
    let w_qs_other = t_as.card_weight(PlayerPosition::East, PlayerPosition::West, qs);
    assert!(
        (w_qs_receiver - 0.20).abs() < 1e-4,
        "passing A♠ without Q♠ must apply strong 0.20 Q♠ discount for receiver (got {w_qs_receiver})"
    );
    assert!(
        (w_qs_other - 1.0).abs() < 1e-5,
        "pass-receipt A♠/K♠ without Q♠ signal must remain strictly private to receiver"
    );

    // Part B: Rule 9 clean-trick 2nd/3rd-seat duck inference (0.65), skipping 4th seat & K♠/A♠ case.
    let mut t_r9 = UnseenTracker::new();
    t_r9.note_trick_completion_with_pre_broken(
        &[
            (PlayerPosition::North, Card::new(Rank::Ten, Suit::Diamonds)),
            (PlayerPosition::East, Card::new(Rank::Five, Suit::Diamonds)),
            (PlayerPosition::South, Card::new(Rank::Six, Suit::Diamonds)),
            (PlayerPosition::West, Card::new(Rank::Three, Suit::Diamonds)),
        ],
        PlayerPosition::North,
        0,
        false,
        false,
    );
    // East (2nd seat) ducked 5♦ under 10♦ -> 6♦..=9♦ scaled to 0.65, 4♦ stays 1.0, J♦ stays 1.0.
    assert!(
        (t_r9.card_weight(
            PlayerPosition::North,
            PlayerPosition::East,
            Card::new(Rank::Eight, Suit::Diamonds)
        ) - 0.65)
            .abs()
            < 1e-4
    );
    assert!(
        (t_r9.card_weight(
            PlayerPosition::North,
            PlayerPosition::East,
            Card::new(Rank::Four, Suit::Diamonds)
        ) - 1.0)
            .abs()
            < 1e-4
    );
    // South (3rd seat) ducked 6♦ under 10♦ -> 7♦..=9♦ scaled to 0.65.
    assert!(
        (t_r9.card_weight(
            PlayerPosition::North,
            PlayerPosition::South,
            Card::new(Rank::Nine, Suit::Diamonds)
        ) - 0.65)
            .abs()
            < 1e-4
    );
    // West (4th seat) ducked 3♦ under 10♦ -> Rule 9 is 2nd/3rd-seat only, so West stays 1.0.
    assert!(
        (t_r9.card_weight(
            PlayerPosition::North,
            PlayerPosition::West,
            Card::new(Rank::Eight, Suit::Diamonds)
        ) - 1.0)
            .abs()
            < 1e-4
    );
}

// =========================================================================
// 5. P1 #7, P1 #10 & L3 — pass.rs kingmaker PIMC, tightened moon alts, 16 cap
// =========================================================================

#[test]
fn r7_pass_kingmaker_pimc_tightened_moon_alts_and_16_candidates() {
    // Part A: P1 #7 — kingmaker target now enables PIMC candidate pool on FutureHard/SearchLookahead!
    // North=10 (leader), East=94 (target), South=40 (us), West=50.
    let scores_km = build_scores([10, 94, 40, 50]);
    let hand_km = vec![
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
    let round_km = build_passing_round(PlayerPosition::South, &hand_km, PassingDirection::Right);
    let mut tr_km = UnseenTracker::new();
    tr_km.reset_for_round(&round_km);
    let ctx_km = BotContext::new(
        PlayerPosition::South,
        &round_km,
        scores_km,
        PassingDirection::Right,
        &tr_km,
        BotDifficulty::SearchLookahead,
    );
    let cands_km = PassPlanner::pimc_candidates(round_km.hand(PlayerPosition::South), &ctx_km);
    assert!(
        cands_km.len() >= 2,
        "kingmaker passing target must now enable MET-aware PIMC pass candidates (got {})",
        cands_km.len()
    );
    let picks_km = PassPlanner::choose(round_km.hand(PlayerPosition::South), &ctx_km).unwrap();
    assert!(
        !picks_km.contains(&Card::new(Rank::Queen, Suit::Spades)),
        "MET-aware Pass PIMC must still avoid kingmaking Q♠ pass to East=94, got {:?}",
        picks_km
    );

    // Part B: P1 #10 — 6-winner hand WITHOUT heart control must NOT inject moon alts!
    // 6 winners across Spades/Diamonds/Clubs, NO Ace of Hearts (has_heart_control == false).
    let hand_no_hctrl = vec![
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Ace, Suit::Clubs),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Diamonds),
    ];
    let round_nh = build_passing_round(
        PlayerPosition::South,
        &hand_no_hctrl,
        PassingDirection::Left,
    );
    let mut tr_nh = UnseenTracker::new();
    tr_nh.reset_for_round(&round_nh);
    let ctx_nh = BotContext::new(
        PlayerPosition::South,
        &round_nh,
        build_scores([10, 10, 10, 10]),
        PassingDirection::Left,
        &tr_nh,
        BotDifficulty::FutureHard,
    );
    let cands_nh = PassPlanner::pimc_candidates(round_nh.hand(PlayerPosition::South), &ctx_nh);
    assert!(
        !cands_nh
            .iter()
            .any(|(t, _)| t.iter().all(|c| c.rank <= Rank::Four)),
        "6-winner hand without heart control must NOT inject low-loser moon pass alts, got {:?}",
        cands_nh
    );

    // Part C: L3 — MAX_CANDIDATES raised to 16 on wide balanced close hand with many comparable triples.
    let hand_wide = vec![
        Card::new(Rank::Six, Suit::Clubs),
        Card::new(Rank::Seven, Suit::Clubs),
        Card::new(Rank::Eight, Suit::Clubs),
        Card::new(Rank::Nine, Suit::Clubs),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Seven, Suit::Diamonds),
        Card::new(Rank::Eight, Suit::Diamonds),
        Card::new(Rank::Nine, Suit::Diamonds),
        Card::new(Rank::Five, Suit::Spades),
        Card::new(Rank::Six, Suit::Spades),
        Card::new(Rank::Seven, Suit::Spades),
        Card::new(Rank::Two, Suit::Hearts),
        Card::new(Rank::Three, Suit::Hearts),
    ];
    let round_w = build_passing_round(PlayerPosition::South, &hand_wide, PassingDirection::Left);
    let mut tr_w = UnseenTracker::new();
    tr_w.reset_for_round(&round_w);
    let ctx_w = BotContext::new(
        PlayerPosition::South,
        &round_w,
        build_scores([10, 10, 10, 10]),
        PassingDirection::Left,
        &tr_w,
        BotDifficulty::SearchLookahead,
    );
    let cands_w = PassPlanner::pimc_candidates(round_w.hand(PlayerPosition::South), &ctx_w);
    assert!(
        cands_w.len() > 12 && cands_w.len() <= 16,
        "widened pass candidate pool must reach > 12 (up to 16), got {}",
        cands_w.len()
    );
}

// =========================================================================
// 6. P1 #8 & L2 — mod.rs heart control, missing-Ace cap, +20 desperation
// =========================================================================

#[test]
fn r7_mod_heart_control_missing_ace_cap_and_desperation_threshold() {
    let scores_even = build_scores([10, 10, 10, 10]);

    // Part A: Bare singleton A♥ at opening/passing MUST NOT grant heart control!
    // 10 winners (A-K-Q-J-10♠, A-K-Q-J♦, A♥) + 3 losers (2♣, 3♣, 4♣), only 1 heart (A♥).
    let hand_bare_ah = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Jack, Suit::Spades),
        Card::new(Rank::Ten, Suit::Spades),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
    ];
    let round_pass =
        build_passing_round(PlayerPosition::South, &hand_bare_ah, PassingDirection::Left);
    let mut tr_pass = UnseenTracker::new();
    tr_pass.reset_for_round(&round_pass);
    let ctx_pass = BotContext::new(
        PlayerPosition::South,
        &round_pass,
        scores_even,
        PassingDirection::Left,
        &tr_pass,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_pass),
        BotStyle::Cautious,
        "bare singleton A♥ at opening/passing must NOT grant heart control for AggressiveMoon"
    );

    // Contrast: A♥ + K♥ (2 solid top hearts) DOES grant heart control at opening!
    let mut hand_ak_h = hand_bare_ah.clone();
    hand_ak_h[12] = Card::new(Rank::King, Suit::Hearts);
    let round_ak_h = build_passing_round(PlayerPosition::South, &hand_ak_h, PassingDirection::Left);
    let mut tr_ak_h = UnseenTracker::new();
    tr_ak_h.reset_for_round(&round_ak_h);
    let ctx_ak_h = BotContext::new(
        PlayerPosition::South,
        &round_ak_h,
        scores_even,
        PassingDirection::Left,
        &tr_ak_h,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_ak_h),
        BotStyle::AggressiveMoon,
        "A♥ + K♥ (heart_count=2, top_solid=2) must still grant opening heart control"
    );

    // Part B: Missing-Ace cap (`higher_out == 1 && suit_len == 4`, `!long_running`) counts 1 loser!
    // Hand: A-K-Q♥ (3 winners) + K-Q-J-10♠ (missing A♠: 3 winners, 1 loser) +
    // K-Q-J-10♦ (missing A♦: 3 winners, 1 loser) + 2♣, 3♣ (2 losers) ->
    // Total = 9 winners, 4 losers? Wait: test K-Q-J-10♠ (3w/1l) + A-K-Q-J♥ (4w/0l) +
    // K-Q-J-10♦ (3w/1l) + 2♣ (1l) vs 8 winners / 3 losers:
    // Construct a hand with K-Q-J-10♠ (missing A♠) + K-Q-J-10♦ (missing A♦) + A-K-Q♥ (3w) + 2♣, 3♣:
    // Previously: 4 + 4 + 3 = 11 winners, 2 losers -> AggressiveMoon even with 2 missing Aces + 2 club losers!
    // Now: 3 + 3 + 3 = 9 winners, 4 losers. Drop one heart winner to 2♣/3♣/4♣ ->
    // A-K-5♥ (2w, 1l) + K-Q-J-10♠ (3w, 1l) + K-Q-J-10♦ (3w, 1l) + 2♣, 3♣ (2l) = 8 winners, 5 losers!
    // Previously: 2 + 4 + 4 = 10 winners, 3 losers -> AggressiveMoon!
    // Now: 8 winners, 5 losers -> Cautious!
    let hand_two_missing_aces = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Five, Suit::Hearts),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Jack, Suit::Spades),
        Card::new(Rank::Ten, Suit::Spades),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Ten, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
    ];
    let round_ma = build_playing_round(PlayerPosition::South, &hand_two_missing_aces);
    let mut tr_ma = UnseenTracker::new();
    tr_ma.reset_for_round(&round_ma);
    let ctx_ma = BotContext::new(
        PlayerPosition::South,
        &round_ma,
        scores_even,
        PassingDirection::Hold,
        &tr_ma,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_ma),
        BotStyle::Cautious,
        "two missing-Ace 4-card suits must each count 1 loser instead of marking all 4 cards winners"
    );

    // Part C: L2 aligned `+20` desperation threshold (`my_score = 76`, `min_score = 54`, gap = 22!).
    // 7 winners, 3 losers (10-card hand mid-round or 13-card? Use 10-card hand after 3 tricks or
    // 13-card hand with 7 winners, 3 losers? Wait: 7 + 3 = 10 cards, Trick 4 -> cards_played = 12 <= 16!).
    let mut t1 = Trick::new(PlayerPosition::North);
    t1.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    t1.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
        .unwrap();
    t1.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
        .unwrap();
    t1.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
        .unwrap();
    let hands_desp = [
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs); 10]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs); 10]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Spades),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs); 10]),
    ];
    let round_desp = RoundState::from_hands_with_state(
        hands_desp,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::West),
        vec![t1],
        false,
    );
    let mut tr_desp = UnseenTracker::new();
    tr_desp.reset_for_round(&round_desp);
    // North=54 (min_score <= 55), East=82 (rival >= 80), South=76 (my_score == min_score + 22 > +20!), West=60.
    let scores_desp = build_scores([54, 82, 76, 60]);
    let ctx_desp = BotContext::new(
        PlayerPosition::South,
        &round_desp,
        scores_desp,
        PassingDirection::Hold,
        &tr_desp,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_desp),
        BotStyle::AggressiveMoon,
        "desperation_trailing must activate at my_score = min_score + 22 (aligned +20 threshold)"
    );
}

// =========================================================================
// 7. P3 M3 & L1 — play.rs moon-kill kingmaker penalty & HuntLeader heart lead
// =========================================================================

#[test]
fn r7_play_moon_kill_kingmaker_penalty_and_hunt_leader_risky_heart_lead() {
    // Part A: P3 M3 — Under active moon_threat (West took 5 sole hearts), East (at 90) is winning
    // a Diamond trick cleanly. North leads match at 10; South (us) is at 40.
    // South is void in Diamonds and holds [Q♠, 5♥, 2♣]:
    // - Sloughing 5♥ gives East 91 (< 100) and cleanly kills West's moon!
    // - Sloughing Q♠ gives East 103 (>= 100), busting East and kingmaking North (10)!
    // South MUST slough 5♥ rather than kingmaking Q♠!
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
    t2.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    t2.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
        .unwrap();
    t2.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
        .unwrap();

    let mut cur = Trick::new(PlayerPosition::West);
    cur.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::North, Card::new(Rank::Six, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Diamonds))
        .unwrap();

    let hands_mk = [
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs)]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs)]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Five, Suit::Hearts),
            Card::new(Rank::Six, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Nine, Suit::Clubs)]),
    ];
    let round_mk = RoundState::from_hands_with_state(
        hands_mk,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        vec![t1, t2],
        true,
    );
    let mut tr_mk = UnseenTracker::new();
    tr_mk.reset_for_round(&round_mk);
    let scores_mk = build_scores([10, 90, 40, 50]);
    let ctx_mk = BotContext::new(
        PlayerPosition::South,
        &round_mk,
        scores_mk,
        PassingDirection::Hold,
        &tr_mk,
        BotDifficulty::NormalHeuristic,
    );
    let legal_mk = round_mk.legal_cards(PlayerPosition::South);
    let pick_mk = PlayPlanner::choose(&legal_mk, &ctx_mk).unwrap();
    assert_eq!(
        pick_mk,
        Card::new(Rank::Five, Suit::Hearts),
        "must pick safe 1-pt 5♥ moon-kill over kingmaking Q♠ bust on East(90)"
    );

    // Part B: L1 — HuntLeader leading risky mid-high heart (p_win > 25) pays -p_win * 45!
    // South (sole leader at 15) vs East at 94 -> HuntLeader.
    // Hearts broken; South leads with [Queen♥ (only A♥, K♥ unseen higher -> p_win > 25),
    // 3♦ (safe low side lead)]. South must lead 3♦ rather than risky Q♥!
    let mut tr_hl = UnseenTracker::new();
    let hands_hl = [
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Hearts),
            Card::new(Rank::Three, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Four, Suit::Diamonds),
        ]),
    ];
    let mut prev_hl = Trick::new(PlayerPosition::North);
    prev_hl
        .play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    prev_hl
        .play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
        .unwrap();
    prev_hl
        .play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
        .unwrap();
    prev_hl
        .play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
        .unwrap();
    let round_hl = RoundState::from_hands_with_state(
        hands_hl,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![prev_hl],
        true,
    );
    tr_hl.reset_for_round(&round_hl);
    let scores_hl = build_scores([30, 94, 15, 40]);
    let ctx_hl = BotContext::new(
        PlayerPosition::South,
        &round_hl,
        scores_hl,
        PassingDirection::Hold,
        &tr_hl,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx_hl), BotStyle::HuntLeader);
    let pick_hl =
        PlayPlanner::choose(&round_hl.legal_cards(PlayerPosition::South), &ctx_hl).unwrap();
    assert_eq!(
        pick_hl,
        Card::new(Rank::Three, Suit::Diamonds),
        "HuntLeader must avoid risky high-p_win Q♥ lead when safe 3♦ exists"
    );
}
