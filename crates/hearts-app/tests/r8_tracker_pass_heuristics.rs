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

// =========================================================================
// 1. P1 #5a — Trailing desperation moon-alt clause (6 winners / 7 losers)
// =========================================================================

#[test]
fn r8_p1_5a_trailing_desperation_moon_alt_fires_on_6w_7l_hand() {
    // Exactly 6 winners (A-K-Q♥, A-K♠, A♦) and 7 losers (2-3-4-5♣, 2-3-4♦) with heart control.
    // On a 13-card hand, winners + losers == 13, so e.winners == 6 implies e.losers == 7.
    let hand = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
    ];
    let round = build_passing_round(PlayerPosition::South, &hand, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);

    // Trailing badly (South=60, North=20 -> gap 40 > 20): MUST inject low-loser moon alt!
    let ctx_trailing = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([20, 40, 60, 45]),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let cands_trailing =
        PassPlanner::pimc_candidates(round.hand(PlayerPosition::South), &ctx_trailing);
    assert!(
        cands_trailing
            .iter()
            .any(|(t, _)| t.iter().all(|c| c.rank <= Rank::Five)),
        "trailing > +20 on 6w/7l hand with heart control must inject low-loser moon alt, got {:?}",
        cands_trailing
    );

    // Even scores (gap 0 <= 20): must NOT inject low-loser moon alt on 6w/7l hand!
    let ctx_even = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([30, 30, 30, 30]),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let cands_even = PassPlanner::pimc_candidates(round.hand(PlayerPosition::South), &ctx_even);
    assert!(
        !cands_even
            .iter()
            .any(|(t, _)| t.iter().all(|c| c.rank <= Rank::Five)),
        "even-score 6w/7l hand must NOT inject low-loser moon alt, got {:?}",
        cands_even
    );
}

// =========================================================================
// 2. P1 #5b — evaluate_moon_hand heart-control stays strict after Trick 1 2♣
// =========================================================================

#[test]
fn r8_p1_5b_bare_singleton_ah_rejected_on_trick1_after_two_clubs() {
    // South holds 10 winners (A-K-Q-J-10♠, A-K-Q-J♦, bare singleton A♥) + 3 losers (3♣, 4♣, 5♣).
    // West leads 2♣ on Trick 1: previously `is_opening` became false immediately after 2♣,
    // flipping bare A♥'s `has_heart_control` from false to true!
    let mut cur = Trick::new(PlayerPosition::West);
    cur.play(PlayerPosition::West, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs); 13]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs); 13]),
        Hand::with_cards(vec![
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
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs); 12]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        vec![],
        false,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([10, 10, 10, 10]),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx),
        BotStyle::Cautious,
        "bare singleton A♥ with 12 unseen opponent hearts must NOT flip to AggressiveMoon after 2♣"
    );

    // Contrast: once 8 opponent hearts have been revealed (only 4 unseen opponent hearts < 6),
    // a single live boss heart DOES grant heart control (with 1 loser in a 5-card endgame).
    let mut tr_late = UnseenTracker::new();
    let late_hands = [
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs); 5]),
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs); 5]),
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs); 5]),
    ];
    let mut t_hist = Trick::new(PlayerPosition::South);
    t_hist
        .play(PlayerPosition::South, Card::new(Rank::King, Suit::Hearts))
        .unwrap();
    t_hist
        .play(PlayerPosition::West, Card::new(Rank::Queen, Suit::Hearts))
        .unwrap();
    t_hist
        .play(PlayerPosition::North, Card::new(Rank::Jack, Suit::Hearts))
        .unwrap();
    t_hist
        .play(PlayerPosition::East, Card::new(Rank::Ten, Suit::Hearts))
        .unwrap();
    let mut t_hist2 = Trick::new(PlayerPosition::South);
    t_hist2
        .play(PlayerPosition::South, Card::new(Rank::Nine, Suit::Hearts))
        .unwrap();
    t_hist2
        .play(PlayerPosition::West, Card::new(Rank::Eight, Suit::Hearts))
        .unwrap();
    t_hist2
        .play(PlayerPosition::North, Card::new(Rank::Seven, Suit::Hearts))
        .unwrap();
    t_hist2
        .play(PlayerPosition::East, Card::new(Rank::Six, Suit::Hearts))
        .unwrap();
    let round_late = RoundState::from_hands_with_state(
        late_hands,
        PlayerPosition::South,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::South),
        vec![t_hist, t_hist2],
        true,
    );
    tr_late.reset_for_round(&round_late);
    // Remaining unseen opponent hearts: 2♥, 3♥, 4♥, 5♥ (4 < 6), South has 8 sole pts + 4w/1l.
    let ctx_late = BotContext::new(
        PlayerPosition::South,
        &round_late,
        build_scores([10, 10, 10, 10]),
        PassingDirection::Hold,
        &tr_late,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(
        determine_style(&ctx_late),
        BotStyle::AggressiveMoon,
        "single live boss A♥ with < 6 unseen opponent hearts must retain heart control"
    );
}

