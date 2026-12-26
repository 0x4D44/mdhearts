//! Multi-threaded pure-Rust self-play dataset generator and AdamW + QAT trainer
//! for MDHearts neural evaluators (`PassNet`, `PlayNet`, `BeliefNet`).
//!
//! Run in release mode (always under `nice -n 19` on FLUX):
//! ```text
//! nice -n 19 cargo run --release -p hearts-app --example nn_trainer -- \
//!     --threads 12 --rounds 20000 --val-rounds 2000 --difficulty mixed \
//!     --out-dir crates/hearts-app/src/bot/weights
//! ```

use hearts_app::bot::nn_eval::{
    BELIEF_IN, BELIEF_LAYER_DIMS, BELIEF_OUT, BeliefNet, MODEL_KIND_BELIEF, MODEL_KIND_PASS,
    MODEL_KIND_PLAY, PASS_IN, PASS_LAYER_DIMS, PASS_OUT, PLAY_IN, PLAY_LAYER_DIMS, PLAY_OUT,
    PassNet, PlayNet, PlayStateView, QuantizedLayer, QuantizedMlp, belief_net, card_to_bit,
    extract_belief_features, extract_pass_features, extract_play_features, hand_to_mask, pass_net,
    play_net, relative_scores, sigmoid,
};
use hearts_app::bot::{BotDifficulty, PassPlanner, PlayPlannerHard};
use hearts_app::controller::GameController;
use hearts_core::game::match_state::MatchState;
use hearts_core::model::card::Card;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::round::RoundPhase;
use rand::rngs::SmallRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

// ============================================================================
// CLI Configuration
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DifficultyMix {
    Hard,
    Search,
    Mixed, // 75% FutureHard + 25% SearchLookahead
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrainTarget {
    All,
    Pass,
    Play,
    Belief,
}

#[derive(Debug, Clone)]
struct Config {
    threads: usize,
    rounds: usize,
    val_rounds: usize,
    seed_start: u64,
    val_seed_start: u64,
    difficulty: DifficultyMix,
    epochs_pass: usize,
    epochs_play: usize,
    epochs_belief: usize,
    qat_epochs: usize,
    batch_size: usize,
    lr: f32,
    wd: f32,
    out_dir: PathBuf,
    only: TrainTarget,
    search_pct: usize,
    benchmark_only: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            threads: 12,
            rounds: 20_000,
            val_rounds: 2_000,
            seed_start: 500_000,
            val_seed_start: 900_000,
            difficulty: DifficultyMix::Mixed,
            epochs_pass: 35,
            epochs_play: 28,
            epochs_belief: 25,
            qat_epochs: 4,
            batch_size: 512,
            lr: 2.0e-3,
            wd: 1.0e-4,
            out_dir: PathBuf::from("crates/hearts-app/src/bot/weights"),
            only: TrainTarget::All,
            search_pct: 25,
            benchmark_only: false,
        }
    }
}

fn parse_args() -> Config {
    let mut cfg = Config::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--threads" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.threads = v;
                }
            }
            "--rounds" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.rounds = v;
                }
            }
            "--val-rounds" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.val_rounds = v;
                }
            }
            "--seed-start" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.seed_start = v;
                }
            }
            "--val-seed-start" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.val_seed_start = v;
                }
            }
            "--difficulty" => {
                if let Some(v) = args.next() {
                    cfg.difficulty = match v.to_ascii_lowercase().as_str() {
                        "hard" => DifficultyMix::Hard,
                        "search" => DifficultyMix::Search,
                        "mixed" => DifficultyMix::Mixed,
                        other => panic!("unknown --difficulty: {other}"),
                    };
                }
            }
            "--search-pct" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.search_pct = v;
                }
            }
            "--epochs" => {
                if let Some(v) = args.next().and_then(|s| s.parse::<usize>().ok()) {
                    cfg.epochs_pass = v;
                    cfg.epochs_play = v;
                    cfg.epochs_belief = v;
                }
            }
            "--epochs-pass" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.epochs_pass = v;
                }
            }
            "--epochs-play" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.epochs_play = v;
                }
            }
            "--epochs-belief" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.epochs_belief = v;
                }
            }
            "--qat-epochs" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.qat_epochs = v;
                }
            }
            "--batch-size" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.batch_size = v;
                }
            }
            "--lr" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.lr = v;
                }
            }
            "--wd" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.wd = v;
                }
            }
            "--out-dir" => {
                if let Some(v) = args.next() {
                    cfg.out_dir = PathBuf::from(v);
                }
            }
            "--only" => {
                if let Some(v) = args.next() {
                    cfg.only = match v.to_ascii_lowercase().as_str() {
                        "all" => TrainTarget::All,
                        "pass" => TrainTarget::Pass,
                        "play" => TrainTarget::Play,
                        "belief" => TrainTarget::Belief,
                        other => panic!("unknown --only: {other}"),
                    };
                }
            }
            "--benchmark-only" => {
                cfg.benchmark_only = true;
            }
            other => {
                eprintln!("Warning: ignoring unknown flag {other}");
            }
        }
    }
    cfg.threads = cfg.threads.max(1);
    cfg
}

fn verify_seed_hygiene(cfg: &Config) {
    let eval_lo = 17_000u64;
    let eval_hi = 22_999u64;
    let tr_lo = cfg.seed_start;
    let tr_hi = cfg.seed_start.saturating_add(cfg.rounds as u64);
    let va_lo = cfg.val_seed_start;
    let va_hi = cfg.val_seed_start.saturating_add(cfg.val_rounds as u64);

    assert!(
        tr_hi <= eval_lo || tr_lo > eval_hi,
        "SEED HYGIENE VIOLATION: train seeds [{tr_lo}, {tr_hi}) overlap eval seeds [{eval_lo}, {eval_hi}]"
    );
    assert!(
        va_hi <= eval_lo || va_lo > eval_hi,
        "SEED HYGIENE VIOLATION: val seeds [{va_lo}, {va_hi}) overlap eval seeds [{eval_lo}, {eval_hi}]"
    );
    assert!(
        tr_hi <= va_lo || va_hi <= tr_lo,
        "SEED HYGIENE VIOLATION: train [{tr_lo}, {tr_hi}) and val [{va_lo}, {va_hi}) overlap"
    );
}

// ============================================================================
// Compact Self-Play Samples
// ============================================================================

#[derive(Clone, Copy)]
struct PassSample {
    rem10_mask: u64,
    pass3_mask: u64,
    dir: PassingDirection,
    rel_scores: [u32; 4],
    eff_pen_self: u8,
    eff_pen_target: u8,
    moon_self: u8,
    moon_target: u8,
}

#[derive(Clone, Copy)]
struct PlaySample {
    view: PlayStateView,
    legal_mask: u64,
    chosen_bit: u8,
    rem_pen_rel: [u8; 4],
    moon_bits: u8, // bit i = seat rel i shot the moon
}

#[derive(Clone)]
struct BeliefSample {
    features: [f32; BELIEF_IN],
    /// `0, 1, 2` for `[left, across, right]` if card is genuinely uncertain (`valid_opps >= 2`
    /// and `known_holder.is_none()`), else `255`.
    true_owner_rel: [u8; 52],
    /// 4-bit suit void masks for `[left, across, right]`.
    opp_voids: [u8; 3],
    /// Only populated for validation samples: normalized `tracker.card_weight` probs `[3]` per card.
    tracker_probs: Option<Box<[[f32; 3]; 52]>>,
}

#[derive(Default)]
struct DatasetChunk {
    pass: Vec<PassSample>,
    play: Vec<PlaySample>,
    belief: Vec<BeliefSample>,
    rounds_done: usize,
    moon_rounds: usize,
}

// ============================================================================
// Self-Play Simulation
// ============================================================================

fn apply_moon_scoring(raw: [u8; 4]) -> [u8; 4] {
    if let Some(shooter) = raw.iter().position(|&p| p == 26) {
        let mut eff = [26u8; 4];
        eff[shooter] = 0;
        eff
    } else {
        raw
    }
}

fn synthetic_scoreboard(rng: &mut SmallRng) -> [u32; 4] {
    let roll: f32 = rng.r#gen();
    if roll < 0.40 {
        // Round 1
        [0, 0, 0, 0]
    } else if roll < 0.85 {
        // Mid-match scoreboard
        let base = rng.gen_range(8u32..65u32);
        let mut s = [0u32; 4];
        for slot in &mut s {
            let delta = rng.gen_range(0u32..32u32);
            *slot = (base + delta).min(96);
        }
        s
    } else {
        // Late-match near-bust pressure scoreboard
        let mut s = [0u32; 4];
        let bust_seat = rng.gen_range(0..4);
        for (i, slot) in s.iter_mut().enumerate() {
            if i == bust_seat {
                *slot = rng.gen_range(80u32..98u32);
            } else {
                *slot = rng.gen_range(30u32..92u32);
            }
        }
        s
    }
}

fn pick_random_pass(hand_cards: &[Card], rng: &mut SmallRng) -> [Card; 3] {
    let mut copy = hand_cards.to_vec();
    copy.shuffle(rng);
    [copy[0], copy[1], copy[2]]
}

