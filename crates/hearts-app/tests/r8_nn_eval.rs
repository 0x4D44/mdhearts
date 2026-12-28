use hearts_app::bot::nn_eval::{
    BELIEF_IN, BELIEF_LAYER_DIMS, BELIEF_OUT, EMBEDDED_BELIEF_WEIGHTS, EMBEDDED_PASS_WEIGHTS,
    EMBEDDED_PLAY_WEIGHTS, MODEL_KIND_BELIEF, MODEL_KIND_PASS, MODEL_KIND_PLAY, NnFormatError,
    PASS_IN, PASS_LAYER_DIMS, PLAY_IN, PLAY_LAYER_DIMS, PassNet, PlayNet, PlayStateView,
    QuantizedLayer, QuantizedMlp, belief_net, card_to_bit, extract_belief_features,
    extract_pass_features, extract_play_features, hand_to_mask, pass_net, play_net,
};
use hearts_app::bot::{BotContext, BotDifficulty, PassPlanner, PlayPlanner, UnseenTracker};
use hearts_app::controller::GameController;
use hearts_core::game::match_state::MatchState;
use hearts_core::model::card::Card;
use hearts_core::model::deck::Deck;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;

fn mask_of(cards: &[(Rank, Suit)]) -> u64 {
    let mut m = 0u64;
    for &(r, s) in cards {
        m |= 1u64 << card_to_bit(Card::new(r, s));
    }
    m
}

#[test]
fn embedded_weights_valid_compact_and_trained() {
    let total_bytes =
        EMBEDDED_PASS_WEIGHTS.len() + EMBEDDED_PLAY_WEIGHTS.len() + EMBEDDED_BELIEF_WEIGHTS.len();
    assert!(
        total_bytes <= 175_000,
        "total embedded int8 weights must stay <= 175 KB, got {total_bytes} bytes"
    );

    let qp =
        QuantizedMlp::from_bytes(EMBEDDED_PASS_WEIGHTS, MODEL_KIND_PASS, &PASS_LAYER_DIMS).unwrap();
    let qpl =
        QuantizedMlp::from_bytes(EMBEDDED_PLAY_WEIGHTS, MODEL_KIND_PLAY, &PLAY_LAYER_DIMS).unwrap();
    let qb = QuantizedMlp::from_bytes(
        EMBEDDED_BELIEF_WEIGHTS,
        MODEL_KIND_BELIEF,
        &BELIEF_LAYER_DIMS,
    )
    .unwrap();

    // Ensure embedded Gen-1 weights are genuinely trained (non-zero scales and weights).
    for (name, mlp) in [("PassNet", &qp), ("PlayNet", &qpl), ("BeliefNet", &qb)] {
        let nonzero_w = mlp
            .layers
            .iter()
            .flat_map(|l| l.weights.iter())
            .filter(|&&w| w != 0)
            .count();
        assert!(
            nonzero_w > 1000,
            "{name} embedded weights appear untrained (nonzero={nonzero_w})"
        );
    }

    // Singleton accessors load without panicking.
    let _ = pass_net();
    let _ = play_net();
    let _ = belief_net();
}

