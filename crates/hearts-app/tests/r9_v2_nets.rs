use hearts_app::bot::nn_eval::{
    BELIEF_H1, BELIEF_H2, BELIEF_IN, BELIEF_LAYER_DIMS, BELIEF_OUT, EMBEDDED_BELIEF_WEIGHTS,
    EMBEDDED_PASS_WEIGHTS, EMBEDDED_PLAY_WEIGHTS, MODEL_KIND_BELIEF, MODEL_KIND_PASS,
    MODEL_KIND_PLAY, PASS_H1, PASS_H2, PASS_IN, PASS_LAYER_DIMS, PASS_OUT, PLAY_H1, PLAY_H2,
    PLAY_IN, PLAY_LAYER_DIMS, PLAY_OUT, PlayStateView, QuantizedMlp, belief_net, card_to_bit,
    extract_belief_features, extract_pass_features, extract_play_features, pass_net, play_net,
};
use hearts_app::bot::{BotContext, BotDifficulty, PassPlanner, PlayPlanner, UnseenTracker};
use hearts_app::controller::GameController;
use hearts_core::game::match_state::MatchState;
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

fn mask_of(cards: &[(Rank, Suit)]) -> u64 {
    let mut m = 0u64;
    for &(r, s) in cards {
        m |= 1u64 << card_to_bit(Card::new(r, s));
    }
    m
}

#[test]
fn v2_architecture_dims_and_embedded_weight_budget() {
    assert_eq!((PASS_IN, PASS_H1, PASS_H2, PASS_OUT), (160, 128, 64, 4));
    assert_eq!((PLAY_IN, PLAY_H1, PLAY_H2, PLAY_OUT), (224, 160, 96, 60));
    assert_eq!(
        (BELIEF_IN, BELIEF_H1, BELIEF_H2, BELIEF_OUT),
        (224, 128, 96, 156)
    );
    assert_eq!(PASS_LAYER_DIMS.len(), 3);
    assert_eq!(PLAY_LAYER_DIMS.len(), 3);
    assert_eq!(BELIEF_LAYER_DIMS.len(), 3);

    let total_bytes =
        EMBEDDED_PASS_WEIGHTS.len() + EMBEDDED_PLAY_WEIGHTS.len() + EMBEDDED_BELIEF_WEIGHTS.len();
    assert!(
        total_bytes <= 175_000,
        "v2 embedded int8 weights must stay <= 175 KB, got {total_bytes} bytes"
    );
    assert!(
        total_bytes >= 120_000,
        "v2 embedded int8 weights unexpectedly small: {total_bytes} bytes"
    );

    assert!(
        QuantizedMlp::from_bytes(EMBEDDED_PASS_WEIGHTS, MODEL_KIND_PASS, &PASS_LAYER_DIMS).is_ok()
    );
    assert!(
        QuantizedMlp::from_bytes(EMBEDDED_PLAY_WEIGHTS, MODEL_KIND_PLAY, &PLAY_LAYER_DIMS).is_ok()
    );
    assert!(
        QuantizedMlp::from_bytes(
            EMBEDDED_BELIEF_WEIGHTS,
            MODEL_KIND_BELIEF,
            &BELIEF_LAYER_DIMS
        )
        .is_ok()
    );
}

