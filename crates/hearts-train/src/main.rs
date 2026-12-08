//! `hearts-train`: self-play data generation, training and evaluation for `hearts-nn`.
//!
//! Every command is deterministic given its seeds and thread count. See `training/README.md`.

mod arena;
mod data;
mod datagen;
mod heuristic;
mod nnbot;
mod pimc;
mod rl;
mod train;
mod valuebot;

use clap::{Parser, Subcommand};
use hearts_core::Rules;
use hearts_nn::{DType, Model, Network};

#[derive(Parser, Debug)]
#[command(
    name = "hearts-train",
    about = "Train and evaluate Hearts neural networks"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Write a randomly initialised model (for tests and as a placeholder).
    Init {
        #[arg(long, default_value = "256,256", value_delimiter = ',')]
        hidden: Vec<usize>,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long)]
        out: String,
    },
    /// Generate self-play training data.
    Gen {
        /// Bot that plays (see `bench --help` for specs).
        #[arg(long, default_value = "pimc:20")]
        actor: String,
        /// Bot that labels each decision (default: the actor itself).
        #[arg(long)]
        teacher: Option<String>,
        #[arg(long, default_value_t = 100)]
        games: usize,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 2)]
        threads: usize,
        /// Softmax temperature (points) for the teacher's soft policy.
        #[arg(long, default_value_t = 1.0)]
        soft_temp: f32,
        /// Output prefix; thread t writes PREFIX.t.hnd
        #[arg(long)]
        out: String,
    },
    /// Train a network on datasets.
    Train {
        #[arg(long, required = true, num_args = 1..)]
        data: Vec<String>,
        #[arg(long, default_value = "256,256", value_delimiter = ',')]
        hidden: Vec<usize>,
        #[arg(long, default_value_t = 10)]
        epochs: usize,
        #[arg(long, default_value_t = 512)]
        batch: usize,
        #[arg(long, default_value_t = 1e-3)]
        lr: f32,
        #[arg(long, default_value_t = 1e-4)]
        wd: f32,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        #[arg(long, default_value_t = 0.05)]
        val_frac: f32,
        #[arg(long, default_value_t = 0.0)]
        soft_mix: f32,
        #[arg(long, default_value_t = 1.0)]
        value_weight: f32,
        #[arg(long, default_value_t = 2)]
        threads: usize,
        /// Start from this model instead of a random initialisation.
        #[arg(long)]
        init: Option<String>,
        #[arg(long, default_value = "f32")]
        dtype: String,
        #[arg(long)]
        out: String,
    },
    /// Duplicate-format evaluation of a test bot against a field of three copies of another.
    ///
    /// Bot specs: random, first, heuristic, pimc[:WORLDS], nn:PATH[:TEMP], nn:shipped,
    /// value:PATH[:WORLDS[:DEPTH]], search[:WORLDS], prior:PATH:WEIGHT[:WORLDS],
    /// ai:easy|medium|normal|hard|expert, json:{AiConfig JSON}.
    Bench {
        #[arg(long)]
        test: String,
        #[arg(long, default_value = "heuristic")]
        field: String,
        #[arg(long, default_value_t = 200)]
        seeds: usize,
        #[arg(long, default_value_t = 1_000_000)]
        seed_start: u64,
        #[arg(long, default_value_t = 2)]
        threads: usize,
    },
    /// Validation metrics of a model on datasets.
    Metrics {
        #[arg(long)]
        model: String,
        #[arg(long, required = true, num_args = 1..)]
        data: Vec<String>,
    },
    /// Inference speed and size of a model.
    Speed {
        #[arg(long)]
        model: String,
        #[arg(long, default_value_t = 20000)]
        positions: usize,
    },
    /// Policy-gradient fine-tuning by self-play against a league.
    Rl(rl::RlArgs),
}

fn dtype(s: &str) -> DType {
    match s {
        "f16" => DType::F16,
        _ => DType::F32,
    }
}