fn simulate_round(
    seed: u64,
    round_idx: usize,
    difficulty: BotDifficulty,
    is_val: bool,
    out: &mut DatasetChunk,
) {
    let mut rng = SmallRng::seed_from_u64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A);
    let dir = PassingDirection::CYCLE[round_idx & 3];
    let pre_scores = synthetic_scoreboard(&mut rng);

    let mut match_state =
        MatchState::with_seed_round_direction(seed, 1, dir, PlayerPosition::North);
    match_state.set_pre_round_scores(pre_scores);
    let mut controller = GameController::new_from_match_state(match_state);
    controller.set_bot_difficulty(difficulty);

    // 1. Passing phase
    let mut pending_passes: Vec<(PlayerPosition, u64, u64, [u32; 4])> = Vec::with_capacity(4);
    if dir.requires_selection()
        && matches!(
            controller.bot_context(PlayerPosition::North).round.phase(),
            RoundPhase::Passing(_)
        )
    {
        // On 15% of training rounds (never validation), explore an alternative pass for 1 random seat
        // so PassNet learns accurate penalty costs for suboptimal passes too.
        let explore_seat = if !is_val && rng.gen_ratio(15, 100) {
            Some(PlayerPosition::LOOP[rng.gen_range(0..4)])
        } else {
            None
        };

        let mut chosen_passes = [[Card::new(
            hearts_core::model::rank::Rank::Two,
            hearts_core::model::suit::Suit::Clubs,
        ); 3]; 4];
        for seat in PlayerPosition::LOOP {
            let ctx = controller.bot_context(seat);
            let hand = ctx.hand();
            let full_mask = hand_to_mask(hand);
            let rel_scores = relative_scores(ctx.scores, seat);

            let pick = if explore_seat == Some(seat) {
                let cands = PassPlanner::pimc_candidates(hand, &ctx);
                if cands.len() >= 2 && rng.gen_ratio(65, 100) {
                    cands[rng.gen_range(0..cands.len())].0
                } else {
                    pick_random_pass(hand.cards(), &mut rng)
                }
            } else {
                PassPlanner::choose(hand, &ctx)
                    .unwrap_or_else(|| pick_random_pass(hand.cards(), &mut rng))
            };
            chosen_passes[seat.index()] = pick;
            let pass_mask = (1u64 << card_to_bit(pick[0]))
                | (1u64 << card_to_bit(pick[1]))
                | (1u64 << card_to_bit(pick[2]));
            let rem10 = full_mask & !pass_mask;
            pending_passes.push((seat, rem10, pass_mask, rel_scores));
        }

        for seat in PlayerPosition::LOOP {
            let _ = controller.submit_pass(seat, chosen_passes[seat.index()]);
        }
        let _ = controller.resolve_passes();
    }

    // 2. Playing phase (52 plays)
    let mut pending_plays: Vec<(PlayStateView, u64, u8, [u8; 4])> = Vec::with_capacity(48);

    for play_step in 0..52usize {
        let seat = controller.expected_to_play();
        let legal = controller.legal_moves(seat);
        if legal.is_empty() {
            break;
        }
        let mut legal_mask = 0u64;
        for &c in &legal {
            legal_mask |= 1u64 << card_to_bit(c);
        }

        let ctx = controller.bot_context(seat);
        let chosen = if legal.len() == 1 {
            legal[0]
        } else {
            PlayPlannerHard::choose(&legal, &ctx).unwrap_or(legal[0])
        };
        let chosen_bit = card_to_bit(chosen);

        // Record PlayNet sample on Tricks 1..=12 (steps 0..48):
        // Keep ~75% of multi-legal moves and ~20% of forced moves (balanced across tricks 1..12).
        if play_step < 48 {
            let keep_play = if legal.len() >= 2 {
                is_val || rng.gen_ratio(75, 100)
            } else {
                rng.gen_ratio(20, 100)
            };
            if keep_play {
                let view = PlayStateView::from_ctx(&ctx);
                let pen_before = ctx.round.penalty_totals();
                pending_plays.push((view, legal_mask, chosen_bit, pen_before));
            }
        }

        // Record BeliefNet sample on Tricks 1..=11 (steps 1..44, ~45% of train plays).
        if (1..44).contains(&play_step)
            && (if is_val {
                rng.gen_ratio(40, 100)
            } else {
                rng.gen_ratio(45, 100)
            })
        {
            let observer = seat;
            let obs_idx = observer.index();
            let opp_seats = [
                PlayerPosition::from_index((obs_idx + 1) & 3).unwrap_or(PlayerPosition::North),
                PlayerPosition::from_index((obs_idx + 2) & 3).unwrap_or(PlayerPosition::North),
                PlayerPosition::from_index((obs_idx + 3) & 3).unwrap_or(PlayerPosition::North),
            ];
            let mut opp_voids = [0u8; 3];
            for (oi, &opp) in opp_seats.iter().enumerate() {
                for suit in hearts_core::model::suit::Suit::ALL {
                    if ctx.tracker.is_void(opp, suit) {
                        opp_voids[oi] |= 1u8 << (suit as u8);
                    }
                }
            }
            // Also include any off-suit void in current trick.
            let cur_plays = ctx.round.current_trick().plays();
            if let Some(lead_suit) = cur_plays.first().map(|p| p.card.suit) {
                for p in cur_plays.iter().skip(1) {
                    if p.card.suit != lead_suit {
                        let rel = (p.position.index() + 4 - obs_idx) & 3;
                        if rel >= 1 {
                            opp_voids[rel - 1] |= 1u8 << (lead_suit as u8);
                        }
                    }
                }
            }

            let mut true_owner_rel = [255u8; 52];
            let mut tracker_probs = if is_val {
                Some(Box::new([[0.0f32; 3]; 52]))
            } else {
                None
            };
            let mut uncertain_cnt = 0usize;

            for (oi, &opp) in opp_seats.iter().enumerate() {
                for &card in ctx.round.hand(opp).iter() {
                    // Exclude cards whose holder observer already knows deterministically via passing.
                    if ctx.tracker.known_holder(observer, card).is_some() {
                        continue;
                    }
                    let bit = card_to_bit(card) as usize;
                    let suit_bit = 1u8 << (bit / 13);
                    let mut valid_cnt = 0u32;
                    for &vm in &opp_voids {
                        if (vm & suit_bit) == 0 {
                            valid_cnt += 1;
                        }
                    }
                    // Only include genuinely uncertain cards (>= 2 non-void opponents) and
                    // guard against synthetic/inconsistent voids.
                    if valid_cnt >= 2 && (opp_voids[oi] & suit_bit) == 0 {
                        true_owner_rel[bit] = oi as u8;
                        uncertain_cnt += 1;
                        if let Some(ref mut tp) = tracker_probs {
                            let mut w = [0.0f32; 3];
                            let mut sum = 0.0f32;
                            for (oj, &o_seat) in opp_seats.iter().enumerate() {
                                if (opp_voids[oj] & suit_bit) == 0 {
                                    let cw =
                                        ctx.tracker.card_weight(observer, o_seat, card).max(1e-6);
                                    w[oj] = cw;
                                    sum += cw;
                                }
                            }
                            if sum > 0.0 {
                                for oj in 0..3 {
                                    tp[bit][oj] = w[oj] / sum;
                                }
                            }
                        }
                    }
                }
            }

            if uncertain_cnt >= 4 {
                let features = extract_belief_features(&ctx);
                out.belief.push(BeliefSample {
                    features,
                    true_owner_rel,
                    opp_voids,
                    tracker_probs,
                });
            }
        }

        if controller.play(seat, chosen).is_err() {
            break;
        }
    }

    // 3. Backfill round outcomes
    let final_raw = controller
        .bot_context(PlayerPosition::North)
        .round
        .penalty_totals();
    let total_pts: u32 = final_raw.iter().map(|&p| p as u32).sum();
    if total_pts != 26 {
        // Incomplete round (should not happen)
        return;
    }

    let final_eff = apply_moon_scoring(final_raw);
    let moon_flags = [
        u8::from(final_raw[0] == 26),
        u8::from(final_raw[1] == 26),
        u8::from(final_raw[2] == 26),
        u8::from(final_raw[3] == 26),
    ];
    if moon_flags.contains(&1) {
        out.moon_rounds += 1;
    }

    for (seat, rem10_mask, pass3_mask, rel_scores) in pending_passes {
        let target = dir.target(seat);
        out.pass.push(PassSample {
            rem10_mask,
            pass3_mask,
            dir,
            rel_scores,
            eff_pen_self: final_eff[seat.index()],
            eff_pen_target: final_eff[target.index()],
            moon_self: moon_flags[seat.index()],
            moon_target: moon_flags[target.index()],
        });
    }

    for (view, legal_mask, chosen_bit, pen_before) in pending_plays {
        let base = (view.seat & 3) as usize;
        let mut rem_pen_rel = [0u8; 4];
        let mut moon_bits = 0u8;
        for (rel, slot) in rem_pen_rel.iter_mut().enumerate() {
            let abs = (base + rel) & 3;
            *slot = final_raw[abs].saturating_sub(pen_before[abs]);
            if moon_flags[abs] == 1 {
                moon_bits |= 1u8 << rel;
            }
        }
        out.play.push(PlaySample {
            view,
            legal_mask,
            chosen_bit,
            rem_pen_rel,
            moon_bits,
        });
    }

    out.rounds_done += 1;
}

fn generate_dataset(
    label: &str,
    rounds: usize,
    seed_start: u64,
    difficulty: DifficultyMix,
    search_pct: usize,
    threads: usize,
    is_val: bool,
) -> DatasetChunk {
    let t0 = Instant::now();
    let counter = AtomicUsize::new(0);
    let mut chunks: Vec<DatasetChunk> = (0..threads).map(|_| DatasetChunk::default()).collect();

    std::thread::scope(|s| {
        for (tid, chunk) in chunks.iter_mut().enumerate() {
            let counter_ref = &counter;
            s.spawn(move || {
                loop {
                    let r = counter_ref.fetch_add(1, Ordering::Relaxed);
                    if r >= rounds {
                        break;
                    }
                    let seed = seed_start + r as u64;
                    let diff = match difficulty {
                        DifficultyMix::Hard => BotDifficulty::FutureHard,
                        DifficultyMix::Search => BotDifficulty::SearchLookahead,
                        DifficultyMix::Mixed => {
                            if (r % 100) < search_pct {
                                BotDifficulty::SearchLookahead
                            } else {
                                BotDifficulty::FutureHard
                            }
                        }
                    };
                    simulate_round(seed, r, diff, is_val, chunk);

                    if tid == 0 && (r + 1).is_multiple_of(500) {
                        let elapsed = t0.elapsed().as_secs_f32();
                        let rate = (r + 1) as f32 / elapsed.max(1e-3);
                        eprintln!(
                            "[{label}] {}/{rounds} rounds ({:.1} rounds/s, {:.1}s elapsed)",
                            r + 1,
                            rate,
                            elapsed
                        );
                    }
                }
            });
        }
    });

    let mut merged = DatasetChunk::default();
    for c in chunks {
        merged.pass.extend(c.pass);
        merged.play.extend(c.play);
        merged.belief.extend(c.belief);
        merged.rounds_done += c.rounds_done;
        merged.moon_rounds += c.moon_rounds;
    }
    let elapsed = t0.elapsed().as_secs_f32();
    eprintln!(
        "[{label}] Done: {} rounds ({} moons, {:.2}%) in {:.1}s ({:.1} rounds/s) | pass={} play={} belief={}",
        merged.rounds_done,
        merged.moon_rounds,
        100.0 * merged.moon_rounds as f32 / merged.rounds_done.max(1) as f32,
        elapsed,
        merged.rounds_done as f32 / elapsed.max(1e-3),
        merged.pass.len(),
        merged.play.len(),
        merged.belief.len(),
    );
    merged
}