#[test]
fn v2_pass_features_tactical_moon_gift_and_match_flags() {
    // 13-card hand with 3 clubs (voidable), 1 diamond, 5 spades, 4 hearts (including A♥, K♥, Q♥).
    let kept = mask_of(&[
        (Rank::Two, Suit::Diamonds),
        (Rank::Ace, Suit::Spades),
        (Rank::Two, Suit::Spades),
        (Rank::Three, Suit::Spades),
        (Rank::Four, Suit::Spades),
        (Rank::Five, Suit::Spades),
        (Rank::Two, Suit::Hearts),
        (Rank::Three, Suit::Hearts),
        (Rank::Four, Suit::Hearts),
        (Rank::Five, Suit::Hearts),
    ]);
    let passed = mask_of(&[
        (Rank::Ace, Suit::Hearts),
        (Rank::King, Suit::Hearts),
        (Rank::Ace, Suit::Clubs),
    ]);

    // Passing Left (target_rel = 1): my_score = 40, left = 20 (leader!), across = 50, right = 60
    let f = extract_pass_features(kept, passed, PassingDirection::Left, [40, 20, 50, 60]);
    assert!((f[128] - 1.0 / 13.0).abs() < 1e-6, "orig clubs = 1");
    assert_eq!(f[132], 1.0, "clubs void created");
    assert_eq!(f[137], 1.0, "kept diamond singleton");
    assert_eq!(f[152], 0.0, "not 3 high hearts (only 2)");
    assert_eq!(f[153], 1.0, "passed A♥ + K♥");
    assert_eq!(f[154], 1.0, "passed moon gift combo (A♥+K♥ + 2 aces)");
    assert_eq!(f[155], 0.0, "did not keep A♥+K♥");
    assert_eq!(f[156], 1.0, "passing to match leader");
    assert_eq!(f[157], 0.0, "not passing to bust target");
    assert_eq!(f[158], 0.0, "not passing to kingmaker target");
    assert!((f[159] - 20.0 / 50.0).abs() < 1e-6, "score gap 20/50");

    // Passing Left to kingmaker target (my=45, left=88, across=20, right=50)
    let f_km = extract_pass_features(kept, passed, PassingDirection::Left, [45, 88, 20, 50]);
    assert_eq!(f_km[156], 0.0);
    assert_eq!(f_km[157], 0.0);
    assert_eq!(f_km[158], 1.0, "passing to kingmaker target");

    // Passing Left as leader to bust target (my=20, left=86, across=50, right=60)
    let f_bust = extract_pass_features(kept, passed, PassingDirection::Left, [20, 86, 50, 60]);
    assert_eq!(f_bust[157], 1.0, "passing to bust target");
    assert_eq!(f_bust[159], 0.0, "leader has 0 gap to min");
}

#[test]
fn v2_play_and_belief_features_strictly_non_peeking() {
    let deck = Deck::shuffled_with_seed(91_003);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);

    // Resolve deterministic passes (North passes Q♠ if held, else first 3 cards)
    let mut tracker = UnseenTracker::new();
    let mut passes = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
    for seat in PlayerPosition::LOOP {
        let cards = round.hand(seat).cards();
        passes[seat.index()] = [cards[0], cards[1], cards[2]];
    }
    let resolved = [passes[0], passes[1], passes[2], passes[3]];
    for seat in PlayerPosition::LOOP {
        round.submit_pass(seat, passes[seat.index()]).unwrap();
    }
    round.resolve_passes().unwrap();
    tracker.reset_for_round(&round);
    tracker.note_pass_selection(
        PlayerPosition::North,
        PassingDirection::Left.target(PlayerPosition::North),
        resolved[0],
    );
    tracker.note_pass_selection(
        PlayerPosition::West,
        PlayerPosition::North,
        resolved[PlayerPosition::West.index()],
    );

    // Play 6 cards (1 complete trick + 2 cards of trick 2) so current-trick & history features fire.
    for _ in 0..6 {
        let trick = round.current_trick();
        let seat =
            PlayerPosition::from_index((trick.leader().index() + trick.plays().len()) & 3).unwrap();
        let legal = round.legal_cards(seat);
        let card = legal[0];
        let pre: Vec<(PlayerPosition, Card)> = round
            .current_trick()
            .plays()
            .iter()
            .map(|p| (p.position, p.card))
            .collect();
        let was_broken = round.hearts_broken();
        let out = round.play_card(seat, card).unwrap();
        tracker.note_card_played(seat, card);
        if let Some(ls) = pre.first().map(|p| p.1.suit)
            && card.suit != ls
        {
            tracker.note_void(seat, ls);
        }
        if let hearts_core::model::round::PlayOutcome::TrickCompleted { winner, penalties } = out {
            let mut full = pre;
            full.push((seat, card));
            tracker.note_trick_completion_with_pre_broken(
                &full,
                winner,
                penalties,
                round.hearts_broken(),
                was_broken,
            );
        }
    }

    let observer = PlayerPosition::North;
    let mut scores = ScoreBoard::new();
    scores.set_totals([35, 82, 20, 61]);

    // Construct a cloned round with East & South hidden hands swapped (different hidden distribution,
    // identical public state & observer hand & hand sizes).
    let mut swapped_hands = [
        round.hand(PlayerPosition::North).clone(),
        round.hand(PlayerPosition::East).clone(),
        round.hand(PlayerPosition::South).clone(),
        round.hand(PlayerPosition::West).clone(),
    ];
    // Swap equal-sized subset so hand sizes stay identical even mid-trick
    let e_cards = swapped_hands[1].cards().to_vec();
    let s_cards = swapped_hands[2].cards().to_vec();
    let n_swap = e_cards.len().min(s_cards.len());
    let mut new_e = s_cards[..n_swap].to_vec();
    new_e.extend_from_slice(&e_cards[n_swap..]);
    let mut new_s = e_cards[..n_swap].to_vec();
    new_s.extend_from_slice(&s_cards[n_swap..]);
    swapped_hands[1] = Hand::with_cards(new_e);
    swapped_hands[2] = Hand::with_cards(new_s);

    let round_swapped = RoundState::from_hands_with_state(
        swapped_hands,
        round.starting_player(),
        round.passing_direction(),
        RoundPhase::Playing,
        round.current_trick().clone(),
        round.trick_history().to_vec(),
        round.hearts_broken(),
    );

    let ctx_a = BotContext::new(
        observer,
        &round,
        scores,
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let ctx_b = BotContext::new(
        observer,
        &round_swapped,
        scores,
        PassingDirection::Left,
        &tracker,
        BotDifficulty::SearchLookahead,
    );

    let pf_a = extract_play_features(&PlayStateView::from_ctx(&ctx_a));
    let pf_b = extract_play_features(&PlayStateView::from_ctx(&ctx_b));
    assert_eq!(
        pf_a, pf_b,
        "PlayNet v2 features must be strictly invariant to hidden opponent hands"
    );
    // Match context features populated
    assert_eq!(pf_a[196], 1.0, "is_match_round must be 1.0");
    assert!(pf_a[198] > 0.0, "East bust pressure (82 > 70) must fire");
    assert_eq!(pf_a[203], 1.0, "South (rel 2, score 20) is sole leader");

    let bf_a = extract_belief_features(&ctx_a);
    let bf_b = extract_belief_features(&ctx_b);
    assert_eq!(
        bf_a, bf_b,
        "BeliefNet v2 features must be strictly invariant to hidden opponent hands"
    );
    // Current trick & pass_dir features populated
    assert!((bf_a[160] - 0.5).abs() < 1e-6, "trick_len = 2 -> 0.5");
    assert_eq!(bf_a[220], 1.0, "pass_dir Left one-hot");
}

