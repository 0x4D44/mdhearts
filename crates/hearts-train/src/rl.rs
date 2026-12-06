//! Experiment (c): policy-gradient fine-tuning by self-play against a league.
//!
//! Each iteration plays full games in which every seat is either the learner (sampling
//! from its policy) or a league member (the rule-based bot, the initial imitation model,
//! or a frozen snapshot of the learner). Each learner decision gets the advantage
//! `A = predicted − actual` relative round cost, where cost is own points minus the
//! opponents' mean (/26) and the prediction comes from the learner's own value head
//! (a learned baseline). The policy is updated with advantage-weighted cross-entropy
//! (REINFORCE with baseline); the value head regresses on the outcomes. Optionally, a
//! fraction of supervised imitation rows is mixed in to keep the policy anchored.

use crate::arena::{self, Factory};
use crate::data::{self, RECORD, Sample};
use crate::nnbot::{Mode, NnBot, parse_spec, sample_card};
use crate::train::{Adam, TrainConfig, fit};
use hearts_ai::Bot;
use hearts_core::{Action, Event, Game, Rng64, Rules, Seat, rng::mix_seed};
use hearts_nn::features::{encode, quantize};
use hearts_nn::{DType, Model, NUM_FEATURES, Network, masked_softmax, top3};
use std::sync::Arc;

#[derive(clap::Args, Debug, Clone)]
pub struct RlArgs {
    /// Starting model (usually the imitation model).
    #[arg(long)]
    pub init: String,
    #[arg(long, default_value_t = 50)]
    pub iters: usize,
    /// Games per iteration.
    #[arg(long, default_value_t = 200)]
    pub games: usize,
    #[arg(long, default_value_t = 1e-4)]
    pub lr: f32,
    #[arg(long, default_value_t = 512)]
    pub batch: usize,
    /// Probability that each non-learner seat is the learner too (self-play share).
    #[arg(long, default_value_t = 0.25)]
    pub self_share: f64,
    /// Extra fixed league members (bot specs).
    #[arg(long, default_value = "heuristic", value_delimiter = ',')]
    pub league: Vec<String>,
    /// Add a frozen snapshot of the learner to the league every N iterations.
    #[arg(long, default_value_t = 10)]
    pub snapshot_every: usize,
    /// Supervised datasets to mix in (anchor).
    #[arg(long, num_args = 0..)]
    pub sup_data: Vec<String>,
    /// Supervised rows per RL row.
    #[arg(long, default_value_t = 0.5)]
    pub sup_ratio: f32,
    /// Evaluate against this field every `eval_every` iterations.
    #[arg(long, default_value = "heuristic")]
    pub eval_field: String,
    #[arg(long, default_value_t = 10)]
    pub eval_every: usize,
    #[arg(long, default_value_t = 100)]
    pub eval_seeds: usize,
    #[arg(long, default_value_t = 1)]
    pub seed: u64,
    #[arg(long, default_value_t = 2)]
    pub threads: usize,
    #[arg(long)]
    pub out: String,
}

/// One learner decision awaiting its round outcome.
struct Pending {
    seat: Seat,
    sample: Sample,
    predicted: f32,
}

fn rel_cost(values: &[f32; 4]) -> f32 {
    values[0] - (values[1] + values[2] + values[3]) / 3.0
}

/// Plays one game; returns the learner's samples with `weight` = raw advantage.
fn rl_game(
    learner: &Model,
    league: &[Box<Factory>],
    learner_seats: [bool; 4],
    picks: [usize; 4],
    seed: u64,
) -> Vec<Sample> {
    let mut rng = Rng64::new(mix_seed(seed, 7));
    let mut opp: Vec<Option<Box<dyn Bot>>> = (0..4)
        .map(|s| (!learner_seats[s]).then(|| league[picks[s]](mix_seed(seed, 300 + s as u64))))
        .collect();
    let net = learner.network();
    let mut g = Game::new(Rules::default(), seed);
    let mut pending: Vec<Pending> = Vec::new();
    let mut out = Vec::new();
    while !g.is_over() {
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        let action = match opp[seat.index()].as_mut() {
            Some(bot) => {
                if v.is_my_turn() {
                    Action::Play {
                        seat,
                        card: bot.choose_play(&v),
                    }
                } else {
                    Action::Pass {
                        seat,
                        cards: bot.choose_pass(&v),
                    }
                }
            }
            None => {
                let f = encode(&v);
                let o = net.forward(&f);
                if v.is_my_turn() {
                    let mask = v.legal_plays().bits();
                    let p = masked_softmax(&o.policy_logits, mask);
                    let card = sample_card(&p, mask, 1.0, &mut rng);
                    if mask.count_ones() > 1 {
                        let mut q = vec![0u8; NUM_FEATURES];
                        quantize(&f, &mut q);
                        let sample = Sample {
                            features: q,
                            pass: false,
                            label: 1 << card.index(),
                            mask,
                            values: [0; 4],
                            soft: [0; 52],
                            weight: 0.0,
                        };
                        pending.push(Pending {
                            seat,
                            sample,
                            predicted: rel_cost(&o.values),
                        });
                    }
                    Action::Play { seat, card }
                } else {
                    let pm = v.hand().bits();
                    Action::Pass {
                        seat,
                        cards: top3(&masked_softmax(&o.pass_logits, pm), pm),
                    }
                }
            }
        };
        for e in g.apply(action).expect("legal") {
            if let Event::RoundScored(r) = e {
                for mut p in pending.drain(..) {
                    let mut vals = [0f32; 4];
                    for (rel, v) in p.sample.values.iter_mut().enumerate() {
                        let a = r.score.awarded[p.seat.offset(rel).index()];
                        *v = a.clamp(-127, 127) as i8;
                        vals[rel] = a as f32 / 26.0;
                    }
                    p.sample.weight = p.predicted - rel_cost(&vals);
                    out.push(p.sample);
                }
            }
        }
    }
    out
}

