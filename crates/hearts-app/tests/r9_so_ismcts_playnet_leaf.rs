use hearts_app::bot::nn_eval::{PlayEval, play_net};
use hearts_app::bot::search_deep::{
    calibrate_playnet_moon_prob, choose_pass_pimc_scored, compact_is_obs_key_for_ctx,
    nn_leaf_utility_for_ctx, nn_leaf_utility_from_eval, so_ismcts_expand_and_selectable_cards,
};
use hearts_app::bot::{BotContext, BotDifficulty, DecisionLimit, PlayPlannerHard, UnseenTracker};
use hearts_core::model::card::Card;
use hearts_core::model::deck::Deck;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use web_time::{Duration, Instant};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for &(k, v) in pairs {
            saved.push((k, std::env::var_os(k)));
            match v {
                Some(val) => unsafe { std::env::set_var(k, val) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, prev) in self.saved.drain(..) {
            match prev {
                Some(val) => unsafe { std::env::set_var(k, val) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
    }
}

fn synthetic_eval(rem_pen_rel: [f32; 4], moon_prob_rel: [f32; 4]) -> PlayEval {
    PlayEval {
        rem_pen_rel,
        moon_prob_rel,
        policy_logits: [0.0; 52],
    }
}

fn build_trick_round(
    hands: [Vec<Card>; 4],
    trick_leader: PlayerPosition,
    plays: &[(PlayerPosition, Card)],
    history: Vec<Trick>,
    hearts_broken: bool,
) -> RoundState {
    let mut current = Trick::new(trick_leader);
    for &(pos, card) in plays {
        current.play(pos, card).expect("valid trick play");
    }
    RoundState::from_hands_with_state(
        [
            Hand::with_cards(hands[0].clone()),
            Hand::with_cards(hands[1].clone()),
            Hand::with_cards(hands[2].clone()),
            Hand::with_cards(hands[3].clone()),
        ],
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        current,
        history,
        hearts_broken,
    )
}

#[test]
fn r9_so_ismcts_expand_vs_avail_mask_never_bans_9c_after_8c_played() {
    // Regression test for P1 #2:
    // North holds {2♣, 5♣, 7♣, 9♣, K♣, A♣}.
    // On Trick 1, 8♣ was alive in root's `public_alive` and was played on Trick 1!
    // On Trick 2, East leads 10♣; `pol_card` is 9♣ (slot 0!).
    // Previously `prune_equivalent_mask` kept only lowest rank (7♣) and silently banned slot-0 9♣!
    let mut trick1 = Trick::new(PlayerPosition::West);
    trick1
        .play(PlayerPosition::West, Card::new(Rank::Eight, Suit::Clubs))
        .unwrap();
    trick1
        .play(
            PlayerPosition::North,
            Card::new(Rank::Three, Suit::Diamonds),
        )
        .unwrap();
    trick1
        .play(PlayerPosition::East, Card::new(Rank::Four, Suit::Diamonds))
        .unwrap();
    trick1
        .play(PlayerPosition::South, Card::new(Rank::Five, Suit::Diamonds))
        .unwrap();

    let north_hand = vec![
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Seven, Suit::Clubs),
        Card::new(Rank::Nine, Suit::Clubs),
        Card::new(Rank::King, Suit::Clubs),
        Card::new(Rank::Ace, Suit::Clubs),
    ];
    let east_hand = vec![
        Card::new(Rank::Three, Suit::Clubs),
        Card::new(Rank::Jack, Suit::Clubs),
        Card::new(Rank::Two, Suit::Diamonds),
        Card::new(Rank::Six, Suit::Diamonds),
        Card::new(Rank::Seven, Suit::Diamonds),
    ];
    let south_hand = vec![
        Card::new(Rank::Four, Suit::Clubs),
        Card::new(Rank::Six, Suit::Clubs),
        Card::new(Rank::Queen, Suit::Clubs),
        Card::new(Rank::Eight, Suit::Diamonds),
        Card::new(Rank::Nine, Suit::Diamonds),
        Card::new(Rank::Ten, Suit::Diamonds),
    ];
    let west_hand = vec![
        Card::new(Rank::Jack, Suit::Diamonds),
        Card::new(Rank::Queen, Suit::Diamonds),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Ace, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Spades),
        Card::new(Rank::Three, Suit::Spades),
    ];

    let ten_c = Card::new(Rank::Ten, Suit::Clubs);
    let round = build_trick_round(
        [
            north_hand.clone(),
            east_hand.clone(),
            south_hand.clone(),
            west_hand.clone(),
        ],
        PlayerPosition::East,
        &[(PlayerPosition::East, ten_c)],
        vec![trick1],
        false,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );

    // Build root's Trick-1 `public_alive`: all current hands + 10♣ on trick + 8♣ (unseen at root!)
    let mut root_public_alive = Vec::new();
    root_public_alive.extend_from_slice(&north_hand);
    root_public_alive.extend_from_slice(&east_hand);
    root_public_alive.extend_from_slice(&south_hand);
    root_public_alive.extend_from_slice(&west_hand);
    root_public_alive.push(ten_c);
    root_public_alive.push(Card::new(Rank::Eight, Suit::Clubs));

    let nine_c = Card::new(Rank::Nine, Suit::Clubs);
    let seven_c = Card::new(Rank::Seven, Suit::Clubs);
    let king_c = Card::new(Rank::King, Suit::Clubs);
    let ace_c = Card::new(Rank::Ace, Suit::Clubs);

    let (expanded, selectable) =
        so_ismcts_expand_and_selectable_cards(&ctx, &root_public_alive, nine_c, 0.0);

    assert_eq!(
        expanded.first().copied(),
        Some(nine_c),
        "9♣ must occupy slot 0 of the expanded IS node"
    );
    assert!(
        selectable.contains(&nine_c),
        "9♣ must be selectable under so_ismcts_avail_mask even after 8♣ was played on Trick 1 (expanded={expanded:?}, selectable={selectable:?})"
    );
    assert!(
        !selectable.contains(&seven_c),
        "7♣ (now equivalent to 9♣) must not split visits with slot-0 9♣"
    );
    assert!(
        !(selectable.contains(&king_c) && selectable.contains(&ace_c)),
        "equivalent K♣ and A♣ must not both appear in selectable"
    );
}

#[test]
fn r9_compact_is_obs_key_18bit_no_tactical_collisions_and_non_peeking() {
    // 1. 10♠ lead vs K♠ lead while holding Q♠: must NOT collide!
    let mk_spade_lead = |lead_card: Card| {
        let round = build_trick_round(
            [
                vec![
                    Card::new(Rank::Queen, Suit::Spades),
                    Card::new(Rank::Two, Suit::Hearts),
                ],
                vec![Card::new(Rank::Three, Suit::Hearts)],
                vec![
                    Card::new(Rank::Four, Suit::Hearts),
                    Card::new(Rank::Five, Suit::Hearts),
                ],
                vec![
                    Card::new(Rank::Six, Suit::Hearts),
                    Card::new(Rank::Seven, Suit::Hearts),
                ],
            ],
            PlayerPosition::East,
            &[(PlayerPosition::East, lead_card)],
            Vec::new(),
            false,
        );
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        (round, tracker)
    };
    let (r_10s, t_10s) = mk_spade_lead(Card::new(Rank::Ten, Suit::Spades));
    let (r_ks, t_ks) = mk_spade_lead(Card::new(Rank::King, Suit::Spades));
    let ctx_10s = BotContext::new(
        PlayerPosition::North,
        &r_10s,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &t_10s,
        BotDifficulty::SearchLookahead,
    );
    let ctx_ks = BotContext::new(
        PlayerPosition::North,
        &r_ks,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &t_ks,
        BotDifficulty::SearchLookahead,
    );
    assert_ne!(
        compact_is_obs_key_for_ctx(&ctx_10s, PlayerPosition::East),
        compact_is_obs_key_for_ctx(&ctx_ks, PlayerPosition::East),
        "10♠ lead (Q♠ eats 13) vs K♠ lead (Q♠ dumps 13) must not collide in obs_key"
    );

    // 2. Moon shooter (East) vs fellow defender (South) winning Trick 2: must NOT collide!
    let mk_winner_case = |east_card: Card, south_card: Card| {
        let round = build_trick_round(
            [
                vec![
                    Card::new(Rank::Ace, Suit::Clubs),
                    Card::new(Rank::Two, Suit::Hearts),
                ],
                vec![Card::new(Rank::Three, Suit::Hearts)],
                vec![Card::new(Rank::Four, Suit::Hearts)],
                vec![
                    Card::new(Rank::Five, Suit::Hearts),
                    Card::new(Rank::Six, Suit::Hearts),
                ],
            ],
            PlayerPosition::East,
            &[
                (PlayerPosition::East, east_card),
                (PlayerPosition::South, south_card),
            ],
            Vec::new(),
            false,
        );
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        (round, tracker)
    };
    let (r_e_win, t_e_win) = mk_winner_case(
        Card::new(Rank::King, Suit::Clubs),
        Card::new(Rank::Two, Suit::Clubs),
    );
    let (r_s_win, t_s_win) = mk_winner_case(
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::King, Suit::Clubs),
    );
    let ctx_e = BotContext::new(
        PlayerPosition::North,
        &r_e_win,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &t_e_win,
        BotDifficulty::SearchLookahead,
    );
    let ctx_s = BotContext::new(
        PlayerPosition::North,
        &r_s_win,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &t_s_win,
        BotDifficulty::SearchLookahead,
    );
    assert_ne!(
        compact_is_obs_key_for_ctx(&ctx_e, PlayerPosition::East),
        compact_is_obs_key_for_ctx(&ctx_s, PlayerPosition::East),
        "East (shooter) vs South (defender) winning Trick 2 must not collide in obs_key"
    );

    // 3. Forced-win follow (holding only A♣) vs void off-suit slough (holding 2♦) on same K♣ lead
    let r_follow = build_trick_round(
        [
            vec![
                Card::new(Rank::Ace, Suit::Clubs),
                Card::new(Rank::Two, Suit::Hearts),
            ],
            vec![Card::new(Rank::Three, Suit::Hearts)],
            vec![
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
            ],
        ],
        PlayerPosition::East,
        &[(PlayerPosition::East, Card::new(Rank::King, Suit::Clubs))],
        Vec::new(),
        false,
    );
    let r_void = build_trick_round(
        [
            vec![
                Card::new(Rank::Two, Suit::Diamonds),
                Card::new(Rank::Two, Suit::Hearts),
            ],
            vec![Card::new(Rank::Three, Suit::Hearts)],
            vec![
                Card::new(Rank::Four, Suit::Hearts),
                Card::new(Rank::Five, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Six, Suit::Hearts),
                Card::new(Rank::Seven, Suit::Hearts),
            ],
        ],
        PlayerPosition::East,
        &[(PlayerPosition::East, Card::new(Rank::King, Suit::Clubs))],
        Vec::new(),
        false,
    );
    let mut tf = UnseenTracker::new();
    tf.reset_for_round(&r_follow);
    let mut tv = UnseenTracker::new();
    tv.reset_for_round(&r_void);
    let ctx_f = BotContext::new(
        PlayerPosition::North,
        &r_follow,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tf,
        BotDifficulty::SearchLookahead,
    );
    let ctx_v = BotContext::new(
        PlayerPosition::North,
        &r_void,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tv,
        BotDifficulty::SearchLookahead,
    );
    assert_ne!(
        compact_is_obs_key_for_ctx(&ctx_f, PlayerPosition::East),
        compact_is_obs_key_for_ctx(&ctx_v, PlayerPosition::East),
        "forced-win follow vs void slough must not collide in obs_key"
    );

    // 4. Non-peeking invariance under rotated hidden opponent hands (even when Q♠ moves between opps)
    let r_rot = build_trick_round(
        [
            vec![
                Card::new(Rank::Ace, Suit::Clubs),
                Card::new(Rank::Two, Suit::Hearts),
            ],
            vec![Card::new(Rank::Queen, Suit::Spades)],
            vec![
                Card::new(Rank::Three, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Five, Suit::Hearts),
                Card::new(Rank::Six, Suit::Hearts),
            ],
        ],
        PlayerPosition::East,
        &[(PlayerPosition::East, Card::new(Rank::King, Suit::Clubs))],
        Vec::new(),
        false,
    );
    let r_rot2 = build_trick_round(
        [
            vec![
                Card::new(Rank::Ace, Suit::Clubs),
                Card::new(Rank::Two, Suit::Hearts),
            ],
            vec![Card::new(Rank::Six, Suit::Hearts)],
            vec![
                Card::new(Rank::Queen, Suit::Spades),
                Card::new(Rank::Five, Suit::Hearts),
            ],
            vec![
                Card::new(Rank::Three, Suit::Hearts),
                Card::new(Rank::Four, Suit::Hearts),
            ],
        ],
        PlayerPosition::East,
        &[(PlayerPosition::East, Card::new(Rank::King, Suit::Clubs))],
        Vec::new(),
        false,
    );
    let mut tr1 = UnseenTracker::new();
    tr1.reset_for_round(&r_rot);
    let mut tr2 = UnseenTracker::new();
    tr2.reset_for_round(&r_rot2);
    let ctx_r1 = BotContext::new(
        PlayerPosition::North,
        &r_rot,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tr1,
        BotDifficulty::SearchLookahead,
    );
    let ctx_r2 = BotContext::new(
        PlayerPosition::North,
        &r_rot2,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tr2,
        BotDifficulty::SearchLookahead,
    );
    assert_eq!(
        compact_is_obs_key_for_ctx(&ctx_r1, PlayerPosition::East),
        compact_is_obs_key_for_ctx(&ctx_r2, PlayerPosition::East),
        "18-bit obs_key must remain strictly non-peeking when Q♠ moves between hidden opponents"
    );
}