// =========================================================================
// 3. P1 #5c — Scaled moon-kill kingmaker penalty & flush_leader guard
// =========================================================================

#[test]
fn r8_p1_5c_singleton_qs_kingmaker_loses_to_2h_on_early_trick_and_at_99() {
    // Active moon threat: West took 5 sole hearts across 2 tricks.
    let mut t1 = Trick::new(PlayerPosition::West);
    t1.play(PlayerPosition::West, Card::new(Rank::Ace, Suit::Hearts))
        .unwrap();
    t1.play(PlayerPosition::North, Card::new(Rank::Three, Suit::Hearts))
        .unwrap();
    t1.play(PlayerPosition::East, Card::new(Rank::Four, Suit::Hearts))
        .unwrap();
    t1.play(PlayerPosition::South, Card::new(Rank::Five, Suit::Hearts))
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

    // Trick 3 (cards_left == 11 >= 8 -> singleton Q♠ gets +2,800 void bonus!):
    // East is winning Diamonds cleanly; South is void in Diamonds with singleton Q♠ and 2♥!
    let mut cur = Trick::new(PlayerPosition::West);
    cur.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::North, Card::new(Rank::Six, Suit::Diamonds))
        .unwrap();
    cur.play(PlayerPosition::East, Card::new(Rank::Ace, Suit::Diamonds))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Seven, Suit::Clubs); 10]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs); 10]),
        Hand::with_cards(vec![
            Card::new(Rank::Queen, Suit::Spades), // singleton spade!
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Seven, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Ten, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Clubs),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Clubs); 10]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::West,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        vec![t1, t2],
        true,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let legal = round.legal_cards(PlayerPosition::South);

    // Case A: East at 90 (2♥ safe, singleton Q♠ kingmakes North=10).
    let ctx_90 = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([10, 90, 40, 50]),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let scores_90 = PlayPlanner::explain_candidates(&legal, &ctx_90);
    let score_2h = scores_90
        .iter()
        .find(|&&(c, _)| c == Card::new(Rank::Two, Suit::Hearts))
        .unwrap()
        .1;
    let score_qs = scores_90
        .iter()
        .find(|&&(c, _)| c == Card::new(Rank::Queen, Suit::Spades))
        .unwrap()
        .1;
    assert!(
        score_2h > score_qs,
        "safe 2♥ ({score_2h}) must strictly outscore kingmaking singleton Q♠ ({score_qs}) on Trick 3"
    );

    // Case B: East at 99 (BOTH 2♥ and Q♠ kingmake North=10).
    // 2♥ must STILL outscore singleton Q♠, and safe non-penalty club must beat both!
    let ctx_99 = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([10, 99, 40, 50]),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let scores_99 = PlayPlanner::explain_candidates(&legal, &ctx_99);
    let score_2h_99 = scores_99
        .iter()
        .find(|&&(c, _)| c == Card::new(Rank::Two, Suit::Hearts))
        .unwrap()
        .1;
    let score_qs_99 = scores_99
        .iter()
        .find(|&&(c, _)| c == Card::new(Rank::Queen, Suit::Spades))
        .unwrap()
        .1;
    assert!(
        score_2h_99 > score_qs_99,
        "at pw=99, 2♥ ({score_2h_99}) must not lose to singleton Q♠ ({score_qs_99})"
    );
    let pick_99 = PlayPlanner::choose(&legal, &ctx_99).unwrap();
    assert_eq!(
        pick_99.penalty_value(),
        0,
        "at pw=99 when safe clubs exist, must avoid kingmaking bust on East, got {:?}",
        pick_99
    );
}