#[test]
fn format_parser_rejects_corrupted_inputs() {
    assert_eq!(
        PassNet::from_bytes(&[]).unwrap_err(),
        NnFormatError::TruncatedData
    );
    let mut bad_magic = EMBEDDED_PASS_WEIGHTS.to_vec();
    bad_magic[0] = b'X';
    assert_eq!(
        PassNet::from_bytes(&bad_magic).unwrap_err(),
        NnFormatError::BadMagic
    );

    let mut bad_ver = EMBEDDED_PASS_WEIGHTS.to_vec();
    bad_ver[4] = 99;
    assert!(matches!(
        PassNet::from_bytes(&bad_ver),
        Err(NnFormatError::UnsupportedVersion(99))
    ));

    // Wrong model kind
    assert!(matches!(
        PlayNet::from_bytes(EMBEDDED_PASS_WEIGHTS),
        Err(NnFormatError::UnexpectedKind { .. })
    ));

    // Truncated & trailing bytes
    assert_eq!(
        PassNet::from_bytes(&EMBEDDED_PASS_WEIGHTS[..EMBEDDED_PASS_WEIGHTS.len() - 1]).unwrap_err(),
        NnFormatError::TruncatedData
    );
    let mut extra = EMBEDDED_PASS_WEIGHTS.to_vec();
    extra.push(0);
    assert_eq!(
        PassNet::from_bytes(&extra).unwrap_err(),
        NnFormatError::TrailingData
    );

    // Non-finite scale
    let mut nan_scale = EMBEDDED_PASS_WEIGHTS.to_vec();
    let nan_bytes = f32::NAN.to_le_bytes();
    nan_scale[12..16].copy_from_slice(&nan_bytes);
    assert_eq!(
        PassNet::from_bytes(&nan_scale).unwrap_err(),
        NnFormatError::NonFiniteFloat
    );
}

#[test]
fn quantization_inference_parity_against_f32_reference() {
    fn f32_forward_3(layers: &[(&[f32], &[f32], usize, usize)], input: &[f32]) -> Vec<f32> {
        let mut cur = input.to_vec();
        for (li, &(w, b, in_d, out_d)) in layers.iter().enumerate() {
            let mut next = vec![0.0f32; out_d];
            let relu = li + 1 < layers.len();
            for o in 0..out_d {
                let mut acc = b[o];
                for i in 0..in_d {
                    acc += cur[i] * w[o * in_d + i];
                }
                next[o] = if relu && acc < 0.0 { 0.0 } else { acc };
            }
            cur = next;
        }
        cur
    }

    let mut state: u64 = 0xCAFE_BABE_1337_0001;
    let mut next_f = |scale: f32| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (((state >> 33) as f32) / (u32::MAX as f32) - 0.5) * 2.0 * scale
    };

    let mut raw_w: Vec<Vec<f32>> = Vec::new();
    let mut raw_b: Vec<Vec<f32>> = Vec::new();
    let mut q_layers: Vec<QuantizedLayer> = Vec::new();

    for &(in_d, out_d) in &PASS_LAYER_DIMS {
        let s = (2.0 / in_d as f32).sqrt() * 0.5;
        let w: Vec<f32> = (0..in_d * out_d).map(|_| next_f(s)).collect();
        let b: Vec<f32> = (0..out_d).map(|_| next_f(0.1)).collect();
        q_layers.push(QuantizedLayer::quantize_from_f32(in_d, out_d, &w, &b));
        raw_w.push(w);
        raw_b.push(b);
    }

    let q_mlp = QuantizedMlp {
        kind: MODEL_KIND_PASS,
        layers: q_layers,
    };
    let bytes = q_mlp.to_bytes();
    let net = PassNet::from_bytes(&bytes).unwrap();

    let layer_refs: Vec<(&[f32], &[f32], usize, usize)> = PASS_LAYER_DIMS
        .iter()
        .enumerate()
        .map(|(i, &(in_d, out_d))| (raw_w[i].as_slice(), raw_b[i].as_slice(), in_d, out_d))
        .collect();

    let mut max_err = 0.0f32;
    for trial in 0..32 {
        let mut inp = [0.0f32; PASS_IN];
        for slot in &mut inp {
            *slot = if next_f(1.0) > 0.4 { 1.0 } else { 0.0 };
        }
        inp[108] = (trial as f32) / 32.0;

        let ref_out = f32_forward_3(&layer_refs, &inp);
        let q_out = net.eval_raw(&inp);
        for i in 0..4 {
            let err = (ref_out[i] - q_out[i]).abs();
            max_err = max_err.max(err);
        }
    }
    assert!(
        max_err < 0.03,
        "quantized PassNet output diverged too far from f32 reference: max_err={max_err}"
    );
}