// ============================================================================
// Pure-Rust Multi-Threaded MLP + AdamW + QAT (STE)
// ============================================================================

#[derive(Clone)]
struct FloatLayer {
    in_dim: usize,
    out_dim: usize,
    w: Vec<f32>, // [out_dim * in_dim]
    b: Vec<f32>, // [out_dim]
    // AdamW moments
    mw: Vec<f32>,
    vw: Vec<f32>,
    mb: Vec<f32>,
    vb: Vec<f32>,
}

impl FloatLayer {
    fn new(in_dim: usize, out_dim: usize, is_output: bool, rng: &mut SmallRng) -> Self {
        let limit = if is_output {
            0.02f32
        } else {
            (6.0 / in_dim as f32).sqrt()
        };
        let mut w = Vec::with_capacity(in_dim * out_dim);
        for _ in 0..in_dim * out_dim {
            let u: f32 = rng.r#gen::<f32>() * 2.0 - 1.0;
            w.push(u * limit);
        }
        let b = vec![0.0f32; out_dim];
        Self {
            in_dim,
            out_dim,
            mw: vec![0.0; w.len()],
            vw: vec![0.0; w.len()],
            mb: vec![0.0; out_dim],
            vb: vec![0.0; out_dim],
            w,
            b,
        }
    }

    fn quantize(&self) -> QuantizedLayer {
        QuantizedLayer::quantize_from_f32(self.in_dim, self.out_dim, &self.w, &self.b)
    }

    /// Return per-channel fake-quantized `f32` weights for QAT (STE) forward pass.
    fn fake_quantized_weights(&self) -> Vec<f32> {
        self.quantize().dequantize_weights()
    }
}

#[derive(Clone)]
struct FloatMlp {
    kind: u8,
    layers: Vec<FloatLayer>,
    step: u64,
}

#[derive(Clone)]
struct LayerGrads {
    dw: Vec<f32>,
    db: Vec<f32>,
}

#[derive(Clone)]
struct MlpGrads {
    layers: Vec<LayerGrads>,
    loss_sum: f64,
    count: usize,
}

impl FloatMlp {
    fn new(kind: u8, dims: &[(usize, usize)], seed: u64) -> Self {
        let mut rng = SmallRng::seed_from_u64(seed);
        let n = dims.len();
        let layers = dims
            .iter()
            .enumerate()
            .map(|(i, &(in_d, out_d))| FloatLayer::new(in_d, out_d, i + 1 == n, &mut rng))
            .collect();
        Self {
            kind,
            layers,
            step: 0,
        }
    }

    fn zero_grads(&self) -> MlpGrads {
        MlpGrads {
            layers: self
                .layers
                .iter()
                .map(|l| LayerGrads {
                    dw: vec![0.0; l.w.len()],
                    db: vec![0.0; l.b.len()],
                })
                .collect(),
            loss_sum: 0.0,
            count: 0,
        }
    }

    fn to_quantized(&self) -> QuantizedMlp {
        QuantizedMlp {
            kind: self.kind,
            layers: self.layers.iter().map(FloatLayer::quantize).collect(),
        }
    }

    fn active_weights(&self, qat: bool) -> Vec<Vec<f32>> {
        if qat {
            self.layers
                .iter()
                .map(FloatLayer::fake_quantized_weights)
                .collect()
        } else {
            self.layers.iter().map(|l| l.w.clone()).collect()
        }
    }

    fn adamw_step(&mut self, grads: &MlpGrads, lr: f32, wd: f32) {
        if grads.count == 0 {
            return;
        }
        let inv_n = 1.0 / grads.count as f32;

        // Global L2 gradient norm clipping at 5.0
        let mut norm_sq = 0.0f64;
        for g in &grads.layers {
            for &v in &g.dw {
                let s = (v * inv_n) as f64;
                norm_sq += s * s;
            }
            for &v in &g.db {
                let s = (v * inv_n) as f64;
                norm_sq += s * s;
            }
        }
        let max_norm = 5.0f64;
        let grad_norm = norm_sq.sqrt();
        let clip_scale = if grad_norm > max_norm {
            (max_norm / grad_norm) as f32 * inv_n
        } else {
            inv_n
        };

        self.step += 1;
        let beta1 = 0.9f32;
        let beta2 = 0.999f32;
        let eps = 1e-8f32;
        let bc1 = 1.0 - beta1.powi(self.step.min(i32::MAX as u64) as i32);
        let bc2 = 1.0 - beta2.powi(self.step.min(i32::MAX as u64) as i32);
        let step_size = lr / bc1;

        for (layer, g) in self.layers.iter_mut().zip(grads.layers.iter()) {
            for i in 0..layer.w.len() {
                let gi = g.dw[i] * clip_scale;
                layer.mw[i] = beta1 * layer.mw[i] + (1.0 - beta1) * gi;
                layer.vw[i] = beta2 * layer.vw[i] + (1.0 - beta2) * gi * gi;
                let denom = (layer.vw[i] / bc2).sqrt() + eps;
                // Decoupled weight decay on weights only
                layer.w[i] -= lr * wd * layer.w[i] + step_size * (layer.mw[i] / denom);
            }
            for i in 0..layer.b.len() {
                let gi = g.db[i] * clip_scale;
                layer.mb[i] = beta1 * layer.mb[i] + (1.0 - beta1) * gi;
                layer.vb[i] = beta2 * layer.vb[i] + (1.0 - beta2) * gi * gi;
                let denom = (layer.vb[i] / bc2).sqrt() + eps;
                layer.b[i] -= step_size * (layer.mb[i] / denom);
            }
        }
    }
}