#[test]
fn r8_p1_5c_flush_leader_guarded_for_committed_moon_leader() {
    // North leads 9♠; East (2nd seat) considers playing K♠ vs 2♠ with Q♠ unseen.
    // When North is Inactive, `flush_leader` discounts North holding Q♠ -> raises Q♠-behind risk ->
    // K♠ is scored LOWER than when North is MoonState::Committed (where North may hold Q♠!).
    let mut prev = Trick::new(PlayerPosition::North);
    prev.play(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .unwrap();
    prev.play(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
        .unwrap();
    prev.play(PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs))
        .unwrap();
    prev.play(PlayerPosition::West, Card::new(Rank::Five, Suit::Clubs))
        .unwrap();

    let mut cur = Trick::new(PlayerPosition::North);
    cur.play(PlayerPosition::North, Card::new(Rank::Nine, Suit::Spades))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Six, Suit::Clubs); 6]),
        Hand::with_cards(vec![
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![Card::new(Rank::Queen, Suit::Spades); 6]),
        Hand::with_cards(vec![Card::new(Rank::Eight, Suit::Clubs); 6]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        cur,
        vec![prev],
        false,
    );
    let scores = build_scores([10, 10, 10, 10]);
    let legal = round.legal_cards(PlayerPosition::East);

    let mut tr_inactive = UnseenTracker::new();
    tr_inactive.reset_for_round(&round);
    let ctx_inactive = BotContext::new(
        PlayerPosition::East,
        &round,
        scores,
        PassingDirection::Hold,
        &tr_inactive,
        BotDifficulty::NormalHeuristic,
    );
    let ks_inactive = PlayPlanner::explain_candidates(&legal, &ctx_inactive)
        .into_iter()
        .find(|&(c, _)| c == Card::new(Rank::King, Suit::Spades))
        .unwrap()
        .1;

    let mut tr_committed = UnseenTracker::new();
    tr_committed.reset_for_round(&round);
    tr_committed.set_moon_state(PlayerPosition::North, MoonState::Committed);
    let ctx_committed = BotContext::new(
        PlayerPosition::East,
        &round,
        scores,
        PassingDirection::Hold,
        &tr_committed,
        BotDifficulty::NormalHeuristic,
    );
    let ks_committed = PlayPlanner::explain_candidates(&legal, &ctx_committed)
        .into_iter()
        .find(|&(c, _)| c == Card::new(Rank::King, Suit::Spades))
        .unwrap()
        .1;

    assert!(
        ks_committed > ks_inactive,
        "Committed leader must NOT trigger flush_leader Q♠-behind inflation (committed={ks_committed} vs inactive={ks_inactive})"
    );
}

// =========================================================================
// 4. P2 — score_moon_pass seen_one_gap_loser cap
// =========================================================================