#[test]
fn non_peeking_invariance_under_hidden_hand_and_pass_permutations() {
    let seed = 910_123u64;
    let dir = PassingDirection::Left;
    let deck = Deck::shuffled_with_seed(seed);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, dir);

    // Deterministic passes for all 4 seats.
    let mut passes = [[Card::new(Rank::Two, Suit::Clubs); 3]; 4];
    for seat in PlayerPosition::LOOP {
        let cards = round.hand(seat).cards();
        passes[seat.index()] = [cards[0], cards[1], cards[2]];
        round.submit_pass(seat, passes[seat.index()]).unwrap();
    }
    round.resolve_passes().unwrap();

    let observer = PlayerPosition::South;
    let pass_source = PlayerPosition::LOOP
        .iter()
        .copied()
        .find(|&s| dir.target(s) == observer)
        .unwrap();

    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    for seat in PlayerPosition::LOOP {
        tracker.note_pass_selection(seat, dir.target(seat), passes[seat.index()]);
    }

    let ctx_a = BotContext::new(
        observer,
        &round,
        ScoreBoard::new(),
        dir,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let play_f_a = extract_play_features(&PlayStateView::from_ctx(&ctx_a));
    let play_ev_a = play_net().eval_ctx(&ctx_a);
    let belief_f_a = extract_belief_features(&ctx_a);
    let belief_ev_a = belief_net().eval_ctx(&ctx_a);

    // Construct round_b where:
    // 1. Two hidden opponents swap their entire hands (observer's hand unchanged, sizes unchanged).
    // 2. Hidden opponent-to-opponent passes in `resolved_passes` are replaced with dummy cards,
    //    leaving ONLY observer's outgoing pass and pass_source's incoming pass intact.
    let mut hands_b = [
        round.hand(PlayerPosition::North).clone(),
        round.hand(PlayerPosition::East).clone(),
        round.hand(PlayerPosition::South).clone(),
        round.hand(PlayerPosition::West).clone(),
    ];
    let opp1 = observer.next().index();
    let opp2 = observer.opposite().index();
    hands_b.swap(opp1, opp2);

    let mut round_b =
        RoundState::from_hands(hands_b, round.starting_player(), dir, RoundPhase::Playing);
    let mut mutated_passes = passes;
    for seat in PlayerPosition::LOOP {
        if seat != observer && seat != pass_source {
            mutated_passes[seat.index()] = [
                Card::new(Rank::Ace, Suit::Hearts),
                Card::new(Rank::King, Suit::Hearts),
                Card::new(Rank::Queen, Suit::Hearts),
            ];
        }
    }
    round_b.set_resolved_passes(Some(mutated_passes));

    let ctx_b = BotContext::new(
        observer,
        &round_b,
        ScoreBoard::new(),
        dir,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let play_f_b = extract_play_features(&PlayStateView::from_ctx(&ctx_b));
    let play_ev_b = play_net().eval_ctx(&ctx_b);
    let belief_f_b = extract_belief_features(&ctx_b);
    let belief_ev_b = belief_net().eval_ctx(&ctx_b);

    assert_eq!(play_f_a, play_f_b, "PlayNet leaked hidden opponent cards");
    assert_eq!(play_ev_a.rem_pen_rel, play_ev_b.rem_pen_rel);
    assert_eq!(play_ev_a.policy_logits, play_ev_b.policy_logits);

    assert_eq!(
        belief_f_a, belief_f_b,
        "BeliefNet leaked hidden opponent cards or opponent-to-opponent passes"
    );
    assert_eq!(belief_ev_a.logits, belief_ev_b.logits);
}

#[test]
fn finite_outputs_and_probability_axioms_across_full_rounds() {
    for r in 0..12usize {
        let seed = 910_000 + r as u64;
        let dir = PassingDirection::CYCLE[r & 3];
        let mut ms = MatchState::with_seed_round_direction(seed, 1, dir, PlayerPosition::North);
        ms.set_pre_round_scores([r as u32 * 5, 20, 45, 78]);
        let mut ctrl = GameController::new_from_match_state(ms);
        ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);

        if dir.requires_selection() {
            for seat in PlayerPosition::LOOP {
                let ctx = ctrl.bot_context(seat);
                let hand = ctx.hand();
                let pick = PassPlanner::choose(hand, &ctx).unwrap();
                let full_m = hand_to_mask(hand);
                let pass_m = (1u64 << card_to_bit(pick[0]))
                    | (1u64 << card_to_bit(pick[1]))
                    | (1u64 << card_to_bit(pick[2]));
                let pe = pass_net().eval(full_m & !pass_m, pass_m, dir, [0, 20, 45, 78]);
                assert!(
                    pe.expected_pen_self.is_finite()
                        && (0.0..=26.0).contains(&pe.expected_pen_self)
                );
                assert!(
                    pe.expected_pen_target.is_finite()
                        && (0.0..=26.0).contains(&pe.expected_pen_target)
                );
                assert!(pe.p_moon_self.is_finite() && (0.0..=1.0).contains(&pe.p_moon_self));
                assert!(pe.p_moon_target.is_finite() && (0.0..=1.0).contains(&pe.p_moon_target));
                ctrl.submit_pass(seat, pick).unwrap();
            }
            ctrl.resolve_passes().unwrap();
        }

        for _ in 0..52 {
            let seat = ctrl.expected_to_play();
            let legal = ctrl.legal_moves(seat);
            if legal.is_empty() {
                break;
            }
            let mut legal_mask = 0u64;
            for &c in &legal {
                legal_mask |= 1u64 << card_to_bit(c);
            }
            let ctx = ctrl.bot_context(seat);

            // Check PlayNet
            let pev = play_net().eval_ctx(&ctx);
            for i in 0..4 {
                assert!(
                    pev.rem_pen_rel[i].is_finite() && (0.0..=26.0).contains(&pev.rem_pen_rel[i])
                );
                assert!(
                    pev.moon_prob_rel[i].is_finite() && (0.0..=1.0).contains(&pev.moon_prob_rel[i])
                );
            }
            for &l in &pev.policy_logits {
                assert!(l.is_finite());
            }
            let probs = pev.policy_probs(legal_mask);
            let mut p_sum = 0.0f32;
            for (bit, &p) in probs.iter().enumerate() {
                assert!(p.is_finite() && p >= 0.0);
                if (legal_mask & (1u64 << bit)) == 0 {
                    assert_eq!(p, 0.0, "illegal bit {bit} received non-zero policy prob");
                }
                p_sum += p;
            }
            assert!((p_sum - 1.0).abs() < 1e-4, "policy probs sum={p_sum}");
            let best_bit = pev.best_legal_bit(legal_mask).unwrap();
            assert_ne!(legal_mask & (1u64 << best_bit), 0);

            // Check BeliefNet
            let bev = belief_net().eval_ctx(&ctx);
            for row in &bev.logits {
                for &v in row {
                    assert!(v.is_finite());
                }
            }
            let opp_seats = [seat.next(), seat.opposite(), seat.previous()];
            let mut opp_voids = [0u8; 3];
            for (oi, &opp) in opp_seats.iter().enumerate() {
                for suit in Suit::ALL {
                    if ctx.tracker.is_void(opp, suit) {
                        opp_voids[oi] |= 1u8 << (suit as u8);
                    }
                }
            }
            let mut opp_unseen = 0u64;
            for &opp in &opp_seats {
                opp_unseen |= hand_to_mask(ctx.round.hand(opp));
            }
            let mprobs = bev.masked_probs(opp_unseen, opp_voids);
            let mlog = bev.masked_log_probs(opp_unseen, opp_voids);
            for bit in 0..52usize {
                if (opp_unseen & (1u64 << bit)) == 0 {
                    for o in 0..3 {
                        assert_eq!(mprobs[o][bit], 0.0);
                        assert!(mlog[o][bit].is_infinite() && mlog[o][bit].is_sign_negative());
                    }
                } else {
                    let sbit = 1u8 << (bit / 13);
                    let mut sum = 0.0f32;
                    for o in 0..3 {
                        if (opp_voids[o] & sbit) != 0 {
                            assert_eq!(mprobs[o][bit], 0.0);
                        }
                        sum += mprobs[o][bit];
                    }
                    assert!((sum - 1.0).abs() < 1e-4, "belief probs sum={sum}");
                }
            }

            let chosen = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);
            ctrl.play(seat, chosen).unwrap();
        }
    }
}

