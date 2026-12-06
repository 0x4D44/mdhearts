//! `bench`: duplicate-format strength benchmark.

use hearts_ai::arena::{BenchSummary, DealResult, play_duplicate, summarize};
use hearts_ai::{AiConfig, Bot, make_bot_with};
use hearts_core::Rules;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[derive(Debug, clap::Args)]
pub struct BenchArgs {
    /// Bot under test: level name, JSON config path or inline JSON, plus `,key=value` overrides.
    #[arg(long, default_value = "hard")]
    pub test: String,
    /// Baseline bot occupying the other three seats.
    #[arg(long, default_value = "normal")]
    pub baseline: String,
    /// Number of deals (each is played as four full games).
    #[arg(long, default_value_t = 100)]
    pub deals: u64,
    /// First deal seed.
    #[arg(long, default_value_t = 1000)]
    pub seed: u64,
    /// Worker threads.
    #[arg(long, default_value_t = 1)]
    pub threads: usize,
    /// Stop a game after this many rounds.
    #[arg(long, default_value_t = 200)]
    pub max_rounds: u32,
    /// Write one CSV row per deal.
    #[arg(long)]
    pub csv: Option<String>,
    /// Write the summary as JSON.
    #[arg(long)]
    pub json: Option<String>,
    /// Print progress every N deals (0 = quiet).
    #[arg(long, default_value_t = 0)]
    pub progress: u64,
}

pub fn run(args: &BenchArgs) -> Result<(), String> {
    let test_cfg = crate::spec::parse_spec(&args.test)?;
    let base_cfg = crate::spec::parse_spec(&args.baseline)?;
    let results = run_deals(&test_cfg, &base_cfg, args)?;
    let summary = summarize(&results);
    print_summary(&args.test, &args.baseline, &summary);
    if let Some(path) = &args.csv {
        write_csv(path, &results).map_err(|e| format!("cannot write {path}: {e}"))?;
    }
    if let Some(path) = &args.json {
        let text = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
        std::fs::write(path, text).map_err(|e| format!("cannot write {path}: {e}"))?;
    }
    Ok(())
}

fn run_deals(
    test_cfg: &AiConfig,
    base_cfg: &AiConfig,
    args: &BenchArgs,
) -> Result<Vec<DealResult>, String> {
    let next = AtomicU64::new(0);
    let done = AtomicU64::new(0);
    let out = Mutex::new(Vec::with_capacity(args.deals as usize));
    let start = Instant::now();
    let clock = move || start.elapsed().as_secs_f64();
    let test = |seed: u64| -> Box<dyn Bot> { make_bot_with(test_cfg, seed) };
    let base = |seed: u64| -> Box<dyn Bot> { make_bot_with(base_cfg, seed) };
    std::thread::scope(|scope| {
        for _ in 0..args.threads.max(1) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= args.deals {
                        break;
                    }
                    let r = play_duplicate(
                        Rules::default(),
                        args.seed + i,
                        &test,
                        &base,
                        Some(&clock),
                        args.max_rounds,
                    );
                    out.lock().expect("no poisoned lock").push(r);
                    let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if args.progress > 0 && d.is_multiple_of(args.progress) {
                        let partial = summarize(&out.lock().expect("no poisoned lock"));
                        eprintln!(
                            "  {d}/{} deals: {:+.2} ±{:.2} pts/round",
                            args.deals, partial.relative_points.mean, partial.relative_points.ci95
                        );
                    }
                }
            });
        }
    });
    let mut results = out.into_inner().map_err(|e| e.to_string())?;
    results.sort_by_key(|r| r.seed);
    Ok(results)
}

fn print_summary(test: &str, baseline: &str, s: &BenchSummary) {
    println!("test {test} vs baseline {baseline}");
    println!(
        "deals {}  games {}  rounds {}{}",
        s.deals,
        s.games,
        s.rounds,
        if s.capped_games > 0 {
            format!("  (capped games: {})", s.capped_games)
        } else {
            String::new()
        }
    );
    println!(
        "points/round vs field  {:+.3} ± {:.3}   (negative = test bot better)",
        s.relative_points.mean, s.relative_points.ci95
    );
    println!(
        "win rate               {:.1}% ± {:.1}%  (parity 25%)",
        100.0 * s.win_rate.mean,
        100.0 * s.win_rate.ci95
    );
    println!(
        "moons per 100 rounds   test {:.2}   each baseline {:.2}",
        s.test_moons_per_100, s.field_moons_per_100
    );
    println!(
        "ms per decision        test {:.3}   baseline {:.3}",
        s.test_ms_per_move, s.baseline_ms_per_move
    );
}

fn write_csv(path: &str, results: &[DealResult]) -> std::io::Result<()> {
    let mut f = std::fs::File::create(path)?;
    writeln!(
        f,
        "seed,rel_points_per_round,win_rate,rounds,test_moons,field_moons,test_secs,test_moves"
    )?;
    for r in results {
        let (tm, fm) = r.moons();
        let (ts, tn, _, _) = r.timing();
        writeln!(
            f,
            "{},{:.4},{:.4},{},{},{},{:.4},{}",
            r.seed,
            r.relative_points_per_round(),
            r.win_rate(),
            r.rounds(),
            tm,
            fm,
            ts,
            tn
        )?;
    }
    Ok(())
}