pub fn run(args: &RlArgs) {
    let init = crate::nnbot::load_model(&args.init).unwrap_or_else(|e| panic!("{e}"));
    let mut net: Network = init.network().clone();
    let mut league: Vec<Box<Factory>> = args
        .league
        .iter()
        .map(|s| parse_spec(s).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    let init_arc = Arc::new(init.clone());
    league.push(Box::new(move |s| {
        Box::new(NnBot::new(init_arc.clone(), Mode::Greedy, s)) as Box<dyn Bot>
    }));
    let sup = if args.sup_data.is_empty() {
        Vec::new()
    } else {
        data::load(&args.sup_data).unwrap_or_else(|e| panic!("{e}"))
    };
    let sup_n = sup.len() / RECORD;
    let field = parse_spec(&args.eval_field).unwrap_or_else(|e| panic!("{e}"));
    let cfg = TrainConfig {
        batch: args.batch,
        lr: args.lr,
        weight_decay: 0.0,
        constant_lr: true,
        pass_weight: 0.0,
        threads: args.threads,
        verbose: false,
        ..TrainConfig::default()
    };
    let mut adam = Adam::new(&net);
    let mut rng = Rng64::new(args.seed);
    let start = std::time::Instant::now();
    for it in 0..args.iters {
        let learner = Model::new(net.clone());
        // Seat assignment per game: one guaranteed learner seat (rotating), others mixed.
        let plans: Vec<([bool; 4], [usize; 4], u64)> = (0..args.games)
            .map(|gi| {
                let mut ls = [false; 4];
                ls[gi % 4] = true;
                let mut picks = [0usize; 4];
                for s in 0..4 {
                    if !ls[s] {
                        if rng.unit_f64() < args.self_share {
                            ls[s] = true;
                        } else {
                            picks[s] = rng.index(league.len());
                        }
                    }
                }
                (
                    ls,
                    picks,
                    mix_seed(args.seed, (it * args.games + gi) as u64 + 1),
                )
            })
            .collect();
        let threads = args.threads.max(1);
        let chunk = plans.len().div_ceil(threads);
        let parts: Vec<Vec<Sample>> = std::thread::scope(|scope| {
            let hs: Vec<_> = plans
                .chunks(chunk)
                .map(|ps| {
                    let (learner, league) = (&learner, &league);
                    scope.spawn(move || {
                        ps.iter()
                            .flat_map(|&(ls, pk, sd)| rl_game(learner, league, ls, pk, sd))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            hs.into_iter()
                .map(|h| h.join().expect("rl worker"))
                .collect()
        });
        let mut samples: Vec<Sample> = parts.into_iter().flatten().collect();
        let n = samples.len();
        let mean_adv = samples.iter().map(|s| s.weight as f64).sum::<f64>() / n as f64;
        let std = (samples
            .iter()
            .map(|s| (s.weight as f64).powi(2))
            .sum::<f64>()
            / n as f64)
            .sqrt()
            .max(1e-6);
        let mut buf = Vec::with_capacity((n as f32 * (1.0 + args.sup_ratio)) as usize * RECORD);
        for s in &mut samples {
            s.weight = (s.weight as f64 / std) as f32;
            s.write_to(&mut buf);
        }
        if sup_n > 0 {
            for _ in 0..(n as f32 * args.sup_ratio) as usize {
                let i = rng.index(sup_n);
                buf.extend_from_slice(&sup[i * RECORD..(i + 1) * RECORD]);
            }
        }
        fit(&mut net, &mut adam, &buf, &cfg, 1, &mut rng, |_, _, _| {});
        eprintln!(
            "iter {:>3} {:>6.0}s | {} learner samples | mean advantage {:+.4} (std {:.3}, /26 units)",
            it + 1,
            start.elapsed().as_secs_f32(),
            n,
            mean_adv,
            std
        );
        if (it + 1) % args.snapshot_every == 0 {
            let snap = Arc::new(Model::new(net.clone()));
            league.push(Box::new(move |s| {
                Box::new(NnBot::new(snap.clone(), Mode::Greedy, s)) as Box<dyn Bot>
            }));
        }
        if (it + 1) % args.eval_every == 0 || it + 1 == args.iters {
            let m = Arc::new(Model::new(net.clone()));
            let test: Box<Factory> =
                Box::new(move |s| Box::new(NnBot::new(m.clone(), Mode::Greedy, s)) as Box<dyn Bot>);
            let r = arena::duplicate(
                test.as_ref(),
                field.as_ref(),
                Rules::default(),
                2_000_000,
                args.eval_seeds,
                args.threads,
            );
            eprintln!("  eval vs 3x {}: {r}", args.eval_field);
            let path = format!("{}.it{}.hnn", args.out, it + 1);
            net.description = format!(
                "RL from {} after {} iters x {} games, lr {}",
                args.init,
                it + 1,
                args.games,
                args.lr
            );
            std::fs::write(&path, hearts_nn::format::to_bytes(&net, DType::F32))
                .expect("write snapshot");
        }
    }
    std::fs::write(&args.out, hearts_nn::format::to_bytes(&net, DType::F32)).expect("write model");
    eprintln!("wrote {}", args.out);
}