#[test]
fn pass_net_prefers_safe_qs_shed_and_detects_moon_hand() {
    let hand_13 = [
        (Rank::Ace, Suit::Spades),
        (Rank::King, Suit::Spades),
        (Rank::Queen, Suit::Spades),
        (Rank::Two, Suit::Spades),
        (Rank::Three, Suit::Spades),
        (Rank::Two, Suit::Clubs),
        (Rank::Three, Suit::Clubs),
        (Rank::Four, Suit::Clubs),
        (Rank::Two, Suit::Diamonds),
        (Rank::Three, Suit::Diamonds),
        (Rank::Four, Suit::Diamonds),
        (Rank::Two, Suit::Hearts),
        (Rank::Three, Suit::Hearts),
    ];
    let full = mask_of(&hand_13);

    // Good pass: shed A♠, K♠, Q♠!
    let good_pass = mask_of(&[
        (Rank::Ace, Suit::Spades),
        (Rank::King, Suit::Spades),
        (Rank::Queen, Suit::Spades),
    ]);
    // Terrible pass: shed our ONLY spade guards 2♠, 3♠ + 2♣, keeping naked A♠ K♠ Q♠!
    let bad_pass = mask_of(&[
        (Rank::Two, Suit::Spades),
        (Rank::Three, Suit::Spades),
        (Rank::Two, Suit::Clubs),
    ]);

    let ev_good = pass_net().eval(full & !good_pass, good_pass, PassingDirection::Left, [0; 4]);
    let ev_bad = pass_net().eval(full & !bad_pass, bad_pass, PassingDirection::Left, [0; 4]);

    // Verify extract_pass_features encodes kept/passed Q♠, direction, and void flags accurately.
    let f_good = extract_pass_features(
        full & !good_pass,
        good_pass,
        PassingDirection::Left,
        [10, 20, 30, 40],
    );
    assert_eq!(f_good[104], 1.0, "Left direction one-hot");
    assert_eq!(f_good[120], 0.0, "kept_qs should be 0");
    assert_eq!(f_good[121], 1.0, "passed_qs should be 1");
    assert!((f_good[108] - 0.10).abs() < 1e-6);
    assert!(
        ev_good.expected_pen_self + 1.0 < ev_bad.expected_pen_self,
        "PassNet should strongly prefer shedding A/K/Q♠ (good={:.2}) over keeping naked A/K/Q♠ (bad={:.2})",
        ev_good.expected_pen_self,
        ev_bad.expected_pen_self
    );

    // Monster moon hand vs weak low hand.
    let moon_keep = mask_of(&[
        (Rank::Ace, Suit::Hearts),
        (Rank::King, Suit::Hearts),
        (Rank::Queen, Suit::Hearts),
        (Rank::Jack, Suit::Hearts),
        (Rank::Ten, Suit::Hearts),
        (Rank::Nine, Suit::Hearts),
        (Rank::Ace, Suit::Spades),
        (Rank::King, Suit::Spades),
        (Rank::Queen, Suit::Spades),
        (Rank::Ace, Suit::Clubs),
    ]);
    let moon_pass = mask_of(&[
        (Rank::Two, Suit::Diamonds),
        (Rank::Three, Suit::Diamonds),
        (Rank::Four, Suit::Diamonds),
    ]);
    let ev_moon = pass_net().eval(moon_keep, moon_pass, PassingDirection::Left, [0; 4]);
    assert!(
        ev_moon.p_moon_self > ev_good.p_moon_self * 3.0,
        "PassNet should predict much higher p_moon_self on monster moon hand ({:.4}) than ducking hand ({:.4})",
        ev_moon.p_moon_self,
        ev_good.p_moon_self
    );
}