#[test]
fn v2_belief_features_capture_current_trick_slough_and_duck() {
    // Trick 2: North leads K♣, East follows 5♣ (ducks under K♣), South sloughs 9♦ (off-suit).
    let mut cur = Trick::new(PlayerPosition::North);
    cur.play(PlayerPosition::North, Card::new(Rank::King, Suit::Clubs))
        .unwrap();
    cur.play(PlayerPosition::East, Card::new(Rank::Five, Suit::Clubs))
        .unwrap();
    cur.play(PlayerPosition::South, Card::new(Rank::Nine, Suit::Diamonds))
        .unwrap();

    let hands = [
        Hand::with_cards(vec![Card::new(Rank::Two, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Three, Suit::Hearts)]),
        Hand::with_cards(vec![Card::new(Rank::Four, Suit::Hearts)]),
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Hearts),
        ]),
    ];
    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Across,
        RoundPhase::Playing,
        cur,
        Vec::new(),
        false,
    );
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        PlayerPosition::West,
        &round,
        ScoreBoard::new(),
        PassingDirection::Across,
        &tracker,
        BotDifficulty::SearchLookahead,
    );
    let bf = extract_belief_features(&ctx);
    assert!((bf[160] - 0.75).abs() < 1e-6, "3 cards on trick");
    assert_eq!(bf[161], 1.0, "Clubs lead suit");
    assert_eq!(bf[171], 0.0, "clean trick");
    // West's opps: opp_0 = North (lead K♣), opp_1 = East (ducked 5♣), opp_2 = South (sloughed 9♦)
    assert_eq!(bf[172], 1.0, "North played on cur trick");
    assert_eq!(bf[172 + 16], 1.0, "East played on cur trick");
    assert_eq!(bf[172 + 16 + 7], 1.0, "East ducked under K♣");
    assert_eq!(bf[172 + 32], 1.0, "South played on cur trick");
    assert_eq!(bf[172 + 32 + 6], 1.0, "South sloughed off-suit 9♦");
    assert_eq!(bf[222], 1.0, "Across pass_dir one-hot");
}