#[test]
fn r9_playnet_moon_calibration_and_cond_rem_conservation() {
    // PlayNet v2 is trained with unweighted moon BCE (`w_pos = 1.0, w_neg = 1.0`), so
    // `calibrate_playnet_moon_prob` is identity clamped to `[0.0, 1.0]`.
    for &p_true in &[0.0f32, 0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 0.8, 1.0] {
        let recovered = calibrate_playnet_moon_prob(p_true);
        assert!(
            (recovered - p_true).abs() < 1e-6,
            "v2 identity calibration failed for p_true={p_true}: recovered={recovered}"
        );
    }
    assert_eq!(calibrate_playnet_moon_prob(-0.2), 0.0);
    assert_eq!(calibrate_playnet_moon_prob(1.5), 1.0);

    // Verify `nn_leaf_utility_for_ctx` applies `calibrate_playnet_moon_prob` to PlayNet's raw output.
    let deck = Deck::shuffled_with_seed(19_050);
    let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::North,
        &round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let mut raw_ev = play_net().eval_ctx(&ctx);
    for p in &mut raw_ev.moon_prob_rel {
        *p = calibrate_playnet_moon_prob(*p);
    }
    let expected = nn_leaf_utility_from_eval([0; 4], 26, 0, 0, 0, 0, 0, [0; 4], &raw_ev);
    assert_eq!(
        nn_leaf_utility_for_ctx(&ctx),
        expected,
        "nn_leaf_utility_for_ctx must use calibrated PlayNet moon probabilities"
    );

    // Fix 3(b): Strict remaining-penalty conservation for `cond_no_moon` (zero phantom points).
    // penalties = [0; 4], rem_pts = 26, rem_abs = [6.5; 4], p_moon = [0, 0.4, 0, 0], p_no_moon = 0.6.
    // Naive unnormalized formula clamped seat 1 to 0 while inflating seats 0,2,3 to 6.5/0.6 = 10.833
    // (total 32.5 > 26 -> 6.5 phantom penalty points, giving e_eff = 16.9 -> -1690).
    // Strict conservation renormalizes cond_rem to [26/3, 0, 26/3, 26/3], sum = 26.0 exact:
    // e_eff = 0.6 * (26/3) + 0.4 * 26 = 5.2 + 10.4 = 15.6 -> -1560!
    let ev_phantom = synthetic_eval([6.5, 6.5, 6.5, 6.5], [0.0, 0.4, 0.0, 0.0]);
    let u = nn_leaf_utility_from_eval([0; 4], 26, 0, 0, 0, 0, 0, [0; 4], &ev_phantom);
    assert_eq!(
        u, -1560,
        "cond_no_moon must strictly conserve rem_pts=26 without phantom penalty inflation (got {u})"
    );
}