#[test]
fn held_out_play_and_belief_accuracy_beat_baselines() {
    // Disjoint held-out seeds 911_000..911_040 (disjoint from train 500k.. and eval 17k..23k).
    let mut pol_top1 = 0usize;
    let mut pol_total = 0usize;
    let mut rand_exp_top1 = 0.0f64;

    let mut val_abs_err = 0.0f64;
    let mut val_baseline_abs_err = 0.0f64;
    let mut val_total = 0usize;

    let mut belief_ce_nn = 0.0f64;
    let mut belief_ce_unif = 0.0f64;
    let mut belief_cards = 0usize;

    for r in 0..40usize {
        let seed = 911_000 + r as u64;
        let dir = PassingDirection::CYCLE[r & 3];
        let ms = MatchState::with_seed_round_direction(seed, 1, dir, PlayerPosition::North);
        let mut ctrl = GameController::new_from_match_state(ms);
        ctrl.set_bot_difficulty(BotDifficulty::NormalHeuristic);

        if dir.requires_selection() {
            for seat in PlayerPosition::LOOP {
                let ctx = ctrl.bot_context(seat);
                let pick = PassPlanner::choose(ctx.hand(), &ctx).unwrap();
                ctrl.submit_pass(seat, pick).unwrap();
            }
            ctrl.resolve_passes().unwrap();
        }

        let mut recorded_val: Vec<(usize, u8, f32, u8)> = Vec::new();
        for step in 0..52usize {
            let seat = ctrl.expected_to_play();
            let legal = ctrl.legal_moves(seat);
            if legal.is_empty() {
                break;
            }
            let mut legal_mask = 0u64;
            for &c in &legal {
                legal_mask |= 1u64 << card_to_bit(c);
            }
            let ctx = ctrl.bot_context(seat);
            let chosen = PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0]);

            if step < 48 {
                let pev = play_net().eval_ctx(&ctx);
                if legal.len() >= 2 {
                    let pred_bit = pev.best_legal_bit(legal_mask).unwrap();
                    if pred_bit == card_to_bit(chosen) {
                        pol_top1 += 1;
                    }
                    rand_exp_top1 += 1.0 / legal.len() as f64;
                    pol_total += 1;
                }
                let pen_before = ctx.round.penalty_totals();
                let rem_total = 26u8.saturating_sub(pen_before.iter().sum::<u8>());
                recorded_val.push((
                    seat.index(),
                    pen_before[seat.index()],
                    pev.rem_pen_rel[0],
                    rem_total,
                ));
            }

            if (4..44).contains(&step) && step % 3 == 0 {
                let bev = belief_net().eval_ctx(&ctx);
                let opp_seats = [seat.next(), seat.opposite(), seat.previous()];
                let mut opp_voids = [0u8; 3];
                for (oi, &opp) in opp_seats.iter().enumerate() {
                    for suit in Suit::ALL {
                        if ctx.tracker.is_void(opp, suit) {
                            opp_voids[oi] |= 1u8 << (suit as u8);
                        }
                    }
                }
                for (oi, &opp) in opp_seats.iter().enumerate() {
                    for &c in ctx.round.hand(opp).iter() {
                        if ctx.tracker.known_holder(seat, c).is_some() {
                            continue;
                        }
                        let bit = card_to_bit(c);
                        let sbit = 1u8 << (bit / 13);
                        let voids = [
                            (opp_voids[0] & sbit) != 0,
                            (opp_voids[1] & sbit) != 0,
                            (opp_voids[2] & sbit) != 0,
                        ];
                        let valid_cnt = voids.iter().filter(|&&v| !v).count();
                        if valid_cnt >= 2 && !voids[oi] {
                            let p = bev.card_probs(bit, voids);
                            belief_ce_nn += -(p[oi].max(1e-7).ln()) as f64;
                            belief_ce_unif += (valid_cnt as f64).ln();
                            belief_cards += 1;
                        }
                    }
                }
            }

            ctrl.play(seat, chosen).unwrap();
        }

        let final_raw = ctrl
            .bot_context(PlayerPosition::North)
            .round
            .penalty_totals();
        for (seat_idx, pen_before, pred_rem, rem_total) in recorded_val {
            let actual_rem = final_raw[seat_idx].saturating_sub(pen_before) as f64;
            val_abs_err += (pred_rem as f64 - actual_rem).abs();
            val_baseline_abs_err += (rem_total as f64 * 0.25 - actual_rem).abs();
            val_total += 1;
        }
    }

    let pol_acc = pol_top1 as f64 / pol_total.max(1) as f64;
    let rand_acc = rand_exp_top1 / pol_total.max(1) as f64;
    assert!(
        pol_acc > rand_acc + 0.25,
        "PlayNet top-1 policy acc ({:.1}%) should substantially exceed random ({:.1}%)",
        pol_acc * 100.0,
        rand_acc * 100.0
    );

    let nn_mae = val_abs_err / val_total.max(1) as f64;
    let base_mae = val_baseline_abs_err / val_total.max(1) as f64;
    assert!(
        nn_mae < base_mae * 0.90,
        "PlayNet rem_pen MAE ({nn_mae:.3}) should beat naive equal-split baseline ({base_mae:.3})"
    );

    let nn_ce = belief_ce_nn / belief_cards.max(1) as f64;
    let unif_ce = belief_ce_unif / belief_cards.max(1) as f64;
    assert!(
        nn_ce < unif_ce - 0.005,
        "BeliefNet CE ({nn_ce:.5}) must beat uniform baseline ({unif_ce:.5})"
    );
}