#[inline]
fn forward_dense(
    w: &[f32],
    b: &[f32],
    in_dim: usize,
    out_dim: usize,
    input: &[f32],
    out: &mut [f32],
    relu: bool,
) {
    for (o, out_slot) in out.iter_mut().enumerate().take(out_dim) {
        let row = &w[o * in_dim..(o + 1) * in_dim];
        let mut s0 = 0.0f32;
        let mut s1 = 0.0f32;
        let mut s2 = 0.0f32;
        let mut s3 = 0.0f32;
        let (ic, ir) = input.as_chunks::<4>();
        let (wc, wr) = row.as_chunks::<4>();
        for (x, r) in ic.iter().zip(wc.iter()) {
            s0 += x[0] * r[0];
            s1 += x[1] * r[1];
            s2 += x[2] * r[2];
            s3 += x[3] * r[3];
        }
        let mut acc = (s0 + s1) + (s2 + s3) + b[o];
        for (&x, &r) in ir.iter().zip(wr.iter()) {
            acc += x * r;
        }
        *out_slot = if relu && acc < 0.0 { 0.0 } else { acc };
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn backward_dense(
    w: &[f32],
    in_dim: usize,
    out_dim: usize,
    input: &[f32],
    d_out: &[f32],
    d_in: Option<&mut [f32]>,
    grads: &mut LayerGrads,
) {
    let dw = &mut grads.dw;
    let db = &mut grads.db;
    if let Some(din) = d_in {
        din.fill(0.0);
        for (o, &go) in d_out.iter().enumerate().take(out_dim) {
            if go == 0.0 {
                continue;
            }
            db[o] += go;
            let row = &w[o * in_dim..(o + 1) * in_dim];
            let dw_row = &mut dw[o * in_dim..(o + 1) * in_dim];
            for i in 0..in_dim {
                dw_row[i] += go * input[i];
                din[i] += go * row[i];
            }
        }
    } else {
        for (o, &go) in d_out.iter().enumerate().take(out_dim) {
            if go == 0.0 {
                continue;
            }
            db[o] += go;
            let dw_row = &mut dw[o * in_dim..(o + 1) * in_dim];
            for i in 0..in_dim {
                dw_row[i] += go * input[i];
            }
        }
    }
}

#[inline]
fn cosine_lr(step: usize, total_steps: usize, lr_max: f32) -> f32 {
    let warmup = (total_steps / 20).max(1);
    if step < warmup {
        lr_max * ((step + 1) as f32 / warmup as f32)
    } else {
        let progress = ((step - warmup) as f32
            / (total_steps.saturating_sub(warmup).max(1)) as f32)
            .clamp(0.0, 1.0);
        let min_lr = lr_max * 0.02;
        min_lr + 0.5 * (lr_max - min_lr) * (1.0 + (std::f32::consts::PI * progress).cos())
    }
}

/// Huber loss and derivative w.r.t. `pred`.
#[inline]
fn huber(pred: f32, target: f32, delta: f32) -> (f32, f32) {
    let diff = pred - target;
    let abs = diff.abs();
    if abs <= delta {
        (0.5 * diff * diff, diff)
    } else {
        (delta * (abs - 0.5 * delta), delta * diff.signum())
    }
}

/// Numerically stable Binary Cross-Entropy with logits and derivative w.r.t. `logit`.
#[inline]
fn bce_with_logits(logit: f32, target: f32) -> (f32, f32) {
    let p = sigmoid(logit);
    let loss = logit.max(0.0) - logit * target + (-logit.abs()).exp().ln_1p();
    (loss, p - target)
}

/// Compute exact ROC-AUC from `(score, is_positive)` pairs.
fn compute_roc_auc(pairs: &mut [(f32, bool)]) -> f64 {
    if pairs.is_empty() {
        return 0.5;
    }
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut pos_total = 0u64;
    let mut neg_total = 0u64;
    for &(_, is_pos) in pairs.iter() {
        if is_pos {
            pos_total += 1;
        } else {
            neg_total += 1;
        }
    }
    if pos_total == 0 || neg_total == 0 {
        return 0.5;
    }
    let mut tp = 0u64;
    let mut fp = 0u64;
    let mut prev_tp = 0u64;
    let mut prev_fp = 0u64;
    let mut auc = 0.0f64;
    let mut i = 0usize;
    while i < pairs.len() {
        let s = pairs[i].0;
        while i < pairs.len() && pairs[i].0 == s {
            if pairs[i].1 {
                tp += 1;
            } else {
                fp += 1;
            }
            i += 1;
        }
        auc += (fp - prev_fp) as f64 * (tp + prev_tp) as f64 * 0.5;
        prev_tp = tp;
        prev_fp = fp;
    }
    auc / (pos_total as f64 * neg_total as f64)
}

// ============================================================================
// 1. PassNet Training & Evaluation
// ============================================================================

fn pass_sample_loss_and_grad(raw: &[f32; PASS_OUT], s: &PassSample) -> (f32, [f32; PASS_OUT]) {
    let mut d = [0.0f32; PASS_OUT];
    let y0 = s.eff_pen_self as f32 / 26.0;
    let y1 = s.eff_pen_target as f32 / 26.0;
    let (l0, g0) = huber(raw[0], y0, 0.15);
    let (l1, g1) = huber(raw[1], y1, 0.15);
    d[0] = 4.0 * g0;
    d[1] = 4.0 * g1;

    let y2 = s.moon_self as f32;
    let y3 = s.moon_target as f32;
    let (l2, g2) = bce_with_logits(raw[2], y2);
    let (l3, g3) = bce_with_logits(raw[3], y3);
    // 2.0x weighting on rare moon events
    let w2 = if s.moon_self > 0 { 2.0 } else { 1.0 } * 0.5;
    let w3 = if s.moon_target > 0 { 2.0 } else { 1.0 } * 0.5;
    d[2] = g2 * w2;
    d[3] = g3 * w3;

    (4.0 * (l0 + l1) + l2 * w2 + l3 * w3, d)
}

struct PassMetrics {
    val_loss: f64,
    rmse_self: f64,
    mae_self: f64,
    rmse_target: f64,
    auc_moon_self: f64,
    auc_moon_target: f64,
}

fn eval_pass_val(net: &PassNet, val: &[PassSample]) -> PassMetrics {
    let mut loss_sum = 0.0f64;
    let mut sq_self = 0.0f64;
    let mut abs_self = 0.0f64;
    let mut sq_tgt = 0.0f64;
    let mut moon_self_pairs = Vec::with_capacity(val.len());
    let mut moon_tgt_pairs = Vec::with_capacity(val.len());

    for s in val {
        let f = extract_pass_features(s.rem10_mask, s.pass3_mask, s.dir, s.rel_scores);
        let raw = net.eval_raw(&f);
        let (l, _) = pass_sample_loss_and_grad(&raw, s);
        loss_sum += l as f64;
        let pred_self = (raw[0] * 26.0).clamp(0.0, 26.0) as f64;
        let pred_tgt = (raw[1] * 26.0).clamp(0.0, 26.0) as f64;
        let err_s = pred_self - s.eff_pen_self as f64;
        let err_t = pred_tgt - s.eff_pen_target as f64;
        sq_self += err_s * err_s;
        abs_self += err_s.abs();
        sq_tgt += err_t * err_t;
        moon_self_pairs.push((sigmoid(raw[2]), s.moon_self > 0));
        moon_tgt_pairs.push((sigmoid(raw[3]), s.moon_target > 0));
    }
    let n = val.len().max(1) as f64;
    PassMetrics {
        val_loss: loss_sum / n,
        rmse_self: (sq_self / n).sqrt(),
        mae_self: abs_self / n,
        rmse_target: (sq_tgt / n).sqrt(),
        auc_moon_self: compute_roc_auc(&mut moon_self_pairs),
        auc_moon_target: compute_roc_auc(&mut moon_tgt_pairs),
    }
}

fn eval_pass_f32_loss(mlp: &FloatMlp, val: &[PassSample]) -> f64 {
    let mut loss_sum = 0.0f64;
    let mut h1 = [0.0f32; 64];
    let mut h2 = [0.0f32; 32];
    let mut out = [0.0f32; PASS_OUT];
    for s in val {
        let f = extract_pass_features(s.rem10_mask, s.pass3_mask, s.dir, s.rel_scores);
        forward_dense(
            &mlp.layers[0].w,
            &mlp.layers[0].b,
            PASS_IN,
            64,
            &f,
            &mut h1,
            true,
        );
        forward_dense(
            &mlp.layers[1].w,
            &mlp.layers[1].b,
            64,
            32,
            &h1,
            &mut h2,
            true,
        );
        forward_dense(
            &mlp.layers[2].w,
            &mlp.layers[2].b,
            32,
            PASS_OUT,
            &h2,
            &mut out,
            false,
        );
        let (l, _) = pass_sample_loss_and_grad(&out, s);
        loss_sum += l as f64;
    }
    loss_sum / val.len().max(1) as f64
}

fn train_pass_net(train: &[PassSample], val: &[PassSample], cfg: &Config) -> QuantizedMlp {
    eprintln!(
        "\n=== Training PassNet (128->64->32->4) | train={} val={} epochs={} + {} QAT ===",
        train.len(),
        val.len(),
        cfg.epochs_pass,
        cfg.qat_epochs
    );
    let mut mlp = FloatMlp::new(MODEL_KIND_PASS, &PASS_LAYER_DIMS, 1001);
    let mut rng = SmallRng::seed_from_u64(2001);
    let mut indices: Vec<usize> = (0..train.len()).collect();
    let batches_per_epoch = train.len().div_ceil(cfg.batch_size);
    let total_steps = batches_per_epoch * cfg.epochs_pass;
    let mut global_step = 0usize;

    let mut best_val = f64::INFINITY;
    let mut best_mlp = mlp.clone();

    let run_epochs = |mlp: &mut FloatMlp,
                      best_val: &mut f64,
                      best_mlp: &mut FloatMlp,
                      epochs: usize,
                      lr_peak: f32,
                      qat: bool,
                      step_offset: &mut usize,
                      total_s: usize,
                      rng: &mut SmallRng,
                      indices: &mut [usize]| {
        for epoch in 0..epochs {
            indices.shuffle(rng);
            let mut train_loss = 0.0f64;
            let mut train_cnt = 0usize;

            for batch in indices.chunks(cfg.batch_size) {
                let w_active = mlp.active_weights(qat);
                let b0 = &mlp.layers[0].b;
                let b1 = &mlp.layers[1].b;
                let b2 = &mlp.layers[2].b;
                let chunk_sz = batch.len().div_ceil(cfg.threads);
                let mut thread_grads: Vec<MlpGrads> =
                    (0..cfg.threads).map(|_| mlp.zero_grads()).collect();

                std::thread::scope(|sc| {
                    for (tid, tg) in thread_grads.iter_mut().enumerate() {
                        let start = tid * chunk_sz;
                        if start >= batch.len() {
                            continue;
                        }
                        let end = (start + chunk_sz).min(batch.len());
                        let sub = &batch[start..end];
                        let w0 = &w_active[0];
                        let w1 = &w_active[1];
                        let w2 = &w_active[2];

                        sc.spawn(move || {
                            let mut h1 = [0.0f32; 64];
                            let mut h2 = [0.0f32; 32];
                            let mut out = [0.0f32; PASS_OUT];
                            let mut dh2 = [0.0f32; 32];
                            let mut dh1 = [0.0f32; 64];
                            for &idx in sub {
                                let s = &train[idx];
                                let f = extract_pass_features(
                                    s.rem10_mask,
                                    s.pass3_mask,
                                    s.dir,
                                    s.rel_scores,
                                );
                                forward_dense(w0, b0, PASS_IN, 64, &f, &mut h1, true);
                                forward_dense(w1, b1, 64, 32, &h1, &mut h2, true);
                                forward_dense(w2, b2, 32, PASS_OUT, &h2, &mut out, false);
                                let (loss, d_out) = pass_sample_loss_and_grad(&out, s);
                                tg.loss_sum += loss as f64;
                                tg.count += 1;

                                backward_dense(
                                    w2,
                                    32,
                                    PASS_OUT,
                                    &h2,
                                    &d_out,
                                    Some(&mut dh2),
                                    &mut tg.layers[2],
                                );
                                for i in 0..32 {
                                    if h2[i] <= 0.0 {
                                        dh2[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w1,
                                    64,
                                    32,
                                    &h1,
                                    &dh2,
                                    Some(&mut dh1),
                                    &mut tg.layers[1],
                                );
                                for i in 0..64 {
                                    if h1[i] <= 0.0 {
                                        dh1[i] = 0.0;
                                    }
                                }
                                backward_dense(w0, PASS_IN, 64, &f, &dh1, None, &mut tg.layers[0]);
                            }
                        });
                    }
                });

                let mut merged = mlp.zero_grads();
                for tg in thread_grads {
                    merged.loss_sum += tg.loss_sum;
                    merged.count += tg.count;
                    for (dst, src) in merged.layers.iter_mut().zip(tg.layers.iter()) {
                        for (a, &b) in dst.dw.iter_mut().zip(src.dw.iter()) {
                            *a += b;
                        }
                        for (a, &b) in dst.db.iter_mut().zip(src.db.iter()) {
                            *a += b;
                        }
                    }
                }
                train_loss += merged.loss_sum;
                train_cnt += merged.count;

                let lr = cosine_lr(*step_offset, total_s, lr_peak);
                mlp.adamw_step(&merged, lr, cfg.wd);
                *step_offset += 1;
            }

            let val_loss = if qat {
                let q = mlp.to_quantized();
                let net = PassNet::from_quantized(&q).expect("valid pass net");
                eval_pass_val(&net, val).val_loss
            } else {
                eval_pass_f32_loss(mlp, val)
            };
            if val_loss < *best_val {
                *best_val = val_loss;
                *best_mlp = mlp.clone();
            }
            if (epoch + 1).is_multiple_of(5) || epoch + 1 == epochs {
                eprintln!(
                    "[PassNet{}] ep {:>2}/{epochs} | train={:.5} val={:.5} best={:.5}",
                    if qat { "-QAT" } else { "" },
                    epoch + 1,
                    train_loss / train_cnt.max(1) as f64,
                    val_loss,
                    *best_val
                );
            }
        }
    };

    run_epochs(
        &mut mlp,
        &mut best_val,
        &mut best_mlp,
        cfg.epochs_pass,
        cfg.lr,
        false,
        &mut global_step,
        total_steps,
        &mut rng,
        &mut indices,
    );

    let best_f32_val = eval_pass_f32_loss(&best_mlp, val);
    let ptq = best_mlp.to_quantized();
    let ptq_net = PassNet::from_quantized(&ptq).expect("valid ptq pass net");
    let ptq_m = eval_pass_val(&ptq_net, val);

    let mut chosen_q = ptq;
    let mut chosen_m = ptq_m;

    if cfg.qat_epochs > 0 {
        let mut qat_mlp = best_mlp.clone();
        let mut qat_best_val = chosen_m.val_loss;
        let mut qat_best_mlp = qat_mlp.clone();
        let mut qat_step = 0usize;
        run_epochs(
            &mut qat_mlp,
            &mut qat_best_val,
            &mut qat_best_mlp,
            cfg.qat_epochs,
            cfg.lr * 0.05,
            true,
            &mut qat_step,
            batches_per_epoch * cfg.qat_epochs,
            &mut rng,
            &mut indices,
        );
        let qat_q = qat_best_mlp.to_quantized();
        let qat_net = PassNet::from_quantized(&qat_q).expect("valid qat pass net");
        let qat_m = eval_pass_val(&qat_net, val);
        if qat_m.val_loss < chosen_m.val_loss {
            chosen_q = qat_q;
            chosen_m = qat_m;
        }
    }

    let q_delta_pct = 100.0 * (chosen_m.val_loss - best_f32_val) / best_f32_val.max(1e-9);
    println!(
        "PASSNET_SUMMARY | f32_val={:.5} i8_val={:.5} (delta={:+.3}%) | rmse_self={:.3} mae_self={:.3} rmse_tgt={:.3} | moon_auc_self={:.4} moon_auc_tgt={:.4}",
        best_f32_val,
        chosen_m.val_loss,
        q_delta_pct,
        chosen_m.rmse_self,
        chosen_m.mae_self,
        chosen_m.rmse_target,
        chosen_m.auc_moon_self,
        chosen_m.auc_moon_target,
    );
    chosen_q
}

// ============================================================================
// 2. PlayNet Training & Evaluation
// ============================================================================

fn play_sample_loss_and_grad(raw: &[f32; PLAY_OUT], s: &PlaySample) -> (f32, [f32; PLAY_OUT]) {
    let mut d = [0.0f32; PLAY_OUT];
    let mut total_loss = 0.0f32;

    // Value head [0..4]: remaining raw penalties / 26.0 (Huber, weight 4.0)
    for i in 0..4 {
        let target = s.rem_pen_rel[i] as f32 / 26.0;
        let (l, g) = huber(raw[i], target, 0.15);
        total_loss += 4.0 * l;
        d[i] = 4.0 * g;
    }

    // Moon head [4..8]: BCE with logits (2.0x on positive moon events, overall 0.5)
    for i in 0..4 {
        let is_moon = ((s.moon_bits >> i) & 1) != 0;
        let target = if is_moon { 1.0 } else { 0.0 };
        let (l, g) = bce_with_logits(raw[4 + i], target);
        let w = if is_moon { 2.0 } else { 1.0 } * 0.5;
        total_loss += w * l;
        d[4 + i] = w * g;
    }

    // Policy head [8..60]: masked CE over legal moves (only when >= 2 legal moves)
    let legal = s.legal_mask;
    if legal.count_ones() >= 2 {
        let mut max_l = f32::NEG_INFINITY;
        let mut m = legal;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            let v = raw[8 + bit];
            if v > max_l {
                max_l = v;
            }
            m &= m - 1;
        }
        let mut sum_exp = 0.0f32;
        let mut exps = [0.0f32; 52];
        m = legal;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            let e = (raw[8 + bit] - max_l).exp();
            exps[bit] = e;
            sum_exp += e;
            m &= m - 1;
        }
        let inv = 1.0 / sum_exp.max(1e-12);
        let chosen = s.chosen_bit as usize;
        let p_chosen = (exps[chosen] * inv).max(1e-7);
        total_loss += -p_chosen.ln();

        m = legal;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            let p = exps[bit] * inv;
            d[8 + bit] = if bit == chosen { p - 1.0 } else { p };
            m &= m - 1;
        }
    }

    (total_loss, d)
}

struct PlayMetrics {
    val_loss: f64,
    rem_pen_rmse_all: f64,
    rem_pen_rmse_self: f64,
    rem_pen_mae_self: f64,
    moon_auc_all: f64,
    policy_ce: f64,
    policy_top1: f64,
    policy_top2: f64,
}

fn eval_play_val(net: &PlayNet, val: &[PlaySample]) -> PlayMetrics {
    let mut loss_sum = 0.0f64;
    let mut sq_all = 0.0f64;
    let mut sq_self = 0.0f64;
    let mut abs_self = 0.0f64;
    let mut moon_pairs = Vec::with_capacity(val.len() * 4);
    let mut pol_ce = 0.0f64;
    let mut pol_top1 = 0usize;
    let mut pol_top2 = 0usize;
    let mut pol_cnt = 0usize;

    for s in val {
        let f = extract_play_features(&s.view);
        let raw = net.eval_raw(&f);
        let (l, _) = play_sample_loss_and_grad(&raw, s);
        loss_sum += l as f64;

        for i in 0..4 {
            let pred = (raw[i] * 26.0).clamp(0.0, 26.0) as f64;
            let err = pred - s.rem_pen_rel[i] as f64;
            sq_all += err * err;
            if i == 0 {
                sq_self += err * err;
                abs_self += err.abs();
            }
            moon_pairs.push((sigmoid(raw[4 + i]), ((s.moon_bits >> i) & 1) != 0));
        }

        if s.legal_mask.count_ones() >= 2 {
            let ev = net.eval_features(&f);
            let probs = ev.policy_probs(s.legal_mask);
            let chosen = s.chosen_bit as usize;
            pol_ce += -(probs[chosen].max(1e-7).ln()) as f64;

            // Rank of chosen among legal moves
            let p_c = probs[chosen];
            let mut better = 0usize;
            let mut m = s.legal_mask;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if bit != chosen && probs[bit] > p_c {
                    better += 1;
                }
                m &= m - 1;
            }
            if better == 0 {
                pol_top1 += 1;
            }
            if better <= 1 {
                pol_top2 += 1;
            }
            pol_cnt += 1;
        }
    }

    let n = val.len().max(1) as f64;
    let pn = pol_cnt.max(1) as f64;
    PlayMetrics {
        val_loss: loss_sum / n,
        rem_pen_rmse_all: (sq_all / (4.0 * n)).sqrt(),
        rem_pen_rmse_self: (sq_self / n).sqrt(),
        rem_pen_mae_self: abs_self / n,
        moon_auc_all: compute_roc_auc(&mut moon_pairs),
        policy_ce: pol_ce / pn,
        policy_top1: 100.0 * pol_top1 as f64 / pn,
        policy_top2: 100.0 * pol_top2 as f64 / pn,
    }
}