#[test]
fn r8_p2_score_moon_pass_caps_aceless_kqjt_by_one_loser() {
    // AggressiveMoon hand:
    // - A-K-Q-J♥ (4 solid heart winners)
    // - A-K-Q♠ (3 solid spade winners)
    // - K-Q-J-10♦ (4-card Ace-less suit: 3 winners + 1 loser, NOT 4 winners!)
    // - 2♣, 3♣ (2 club losers; keeping 2♣+3♣ is terrible, so we MUST pass 2♣, 3♣ + 1 more card!)
    // Wait: we have 13 cards and pass 3 cards. Choice for the 3rd pass card:
    //   Compare A-K-Q-J-2♣? Let's construct a symmetric choice between:
    //   - Passing 3♣, 2♣, and breaking K-Q-J-10♦ (no, breaking 4-card K-Q-J-10 drops it to 3-card K-Q-J
    //     which has 0 winners!)
    //   Better: hand has 10 solid winners + K-Q-J-10♦? That's 14 cards.
    //   Try: A-K-Q-J-10♥ (5w) + A-K-Q-J♠ (4w) + K-Q-J-10♦ (4 cards, missing A♦: 3w+1l)! Total = 13 cards!
    //   Wait: which 3 cards should we pass?
    //   - Option A: Pass 10♦, J♦, Q♦ (leaves K♦: 1 loser) -> 5 + 4 = 9w, 1l!
    //   - Option B: Pass J♠, Q♠, K♠? Terrible, loses 3 solid winners!
    //   - Option C: Compare K-Q-J-10♦ (missing A♦, 3w+1l) vs A-K-Q-9♣ (missing J/10, 3w+1l) vs A-K-Q-J♣ (4w+0l)!
    //   Construct a 13-card AggressiveMoon hand with:
    //   - A-K-Q-J-10♥ (5w)
    //   - A-K-Q-J♣ (4w, solid!)
    //   - K-Q-J-10♦ (4 cards, missing A♦ -> 3w + 1l!)
    //   Total = 13 cards, 12w/1l -> AggressiveMoon!
    //   Without `seen_one_gap_loser`, K-Q-J-10♦ was scored as 4 winners (higher total rank values
    //   than A-K-Q-J♣? No, A+K+Q+J > K+Q+J+10; so make the solid suit 4-card A-K-Q-J♣ vs K-Q-J-10♦
    //   wait: A+K+Q+J = 14+13+12+11 = 50, K+Q+J+10 = 13+12+11+10 = 46).
    //   What if we have:
    //   - A-K-Q-J-10♥ (5w)
    //   - A-K-Q♠ (3w, rank sum 39)
    //   - K-Q-J-10♦ (4 cards, missing A♦ -> previously 4w = +4*6500, NOW 3w + 1l = +2*6500 - 5500!)
    //   - 2♣ (1 loser)
    //   Passing 3 cards:
    //   - Pass [2♣, and 2 of A-K-Q♠] -> keeps K-Q-J-10♦ (4 cards):
    //       Old score for K-Q-J-10♦: 4 winners (~+37,960), keeping A♠ (1w) -> 5w total in S+D.
    //       New score for K-Q-J-10♦: 3 winners + 1 loser (~+23,600), keeping A♠ (1w) -> 4w + 1l!
    //   - Pass [2♣, 10♦, J♦] -> keeps A-K-Q♠ (3w) + K-Q♦ (2l) -> 3w + 2l.
    //   Even cleaner: give 2♣ + K-Q-J-10♦ (4 cards, 3w+1l) vs A-K-Q-J♣ (4 cards, 4w+0l)?
    //   Make hand:
    //   - A-K-Q-J-10♥ (5w)
    //   - A-K-Q-J♠ (4w) — Wait: 3 cards passed out of 13 leaves 10 cards!
    //   If we hold:
    //   - A-K-Q-J♥ (4w)
    //   - A-K-Q♣ (3w) + 2♣ (1l)? No, 3-card A-K-Q-J?
    //   Hold: A-K-Q♥ (3w), A-K-Q♠ (3w), K-Q-J-10♦ (4 cards), A-K-2♣ (3 cards: 2w+1l)!
    //   Compare passing [K♦, Q♦, J♦] vs passing [A♣, K♣, 2♣] (voiding Clubs = +4,000, keeping K-Q-J-10♦)!
    //   WAIT A SECOND! Look at THAT comparison:
    //   Hand (13 cards, 10w / 3l -> AggressiveMoon!):
    //   - A♥, K♥, Q♥ (3w)
    //   - A♠, K♠, Q♠ (3w)
    //   - K♦, Q♦, J♦, 10♦ (4 cards missing A♦: OLD = 4w, NEW = 3w + 1l!)
    //   - A♣, K♣, 2♣ (3 cards: 2w + 1l)
    //   Compare two passes:
    //   1) Pass [A♣, K♣, 2♣] (voids Clubs -> +4,000, keeps K-Q-J-10♦):
    //      Remaining Clubs+Diamonds = void (+4,000) + K-Q-J-10♦.
    //      OLD: 4_000 + 4*(6500) + (13+12+11+10)*260 = 4_000 + 26_000 + 11_960 = +41_960!
    //      NEW: 4_000 + 3*(6500) + (12+11+10)*260 - 5_500 - (15-13)*220 = 4_000 + 19_500 + 8_580 - 5_940 = +26_140!
    //   2) Pass [Q♦, J♦, 10♦] (keeps K♦ + A♣, K♣, 2♣? No, 2 losers).
    //      Instead give A♣, K♣, Q♣ (3 solid winners) + 2♠ (or 4th heart)!
    //      Hand (13 cards, 11w / 2l -> AggressiveMoon!):
    //      - A♥, K♥, Q♥ (3w)
    //      - A♠, K♠, Q♠ (3w)
    //      - A♣, K♣, Q♣ (3w)
    //      - K♦, Q♦, J♦, 10♦ (4 cards missing A♦: OLD = 4w, NEW = 3w + 1l!)
    //      Look at what happens if you pass 3 cards from this 13-card hand:
    //      - Pass [A♣, K♣, Q♣] (void Clubs +4,000, keep K-Q-J-10♦):
    //          OLD: +4_000 + 26_000 + 11_960 = +41_960!
    //          NEW: +4_000 + 19_500 + 8_580 - 5_940 = +26_140!
    //      - Pass [K♦, Q♦, J♦] (keeps 10♦ loser + A-K-Q♣ 3 winners):
    //          Score for Clubs+Diamonds = 3*(6500) + (14+13+12)*260 - 5500 - (15-10)*220
    //                                   = 19_500 + 10_140 - 6_600 = +23_040 (close, wait: pass Q♦, J♦, 10♦ keeps K♦ = -5940 -> +23_700).
    //      Wait: if instead Clubs is [A♣, K♣, Q♣, J♣] (4 cards, 4w) and Spades is [A♠, K♠] (2 cards, 2w) and Hearts is [A♥, K♥, Q♥] (3w):
    //      Total = 4 + 2 + 3 + 4 = 13 cards!
    //      - Pass [A♠, K♠, 10♦]: voids Spades (+4,000), ruins Diamonds!
    //      - Pass [K♦, Q♦, J♦]: keeps A-K-Q-J♣ (4w) + A-K♠ (2w) + 10♦ (1l)!
    //      Compare passing 3 cards from [A-K-Q♥, A-K-Q♣, K-Q-J-10♦, 4♠, 3♠, 2♠]: no, obviously passes 4♠,3♠,2♠.
    //      Instead: [A-K-Q♥ (3), A-K-Q-J♣ (4), K-Q-J-10♦ (4), A♠, 2♠ (2)] = 13 cards!
    //      Wait: passing [2♠, and 2 of K-Q-J-10♦] vs passing [A♠, 2♠, ...]:
    //      Let's test directly: [A-K-Q-J-10♥ (5), A-K-Q♣ (3), K-Q-J-10♦ (4), 2♠ (1)] = 13 cards!
    //      Compare:
    //      - Pass [A♣, K♣, Q♣] (voids Clubs +4000, keeps 2♠ loser + K-Q-J-10♦):
    //          OLD: +4000 + 37960 - 8360 = +33600
    //          NEW: +4000 + 22140 - 8360 = +17780
    //      - Pass [K♦, Q♦, 2♠] (voids Spades +4000, keeps A-K-Q♣ + J-10♦): 3w + 2l
    //      - Pass [Q♦, J♦, 10♦] (keeps A-K-Q♣ + K♦ + 2♠): 3w + 2l
    //      Even BETTER (100% clean, zero void confounding!):
    //      Hand: [A♥, K♥, Q♥, J♥, 10♥ (5w), A♠, K♠, Q♠, J♠ (4w), K♦, Q♦, J♦, 10♦ (4 cards, missing A♦)] = 13 cards!
    //      Check:
    //      - Pass [Q♦, J♦, 10♦] (keeps A-K-Q-J♠ = 4 solid winners + K♦ = 1 loser):
    //        Score(Spades+Diamonds) = 4*6500 + (14+13+12+11)*260 - 5500 - 2*220 = 26000 + 13000 - 5940 = +33,060!
    //      - Pass [K♠, Q♠, J♠] (keeps A♠ = 1w + K-Q-J-10♦):
    //        OLD Score(Spades+Diamonds) = (6500 + 14*260) + (4*6500 + 46*260) = 10140 + 37960 = +48,100!! (OLD BUG PASSED K♠, Q♠, J♠!)
    //        NEW Score(Spades+Diamonds) = 10140 + (3*6500 + 33*260 - 5940) = 10140 + 22140 = +32,280 < +33,060!!
    //      OH!! WHAT A KILLER TEST CASE!!
    //      Before the fix, `score_moon_pass` literally threw away solid K♠-Q♠-J♠ to keep Ace-less K-Q-J-10♦!
    //      After the fix, `score_moon_pass` keeps solid A-K-Q-J♠ and dumps 3 of K-Q-J-10♦!
    let hand = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Spades),
        Card::new(Rank::King, Suit::Spades),
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Jack, Suit::Spades),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Ten, Suit::Diamonds),
    ];
    let round = build_passing_round(PlayerPosition::South, &hand, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::South,
        &round,
        build_scores([10, 10, 10, 10]),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    assert_eq!(determine_style(&ctx), BotStyle::AggressiveMoon);
    let picks = PassPlanner::choose(round.hand(PlayerPosition::South), &ctx).unwrap();
    assert!(
        picks.iter().all(|c| c.suit == Suit::Diamonds),
        "seen_one_gap_loser cap must keep solid A-K-Q-J♠ and shed 3 Ace-less Diamonds, got {:?}",
        picks
    );
}

