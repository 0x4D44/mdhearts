//! `mdhearts-cli`: AI benchmarks, decision explanations and game replays.

mod bench;
mod show;
mod spec;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "mdhearts-cli",
    version,
    about = "MDHearts tools: benchmark, explain, replay"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Duplicate-format benchmark of a test bot against three baseline bots.
    Bench(bench::BenchArgs),
    /// Show a bot's ranked decision for a position.
    Explain(show::ExplainArgs),
    /// Print a saved game record.
    Replay(show::ReplayArgs),
    /// Play one game between four bots (optionally saving the record).
    Play(show::PlayArgs),
}

fn main() {
    let cli = Cli::parse();
    let result = match &cli.command {
        Command::Bench(a) => bench::run(a),
        Command::Explain(a) => show::explain(a),
        Command::Replay(a) => show::replay(a),
        Command::Play(a) => show::play(a),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