#[test]
fn r9_bust_cliff_jensen_guard_uses_pure_rollout_on_bust_round() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());

    // Play 3 tricks forward on a real deal -> 10-card midgame SO-ISMCTS position.
    let deck = Deck::shuffled_with_seed(19_077);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..12 {
        let to_play = round
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| round.current_trick().leader());
        let legal = round.legal_cards(to_play);
        round.play_card(to_play, legal[0]).unwrap();
    }
    let seat = round.current_trick().leader();
    let legal = round.legal_cards(seat);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);

    // Base score has seat 1 at 99 -> every non-terminal leaf with rem_pts >= 1 satisfies
    // `max_i(base[i] + pen[i]) + rem_pts >= 100`, so the bust-cliff Jensen guard must force
    // `eff_w = 0.0` (matching MDH_NN_PLAY_LEAF_WEIGHT=0.0 exactly when policy_weight=1.0).
    let mut bust_scores = ScoreBoard::new();
    bust_scores.set_totals([60, 99, 70, 75]);
    let ctx = BotContext::new(
        seat,
        &round,
        bust_scores,
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );

    let cands_default = {
        let _g = EnvGuard::set(&[
            ("MDH_HARD_DETERMINISTIC", Some("1")),
            ("MDH_NN_PLAY_LEAF_WEIGHT", Some("0.15")),
            ("MDH_NN_PLAY_POLICY", Some("1.0")),
        ]);
        PlayPlannerHard::explain_candidates(&legal, &ctx)
    };
    let cands_zero_leaf = {
        let _g = EnvGuard::set(&[
            ("MDH_HARD_DETERMINISTIC", Some("1")),
            ("MDH_NN_PLAY_LEAF_WEIGHT", Some("0.0")),
            ("MDH_NN_PLAY_POLICY", Some("1.0")),
        ]);
        PlayPlannerHard::explain_candidates(&legal, &ctx)
    };
    assert_eq!(
        cands_default, cands_zero_leaf,
        "bust-cliff Jensen guard must match pure-rollout leaf utility on bust-cliff match rounds"
    );
}

