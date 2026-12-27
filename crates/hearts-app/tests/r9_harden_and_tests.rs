use hearts_app::bot::nn_eval::{
    BELIEF_LAYER_DIMS, BeliefNet, MODEL_KIND_BELIEF, MODEL_KIND_PASS, MODEL_KIND_PLAY,
    NnFormatError, PASS_LAYER_DIMS, PLAY_LAYER_DIMS, PassNet, PlayNet, PlayStateView,
    QuantizedLayer, QuantizedMlp, WEIGHT_MAGIC, WEIGHT_VERSION, play_net,
};
use hearts_app::bot::{BotContext, BotDifficulty, PassPlanner, UnseenTracker};
use hearts_core::model::deck::Deck;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::round::RoundState;
use hearts_core::model::score::ScoreBoard;
use std::ffi::OsString;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVarGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, prev }
    }

    fn remove(key: &'static str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::remove_var(key);
        }
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

#[test]
fn quantized_mlp_from_bytes_rejects_extreme_scale_truncated_and_dim_overflow() {
    // 1. Extreme finite scale (1e38 * 127.0 -> Inf -> 0.0 * Inf = NaN in forward pass).
    let mut mlp = QuantizedMlp {
        kind: MODEL_KIND_PASS,
        layers: vec![QuantizedLayer {
            in_dim: 4,
            out_dim: 2,
            scales: vec![1e38_f32, 0.01],
            biases: vec![0.0, 0.0],
            weights: vec![0; 8],
        }],
    };
    let bytes_extreme_pos = mlp.to_bytes();
    assert_eq!(
        QuantizedMlp::from_bytes(&bytes_extreme_pos, MODEL_KIND_PASS, &[(4, 2)]).unwrap_err(),
        NnFormatError::NonFiniteFloat
    );

    // Negative extreme scale and boundary value (f32::MAX / 127.5 overflows at -128).
    mlp.layers[0].scales[0] = -1e38_f32;
    assert_eq!(
        QuantizedMlp::from_bytes(&mlp.to_bytes(), MODEL_KIND_PASS, &[(4, 2)]).unwrap_err(),
        NnFormatError::NonFiniteFloat
    );
    mlp.layers[0].scales[0] = f32::MAX / 127.5;
    assert_eq!(
        QuantizedMlp::from_bytes(&mlp.to_bytes(), MODEL_KIND_PASS, &[(4, 2)]).unwrap_err(),
        NnFormatError::NonFiniteFloat
    );

    // Crafted full PassNet bytes with a single 1e38 scale must be rejected by PassNet::from_bytes.
    let mut pass_q = QuantizedMlp::zeros(MODEL_KIND_PASS, &PASS_LAYER_DIMS);
    pass_q.layers[0].scales[0] = 1e38_f32;
    assert_eq!(
        PassNet::from_bytes(&pass_q.to_bytes()).unwrap_err(),
        NnFormatError::NonFiniteFloat
    );

    // 2. Truncated buffers at header, layer-dim, and payload boundaries.
    let valid_bytes = QuantizedMlp::zeros(MODEL_KIND_PASS, &[(4, 2)]).to_bytes();
    assert_eq!(
        QuantizedMlp::from_bytes(&valid_bytes[..4], MODEL_KIND_PASS, &[(4, 2)]).unwrap_err(),
        NnFormatError::TruncatedData
    );
    assert_eq!(
        QuantizedMlp::from_bytes(&valid_bytes[..10], MODEL_KIND_PASS, &[(4, 2)]).unwrap_err(),
        NnFormatError::TruncatedData
    );
    assert_eq!(
        QuantizedMlp::from_bytes(
            &valid_bytes[..valid_bytes.len() - 1],
            MODEL_KIND_PASS,
            &[(4, 2)]
        )
        .unwrap_err(),
        NnFormatError::TruncatedData
    );

    // 3. Huge dimension overflow case (u16::MAX x u16::MAX overflows 32-bit usize when adding
    //    scales + biases bytes; must return TruncatedData without arithmetic overflow/panic).
    let mut huge_header = Vec::with_capacity(12);
    huge_header.extend_from_slice(&WEIGHT_MAGIC);
    huge_header.extend_from_slice(&WEIGHT_VERSION.to_le_bytes());
    huge_header.push(MODEL_KIND_PASS);
    huge_header.push(1u8);
    huge_header.extend_from_slice(&u16::MAX.to_le_bytes());
    huge_header.extend_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(
        QuantizedMlp::from_bytes(
            &huge_header,
            MODEL_KIND_PASS,
            &[(u16::MAX as usize, u16::MAX as usize)]
        )
        .unwrap_err(),
        NnFormatError::TruncatedData
    );
}