// =========================================================================
// 5. P1 #4 — Moon-gift hazard check in PassPlanner
// =========================================================================

#[test]
fn r8_p1_4_pass_planner_avoids_moon_gift_concentration() {
    // Part A: 3 high hearts [A♥, K♥, 10♥] + 0 low hearts + K♦ (length 3, so keeping 10♥ costs
    // 4_200 + 2_400 = 6_600 vs passing K♦ saving 4_800). Without the -2_800 moon-gift penalty,
    // PassPlanner dumps all 3 high hearts [10♥, K♥, A♥] to one opponent; with the penalty,
    // it breaks up the moon gift and passes [K♦, K♥, A♥]!
    let hand_3h = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Ten, Suit::Hearts),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Four, Suit::Diamonds),
        Card::new(Rank::Eight, Suit::Clubs),
        Card::new(Rank::Six, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Seven, Suit::Spades),
        Card::new(Rank::Five, Suit::Spades),
        Card::new(Rank::Three, Suit::Spades),
    ];
    let round_3h = build_passing_round(PlayerPosition::North, &hand_3h, PassingDirection::Across);
    let mut tr_3h = UnseenTracker::new();
    tr_3h.reset_for_round(&round_3h);
    let ctx_3h = BotContext::new(
        PlayerPosition::North,
        &round_3h,
        build_scores([0, 0, 0, 0]),
        PassingDirection::Across,
        &tr_3h,
        BotDifficulty::NormalHeuristic,
    );
    let picks_3h = PassPlanner::choose(round_3h.hand(PlayerPosition::North), &ctx_3h).unwrap();
    let high_hearts_passed = picks_3h
        .iter()
        .filter(|c| c.suit == Suit::Hearts && c.rank >= Rank::Ten)
        .count();
    assert!(
        high_hearts_passed <= 2 && picks_3h.contains(&Card::new(Rank::King, Suit::Diamonds)),
        "must split moon-gift concentration by passing K♦ over 3rd high heart 10♥, got {:?}",
        picks_3h
    );

    // Part B: Passing to a bust target (North=10 sole leader, South=92 bust target on Across)
    // skips the moon-gift hazard check so we still dump all 3 high hearts to bust South!
    let ctx_bust = BotContext::new(
        PlayerPosition::North,
        &round_3h,
        build_scores([10, 40, 92, 50]),
        PassingDirection::Across,
        &tr_3h,
        BotDifficulty::NormalHeuristic,
    );
    let picks_bust = PassPlanner::choose(round_3h.hand(PlayerPosition::North), &ctx_bust).unwrap();
    assert_eq!(
        picks_bust
            .iter()
            .filter(|c| c.suit == Suit::Hearts && c.rank >= Rank::Ten)
            .count(),
        3,
        "bust-target pass should skip moon-gift hazard check and dump all 3 high hearts, got {:?}",
        picks_bust
    );

    // Part C: A♥ + K♥ + A♦ vs A♥ + K♥ + K♦ (doubleton K♦ vs 5-card A♦? Make A♦ in 5-card suit
    // so A♦ base=-6200+900=-5300 vs K♦ in 3-card suit base=-4800: without -1_800 moon-gift penalty
    // on 2 Aces + high heart, A♦ beats K♦ by 500; with -1_800 penalty, [K♦, K♥, A♥] beats [A♦, K♥, A♥]!).
    let hand_2a = vec![
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Two, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Clubs),
        Card::new(Rank::Six, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Five, Suit::Diamonds),
        Card::new(Rank::Three, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Spades),
        Card::new(Rank::Four, Suit::Spades),
    ];
    let round_2a = build_passing_round(PlayerPosition::North, &hand_2a, PassingDirection::Across);
    let mut tr_2a = UnseenTracker::new();
    tr_2a.reset_for_round(&round_2a);
    let ctx_2a = BotContext::new(
        PlayerPosition::North,
        &round_2a,
        build_scores([0, 0, 0, 0]),
        PassingDirection::Across,
        &tr_2a,
        BotDifficulty::NormalHeuristic,
    );
    let picks_2a = PassPlanner::choose(round_2a.hand(PlayerPosition::North), &ctx_2a).unwrap();
    assert!(
        picks_2a.contains(&Card::new(Rank::King, Suit::Diamonds))
            && !picks_2a.contains(&Card::new(Rank::Ace, Suit::Clubs)),
        "must prefer [K♦, K♥, A♥] over moon-gift [A♣, K♥, A♥], got {:?}",
        picks_2a
    );
}