fn eval_play_f32_loss(mlp: &FloatMlp, val: &[PlaySample], threads: usize) -> f64 {
    let chunk_sz = val.len().div_ceil(threads);
    let mut partial = vec![0.0f64; threads];
    std::thread::scope(|sc| {
        for (tid, slot) in partial.iter_mut().enumerate() {
            let start = tid * chunk_sz;
            if start >= val.len() {
                continue;
            }
            let end = (start + chunk_sz).min(val.len());
            let sub = &val[start..end];
            let l0 = &mlp.layers[0];
            let l1 = &mlp.layers[1];
            let l2 = &mlp.layers[2];
            sc.spawn(move || {
                let mut h1 = [0.0f32; 96];
                let mut h2 = [0.0f32; 48];
                let mut out = [0.0f32; PLAY_OUT];
                let mut acc = 0.0f64;
                for s in sub {
                    let f = extract_play_features(&s.view);
                    forward_dense(&l0.w, &l0.b, PLAY_IN, 96, &f, &mut h1, true);
                    forward_dense(&l1.w, &l1.b, 96, 48, &h1, &mut h2, true);
                    forward_dense(&l2.w, &l2.b, 48, PLAY_OUT, &h2, &mut out, false);
                    let (l, _) = play_sample_loss_and_grad(&out, s);
                    acc += l as f64;
                }
                *slot = acc;
            });
        }
    });
    partial.iter().sum::<f64>() / val.len().max(1) as f64
}