#[test]
fn single_call_inference_smoke_and_latency_guard() {
    let pass_f = [0.1f32; PASS_IN];
    let play_f = [0.1f32; PLAY_IN];
    let belief_f = [0.1f32; BELIEF_IN];

    // Warm up lazy OnceLock weight decoding and caches before timing.
    let _ = pass_net().eval_features(std::hint::black_box(&pass_f));
    let _ = play_net().eval_features(std::hint::black_box(&play_f));
    let _ = belief_net().eval_features(std::hint::black_box(&belief_f));

    let iters = 200usize;
    let t0 = std::time::Instant::now();
    let mut acc = 0.0f32;
    for _ in 0..iters {
        let pe = pass_net().eval_features(std::hint::black_box(&pass_f));
        let ple = play_net().eval_features(std::hint::black_box(&play_f));
        let be = belief_net().eval_features(std::hint::black_box(&belief_f));
        acc += pe.expected_pen_self + ple.rem_pen_rel[0] + be.logits[0][0];
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!(acc.is_finite());
    // Unoptimized debug builds on loaded 2-vCPU CI runners can run much slower than local
    // workstations; keep a tighter guard in release builds while preventing CI flakes in debug.
    let max_ms = if cfg!(debug_assertions) {
        10_000.0
    } else {
        500.0
    };
    assert!(
        elapsed_ms < max_ms,
        "inference unexpectedly slow: {iters} combined evals took {elapsed_ms:.1} ms (limit {max_ms:.0} ms)"
    );

    // Ensure BELIEF_OUT constant matches 3 * 52.
    assert_eq!(BELIEF_OUT, 3 * 52);
}
