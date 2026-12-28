//! Multi-threaded pure-Rust self-play dataset generator and AdamW + QAT trainer
//! for MDHearts v2 neural evaluators (`PassNet` v2, `PlayNet` v2, `BeliefNet` v2).
//!
//! Expert iteration: self-play uses the bots with the *embedded* weights, so leave every
//! `MDH_NN_*` override unset. Run in release mode under `nice -n 19` on FLUX:
//! ```text
//! MDH_HARD_DETERMINISTIC=1 nice -n 19 cargo run --release -p hearts-app --example nn_trainer -- \
//!     --threads 16 --rounds 30000 --val-rounds 2000 --seed-start 700000 \
//!     --val-seed-start 900000 --rollout-k 6 --baseline-dir crates/hearts-app/src/bot/weights \
//!     --out-dir .scratch/gen3 < /dev/null
//! ```
//! `--baseline-dir` scores those weights on the same validation set and adds a warm-started
//! candidate per net next to the fresh one; the better held-out loss is written to `--out-dir`.

use hearts_app::bot::nn_eval::{
    BELIEF_H1, BELIEF_H2, BELIEF_IN, BELIEF_LAYER_DIMS, BELIEF_OUT, BeliefNet, MODEL_KIND_BELIEF,
    MODEL_KIND_PASS, MODEL_KIND_PLAY, PASS_H1, PASS_H2, PASS_IN, PASS_LAYER_DIMS, PASS_OUT,
    PLAY_H1, PLAY_H2, PLAY_IN, PLAY_LAYER_DIMS, PLAY_OUT, PassNet, PlayNet, PlayStateView,
    QuantizedLayer, QuantizedMlp, belief_net, card_to_bit, extract_belief_features,
    extract_pass_features, extract_play_features, hand_to_mask, relative_scores, sigmoid,
};
use hearts_app::bot::search_deep::{trainer_bootstrap_pass_worlds, trainer_bootstrap_play_worlds};
use hearts_app::bot::{BotDifficulty, PassPlanner, PlayPlanner, PlayPlannerHard};
use hearts_app::controller::GameController;
use hearts_core::game::match_state::MatchState;
use hearts_core::model::card::Card;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::round::RoundPhase;
use rand::rngs::SmallRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