#[test]
fn v2_networks_accuracy_and_latency_sanity() {
    // 1. Latency check (strict < 10 µs per eval in release, generous in debug)
    let pass_f = [0.2f32; PASS_IN];
    let play_f = [0.2f32; PLAY_IN];
    let belief_f = [0.2f32; BELIEF_IN];

    // Warm up OnceLocks
    let _ = pass_net().eval_features(&pass_f);
    let _ = play_net().eval_features(&play_f);
    let _ = belief_net().eval_features(&belief_f);

    let iters = if cfg!(debug_assertions) { 200 } else { 2000 };
    let t0 = std::time::Instant::now();
    let mut sink = 0.0f32;
    for _ in 0..iters {
        sink += play_net()
            .eval_features(std::hint::black_box(&play_f))
            .rem_pen_rel[0];
    }
    let play_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;
    std::hint::black_box(sink);
    if !cfg!(debug_assertions) {
        assert!(
            play_us < 10.0,
            "PlayNet v2 single-call latency must be < 10 us in release, got {play_us:.2} us"
        );
    }

    // 2. BeliefNet v2 beats uniform on Normal-opponent games (fixing Gen-2 domain gap!)
    let mut ce_nn = 0.0f64;
    let mut ce_unif = 0.0f64;
    let mut cards = 0usize;
    for seed in 88_000u64..88_012 {
        let dir = PassingDirection::CYCLE[(seed as usize) & 3];
        let ms = MatchState::with_seed_round_direction(seed, 1, dir, PlayerPosition::North);
        let mut ctrl = GameController::new_from_match_state(ms);
        ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);
        if dir.requires_selection() {
            let mut picks = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
            for s in PlayerPosition::LOOP {
                let ctx = ctrl.bot_context(s);
                let c = ctx.hand().cards();
                picks[s.index()] =
                    PassPlanner::choose(ctx.hand(), &ctx).unwrap_or([c[0], c[1], c[2]]);
            }
            for s in PlayerPosition::LOOP {
                let _ = ctrl.submit_pass(s, picks[s.index()]);
            }
            let _ = ctrl.resolve_passes();
        }
        for step in 0..44 {
            let seat = ctrl.expected_to_play();
            let legal = ctrl.legal_moves(seat);
            if legal.is_empty() {
                break;
            }
            let ctx = ctrl.bot_context(seat);
            if step >= 4 && step % 3 == 0 {
                let bev = belief_net().eval_ctx(&ctx);
                let obs_idx = seat.index();
                let opps = [
                    PlayerPosition::from_index((obs_idx + 1) & 3).unwrap(),
                    PlayerPosition::from_index((obs_idx + 2) & 3).unwrap(),
                    PlayerPosition::from_index((obs_idx + 3) & 3).unwrap(),
                ];
                let mut opp_voids = [0u8; 3];
                for (oi, &opp) in opps.iter().enumerate() {
                    for s in Suit::ALL {
                        if ctx.tracker.is_void(opp, s) {
                            opp_voids[oi] |= 1u8 << (s as u8);
                        }
                    }
                }
                for (oi, &opp) in opps.iter().enumerate() {
                    for &c in ctx.round.hand(opp).iter() {
                        if ctx.tracker.known_holder(seat, c).is_some() {
                            continue;
                        }
                        let bit = card_to_bit(c);
                        let sb = 1u8 << (bit / 13);
                        let voids = [
                            (opp_voids[0] & sb) != 0,
                            (opp_voids[1] & sb) != 0,
                            (opp_voids[2] & sb) != 0,
                        ];
                        let vc = voids.iter().filter(|&&v| !v).count();
                        if vc >= 2 && !voids[oi] {
                            let p = bev.card_probs(bit, voids);
                            ce_nn += -(p[oi].max(1e-7).ln()) as f64;
                            ce_unif += (vc as f64).ln();
                            cards += 1;
                        }
                    }
                }
            }
            let pick = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);
            ctrl.play(seat, pick).unwrap();
        }
    }
    assert!(cards > 500);
    assert!(
        ce_nn / (cards as f64) < ce_unif / (cards as f64) - 0.02,
        "BeliefNet v2 must clearly beat uniform on Normal-opponent games (nn={:.5} vs unif={:.5})",
        ce_nn / (cards as f64),
        ce_unif / (cards as f64)
    );
}