#[test]
fn r9_live_stage1_and_pass_pimc_budget_reservation_smoke() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _g = EnvGuard::set(&[
        ("MDH_HARD_DETERMINISTIC", None),
        ("MDH_SEARCH_TIME_MS", Some("150")),
        ("MDH_HARD_TIME_CAP_MS", Some("40")),
    ]);

    // 1. LIVE SearchLookahead play search completes cleanly within cap and returns a legal move.
    let deck = Deck::shuffled_with_seed(20_005);
    let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);

    // LIVE Pass PIMC with SearchLookahead & FutureHard (with generous and tight deadlines)
    let pass_ctx_search = BotContext::new(
        PlayerPosition::North,
        &round,
        ScoreBoard::new(),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let hand_cards = round.hand(PlayerPosition::North).cards();
    let cand1 = [hand_cards[0], hand_cards[1], hand_cards[2]];
    let cand2 = [hand_cards[1], hand_cards[2], hand_cards[3]];
    let cand3 = [hand_cards[2], hand_cards[3], hand_cards[4]];
    let cand4 = [hand_cards[3], hand_cards[4], hand_cards[5]];
    let cands = [(cand1, 100), (cand2, 95), (cand3, 90), (cand4, 85)];

    let t0 = Instant::now();
    let picked_pass = choose_pass_pimc_scored(&pass_ctx_search, &cands, None);
    assert!(
        picked_pass.is_some(),
        "LIVE Pass PIMC must return a valid pass candidate"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "LIVE Pass PIMC exceeded sane wall-clock bound"
    );

    // Cancelled limit must abort Pass PIMC promptly
    let cancel = AtomicBool::new(true);
    let cancelled_limit = DecisionLimit {
        deadline: None,
        cancel: Some(&cancel),
    };
    assert!(
        choose_pass_pimc_scored(&pass_ctx_search, &cands, Some(&cancelled_limit)).is_none(),
        "cancelled Pass PIMC must return None immediately"
    );

    // 2. LIVE midgame SearchLookahead play search (after 2 tricks on a Hold round in Playing phase)
    let mut play_round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..8 {
        let to_play = play_round
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| play_round.current_trick().leader());
        let legal = play_round.legal_cards(to_play);
        play_round.play_card(to_play, legal[0]).unwrap();
    }
    tracker.reset_for_round(&play_round);
    let seat = play_round.current_trick().leader();
    let legal = play_round.legal_cards(seat);
    let play_ctx = BotContext::new(
        seat,
        &play_round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let t1 = Instant::now();
    let explained = PlayPlannerHard::explain_candidates(&legal, &play_ctx);
    assert_eq!(explained.len(), legal.len());
    assert!(
        t1.elapsed() < Duration::from_secs(2),
        "LIVE SearchLookahead play search exceeded sane wall-clock bound"
    );
}