fn train_play_net(train: &[PlaySample], val: &[PlaySample], cfg: &Config) -> QuantizedMlp {
    eprintln!(
        "\n=== Training PlayNet (192->96->48->60) | train={} val={} epochs={} + {} QAT ===",
        train.len(),
        val.len(),
        cfg.epochs_play,
        cfg.qat_epochs
    );
    let mut mlp = FloatMlp::new(MODEL_KIND_PLAY, &PLAY_LAYER_DIMS, 1002);
    let mut rng = SmallRng::seed_from_u64(2002);
    let mut indices: Vec<usize> = (0..train.len()).collect();
    let batches_per_epoch = train.len().div_ceil(cfg.batch_size);
    let total_steps = batches_per_epoch * cfg.epochs_play;
    let mut global_step = 0usize;

    let mut best_val = f64::INFINITY;
    let mut best_mlp = mlp.clone();

    let run_epochs = |mlp: &mut FloatMlp,
                      best_val: &mut f64,
                      best_mlp: &mut FloatMlp,
                      epochs: usize,
                      lr_peak: f32,
                      qat: bool,
                      step_offset: &mut usize,
                      total_s: usize,
                      rng: &mut SmallRng,
                      indices: &mut [usize]| {
        for epoch in 0..epochs {
            let ep_t0 = Instant::now();
            indices.shuffle(rng);
            let mut train_loss = 0.0f64;
            let mut train_cnt = 0usize;

            for batch in indices.chunks(cfg.batch_size) {
                let w_active = mlp.active_weights(qat);
                let b0 = &mlp.layers[0].b;
                let b1 = &mlp.layers[1].b;
                let b2 = &mlp.layers[2].b;
                let chunk_sz = batch.len().div_ceil(cfg.threads);
                let mut thread_grads: Vec<MlpGrads> =
                    (0..cfg.threads).map(|_| mlp.zero_grads()).collect();

                std::thread::scope(|sc| {
                    for (tid, tg) in thread_grads.iter_mut().enumerate() {
                        let start = tid * chunk_sz;
                        if start >= batch.len() {
                            continue;
                        }
                        let end = (start + chunk_sz).min(batch.len());
                        let sub = &batch[start..end];
                        let w0 = &w_active[0];
                        let w1 = &w_active[1];
                        let w2 = &w_active[2];

                        sc.spawn(move || {
                            let mut h1 = [0.0f32; 96];
                            let mut h2 = [0.0f32; 48];
                            let mut out = [0.0f32; PLAY_OUT];
                            let mut dh2 = [0.0f32; 48];
                            let mut dh1 = [0.0f32; 96];
                            for &idx in sub {
                                let s = &train[idx];
                                let f = extract_play_features(&s.view);
                                forward_dense(w0, b0, PLAY_IN, 96, &f, &mut h1, true);
                                forward_dense(w1, b1, 96, 48, &h1, &mut h2, true);
                                forward_dense(w2, b2, 48, PLAY_OUT, &h2, &mut out, false);
                                let (loss, d_out) = play_sample_loss_and_grad(&out, s);
                                tg.loss_sum += loss as f64;
                                tg.count += 1;

                                backward_dense(
                                    w2,
                                    48,
                                    PLAY_OUT,
                                    &h2,
                                    &d_out,
                                    Some(&mut dh2),
                                    &mut tg.layers[2],
                                );
                                for i in 0..48 {
                                    if h2[i] <= 0.0 {
                                        dh2[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w1,
                                    96,
                                    48,
                                    &h1,
                                    &dh2,
                                    Some(&mut dh1),
                                    &mut tg.layers[1],
                                );
                                for i in 0..96 {
                                    if h1[i] <= 0.0 {
                                        dh1[i] = 0.0;
                                    }
                                }
                                backward_dense(w0, PLAY_IN, 96, &f, &dh1, None, &mut tg.layers[0]);
                            }
                        });
                    }
                });

                let mut merged = mlp.zero_grads();
                for tg in thread_grads {
                    merged.loss_sum += tg.loss_sum;
                    merged.count += tg.count;
                    for (dst, src) in merged.layers.iter_mut().zip(tg.layers.iter()) {
                        for (a, &b) in dst.dw.iter_mut().zip(src.dw.iter()) {
                            *a += b;
                        }
                        for (a, &b) in dst.db.iter_mut().zip(src.db.iter()) {
                            *a += b;
                        }
                    }
                }
                train_loss += merged.loss_sum;
                train_cnt += merged.count;

                let lr = cosine_lr(*step_offset, total_s, lr_peak);
                mlp.adamw_step(&merged, lr, cfg.wd);
                *step_offset += 1;
            }

            let val_loss = if qat {
                let q = mlp.to_quantized();
                let net = PlayNet::from_quantized(&q).expect("valid play net");
                eval_play_val(&net, val).val_loss
            } else {
                eval_play_f32_loss(mlp, val, cfg.threads)
            };
            if val_loss < *best_val {
                *best_val = val_loss;
                *best_mlp = mlp.clone();
            }
            if (epoch + 1).is_multiple_of(4) || epoch + 1 == epochs {
                eprintln!(
                    "[PlayNet{}] ep {:>2}/{epochs} | train={:.5} val={:.5} best={:.5} ({:.1}s)",
                    if qat { "-QAT" } else { "" },
                    epoch + 1,
                    train_loss / train_cnt.max(1) as f64,
                    val_loss,
                    *best_val,
                    ep_t0.elapsed().as_secs_f32()
                );
            }
        }
    };

    run_epochs(
        &mut mlp,
        &mut best_val,
        &mut best_mlp,
        cfg.epochs_play,
        cfg.lr,
        false,
        &mut global_step,
        total_steps,
        &mut rng,
        &mut indices,
    );

    let best_f32_val = eval_play_f32_loss(&best_mlp, val, cfg.threads);
    let ptq = best_mlp.to_quantized();
    let ptq_net = PlayNet::from_quantized(&ptq).expect("valid ptq play net");
    let ptq_m = eval_play_val(&ptq_net, val);

    let mut chosen_q = ptq;
    let mut chosen_m = ptq_m;

    if cfg.qat_epochs > 0 {
        let mut qat_mlp = best_mlp.clone();
        let mut qat_best_val = chosen_m.val_loss;
        let mut qat_best_mlp = qat_mlp.clone();
        let mut qat_step = 0usize;
        run_epochs(
            &mut qat_mlp,
            &mut qat_best_val,
            &mut qat_best_mlp,
            cfg.qat_epochs,
            cfg.lr * 0.05,
            true,
            &mut qat_step,
            batches_per_epoch * cfg.qat_epochs,
            &mut rng,
            &mut indices,
        );
        let qat_q = qat_best_mlp.to_quantized();
        let qat_net = PlayNet::from_quantized(&qat_q).expect("valid qat play net");
        let qat_m = eval_play_val(&qat_net, val);
        if qat_m.val_loss < chosen_m.val_loss {
            chosen_q = qat_q;
            chosen_m = qat_m;
        }
    }

    let q_delta_pct = 100.0 * (chosen_m.val_loss - best_f32_val) / best_f32_val.max(1e-9);
    println!(
        "PLAYNET_SUMMARY | f32_val={:.5} i8_val={:.5} (delta={:+.3}%) | rem_rmse_all={:.3} rem_rmse_self={:.3} mae_self={:.3} | moon_auc={:.4} | pol_ce={:.4} top1={:.2}% top2={:.2}%",
        best_f32_val,
        chosen_m.val_loss,
        q_delta_pct,
        chosen_m.rem_pen_rmse_all,
        chosen_m.rem_pen_rmse_self,
        chosen_m.rem_pen_mae_self,
        chosen_m.moon_auc_all,
        chosen_m.policy_ce,
        chosen_m.policy_top1,
        chosen_m.policy_top2,
    );
    chosen_q
}

// ============================================================================
// 3. BeliefNet Training & Evaluation
// ============================================================================

fn belief_sample_loss_and_grad(
    raw: &[f32; BELIEF_OUT],
    s: &BeliefSample,
) -> (f32, [f32; BELIEF_OUT]) {
    let mut d = [0.0f32; BELIEF_OUT];
    let mut card_cnt = 0usize;
    for &owner in &s.true_owner_rel {
        if owner < 3 {
            card_cnt += 1;
        }
    }
    if card_cnt == 0 {
        return (0.0, d);
    }
    let inv_cnt = 1.0 / card_cnt as f32;
    let mut loss_sum = 0.0f32;

    for c in 0..52usize {
        let owner = s.true_owner_rel[c];
        if owner >= 3 {
            continue;
        }
        let suit_bit = 1u8 << (c / 13);
        let voids = [
            (s.opp_voids[0] & suit_bit) != 0,
            (s.opp_voids[1] & suit_bit) != 0,
            (s.opp_voids[2] & suit_bit) != 0,
        ];
        let logits = [raw[c], raw[52 + c], raw[104 + c]];
        let mut max_l = f32::NEG_INFINITY;
        for o in 0..3 {
            if !voids[o] && logits[o] > max_l {
                max_l = logits[o];
            }
        }
        let mut exps = [0.0f32; 3];
        let mut sum_e = 0.0f32;
        for o in 0..3 {
            if !voids[o] {
                let e = (logits[o] - max_l).exp();
                exps[o] = e;
                sum_e += e;
            }
        }
        let inv_e = 1.0 / sum_e.max(1e-12);
        let p_owner = (exps[owner as usize] * inv_e).max(1e-7);
        loss_sum += -p_owner.ln();

        for o in 0..3 {
            if !voids[o] {
                let p = exps[o] * inv_e;
                let g = if o == owner as usize { p - 1.0 } else { p };
                d[o * 52 + c] = g * inv_cnt;
            }
        }
    }

    (loss_sum * inv_cnt, d)
}

struct BeliefMetrics {
    card_ce: f64,
    uniform_ce: f64,
    tracker_ce: f64,
    blended_ce: f64,
    qs_ce_nn: f64,
    qs_ce_trk: f64,
    qs_ce_blend: f64,
    top1_acc: f64,
    tracker_top1_acc: f64,
    total_cards: usize,
}

fn eval_belief_val(net: &BeliefNet, val: &[BeliefSample]) -> BeliefMetrics {
    const QS_BIT_IDX: usize = 2 * 13 + 10; // 36
    let mut ce_nn = 0.0f64;
    let mut ce_unif = 0.0f64;
    let mut ce_trk = 0.0f64;
    let mut ce_blend = 0.0f64;
    let mut qs_nn = 0.0f64;
    let mut qs_trk = 0.0f64;
    let mut qs_blend = 0.0f64;
    let mut qs_cnt = 0usize;
    let mut top1_nn = 0usize;
    let mut top1_trk = 0usize;
    let mut total = 0usize;

    for s in val {
        let ev = net.eval_features(&s.features);
        for c in 0..52usize {
            let owner = s.true_owner_rel[c];
            if owner >= 3 {
                continue;
            }
            let suit_bit = 1u8 << (c / 13);
            let voids = [
                (s.opp_voids[0] & suit_bit) != 0,
                (s.opp_voids[1] & suit_bit) != 0,
                (s.opp_voids[2] & suit_bit) != 0,
            ];
            let valid_cnt = voids.iter().filter(|&&v| !v).count();
            if valid_cnt < 2 {
                continue;
            }
            let p_nn = ev.card_probs(c as u8, voids);
            let nn_l = -(p_nn[owner as usize].max(1e-7).ln()) as f64;
            ce_nn += nn_l;
            ce_unif += (valid_cnt as f64).ln();

            let best_nn = (0..3)
                .filter(|&o| !voids[o])
                .max_by(|&a, &b| p_nn[a].total_cmp(&p_nn[b]))
                .unwrap_or(0);
            if best_nn == owner as usize {
                top1_nn += 1;
            }

            if let Some(ref tp) = s.tracker_probs {
                let p_trk = tp[c];
                let trk_l = -(p_trk[owner as usize].max(1e-7).ln()) as f64;
                ce_trk += trk_l;
                let best_trk = (0..3)
                    .filter(|&o| !voids[o])
                    .max_by(|&a, &b| p_trk[a].total_cmp(&p_trk[b]))
                    .unwrap_or(0);
                if best_trk == owner as usize {
                    top1_trk += 1;
                }

                // 50/50 geometric (log-space) blend of tracker + BeliefNet
                let mut b_scores = [f32::NEG_INFINITY; 3];
                let mut max_b = f32::NEG_INFINITY;
                for o in 0..3 {
                    if !voids[o] {
                        let v = 0.5 * p_trk[o].max(1e-7).ln() + 0.5 * p_nn[o].max(1e-7).ln();
                        b_scores[o] = v;
                        if v > max_b {
                            max_b = v;
                        }
                    }
                }
                let mut sum_b = 0.0f32;
                let mut p_b = [0.0f32; 3];
                for o in 0..3 {
                    if !voids[o] {
                        p_b[o] = (b_scores[o] - max_b).exp();
                        sum_b += p_b[o];
                    }
                }
                let p_b_owner = (p_b[owner as usize] / sum_b.max(1e-12)).max(1e-7);
                let bl_l = -(p_b_owner.ln()) as f64;
                ce_blend += bl_l;

                if c == QS_BIT_IDX {
                    qs_nn += nn_l;
                    qs_trk += trk_l;
                    qs_blend += bl_l;
                    qs_cnt += 1;
                }
            }

            total += 1;
        }
    }

    let n = total.max(1) as f64;
    let qn = qs_cnt.max(1) as f64;
    BeliefMetrics {
        card_ce: ce_nn / n,
        uniform_ce: ce_unif / n,
        tracker_ce: ce_trk / n,
        blended_ce: ce_blend / n,
        qs_ce_nn: qs_nn / qn,
        qs_ce_trk: qs_trk / qn,
        qs_ce_blend: qs_blend / qn,
        top1_acc: 100.0 * top1_nn as f64 / n,
        tracker_top1_acc: 100.0 * top1_trk as f64 / n,
        total_cards: total,
    }
}

fn eval_belief_f32_loss(mlp: &FloatMlp, val: &[BeliefSample], threads: usize) -> f64 {
    let chunk_sz = val.len().div_ceil(threads);
    let mut partial = vec![(0.0f64, 0usize); threads];
    std::thread::scope(|sc| {
        for (tid, slot) in partial.iter_mut().enumerate() {
            let start = tid * chunk_sz;
            if start >= val.len() {
                continue;
            }
            let end = (start + chunk_sz).min(val.len());
            let sub = &val[start..end];
            let l0 = &mlp.layers[0];
            let l1 = &mlp.layers[1];
            sc.spawn(move || {
                let mut h1 = [0.0f32; 80];
                let mut out = [0.0f32; BELIEF_OUT];
                let mut ce_sum = 0.0f64;
                let mut cnt = 0usize;
                for s in sub {
                    forward_dense(&l0.w, &l0.b, BELIEF_IN, 80, &s.features, &mut h1, true);
                    forward_dense(&l1.w, &l1.b, 80, BELIEF_OUT, &h1, &mut out, false);
                    for c in 0..52usize {
                        let owner = s.true_owner_rel[c];
                        if owner >= 3 {
                            continue;
                        }
                        let suit_bit = 1u8 << (c / 13);
                        let voids = [
                            (s.opp_voids[0] & suit_bit) != 0,
                            (s.opp_voids[1] & suit_bit) != 0,
                            (s.opp_voids[2] & suit_bit) != 0,
                        ];
                        let logits = [out[c], out[52 + c], out[104 + c]];
                        let mut max_l = f32::NEG_INFINITY;
                        for o in 0..3 {
                            if !voids[o] && logits[o] > max_l {
                                max_l = logits[o];
                            }
                        }
                        let mut sum_e = 0.0f32;
                        for o in 0..3 {
                            if !voids[o] {
                                sum_e += (logits[o] - max_l).exp();
                            }
                        }
                        let p =
                            ((logits[owner as usize] - max_l).exp() / sum_e.max(1e-12)).max(1e-7);
                        ce_sum += -(p.ln()) as f64;
                        cnt += 1;
                    }
                }
                *slot = (ce_sum, cnt);
            });
        }
    });
    let total_ce: f64 = partial.iter().map(|x| x.0).sum();
    let total_cnt: usize = partial.iter().map(|x| x.1).sum();
    total_ce / total_cnt.max(1) as f64
}

fn train_belief_net(train: &[BeliefSample], val: &[BeliefSample], cfg: &Config) -> QuantizedMlp {
    eprintln!(
        "\n=== Training BeliefNet (160->80->156) | train={} val={} epochs={} + {} QAT ===",
        train.len(),
        val.len(),
        cfg.epochs_belief,
        cfg.qat_epochs
    );
    let mut mlp = FloatMlp::new(MODEL_KIND_BELIEF, &BELIEF_LAYER_DIMS, 1003);
    let mut rng = SmallRng::seed_from_u64(2003);
    let mut indices: Vec<usize> = (0..train.len()).collect();
    let batches_per_epoch = train.len().div_ceil(cfg.batch_size);
    let total_steps = batches_per_epoch * cfg.epochs_belief;
    let mut global_step = 0usize;

    let mut best_val = f64::INFINITY;
    let mut best_mlp = mlp.clone();

    let run_epochs = |mlp: &mut FloatMlp,
                      best_val: &mut f64,
                      best_mlp: &mut FloatMlp,
                      epochs: usize,
                      lr_peak: f32,
                      qat: bool,
                      step_offset: &mut usize,
                      total_s: usize,
                      rng: &mut SmallRng,
                      indices: &mut [usize]| {
        for epoch in 0..epochs {
            let ep_t0 = Instant::now();
            indices.shuffle(rng);
            let mut train_loss = 0.0f64;
            let mut train_cnt = 0usize;

            for batch in indices.chunks(cfg.batch_size) {
                let w_active = mlp.active_weights(qat);
                let b0 = &mlp.layers[0].b;
                let b1 = &mlp.layers[1].b;
                let chunk_sz = batch.len().div_ceil(cfg.threads);
                let mut thread_grads: Vec<MlpGrads> =
                    (0..cfg.threads).map(|_| mlp.zero_grads()).collect();

                std::thread::scope(|sc| {
                    for (tid, tg) in thread_grads.iter_mut().enumerate() {
                        let start = tid * chunk_sz;
                        if start >= batch.len() {
                            continue;
                        }
                        let end = (start + chunk_sz).min(batch.len());
                        let sub = &batch[start..end];
                        let w0 = &w_active[0];
                        let w1 = &w_active[1];

                        sc.spawn(move || {
                            let mut h1 = [0.0f32; 80];
                            let mut out = [0.0f32; BELIEF_OUT];
                            let mut dh1 = [0.0f32; 80];
                            for &idx in sub {
                                let s = &train[idx];
                                forward_dense(w0, b0, BELIEF_IN, 80, &s.features, &mut h1, true);
                                forward_dense(w1, b1, 80, BELIEF_OUT, &h1, &mut out, false);
                                let (loss, d_out) = belief_sample_loss_and_grad(&out, s);
                                tg.loss_sum += loss as f64;
                                tg.count += 1;

                                backward_dense(
                                    w1,
                                    80,
                                    BELIEF_OUT,
                                    &h1,
                                    &d_out,
                                    Some(&mut dh1),
                                    &mut tg.layers[1],
                                );
                                for i in 0..80 {
                                    if h1[i] <= 0.0 {
                                        dh1[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w0,
                                    BELIEF_IN,
                                    80,
                                    &s.features,
                                    &dh1,
                                    None,
                                    &mut tg.layers[0],
                                );
                            }
                        });
                    }
                });

                let mut merged = mlp.zero_grads();
                for tg in thread_grads {
                    merged.loss_sum += tg.loss_sum;
                    merged.count += tg.count;
                    for (dst, src) in merged.layers.iter_mut().zip(tg.layers.iter()) {
                        for (a, &b) in dst.dw.iter_mut().zip(src.dw.iter()) {
                            *a += b;
                        }
                        for (a, &b) in dst.db.iter_mut().zip(src.db.iter()) {
                            *a += b;
                        }
                    }
                }
                train_loss += merged.loss_sum;
                train_cnt += merged.count;

                let lr = cosine_lr(*step_offset, total_s, lr_peak);
                mlp.adamw_step(&merged, lr, cfg.wd);
                *step_offset += 1;
            }

            let val_ce = if qat {
                let q = mlp.to_quantized();
                let net = BeliefNet::from_quantized(&q).expect("valid belief net");
                eval_belief_val(&net, val).card_ce
            } else {
                eval_belief_f32_loss(mlp, val, cfg.threads)
            };
            if val_ce < *best_val {
                *best_val = val_ce;
                *best_mlp = mlp.clone();
            }
            if (epoch + 1).is_multiple_of(5) || epoch + 1 == epochs {
                eprintln!(
                    "[BeliefNet{}] ep {:>2}/{epochs} | train={:.5} val_ce={:.5} best={:.5} ({:.1}s)",
                    if qat { "-QAT" } else { "" },
                    epoch + 1,
                    train_loss / train_cnt.max(1) as f64,
                    val_ce,
                    *best_val,
                    ep_t0.elapsed().as_secs_f32()
                );
            }
        }
    };

    run_epochs(
        &mut mlp,
        &mut best_val,
        &mut best_mlp,
        cfg.epochs_belief,
        cfg.lr,
        false,
        &mut global_step,
        total_steps,
        &mut rng,
        &mut indices,
    );

    let best_f32_ce = eval_belief_f32_loss(&best_mlp, val, cfg.threads);
    let ptq = best_mlp.to_quantized();
    let ptq_net = BeliefNet::from_quantized(&ptq).expect("valid ptq belief net");
    let ptq_m = eval_belief_val(&ptq_net, val);

    let mut chosen_q = ptq;
    let mut chosen_m = ptq_m;

    if cfg.qat_epochs > 0 {
        let mut qat_mlp = best_mlp.clone();
        let mut qat_best_val = chosen_m.card_ce;
        let mut qat_best_mlp = qat_mlp.clone();
        let mut qat_step = 0usize;
        run_epochs(
            &mut qat_mlp,
            &mut qat_best_val,
            &mut qat_best_mlp,
            cfg.qat_epochs,
            cfg.lr * 0.05,
            true,
            &mut qat_step,
            batches_per_epoch * cfg.qat_epochs,
            &mut rng,
            &mut indices,
        );
        let qat_q = qat_best_mlp.to_quantized();
        let qat_net = BeliefNet::from_quantized(&qat_q).expect("valid qat belief net");
        let qat_m = eval_belief_val(&qat_net, val);
        if qat_m.card_ce < chosen_m.card_ce {
            chosen_q = qat_q;
            chosen_m = qat_m;
        }
    }

    let q_delta_pct = 100.0 * (chosen_m.card_ce - best_f32_ce) / best_f32_ce.max(1e-9);
    println!(
        "BELIEFNET_SUMMARY | cards={} | uniform_ce={:.5} tracker_ce={:.5} f32_nn_ce={:.5} i8_nn_ce={:.5} (delta={:+.3}%) blended_ce={:.5} | qs_ce(trk={:.4} nn={:.4} blend={:.4}) | top1_nn={:.2}% top1_trk={:.2}%",
        chosen_m.total_cards,
        chosen_m.uniform_ce,
        chosen_m.tracker_ce,
        best_f32_ce,
        chosen_m.card_ce,
        q_delta_pct,
        chosen_m.blended_ce,
        chosen_m.qs_ce_trk,
        chosen_m.qs_ce_nn,
        chosen_m.qs_ce_blend,
        chosen_m.top1_acc,
        chosen_m.tracker_top1_acc,
    );
    chosen_q
}

// ============================================================================
// Single-Call Release Inference Latency Benchmark
// ============================================================================

fn benchmark_inference(out_dir: &std::path::Path) {
    let pass_bytes = std::fs::read(out_dir.join("pass_net.bin")).expect("read pass_net.bin");
    let play_bytes = std::fs::read(out_dir.join("play_net.bin")).expect("read play_net.bin");
    let belief_bytes = std::fs::read(out_dir.join("belief_net.bin")).expect("read belief_net.bin");

    let pnet = PassNet::from_bytes(&pass_bytes).expect("parse pass_net");
    let plnet = PlayNet::from_bytes(&play_bytes).expect("parse play_net");
    let bnet = BeliefNet::from_bytes(&belief_bytes).expect("parse belief_net");

    let pass_f = [0.25f32; PASS_IN];
    let play_f = [0.25f32; PLAY_IN];
    let belief_f = [0.25f32; BELIEF_IN];

    fn median_us(sink: &mut f32, mut f: impl FnMut() -> f32) -> f64 {
        let batch_iters = 1_000usize;
        let batches = 21usize;
        for _ in 0..500 {
            *sink += f();
        }
        let mut samples = Vec::with_capacity(batches);
        for _ in 0..batches {
            let t = Instant::now();
            for _ in 0..batch_iters {
                *sink += f();
            }
            samples.push(t.elapsed().as_secs_f64() * 1e6 / batch_iters as f64);
        }
        samples.sort_by(f64::total_cmp);
        samples[batches / 2]
    }

    let mut sink = 0.0f32;
    let pass_us = median_us(&mut sink, || {
        pnet.eval_features(std::hint::black_box(&pass_f))
            .expected_pen_self
    });
    let play_us = median_us(&mut sink, || {
        plnet
            .eval_features(std::hint::black_box(&play_f))
            .rem_pen_rel[0]
    });
    let belief_us = median_us(&mut sink, || {
        bnet.eval_features(std::hint::black_box(&belief_f)).logits[0][0]
    });

    std::hint::black_box(sink);
    println!(
        "LATENCY_BENCH | PassNet={:.2} us (286 passes={:.2} ms) | PlayNet={:.2} us | BeliefNet={:.2} us | weights={} + {} + {} = {} bytes",
        pass_us,
        pass_us * 286.0 / 1000.0,
        play_us,
        belief_us,
        pass_bytes.len(),
        play_bytes.len(),
        belief_bytes.len(),
        pass_bytes.len() + play_bytes.len() + belief_bytes.len(),
    );
}

fn main() {
    let cfg = parse_args();
    if cfg.benchmark_only {
        benchmark_inference(&cfg.out_dir);
        return;
    }

    verify_seed_hygiene(&cfg);
    std::fs::create_dir_all(&cfg.out_dir).expect("create out_dir");

    eprintln!(
        "nn_trainer: threads={} rounds={} (seeds {}..{}) val_rounds={} (seeds {}..{}) difficulty={:?} search_pct={}% out_dir={}",
        cfg.threads,
        cfg.rounds,
        cfg.seed_start,
        cfg.seed_start + cfg.rounds as u64,
        cfg.val_rounds,
        cfg.val_seed_start,
        cfg.val_seed_start + cfg.val_rounds as u64,
        cfg.difficulty,
        cfg.search_pct,
        cfg.out_dir.display()
    );

    let val_data = generate_dataset(
        "VAL",
        cfg.val_rounds,
        cfg.val_seed_start,
        cfg.difficulty,
        cfg.search_pct,
        cfg.threads,
        true,
    );

    // Evaluate currently embedded weights on the exact same held-out validation set
    // for an apples-to-apples Gen-N vs Gen-(N+1) comparison.
    if matches!(cfg.only, TrainTarget::All | TrainTarget::Pass) {
        let m = eval_pass_val(pass_net(), &val_data.pass);
        println!(
            "PASSNET_BASELINE | i8_val={:.5} | rmse_self={:.3} mae_self={:.3} rmse_tgt={:.3} | moon_auc_self={:.4} moon_auc_tgt={:.4}",
            m.val_loss, m.rmse_self, m.mae_self, m.rmse_target, m.auc_moon_self, m.auc_moon_target,
        );
    }
    if matches!(cfg.only, TrainTarget::All | TrainTarget::Play) {
        let m = eval_play_val(play_net(), &val_data.play);
        println!(
            "PLAYNET_BASELINE | i8_val={:.5} | rem_rmse_all={:.3} rem_rmse_self={:.3} mae_self={:.3} | moon_auc={:.4} | pol_ce={:.4} top1={:.2}% top2={:.2}%",
            m.val_loss,
            m.rem_pen_rmse_all,
            m.rem_pen_rmse_self,
            m.rem_pen_mae_self,
            m.moon_auc_all,
            m.policy_ce,
            m.policy_top1,
            m.policy_top2,
        );
    }
    if matches!(cfg.only, TrainTarget::All | TrainTarget::Belief) {
        let m = eval_belief_val(belief_net(), &val_data.belief);
        println!(
            "BELIEFNET_BASELINE | cards={} | uniform_ce={:.5} tracker_ce={:.5} i8_nn_ce={:.5} blended_ce={:.5} | qs_ce(trk={:.4} nn={:.4} blend={:.4}) | top1_nn={:.2}% top1_trk={:.2}%",
            m.total_cards,
            m.uniform_ce,
            m.tracker_ce,
            m.card_ce,
            m.blended_ce,
            m.qs_ce_trk,
            m.qs_ce_nn,
            m.qs_ce_blend,
            m.top1_acc,
            m.tracker_top1_acc,
        );
    }

    let train_data = generate_dataset(
        "TRAIN",
        cfg.rounds,
        cfg.seed_start,
        cfg.difficulty,
        cfg.search_pct,
        cfg.threads,
        false,
    );

    if matches!(cfg.only, TrainTarget::All | TrainTarget::Pass) {
        let q = train_pass_net(&train_data.pass, &val_data.pass, &cfg);
        let bytes = q.to_bytes();
        let path = cfg.out_dir.join("pass_net.bin");
        std::fs::write(&path, &bytes).expect("write pass_net.bin");
        eprintln!("Wrote {} ({} bytes)", path.display(), bytes.len());
    }

    if matches!(cfg.only, TrainTarget::All | TrainTarget::Play) {
        let q = train_play_net(&train_data.play, &val_data.play, &cfg);
        let bytes = q.to_bytes();
        let path = cfg.out_dir.join("play_net.bin");
        std::fs::write(&path, &bytes).expect("write play_net.bin");
        eprintln!("Wrote {} ({} bytes)", path.display(), bytes.len());
    }

    if matches!(cfg.only, TrainTarget::All | TrainTarget::Belief) {
        let q = train_belief_net(&train_data.belief, &val_data.belief, &cfg);
        let bytes = q.to_bytes();
        let path = cfg.out_dir.join("belief_net.bin");
        std::fs::write(&path, &bytes).expect("write belief_net.bin");
        eprintln!("Wrote {} ({} bytes)", path.display(), bytes.len());
    }

    benchmark_inference(&cfg.out_dir);
}