// =========================================================================
// 6. P2 — Post-pass belief calibration (minor honors & Left/Right vs Across Q♠)
// =========================================================================

#[test]
fn r8_p2_minor_honor_sheds_do_not_imply_void() {
    let six_d = Card::new(Rank::Six, Suit::Diamonds);
    let six_c = Card::new(Rank::Six, Suit::Clubs);

    // Passing A♦, K♦, Q♦ are danger sheds, NOT voiding passes -> passer's remaining Diamonds stay 1.0!
    let mut t_honors = UnseenTracker::new();
    t_honors.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
        ],
    );
    let w_d = t_honors.card_weight(PlayerPosition::North, PlayerPosition::West, six_d);
    assert!(
        (w_d - 1.0).abs() < 1e-5,
        "receiving A♦/K♦/Q♦ danger sheds must NOT discount passer's remaining Diamonds (got {w_d})"
    );

    let mut t_club_honors = UnseenTracker::new();
    t_club_honors.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Clubs),
        ],
    );
    let w_c = t_club_honors.card_weight(PlayerPosition::North, PlayerPosition::West, six_c);
    assert!(
        (w_c - 1.0).abs() < 1e-5,
        "receiving A♣/K♣/Q♣ danger sheds must NOT discount passer's remaining Clubs (got {w_c})"
    );

    // Contrast: non-honor Diamonds [10♦, 8♦, 4♦] DO discount passer's remaining Diamonds!
    let mut t_low = UnseenTracker::new();
    t_low.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        [
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::Four, Suit::Diamonds),
        ],
    );
    let w_d_low = t_low.card_weight(PlayerPosition::North, PlayerPosition::West, six_d);
    assert!(
        (w_d_low - 0.55f32.powi(3)).abs() < 1e-4,
        "receiving 3 non-honor Diamonds must still discount remaining Diamonds (got {w_d_low})"
    );
}