#[test]
fn from_quantized_rejects_mismatched_slice_lengths_and_extreme_scales() {
    fn check_model<T>(
        kind: u8,
        dims: &[(usize, usize)],
        build: impl Fn(&QuantizedMlp) -> Result<T, NnFormatError>,
    ) {
        let base = QuantizedMlp::zeros(kind, dims);
        assert!(build(&base).is_ok(), "valid zero MLP must load");

        // Short scales
        let mut q = base.clone();
        q.layers[0].scales.pop();
        assert_eq!(build(&q).err(), Some(NnFormatError::TruncatedData));

        // Extra scales
        let mut q = base.clone();
        q.layers[0].scales.push(0.0);
        assert_eq!(build(&q).err(), Some(NnFormatError::TrailingData));

        // Short biases
        let mut q = base.clone();
        q.layers[0].biases.pop();
        assert_eq!(build(&q).err(), Some(NnFormatError::TruncatedData));

        // Extra biases
        let mut q = base.clone();
        q.layers[0].biases.push(0.0);
        assert_eq!(build(&q).err(), Some(NnFormatError::TrailingData));

        // Short weights
        let mut q = base.clone();
        q.layers[0].weights.pop();
        assert_eq!(build(&q).err(), Some(NnFormatError::TruncatedData));

        // Extra weights
        let mut q = base.clone();
        q.layers[0].weights.push(0);
        assert_eq!(build(&q).err(), Some(NnFormatError::TrailingData));

        // Extreme scale (1e38 * 127 -> Inf)
        let mut q = base.clone();
        q.layers[0].scales[0] = 1e38_f32;
        assert_eq!(build(&q).err(), Some(NnFormatError::NonFiniteFloat));

        // NaN / Inf scale
        let mut q = base.clone();
        q.layers[0].scales[0] = f32::NAN;
        assert_eq!(build(&q).err(), Some(NnFormatError::NonFiniteFloat));

        let mut q = base.clone();
        q.layers[0].scales[0] = f32::INFINITY;
        assert_eq!(build(&q).err(), Some(NnFormatError::NonFiniteFloat));

        // NaN / Inf bias
        let mut q = base.clone();
        q.layers[0].biases[0] = f32::NAN;
        assert_eq!(build(&q).err(), Some(NnFormatError::NonFiniteFloat));

        let mut q = base.clone();
        q.layers[0].biases[0] = f32::NEG_INFINITY;
        assert_eq!(build(&q).err(), Some(NnFormatError::NonFiniteFloat));
    }

    check_model(MODEL_KIND_PASS, &PASS_LAYER_DIMS, PassNet::from_quantized);
    check_model(MODEL_KIND_PLAY, &PLAY_LAYER_DIMS, PlayNet::from_quantized);
    check_model(
        MODEL_KIND_BELIEF,
        &BELIEF_LAYER_DIMS,
        BeliefNet::from_quantized,
    );
}

#[test]
fn play_state_view_after_completed_trick_zeros_lead_suit_and_win_rank() {
    let deck = Deck::shuffled_with_seed(42_009);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);

    // Complete trick 1 (4 cards) so current trick has trick_len == 0.
    for _ in 0..4 {
        let trick = round.current_trick();
        let seat =
            PlayerPosition::from_index((trick.leader().index() + trick.plays().len()) & 3).unwrap();
        let card = round.legal_cards(seat)[0];
        let _ = round.play_card(seat, card).unwrap();
        tracker.note_card_played(seat, card);
    }

    let leader = round.current_trick().leader();
    let ctx = BotContext::new(
        leader,
        &round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::FutureHard,
    );
    let view = PlayStateView::from_ctx(&ctx);
    assert_eq!(view.trick_len, 0);
    assert_eq!(view.trick_lead_suit, 0);
    assert_eq!(view.trick_win_rank, 0);

    let eval = play_net().eval_view(&view);
    assert!(eval.rem_pen_rel.iter().all(|v| v.is_finite()));
    assert!(eval.moon_prob_rel.iter().all(|v| v.is_finite()));
    assert!(eval.policy_logits.iter().all(|v| v.is_finite()));
}

#[test]
fn mdh_nn_pass_weight_extreme_env_clamps_cleanly_without_saturation() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");

    let deck = Deck::shuffled_with_seed(77_001);
    let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let seat = PlayerPosition::North;
    let hand = round.hand(seat);

    for diff in [BotDifficulty::NormalHeuristic, BotDifficulty::FutureHard] {
        let ctx = BotContext::new(
            seat,
            &round,
            ScoreBoard::new(),
            PassingDirection::Left,
            &tracker,
            diff,
        );

        let (pick_extreme, cands_extreme) = {
            let _w = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "1e30");
            (
                PassPlanner::choose(hand, &ctx),
                PassPlanner::pimc_candidates(hand, &ctx),
            )
        };
        let (pick_clamped, cands_clamped) = {
            let _w = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "10.0");
            (
                PassPlanner::choose(hand, &ctx),
                PassPlanner::pimc_candidates(hand, &ctx),
            )
        };

        assert!(pick_extreme.is_some(), "1e30 must produce a valid pass");
        assert_eq!(
            pick_extreme, pick_clamped,
            "MDH_NN_PASS_WEIGHT=1e30 must clamp identically to 10.0 for {diff:?}"
        );
        assert_eq!(
            cands_extreme, cands_clamped,
            "PIMC candidate pool/scores under 1e30 must match 10.0 for {diff:?}"
        );
        for &(_, score) in &cands_extreme {
            assert_ne!(
                score,
                i32::MAX,
                "candidate score must not saturate i32::MAX"
            );
            assert_ne!(
                score,
                i32::MIN,
                "candidate score must not saturate i32::MIN"
            );
        }
    }

    // Invalid values (NaN, negative) must cleanly fall back to default weight.
    let ctx = BotContext::new(
        seat,
        &round,
        ScoreBoard::new(),
        PassingDirection::Left,
        &tracker,
        BotDifficulty::NormalHeuristic,
    );
    let pick_default = {
        let _w = EnvVarGuard::remove("MDH_NN_PASS_WEIGHT");
        PassPlanner::choose(hand, &ctx)
    };
    let pick_nan = {
        let _w = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "NaN");
        PassPlanner::choose(hand, &ctx)
    };
    let pick_neg = {
        let _w = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "-5.0");
        PassPlanner::choose(hand, &ctx)
    };
    assert_eq!(pick_nan, pick_default);
    assert_eq!(pick_neg, pick_default);
}