// ============================================================================
// CLI Configuration
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolMode {
    Mixed35Normal, // 35% Normal-inclusive tables + 65% strong Hard/Search tables
    NormalOnly,    // 100% Normal-inclusive tables (snnn, hnnn, shnn, nnnn)
    StrongOnly,    // 100% strong tables (shsh, ssss, hhhh)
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
    rollout_k: usize,
    epochs_pass: usize,
    epochs_play: usize,
    epochs_belief: usize,
    qat_epochs: usize,
    batch_size: usize,
    lr: f32,
    wd: f32,
    out_dir: PathBuf,
    baseline_dir: Option<PathBuf>,
    only: TrainTarget,
    benchmark_only: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            threads: 16,
            rounds: 36_000,
            val_rounds: 2_000,
            seed_start: 700_000,
            val_seed_start: 900_000,
            rollout_k: 6,
            epochs_pass: 35,
            epochs_play: 28,
            epochs_belief: 28,
            qat_epochs: 4,
            batch_size: 512,
            lr: 2.0e-3,
            wd: 1.0e-4,
            out_dir: PathBuf::from("crates/hearts-app/src/bot/weights"),
            baseline_dir: None,
            only: TrainTarget::All,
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
            "--rollout-k" => {
                if let Some(v) = args.next().and_then(|s| s.parse().ok()) {
                    cfg.rollout_k = v;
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
            "--baseline-dir" => {
                if let Some(v) = args.next() {
                    cfg.baseline_dir = Some(PathBuf::from(v));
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
    cfg.rollout_k = cfg.rollout_k.max(1);
    cfg
}

/// Self-play strength depends on every `MDH_*` override, so print them all before generating.
fn log_self_play_env() {
    let mut vars: Vec<_> = std::env::vars_os()
        .filter(|(k, _)| k.to_string_lossy().starts_with("MDH_"))
        .collect();
    vars.sort();
    eprintln!("=== EXPERT ITERATION: self-play bots use the embedded weights ===");
    for (k, v) in &vars {
        eprintln!("  env {}={}", k.to_string_lossy(), v.to_string_lossy());
    }
    if !vars.iter().any(|(k, _)| k == "MDH_HARD_DETERMINISTIC") {
        eprintln!("  WARNING: MDH_HARD_DETERMINISTIC unset; labels depend on wall-clock load");
    }
    if vars
        .iter()
        .any(|(k, _)| k.to_string_lossy().starts_with("MDH_NN_"))
    {
        eprintln!("  WARNING: MDH_NN_* override active; self-play is NOT the default bot");
    } else {
        eprintln!("  MDH_NN_*: none set (default net weights active)");
    }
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
    eff_pen_self: f32,
    eff_pen_target: f32,
    moon_self: f32,
    moon_target: f32,
}

#[derive(Clone, Copy)]
struct PlaySample {
    view: PlayStateView,
    legal_mask: u64,
    chosen_bit: u8,
    policy_valid: bool,
    rem_pen_rel: [f32; 4],
    moon_prob_rel: [f32; 4],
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
    /// Only populated for validation samples: production `WorldSampler` log-weights minus the
    /// embedded net's `alpha * log_prob` term, i.e. `(1 - alpha) * r12 + 1.0 * r89`. Adding
    /// `alpha * log_prob` of any candidate net gives the posterior production would sample from.
    prod_rest: Option<Box<[[f32; 3]; 52]>>,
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
// Self-Play Simulation (Mixed Normal + Strong Tables, K-Rollout + Exact EG)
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
        [0, 0, 0, 0]
    } else if roll < 0.82 {
        let base = rng.gen_range(8u32..65u32);
        let mut s = [0u32; 4];
        for slot in &mut s {
            let delta = rng.gen_range(0u32..32u32);
            *slot = (base + delta).min(96);
        }
        s
    } else if roll < 0.85 {
        // Overtime: a match only continues past 100 while the lowest score is tied.
        let low = rng.gen_range(55u32..98u32);
        let mut s = [low, low, rng.gen_range(100u32..122u32), 0];
        s[3] = rng.gen_range(low..122u32);
        s.shuffle(rng);
        s
    } else {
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

fn table_difficulties(round_idx: usize, mode: PoolMode) -> [BotDifficulty; 4] {
    use BotDifficulty::{FutureHard as H, NormalHeuristic as N, SearchLookahead as S};
    let base = match mode {
        PoolMode::NormalOnly => {
            let slot = round_idx % 35;
            if slot < 10 {
                [S, N, N, N]
            } else if slot < 20 {
                [H, N, N, N]
            } else if slot < 28 {
                [S, H, N, N]
            } else {
                [N, N, N, N]
            }
        }
        PoolMode::StrongOnly => {
            let slot = round_idx % 65;
            if slot < 25 {
                [S, H, S, H]
            } else if slot < 40 {
                [S, S, S, S]
            } else {
                [H, H, H, H]
            }
        }
        PoolMode::Mixed35Normal => {
            let slot = round_idx % 100;
            if slot < 10 {
                [S, N, N, N]
            } else if slot < 20 {
                [H, N, N, N]
            } else if slot < 28 {
                [S, H, N, N]
            } else if slot < 35 {
                [N, N, N, N]
            } else if slot < 60 {
                [S, H, S, H]
            } else if slot < 75 {
                [S, S, S, S]
            } else {
                [H, H, H, H]
            }
        }
    };
    let rot = (round_idx / 4) & 3;
    [
        base[rot & 3],
        base[(rot + 1) & 3],
        base[(rot + 2) & 3],
        base[(rot + 3) & 3],
    ]
}

struct PendingPass {
    seat: PlayerPosition,
    rem10: u64,
    pass3: u64,
    rel_scores: [u32; 4],
    extra_eff_self: f32,
    extra_eff_tgt: f32,
    extra_moon_self: f32,
    extra_moon_tgt: f32,
    extra_cnt: u32,
}

struct PendingPlay {
    view: PlayStateView,
    legal_mask: u64,
    chosen_bit: u8,
    policy_valid: bool,
    pen_before: [u8; 4],
    exact_eg_done: bool,
    boot_rem: [f32; 4],
    boot_moon: [f32; 4],
    boot_cnt: u32,
}

/// `DEFAULT_NN_BELIEF_WEIGHT` in `tracker.rs`.
const PROD_BELIEF_ALPHA: f32 = 0.75;

fn simulate_round(
    seed: u64,
    round_idx: usize,
    mode: PoolMode,
    rollout_k: usize,
    is_val: bool,
    out: &mut DatasetChunk,
) {
    let mut rng = SmallRng::seed_from_u64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A);
    let dir = PassingDirection::CYCLE[round_idx & 3];
    let pre_scores = synthetic_scoreboard(&mut rng);
    let seat_diffs = table_difficulties(round_idx, mode);

    let mut match_state =
        MatchState::with_seed_round_direction(seed, 1, dir, PlayerPosition::North);
    match_state.set_pre_round_scores(pre_scores);
    let mut controller = GameController::new_from_match_state(match_state);

    // 1. Passing phase
    let mut pending_passes: Vec<PendingPass> = Vec::with_capacity(4);
    if dir.requires_selection()
        && matches!(
            controller.bot_context(PlayerPosition::North).round.phase(),
            RoundPhase::Passing(_)
        )
    {
        let explore_seat = if !is_val && rng.gen_ratio(35, 100) {
            Some(PlayerPosition::LOOP[rng.gen_range(0..4)])
        } else {
            None
        };

        let mut chosen_passes = [[Card::new(
            hearts_core::model::rank::Rank::Two,
            hearts_core::model::suit::Suit::Clubs,
        ); 3]; 4];
        for seat in PlayerPosition::LOOP {
            controller.set_bot_difficulty(seat_diffs[seat.index()]);
            let ctx = controller.bot_context(seat);
            let hand = ctx.hand();
            let full_mask = hand_to_mask(hand);
            let rel_scores = relative_scores(ctx.scores, seat);

            let pick = if explore_seat == Some(seat) {
                let cands = PassPlanner::pimc_candidates(hand, &ctx);
                if cands.len() >= 2 && rng.gen_ratio(70, 100) {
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

            // Variance-reduced K-world rollouts on training pass samples (never val)
            let (es, et, ms, mt, cnt) = if !is_val && rollout_k > 1 {
                let boot_seed =
                    seed.wrapping_mul(0xD1B5_4A32_D192_ED03) ^ ((seat.index() as u64) + 17);
                trainer_bootstrap_pass_worlds(
                    rem10,
                    pass_mask,
                    seat,
                    dir,
                    ctx.scores,
                    rollout_k - 1,
                    boot_seed,
                )
            } else {
                (0.0, 0.0, 0.0, 0.0, 0)
            };

            pending_passes.push(PendingPass {
                seat,
                rem10,
                pass3: pass_mask,
                rel_scores,
                extra_eff_self: es,
                extra_eff_tgt: et,
                extra_moon_self: ms,
                extra_moon_tgt: mt,
                extra_cnt: cnt,
            });
        }

        for seat in PlayerPosition::LOOP {
            let _ = controller.submit_pass(seat, chosen_passes[seat.index()]);
        }
        let _ = controller.resolve_passes();
    }

    // 2. Playing phase (52 plays)
    let mut pending_plays: Vec<PendingPlay> = Vec::with_capacity(32);

    for play_step in 0..52usize {
        let seat = controller.expected_to_play();
        let legal = controller.legal_moves(seat);
        if legal.is_empty() {
            break;
        }
        let seat_diff = seat_diffs[seat.index()];
        controller.set_bot_difficulty(seat_diff);

        let mut legal_mask = 0u64;
        for &c in &legal {
            legal_mask |= 1u64 << card_to_bit(c);
        }

        let ctx = controller.bot_context(seat);
        let chosen = if legal.len() == 1 {
            legal[0]
        } else if seat_diff == BotDifficulty::NormalHeuristic {
            PlayPlanner::choose(&legal, &ctx).unwrap_or(legal[0])
        } else {
            PlayPlannerHard::choose(&legal, &ctx).unwrap_or(legal[0])
        };
        let chosen_bit = card_to_bit(chosen);
        let is_strong_seat = matches!(
            seat_diff,
            BotDifficulty::FutureHard | BotDifficulty::SearchLookahead
        );

        // Record PlayNet sample on Tricks 1..=12 (steps 0..48):
        // Keep ~55% of multi-legal moves and ~15% of forced moves on train (~70% on val).
        if play_step < 48 {
            let keep_play = if is_val {
                if legal.len() >= 2 {
                    true
                } else {
                    rng.gen_ratio(20, 100)
                }
            } else if legal.len() >= 2 {
                rng.gen_ratio(55, 100)
            } else {
                rng.gen_ratio(15, 100)
            };
            if keep_play {
                let view = PlayStateView::from_ctx(&ctx);
                let pen_before = ctx.round.penalty_totals();
                let policy_valid = is_strong_seat && legal.len() >= 2;
                let (exact_eg_done, boot_rem, boot_moon, boot_cnt) = if !is_val && rollout_k > 1 {
                    let use_exact_eg = ctx.hand().len() <= 6;
                    let boot_seed = seed.wrapping_mul(0x94D0_49BB_1331_11EB)
                        ^ ((play_step as u64) * 0xBF58_476D_1CE4_E5B9);
                    let (sr, sm, cnt) =
                        trainer_bootstrap_play_worlds(&ctx, rollout_k - 1, use_exact_eg, boot_seed);
                    (use_exact_eg && cnt > 0, sr, sm, cnt)
                } else {
                    (false, [0.0; 4], [0.0; 4], 0)
                };
                pending_plays.push(PendingPlay {
                    view,
                    legal_mask,
                    chosen_bit,
                    policy_valid,
                    pen_before,
                    exact_eg_done,
                    boot_rem,
                    boot_moon,
                    boot_cnt,
                });
            }
        }

        // Record BeliefNet sample on Tricks 1..=12 (steps 1..48).
        if (1..48).contains(&play_step)
            && (if is_val {
                rng.gen_ratio(45, 100)
            } else {
                rng.gen_ratio(40, 100)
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

            // Trick 12 has at most 6 hidden cards, so accept its smaller samples too.
            if uncertain_cnt >= if play_step < 44 { 4 } else { 2 } {
                let features = extract_belief_features(&ctx);
                let prod_rest = is_val.then(|| {
                    let prod = ctx.tracker.world_sampler_log_weights(observer, ctx.round);
                    let unseen = opp_seats
                        .iter()
                        .fold(0u64, |m, &o| m | hand_to_mask(ctx.round.hand(o)));
                    let nn = belief_net()
                        .eval_features(&features)
                        .masked_log_probs(unseen, opp_voids);
                    let mut rest = Box::new([[0.0f32; 3]; 52]);
                    for (bit, row) in rest.iter_mut().enumerate() {
                        for (o, slot) in row.iter_mut().enumerate() {
                            if nn[o][bit].is_finite() {
                                *slot = prod[opp_seats[o].index()][bit]
                                    - PROD_BELIEF_ALPHA * nn[o][bit];
                            }
                        }
                    }
                    rest
                });
                out.belief.push(BeliefSample {
                    features,
                    true_owner_rel,
                    opp_voids,
                    tracker_probs,
                    prod_rest,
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
        return;
    }

    let final_eff = apply_moon_scoring(final_raw);
    let moon_flags = [
        f32::from(u8::from(final_raw[0] == 26)),
        f32::from(u8::from(final_raw[1] == 26)),
        f32::from(u8::from(final_raw[2] == 26)),
        f32::from(u8::from(final_raw[3] == 26)),
    ];
    if final_raw.contains(&26) {
        out.moon_rounds += 1;
    }

    for pp in pending_passes {
        let target = dir.target(pp.seat);
        let denom = (1 + pp.extra_cnt) as f32;
        out.pass.push(PassSample {
            rem10_mask: pp.rem10,
            pass3_mask: pp.pass3,
            dir,
            rel_scores: pp.rel_scores,
            eff_pen_self: (final_eff[pp.seat.index()] as f32 + pp.extra_eff_self) / denom,
            eff_pen_target: (final_eff[target.index()] as f32 + pp.extra_eff_tgt) / denom,
            moon_self: (moon_flags[pp.seat.index()] + pp.extra_moon_self) / denom,
            moon_target: (moon_flags[target.index()] + pp.extra_moon_tgt) / denom,
        });
    }

    for pl in pending_plays {
        let base = (pl.view.seat & 3) as usize;
        let mut rem_pen_rel = [0.0f32; 4];
        let mut moon_prob_rel = [0.0f32; 4];
        if pl.exact_eg_done {
            let inv = 1.0 / (pl.boot_cnt as f32);
            for rel in 0..4 {
                rem_pen_rel[rel] = pl.boot_rem[rel] * inv;
                moon_prob_rel[rel] = pl.boot_moon[rel] * inv;
            }
        } else {
            let denom = (1 + pl.boot_cnt) as f32;
            for rel in 0..4 {
                let abs = (base + rel) & 3;
                let actual_rem = final_raw[abs].saturating_sub(pl.pen_before[abs]) as f32;
                rem_pen_rel[rel] = (actual_rem + pl.boot_rem[rel]) / denom;
                moon_prob_rel[rel] = (moon_flags[abs] + pl.boot_moon[rel]) / denom;
            }
        }
        out.play.push(PlaySample {
            view: pl.view,
            legal_mask: pl.legal_mask,
            chosen_bit: pl.chosen_bit,
            policy_valid: pl.policy_valid,
            rem_pen_rel,
            moon_prob_rel,
        });
    }

    out.rounds_done += 1;
}

fn generate_dataset(
    label: &str,
    rounds: usize,
    seed_start: u64,
    mode: PoolMode,
    rollout_k: usize,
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
                    simulate_round(seed, r, mode, rollout_k, is_val, chunk);

                    if tid == 0 && (r + 1).is_multiple_of(1000) {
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
    w: Vec<f32>,
    b: Vec<f32>,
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
        QuantizedLayer::quantize_from_f32_mse(self.in_dim, self.out_dim, &self.w, &self.b)
    }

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

    fn from_quantized(q: &QuantizedMlp) -> Self {
        let mut mlp = Self::new(
            q.kind,
            &q.layers
                .iter()
                .map(|l| (l.in_dim, l.out_dim))
                .collect::<Vec<_>>(),
            0,
        );
        for (dst, src) in mlp.layers.iter_mut().zip(&q.layers) {
            dst.w = src.dequantize_weights();
            dst.b.clone_from(&src.biases);
        }
        mlp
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
// Quantization Statistics & Baseline Evaluation
// ============================================================================

/// `(avg |q|, max over rows of max|q| / p95|q|)`.
fn q_spread(l: &QuantizedLayer) -> (f64, f64) {
    let avg = l.weights.iter().map(|&q| f64::from(q).abs()).sum::<f64>() / l.weights.len() as f64;
    let worst = l
        .weights
        .chunks(l.in_dim)
        .map(|row| {
            let mut a: Vec<f64> = row.iter().map(|&q| f64::from(q).abs()).collect();
            a.sort_by(f64::total_cmp);
            a[a.len() - 1] / a[(a.len() - 1) * 95 / 100].max(1.0)
        })
        .fold(0.0, f64::max);
    (avg, worst)
}

fn log_quant_spread(tag: &str, q: &QuantizedMlp) {
    for (i, l) in q.layers.iter().enumerate() {
        let (avg, worst) = q_spread(l);
        println!("QUANT[{tag}] L{i} | avg|q|={avg:.2} max(max/p95)={worst:.2}");
    }
}

/// Compare absmax against the exported MSE-optimal quantization of the same float weights.
fn log_quant_gain(tag: &str, mlp: &FloatMlp) {
    for (i, l) in mlp.layers.iter().enumerate() {
        let mse = |q: &QuantizedLayer| {
            let deq = q.dequantize_weights();
            let sse: f64 =
                l.w.iter()
                    .zip(&deq)
                    .map(|(a, b)| f64::from(a - b).powi(2))
                    .sum();
            sse / l.w.len() as f64
        };
        let abs = QuantizedLayer::quantize_from_f32(l.in_dim, l.out_dim, &l.w, &l.b);
        let opt = l.quantize();
        let ((a_avg, a_worst), (o_avg, o_worst)) = (q_spread(&abs), q_spread(&opt));
        println!(
            "QUANT[{tag}] L{i} | mse {:.4e} -> {:.4e} | avg|q| {a_avg:.2} -> {o_avg:.2} | max(max/p95) {a_worst:.2} -> {o_worst:.2} (absmax -> mse-optimal)",
            mse(&abs),
            mse(&opt),
        );
    }
}

fn load_quantized(dir: &Path, file: &str, kind: u8, dims: &[(usize, usize)]) -> QuantizedMlp {
    let bytes = std::fs::read(dir.join(file)).expect("read baseline weights");
    QuantizedMlp::from_bytes(&bytes, kind, dims).expect("parse baseline weights")
}

// ============================================================================
// 1. PassNet v2 Training & Evaluation (160 -> 128 -> 64 -> 4)
// ============================================================================

fn pass_sample_loss_and_grad(raw: &[f32; PASS_OUT], s: &PassSample) -> (f32, [f32; PASS_OUT]) {
    let mut d = [0.0f32; PASS_OUT];
    let y0 = s.eff_pen_self / 26.0;
    let y1 = s.eff_pen_target / 26.0;
    // Wider Huber (delta = 0.25 = 6.5 pts) on variance-reduced K=6 targets avoids median shrinkage.
    let (l0, g0) = huber(raw[0], y0, 0.25);
    let (l1, g1) = huber(raw[1], y1, 0.25);
    d[0] = 4.0 * g0;
    d[1] = 4.0 * g1;

    // Unweighted moon BCE (w_pos = 1.0, w_neg = 1.0, overall 0.5) -> calibrated probabilities.
    let (l2, g2) = bce_with_logits(raw[2], s.moon_self);
    let (l3, g3) = bce_with_logits(raw[3], s.moon_target);
    d[2] = 0.5 * g2;
    d[3] = 0.5 * g3;

    (4.0 * (l0 + l1) + 0.5 * (l2 + l3), d)
}

struct PassMetrics {
    val_loss: f64,
    rmse_self: f64,
    mae_self: f64,
    rmse_target: f64,
    auc_moon_self: f64,
    auc_moon_target: f64,
    mean_pred_moon_self: f64,
    mean_true_moon_self: f64,
    mean_pred_moon_tgt: f64,
    mean_true_moon_tgt: f64,
}

fn eval_pass_with_fn(
    val: &[PassSample],
    mut eval_fn: impl FnMut(&[f32; PASS_IN]) -> [f32; PASS_OUT],
) -> PassMetrics {
    let mut loss_sum = 0.0f64;
    let mut sq_self = 0.0f64;
    let mut abs_self = 0.0f64;
    let mut sq_tgt = 0.0f64;
    let mut pred_ms = 0.0f64;
    let mut true_ms = 0.0f64;
    let mut pred_mt = 0.0f64;
    let mut true_mt = 0.0f64;
    let mut moon_self_pairs = Vec::with_capacity(val.len());
    let mut moon_tgt_pairs = Vec::with_capacity(val.len());

    for s in val {
        let f = extract_pass_features(s.rem10_mask, s.pass3_mask, s.dir, s.rel_scores);
        let raw = eval_fn(&f);
        let (l, _) = pass_sample_loss_and_grad(&raw, s);
        loss_sum += l as f64;
        let pred_self = (raw[0] * 26.0).clamp(0.0, 26.0) as f64;
        let pred_tgt = (raw[1] * 26.0).clamp(0.0, 26.0) as f64;
        let err_s = pred_self - s.eff_pen_self as f64;
        let err_t = pred_tgt - s.eff_pen_target as f64;
        sq_self += err_s * err_s;
        abs_self += err_s.abs();
        sq_tgt += err_t * err_t;
        let pms = sigmoid(raw[2]);
        let pmt = sigmoid(raw[3]);
        pred_ms += pms as f64;
        true_ms += s.moon_self as f64;
        pred_mt += pmt as f64;
        true_mt += s.moon_target as f64;
        moon_self_pairs.push((pms, s.moon_self > 0.5));
        moon_tgt_pairs.push((pmt, s.moon_target > 0.5));
    }
    let n = val.len().max(1) as f64;
    PassMetrics {
        val_loss: loss_sum / n,
        rmse_self: (sq_self / n).sqrt(),
        mae_self: abs_self / n,
        rmse_target: (sq_tgt / n).sqrt(),
        auc_moon_self: compute_roc_auc(&mut moon_self_pairs),
        auc_moon_target: compute_roc_auc(&mut moon_tgt_pairs),
        mean_pred_moon_self: pred_ms / n,
        mean_true_moon_self: true_ms / n,
        mean_pred_moon_tgt: pred_mt / n,
        mean_true_moon_tgt: true_mt / n,
    }
}

fn eval_pass_val(net: &PassNet, val: &[PassSample]) -> PassMetrics {
    eval_pass_with_fn(val, |f| net.eval_raw(f))
}

fn print_pass_metrics(tag: &str, m: &PassMetrics) {
    println!(
        "PASSNET[{tag}] i8_val={:.5} | rmse_self={:.3} mae_self={:.3} rmse_tgt={:.3} | moon_auc_self={:.4} moon_auc_tgt={:.4} | moon_cal(self={:.4}/{:.4} tgt={:.4}/{:.4})",
        m.val_loss,
        m.rmse_self,
        m.mae_self,
        m.rmse_target,
        m.auc_moon_self,
        m.auc_moon_target,
        m.mean_pred_moon_self,
        m.mean_true_moon_self,
        m.mean_pred_moon_tgt,
        m.mean_true_moon_tgt,
    );
}

fn eval_pass_f32_loss(mlp: &FloatMlp, val: &[PassSample]) -> f64 {
    let mut loss_sum = 0.0f64;
    let mut h1 = [0.0f32; PASS_H1];
    let mut h2 = [0.0f32; PASS_H2];
    let mut out = [0.0f32; PASS_OUT];
    for s in val {
        let f = extract_pass_features(s.rem10_mask, s.pass3_mask, s.dir, s.rel_scores);
        forward_dense(
            &mlp.layers[0].w,
            &mlp.layers[0].b,
            PASS_IN,
            PASS_H1,
            &f,
            &mut h1,
            true,
        );
        forward_dense(
            &mlp.layers[1].w,
            &mlp.layers[1].b,
            PASS_H1,
            PASS_H2,
            &h1,
            &mut h2,
            true,
        );
        forward_dense(
            &mlp.layers[2].w,
            &mlp.layers[2].b,
            PASS_H2,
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

fn train_pass_net(
    train: &[PassSample],
    val: &[PassSample],
    init: Option<&QuantizedMlp>,
    cfg: &Config,
) -> (f64, QuantizedMlp) {
    eprintln!(
        "\n=== Training PassNet v2 ({PASS_IN}->{PASS_H1}->{PASS_H2}->{PASS_OUT}) | train={} val={} epochs={} + {} QAT ===",
        train.len(),
        val.len(),
        cfg.epochs_pass,
        cfg.qat_epochs
    );
    let (mut mlp, label, lr_peak) = match init {
        Some(q) => (FloatMlp::from_quantized(q), "warm", cfg.lr * 0.5),
        None => (
            FloatMlp::new(MODEL_KIND_PASS, &PASS_LAYER_DIMS, 1001),
            "fresh",
            cfg.lr,
        ),
    };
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
                            let mut h1 = [0.0f32; PASS_H1];
                            let mut h2 = [0.0f32; PASS_H2];
                            let mut out = [0.0f32; PASS_OUT];
                            let mut dh2 = [0.0f32; PASS_H2];
                            let mut dh1 = [0.0f32; PASS_H1];
                            for &idx in sub {
                                let s = &train[idx];
                                let f = extract_pass_features(
                                    s.rem10_mask,
                                    s.pass3_mask,
                                    s.dir,
                                    s.rel_scores,
                                );
                                forward_dense(w0, b0, PASS_IN, PASS_H1, &f, &mut h1, true);
                                forward_dense(w1, b1, PASS_H1, PASS_H2, &h1, &mut h2, true);
                                forward_dense(w2, b2, PASS_H2, PASS_OUT, &h2, &mut out, false);
                                let (loss, d_out) = pass_sample_loss_and_grad(&out, s);
                                tg.loss_sum += loss as f64;
                                tg.count += 1;

                                backward_dense(
                                    w2,
                                    PASS_H2,
                                    PASS_OUT,
                                    &h2,
                                    &d_out,
                                    Some(&mut dh2),
                                    &mut tg.layers[2],
                                );
                                for i in 0..PASS_H2 {
                                    if h2[i] <= 0.0 {
                                        dh2[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w1,
                                    PASS_H1,
                                    PASS_H2,
                                    &h1,
                                    &dh2,
                                    Some(&mut dh1),
                                    &mut tg.layers[1],
                                );
                                for i in 0..PASS_H1 {
                                    if h1[i] <= 0.0 {
                                        dh1[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w0,
                                    PASS_IN,
                                    PASS_H1,
                                    &f,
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
                    "[PassNet:{label}{}] ep {:>2}/{epochs} | train={:.5} val={:.5} best={:.5}",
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
        lr_peak,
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
    let mut chosen_f = best_mlp.clone();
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
            chosen_f = qat_best_mlp;
            chosen_m = qat_m;
        }
    }

    print_pass_metrics(label, &chosen_m);
    println!("PASSNET[{label}] f32_val={best_f32_val:.5}");
    log_quant_gain(&format!("pass:{label}"), &chosen_f);
    (chosen_m.val_loss, chosen_q)
}

// ============================================================================
// 2. PlayNet v2 Training & Evaluation (224 -> 160 -> 96 -> 60)
// ============================================================================

fn play_sample_loss_and_grad(raw: &[f32; PLAY_OUT], s: &PlaySample) -> (f32, [f32; PLAY_OUT]) {
    let mut d = [0.0f32; PLAY_OUT];
    let mut total_loss = 0.0f32;

    // Value head [0..4]: wider Huber (delta = 0.25) on variance-reduced remaining raw penalties / 26.0
    for i in 0..4 {
        let target = s.rem_pen_rel[i] / 26.0;
        let (l, g) = huber(raw[i], target, 0.25);
        total_loss += 4.0 * l;
        d[i] = 4.0 * g;
    }

    // Moon head [4..8]: UNWEIGHTED BCE (w_pos = 1.0, w_neg = 1.0, overall 0.5) -> calibrated probs!
    for i in 0..4 {
        let (l, g) = bce_with_logits(raw[4 + i], s.moon_prob_rel[i]);
        total_loss += 0.5 * l;
        d[4 + i] = 0.5 * g;
    }

    // Policy head [8..60]: masked CE over legal moves (strong seats with >= 2 legal moves only)
    let legal = s.legal_mask;
    if s.policy_valid && legal.count_ones() >= 2 {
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
    moon_bce: f64,
    moon_auc_all: f64,
    mean_pred_moon: f64,
    mean_true_moon: f64,
    policy_ce: f64,
    policy_top1: f64,
    policy_top2: f64,
}

fn eval_play_with_fn(
    val: &[PlaySample],
    mut eval_fn: impl FnMut(&[f32; PLAY_IN]) -> [f32; PLAY_OUT],
) -> PlayMetrics {
    let mut loss_sum = 0.0f64;
    let mut sq_all = 0.0f64;
    let mut sq_self = 0.0f64;
    let mut abs_self = 0.0f64;
    let mut pred_m = 0.0f64;
    let mut true_m = 0.0f64;
    let mut moon_bce = 0.0f64;
    let mut moon_pairs = Vec::with_capacity(val.len() * 4);
    let mut pol_ce = 0.0f64;
    let mut pol_top1 = 0usize;
    let mut pol_top2 = 0usize;
    let mut pol_cnt = 0usize;

    for s in val {
        let f = extract_play_features(&s.view);
        let raw = eval_fn(&f);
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
            let pm = sigmoid(raw[4 + i]);
            moon_bce += bce_with_logits(raw[4 + i], s.moon_prob_rel[i]).0 as f64;
            pred_m += pm as f64;
            true_m += s.moon_prob_rel[i] as f64;
            moon_pairs.push((pm, s.moon_prob_rel[i] > 0.5));
        }

        if s.policy_valid && s.legal_mask.count_ones() >= 2 {
            let mut max_l = f32::NEG_INFINITY;
            let mut m = s.legal_mask;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if raw[8 + bit] > max_l {
                    max_l = raw[8 + bit];
                }
                m &= m - 1;
            }
            let mut sum = 0.0f32;
            let mut probs = [0.0f32; 52];
            m = s.legal_mask;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                let e = (raw[8 + bit] - max_l).exp();
                probs[bit] = e;
                sum += e;
                m &= m - 1;
            }
            let inv = 1.0 / sum.max(1e-12);
            let chosen = s.chosen_bit as usize;
            let p_c = probs[chosen] * inv;
            pol_ce += -(p_c.max(1e-7).ln()) as f64;

            let mut better = 0usize;
            m = s.legal_mask;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if bit != chosen && probs[bit] * inv > p_c {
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
        moon_bce: moon_bce / (4.0 * n),
        moon_auc_all: compute_roc_auc(&mut moon_pairs),
        mean_pred_moon: pred_m / (4.0 * n),
        mean_true_moon: true_m / (4.0 * n),
        policy_ce: pol_ce / pn,
        policy_top1: 100.0 * pol_top1 as f64 / pn,
        policy_top2: 100.0 * pol_top2 as f64 / pn,
    }
}

fn eval_play_val(net: &PlayNet, val: &[PlaySample]) -> PlayMetrics {
    eval_play_with_fn(val, |f| net.eval_raw(f))
}

fn print_play_metrics(tag: &str, m: &PlayMetrics) {
    println!(
        "PLAYNET[{tag}] i8_val={:.5} | rem_rmse_all={:.3} rem_rmse_self={:.3} mae_self={:.3} | moon_bce={:.5} moon_auc={:.4} moon_cal={:.4}/{:.4} | pol_ce={:.4} top1={:.2}% top2={:.2}%",
        m.val_loss,
        m.rem_pen_rmse_all,
        m.rem_pen_rmse_self,
        m.rem_pen_mae_self,
        m.moon_bce,
        m.moon_auc_all,
        m.mean_pred_moon,
        m.mean_true_moon,
        m.policy_ce,
        m.policy_top1,
        m.policy_top2,
    );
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
                let mut h1 = [0.0f32; PLAY_H1];
                let mut h2 = [0.0f32; PLAY_H2];
                let mut out = [0.0f32; PLAY_OUT];
                let mut acc = 0.0f64;
                for s in sub {
                    let f = extract_play_features(&s.view);
                    forward_dense(&l0.w, &l0.b, PLAY_IN, PLAY_H1, &f, &mut h1, true);
                    forward_dense(&l1.w, &l1.b, PLAY_H1, PLAY_H2, &h1, &mut h2, true);
                    forward_dense(&l2.w, &l2.b, PLAY_H2, PLAY_OUT, &h2, &mut out, false);
                    let (l, _) = play_sample_loss_and_grad(&out, s);
                    acc += l as f64;
                }
                *slot = acc;
            });
        }
    });
    partial.iter().sum::<f64>() / val.len().max(1) as f64
}

fn train_play_net(
    train: &[PlaySample],
    val: &[PlaySample],
    init: Option<&QuantizedMlp>,
    cfg: &Config,
) -> (f64, QuantizedMlp) {
    eprintln!(
        "\n=== Training PlayNet v2 ({PLAY_IN}->{PLAY_H1}->{PLAY_H2}->{PLAY_OUT}) | train={} val={} epochs={} + {} QAT ===",
        train.len(),
        val.len(),
        cfg.epochs_play,
        cfg.qat_epochs
    );
    let (mut mlp, label, lr_peak) = match init {
        Some(q) => (FloatMlp::from_quantized(q), "warm", cfg.lr * 0.5),
        None => (
            FloatMlp::new(MODEL_KIND_PLAY, &PLAY_LAYER_DIMS, 1002),
            "fresh",
            cfg.lr,
        ),
    };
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
                            let mut h1 = [0.0f32; PLAY_H1];
                            let mut h2 = [0.0f32; PLAY_H2];
                            let mut out = [0.0f32; PLAY_OUT];
                            let mut dh2 = [0.0f32; PLAY_H2];
                            let mut dh1 = [0.0f32; PLAY_H1];
                            for &idx in sub {
                                let s = &train[idx];
                                let f = extract_play_features(&s.view);
                                forward_dense(w0, b0, PLAY_IN, PLAY_H1, &f, &mut h1, true);
                                forward_dense(w1, b1, PLAY_H1, PLAY_H2, &h1, &mut h2, true);
                                forward_dense(w2, b2, PLAY_H2, PLAY_OUT, &h2, &mut out, false);
                                let (loss, d_out) = play_sample_loss_and_grad(&out, s);
                                tg.loss_sum += loss as f64;
                                tg.count += 1;

                                backward_dense(
                                    w2,
                                    PLAY_H2,
                                    PLAY_OUT,
                                    &h2,
                                    &d_out,
                                    Some(&mut dh2),
                                    &mut tg.layers[2],
                                );
                                for i in 0..PLAY_H2 {
                                    if h2[i] <= 0.0 {
                                        dh2[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w1,
                                    PLAY_H1,
                                    PLAY_H2,
                                    &h1,
                                    &dh2,
                                    Some(&mut dh1),
                                    &mut tg.layers[1],
                                );
                                for i in 0..PLAY_H1 {
                                    if h1[i] <= 0.0 {
                                        dh1[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w0,
                                    PLAY_IN,
                                    PLAY_H1,
                                    &f,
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
                    "[PlayNet:{label}{}] ep {:>2}/{epochs} | train={:.5} val={:.5} best={:.5} ({:.1}s)",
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
        lr_peak,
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
    let mut chosen_f = best_mlp.clone();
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
            chosen_f = qat_best_mlp;
            chosen_m = qat_m;
        }
    }

    print_play_metrics(label, &chosen_m);
    println!("PLAYNET[{label}] f32_val={best_f32_val:.5}");
    log_quant_gain(&format!("play:{label}"), &chosen_f);
    (chosen_m.val_loss, chosen_q)
}

// ============================================================================
// 3. BeliefNet v2 Training & Evaluation (224 -> 128 -> 96 -> 156, equal per-card weight)
// ============================================================================

/// Returns unnormalized `(loss_sum, grad_out, card_cnt)` so minibatch gradients divide by total
/// uncertain cards in the minibatch (equal per-card weight across Tricks 1..12!).
fn belief_sample_loss_and_grad(
    raw: &[f32; BELIEF_OUT],
    s: &BeliefSample,
) -> (f32, [f32; BELIEF_OUT], usize) {
    let mut d = [0.0f32; BELIEF_OUT];
    let mut card_cnt = 0usize;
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
        card_cnt += 1;

        for o in 0..3 {
            if !voids[o] {
                let p = exps[o] * inv_e;
                d[o * 52 + c] = if o == owner as usize { p - 1.0 } else { p };
            }
        }
    }

    (loss_sum, d, card_cnt)
}

struct BeliefMetrics {
    card_ce: f64,
    uniform_ce: f64,
    tracker_ce: f64,
    blended_ce_75: f64,
    prod_ce: f64,
    qs_ce_nn: f64,
    qs_ce_trk: f64,
    qs_ce_blend_75: f64,
    qs_ce_prod: f64,
    top1_acc: f64,
    tracker_top1_acc: f64,
    total_cards: usize,
}

/// Owner cross-entropy of `softmax(rest + PROD_BELIEF_ALPHA * ln p_nn)` over non-void seats.
fn blend_ce(rest: [f32; 3], p_nn: [f32; 3], voids: [bool; 3], owner: u8) -> f64 {
    let score = |o: usize| rest[o] + PROD_BELIEF_ALPHA * p_nn[o].max(1e-7).ln();
    let own = score(owner as usize);
    let sum: f32 = (0..3)
        .filter(|&o| !voids[o])
        .map(|o| (score(o) - own).exp())
        .sum();
    f64::from(sum.ln())
}

fn eval_belief_with_fn(
    val: &[BeliefSample],
    mut eval_fn: impl FnMut(&[f32; BELIEF_IN]) -> [[f32; 52]; 3],
) -> BeliefMetrics {
    const QS_BIT_IDX: usize = 2 * 13 + 10;
    let mut ce_nn = 0.0f64;
    let mut ce_unif = 0.0f64;
    let mut ce_trk = 0.0f64;
    let mut ce_blend_75 = 0.0f64;
    let mut qs_nn = 0.0f64;
    let mut qs_trk = 0.0f64;
    let mut qs_blend_75 = 0.0f64;
    let mut ce_prod = 0.0f64;
    let mut qs_prod = 0.0f64;
    let mut qs_cnt = 0usize;
    let mut top1_nn = 0usize;
    let mut top1_trk = 0usize;
    let mut total = 0usize;

    for s in val {
        let logits = eval_fn(&s.features);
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
            let mut max_l = f32::NEG_INFINITY;
            for o in 0..3 {
                if !voids[o] && logits[o][c] > max_l {
                    max_l = logits[o][c];
                }
            }
            let mut p_nn = [0.0f32; 3];
            let mut sum_e = 0.0f32;
            for o in 0..3 {
                if !voids[o] {
                    let e = (logits[o][c] - max_l).exp();
                    p_nn[o] = e;
                    sum_e += e;
                }
            }
            let inv = 1.0 / sum_e.max(1e-12);
            for p in &mut p_nn {
                *p *= inv;
            }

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

            if let (Some(tp), Some(rest)) = (&s.tracker_probs, &s.prod_rest) {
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

                let bl_75 = blend_ce(p_trk.map(|p| 0.25 * p.max(1e-7).ln()), p_nn, voids, owner);
                let prod = blend_ce(rest[c], p_nn, voids, owner);
                ce_blend_75 += bl_75;
                ce_prod += prod;

                if c == QS_BIT_IDX {
                    qs_nn += nn_l;
                    qs_trk += trk_l;
                    qs_blend_75 += bl_75;
                    qs_prod += prod;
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
        blended_ce_75: ce_blend_75 / n,
        prod_ce: ce_prod / n,
        qs_ce_nn: qs_nn / qn,
        qs_ce_trk: qs_trk / qn,
        qs_ce_blend_75: qs_blend_75 / qn,
        qs_ce_prod: qs_prod / qn,
        top1_acc: 100.0 * top1_nn as f64 / n,
        tracker_top1_acc: 100.0 * top1_trk as f64 / n,
        total_cards: total,
    }
}

fn eval_belief_val(net: &BeliefNet, val: &[BeliefSample]) -> BeliefMetrics {
    eval_belief_with_fn(val, |f| net.eval_features(f).logits)
}

fn print_belief_metrics(tag: &str, pool: &str, m: &BeliefMetrics) {
    println!(
        "BELIEFNET[{tag}][{pool}] cards={} | unif={:.5} trk={:.5} nn={:.5} val_blend_ce_75={:.5} prod_blend={:.5} | qs(trk={:.4} nn={:.4} b75={:.4} prod={:.4}) | top1_nn={:.2}% top1_trk={:.2}%",
        m.total_cards,
        m.uniform_ce,
        m.tracker_ce,
        m.card_ce,
        m.blended_ce_75,
        m.prod_ce,
        m.qs_ce_trk,
        m.qs_ce_nn,
        m.qs_ce_blend_75,
        m.qs_ce_prod,
        m.top1_acc,
        m.tracker_top1_acc,
    );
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
            let l2 = &mlp.layers[2];
            sc.spawn(move || {
                let mut h1 = [0.0f32; BELIEF_H1];
                let mut h2 = [0.0f32; BELIEF_H2];
                let mut out = [0.0f32; BELIEF_OUT];
                let mut ce_sum = 0.0f64;
                let mut cnt = 0usize;
                for s in sub {
                    forward_dense(
                        &l0.w,
                        &l0.b,
                        BELIEF_IN,
                        BELIEF_H1,
                        &s.features,
                        &mut h1,
                        true,
                    );
                    forward_dense(&l1.w, &l1.b, BELIEF_H1, BELIEF_H2, &h1, &mut h2, true);
                    forward_dense(&l2.w, &l2.b, BELIEF_H2, BELIEF_OUT, &h2, &mut out, false);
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

fn train_belief_net(
    train: &[BeliefSample],
    val_normal: &[BeliefSample],
    val_strong: &[BeliefSample],
    init: Option<&QuantizedMlp>,
    cfg: &Config,
) -> (f64, QuantizedMlp) {
    eprintln!(
        "\n=== Training BeliefNet v2 ({BELIEF_IN}->{BELIEF_H1}->{BELIEF_H2}->{BELIEF_OUT}) | train={} val_normal={} val_strong={} epochs={} + {} QAT ===",
        train.len(),
        val_normal.len(),
        val_strong.len(),
        cfg.epochs_belief,
        cfg.qat_epochs
    );
    let (mut mlp, label, lr_peak) = match init {
        Some(q) => (FloatMlp::from_quantized(q), "warm", cfg.lr * 0.5),
        None => (
            FloatMlp::new(MODEL_KIND_BELIEF, &BELIEF_LAYER_DIMS, 1003),
            "fresh",
            cfg.lr,
        ),
    };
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
            let mut train_cards = 0usize;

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
                            let mut h1 = [0.0f32; BELIEF_H1];
                            let mut h2 = [0.0f32; BELIEF_H2];
                            let mut out = [0.0f32; BELIEF_OUT];
                            let mut dh2 = [0.0f32; BELIEF_H2];
                            let mut dh1 = [0.0f32; BELIEF_H1];
                            for &idx in sub {
                                let s = &train[idx];
                                forward_dense(
                                    w0,
                                    b0,
                                    BELIEF_IN,
                                    BELIEF_H1,
                                    &s.features,
                                    &mut h1,
                                    true,
                                );
                                forward_dense(w1, b1, BELIEF_H1, BELIEF_H2, &h1, &mut h2, true);
                                forward_dense(w2, b2, BELIEF_H2, BELIEF_OUT, &h2, &mut out, false);
                                let (loss_sum, d_out, card_cnt) =
                                    belief_sample_loss_and_grad(&out, s);
                                if card_cnt == 0 {
                                    continue;
                                }
                                // Equal per-card gradient weighting: divide minibatch by total uncertain cards.
                                tg.loss_sum += loss_sum as f64;
                                tg.count += card_cnt;

                                backward_dense(
                                    w2,
                                    BELIEF_H2,
                                    BELIEF_OUT,
                                    &h2,
                                    &d_out,
                                    Some(&mut dh2),
                                    &mut tg.layers[2],
                                );
                                for i in 0..BELIEF_H2 {
                                    if h2[i] <= 0.0 {
                                        dh2[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w1,
                                    BELIEF_H1,
                                    BELIEF_H2,
                                    &h1,
                                    &dh2,
                                    Some(&mut dh1),
                                    &mut tg.layers[1],
                                );
                                for i in 0..BELIEF_H1 {
                                    if h1[i] <= 0.0 {
                                        dh1[i] = 0.0;
                                    }
                                }
                                backward_dense(
                                    w0,
                                    BELIEF_IN,
                                    BELIEF_H1,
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
                train_cards += merged.count;

                let lr = cosine_lr(*step_offset, total_s, lr_peak);
                mlp.adamw_step(&merged, lr, cfg.wd);
                *step_offset += 1;
            }

            let (ce_norm, ce_str) = if qat {
                let q = mlp.to_quantized();
                let net = BeliefNet::from_quantized(&q).expect("valid belief net");
                (
                    eval_belief_val(&net, val_normal).card_ce,
                    eval_belief_val(&net, val_strong).card_ce,
                )
            } else {
                (
                    eval_belief_f32_loss(mlp, val_normal, cfg.threads),
                    eval_belief_f32_loss(mlp, val_strong, cfg.threads),
                )
            };
            let val_ce = 0.35 * ce_norm + 0.65 * ce_str;
            if val_ce < *best_val {
                *best_val = val_ce;
                *best_mlp = mlp.clone();
            }
            if (epoch + 1).is_multiple_of(4) || epoch + 1 == epochs {
                eprintln!(
                    "[BeliefNet:{label}{}] ep {:>2}/{epochs} | train_ce={:.5} val_norm={:.5} val_str={:.5} comb={:.5} best={:.5} ({:.1}s)",
                    if qat { "-QAT" } else { "" },
                    epoch + 1,
                    train_loss / train_cards.max(1) as f64,
                    ce_norm,
                    ce_str,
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
        lr_peak,
        false,
        &mut global_step,
        total_steps,
        &mut rng,
        &mut indices,
    );

    let best_f32_norm = eval_belief_f32_loss(&best_mlp, val_normal, cfg.threads);
    let best_f32_str = eval_belief_f32_loss(&best_mlp, val_strong, cfg.threads);
    let ptq = best_mlp.to_quantized();
    let ptq_net = BeliefNet::from_quantized(&ptq).expect("valid ptq belief net");
    let ptq_mn = eval_belief_val(&ptq_net, val_normal);
    let ptq_ms = eval_belief_val(&ptq_net, val_strong);

    let mut chosen_q = ptq;
    let mut chosen_f = best_mlp.clone();
    let mut chosen_mn = ptq_mn;
    let mut chosen_ms = ptq_ms;

    if cfg.qat_epochs > 0 {
        let mut qat_mlp = best_mlp.clone();
        let mut qat_best_val = 0.35 * chosen_mn.card_ce + 0.65 * chosen_ms.card_ce;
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
        let qat_mn = eval_belief_val(&qat_net, val_normal);
        let qat_ms = eval_belief_val(&qat_net, val_strong);
        if 0.35 * qat_mn.card_ce + 0.65 * qat_ms.card_ce
            < 0.35 * chosen_mn.card_ce + 0.65 * chosen_ms.card_ce
        {
            chosen_q = qat_q;
            chosen_f = qat_best_mlp;
            chosen_mn = qat_mn;
            chosen_ms = qat_ms;
        }
    }

    print_belief_metrics(label, "val_normal", &chosen_mn);
    print_belief_metrics(label, "val_strong", &chosen_ms);
    println!("BELIEFNET[{label}] f32_ce normal={best_f32_norm:.5} strong={best_f32_str:.5}");
    log_quant_gain(&format!("belief:{label}"), &chosen_f);
    (
        0.35 * chosen_mn.card_ce + 0.65 * chosen_ms.card_ce,
        chosen_q,
    )
}

// ============================================================================
// Single-Call Release Inference Latency Benchmark
// ============================================================================

fn benchmark_inference(out_dir: &Path) {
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
    log_self_play_env();
    std::fs::create_dir_all(&cfg.out_dir).expect("create out_dir");

    let val_norm_rounds = cfg.val_rounds / 2;
    let val_str_rounds = cfg.val_rounds - val_norm_rounds;
    eprintln!(
        "nn_trainer v2: threads={} rounds={} (seeds {}..{}) val_normal={} ({}..{}) val_strong={} ({}..{}) rollout_k={} out_dir={}",
        cfg.threads,
        cfg.rounds,
        cfg.seed_start,
        cfg.seed_start + cfg.rounds as u64,
        val_norm_rounds,
        cfg.val_seed_start,
        cfg.val_seed_start + val_norm_rounds as u64,
        val_str_rounds,
        cfg.val_seed_start + val_norm_rounds as u64,
        cfg.val_seed_start + cfg.val_rounds as u64,
        cfg.rollout_k,
        cfg.out_dir.display()
    );

    let val_normal = generate_dataset(
        "VAL_NORMAL",
        val_norm_rounds,
        cfg.val_seed_start,
        PoolMode::NormalOnly,
        1,
        cfg.threads,
        true,
    );
    let val_strong = generate_dataset(
        "VAL_STRONG",
        val_str_rounds,
        cfg.val_seed_start + val_norm_rounds as u64,
        PoolMode::StrongOnly,
        1,
        cfg.threads,
        true,
    );

    let mut val_all_pass = Vec::with_capacity(val_normal.pass.len() + val_strong.pass.len());
    val_all_pass.extend_from_slice(&val_normal.pass);
    val_all_pass.extend_from_slice(&val_strong.pass);

    let mut val_all_play = Vec::with_capacity(val_normal.play.len() + val_strong.play.len());
    val_all_play.extend_from_slice(&val_normal.play);
    val_all_play.extend_from_slice(&val_strong.play);

    let baseline = cfg.baseline_dir.as_deref().map(|dir| {
        let pass = load_quantized(dir, "pass_net.bin", MODEL_KIND_PASS, &PASS_LAYER_DIMS);
        let play = load_quantized(dir, "play_net.bin", MODEL_KIND_PLAY, &PLAY_LAYER_DIMS);
        let belief = load_quantized(dir, "belief_net.bin", MODEL_KIND_BELIEF, &BELIEF_LAYER_DIMS);
        let pass_net = PassNet::from_quantized(&pass).expect("valid pass net");
        print_pass_metrics("baseline", &eval_pass_val(&pass_net, &val_all_pass));
        let play_net = PlayNet::from_quantized(&play).expect("valid play net");
        print_play_metrics("baseline", &eval_play_val(&play_net, &val_all_play));
        let net = BeliefNet::from_quantized(&belief).expect("valid belief net");
        for (pool, val) in [("val_normal", &val_normal), ("val_strong", &val_strong)] {
            print_belief_metrics("baseline", pool, &eval_belief_val(&net, &val.belief));
        }
        for (tag, q) in [("pass", &pass), ("play", &play), ("belief", &belief)] {
            log_quant_spread(&format!("{tag}:baseline"), q);
        }
        [pass, play, belief]
    });

    let train_data = generate_dataset(
        "TRAIN",
        cfg.rounds,
        cfg.seed_start,
        PoolMode::Mixed35Normal,
        cfg.rollout_k,
        cfg.threads,
        false,
    );

    // Train every selected net (fresh, plus warm-started when a baseline is given) concurrently:
    // minibatches sync on their slowest thread, so a few small teams beat one wide one.
    let nets: Vec<usize> = [TrainTarget::Pass, TrainTarget::Play, TrainTarget::Belief]
        .iter()
        .enumerate()
        .filter(|&(_, t)| cfg.only == TrainTarget::All || cfg.only == *t)
        .map(|(i, _)| i)
        .collect();
    let mut inits = vec![None];
    inits.extend(baseline.as_ref().map(Some));
    let job_cfg = Config {
        threads: cfg.threads.div_ceil(nets.len() * inits.len()),
        ..cfg.clone()
    };
    let train = |net: usize, init: Option<&[QuantizedMlp; 3]>| {
        let init = init.map(|b| &b[net]);
        match net {
            0 => train_pass_net(&train_data.pass, &val_all_pass, init, &job_cfg),
            1 => train_play_net(&train_data.play, &val_all_play, init, &job_cfg),
            _ => train_belief_net(
                &train_data.belief,
                &val_normal.belief,
                &val_strong.belief,
                init,
                &job_cfg,
            ),
        }
    };
    std::thread::scope(|sc| {
        let train = &train;
        let jobs: Vec<_> = nets
            .iter()
            .flat_map(|&n| {
                inits
                    .iter()
                    .map(move |&init| (n, sc.spawn(move || train(n, init))))
            })
            .collect();
        let mut best: [Option<(f64, QuantizedMlp)>; 3] = [None, None, None];
        for (net, job) in jobs {
            let result = job.join().expect("training thread panicked");
            if best[net].as_ref().is_none_or(|b| result.0 < b.0) {
                best[net] = Some(result);
            }
        }
        for (file, result) in ["pass_net.bin", "play_net.bin", "belief_net.bin"]
            .iter()
            .zip(best)
        {
            if let Some((val, q)) = result {
                let path = cfg.out_dir.join(file);
                std::fs::write(&path, q.to_bytes()).expect("write weights");
                eprintln!("Wrote {} (held-out loss {val:.5})", path.display());
            }
        }
    });

    if cfg.only == TrainTarget::All {
        benchmark_inference(&cfg.out_dir);
    }
}