#[test]
fn r8_p2_simultaneous_pass_qs_bayes_left_vs_across() {
    let qs = Card::new(Rank::Queen, Suit::Spades);

    // Part A: Left pass (North -> East -> South -> West -> North).
    // Observer is North:
    // - North passes to East WITHOUT Q♠ (our_pass_target = East -> 0.45!)
    // - West passes A♠ without Q♠ to North (pass_source = West, received from South -> 0.75!)
    // - South is the third seat -> 1.0!
    let mut t_left = UnseenTracker::new();
    t_left.note_pass_selection(
        PlayerPosition::North,
        PlayerPosition::East,
        [
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
        ],
    );
    t_left.note_pass_selection(
        PlayerPosition::East,
        PlayerPosition::South,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ],
    );
    t_left.note_pass_selection(
        PlayerPosition::South,
        PlayerPosition::West,
        [
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
        ],
    );
    t_left.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Clubs),
        ],
    );

    let w_east = t_left.card_weight(PlayerPosition::North, PlayerPosition::East, qs);
    let w_west = t_left.card_weight(PlayerPosition::North, PlayerPosition::West, qs);
    let w_south = t_left.card_weight(PlayerPosition::North, PlayerPosition::South, qs);
    assert!(
        (w_east - 0.45).abs() < 1e-4,
        "Left our_pass_target without Q♠ passed must have 0.45 Q♠ prior, got {w_east}"
    );
    assert!(
        (w_west - 0.75).abs() < 1e-4,
        "Left pass_source who passed A♠ without Q♠ (but received from South) must have mild 0.75, got {w_west}"
    );
    assert!(
        (w_south - 1.0).abs() < 1e-4,
        "Left third seat must stay at 1.0 Q♠ prior, got {w_south}"
    );

    // Part B: Across pass (North <-> South, East <-> West).
    // Observer is North:
    // - North passes to South without Q♠, South passes A♠ without Q♠ to North -> 0.20!
    // - East & West stay 1.0!
    let mut t_across = UnseenTracker::new();
    t_across.note_pass_selection(
        PlayerPosition::North,
        PlayerPosition::South,
        [
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
        ],
    );
    t_across.note_pass_selection(
        PlayerPosition::South,
        PlayerPosition::North,
        [
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Clubs),
        ],
    );
    t_across.note_pass_selection(
        PlayerPosition::East,
        PlayerPosition::West,
        [
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Four, Suit::Clubs),
        ],
    );
    t_across.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::East,
        [
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
        ],
    );

    let w_across_south = t_across.card_weight(PlayerPosition::North, PlayerPosition::South, qs);
    let w_across_east = t_across.card_weight(PlayerPosition::North, PlayerPosition::East, qs);
    assert!(
        (w_across_south - 0.20).abs() < 1e-4,
        "Across partner who passed A♠ without Q♠ (and received only from us) must have 0.20 Q♠ prior, got {w_across_south}"
    );
    assert!(
        (w_across_east - 1.0).abs() < 1e-4,
        "Across non-partner must stay at 1.0 Q♠ prior, got {w_across_east}"
    );
}