fn save(net: &Network, path: &str, dt: DType) {
    let bytes = hearts_nn::format::to_bytes(net, dt);
    std::fs::write(path, &bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
    eprintln!(
        "wrote {path} ({} bytes, {} params)",
        bytes.len(),
        net.num_params()
    );
}

fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Init { hidden, seed, out } => {
            let mut net = Network::random(hearts_nn::NUM_FEATURES, &hidden, seed);
            net.description = format!("random init hidden={hidden:?} seed={seed}");
            save(&net, &out, DType::F32);
        }
        Cmd::Gen {
            actor,
            teacher,
            games,
            seed,
            threads,
            soft_temp,
            out,
        } => {
            let a = nnbot::parse_spec(&actor).unwrap_or_else(|e| panic!("{e}"));
            let t = teacher
                .as_ref()
                .map(|s| nnbot::parse_spec(s).unwrap_or_else(|e| panic!("{e}")));
            let cfg = datagen::GenConfig {
                games,
                seed,
                threads,
                rules: Rules::default(),
                soft_temp,
                out,
            };
            let start = std::time::Instant::now();
            let n =
                datagen::generate(a.as_ref(), t.as_deref(), &cfg).unwrap_or_else(|e| panic!("{e}"));
            eprintln!(
                "wrote {n} samples from {games} games in {:.1}s",
                start.elapsed().as_secs_f32()
            );
        }
        Cmd::Train {
            data,
            hidden,
            epochs,
            batch,
            lr,
            wd,
            seed,
            val_frac,
            soft_mix,
            value_weight,
            threads,
            init,
            dtype: dt,
            out,
        } => {
            let buf = data::load(&data).unwrap_or_else(|e| panic!("{e}"));
            let cfg = train::TrainConfig {
                hidden: hidden.clone(),
                epochs,
                batch,
                lr,
                weight_decay: wd,
                seed,
                val_frac,
                soft_mix,
                value_weight,
                threads,
                ..train::TrainConfig::default()
            };
            let init_net = init.map(|p| {
                nnbot::load_model(&p)
                    .unwrap_or_else(|e| panic!("{e}"))
                    .network()
                    .clone()
            });
            let start = std::time::Instant::now();
            let (mut net, m) = train::train(&buf, &cfg, init_net);
            net.description = format!(
                "hearts-nn v{}: hidden={:?} epochs={epochs} batch={batch} lr={lr} wd={wd} soft_mix={soft_mix} seed={seed} records={} data={:?} | val: {m}",
                hearts_nn::FEATURE_VERSION,
                net.hidden(),
                buf.len() / data::RECORD,
                data
            );
            eprintln!(
                "trained in {:.1}s | final val {m}",
                start.elapsed().as_secs_f32()
            );
            save(&net, &out, dtype(&dt));
        }
        Cmd::Bench {
            test,
            field,
            seeds,
            seed_start,
            threads,
        } => {
            let t = nnbot::parse_spec(&test).unwrap_or_else(|e| panic!("{e}"));
            let f = nnbot::parse_spec(&field).unwrap_or_else(|e| panic!("{e}"));
            let start = std::time::Instant::now();
            let r = arena::duplicate(
                t.as_ref(),
                f.as_ref(),
                Rules::default(),
                seed_start,
                seeds,
                threads,
            );
            println!(
                "{test} vs 3x {field}: {r} | {:.0}s",
                start.elapsed().as_secs_f32()
            );
        }
        Cmd::Metrics { model, data } => {
            let m = nnbot::load_model(&model).unwrap_or_else(|e| panic!("{e}"));
            let buf = data::load(&data).unwrap_or_else(|e| panic!("{e}"));
            println!("{model}: {}", train::evaluate(m.network(), &buf));
        }
        Cmd::Speed { model, positions } => speed(&model, positions),
        Cmd::Rl(args) => rl::run(&args),
    }
}

/// Measures policy inference time on positions from heuristic self-play.
fn speed(path: &str, positions: usize) {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let model = Model::from_bytes(&bytes).unwrap_or_else(|e| panic!("{e}"));
    let mut views = Vec::new();
    let mut seed = 1;
    while views.len() < positions {
        let mut g = hearts_core::Game::new(Rules::default(), seed);
        seed += 1;
        while !g.is_over() && views.len() < positions {
            let s = g.awaiting()[0];
            let v = g.view(s);
            let a = if v.is_my_turn() {
                let c = heuristic::choose_play(&heuristic::Ctx::from_view(&v));
                views.push(v);
                hearts_core::Action::Play { seat: s, card: c }
            } else {
                hearts_core::Action::Pass {
                    seat: s,
                    cards: heuristic::choose_pass(v.hand()),
                }
            };
            g.apply(a).expect("legal");
        }
    }
    let t = std::time::Instant::now();
    let mut acc = 0.0;
    for v in &views {
        acc += model.policy(v)[0];
    }
    let el = t.elapsed().as_secs_f64();
    let t2 = std::time::Instant::now();
    for v in &views {
        acc += hearts_nn::encode(v)[0];
    }
    let enc = t2.elapsed().as_secs_f64();
    println!(
        "{path}: {} bytes, {} params, hidden {:?} | policy {:.4} ms/move (encode alone {:.4} ms) [{acc:.0}]",
        bytes.len(),
        model.network().num_params(),
        model.network().hidden(),
        el * 1e3 / views.len() as f64,
        enc * 1e3 / views.len() as f64
    );
}
