use crate::debug::debug_enabled;
use crate::endgame_export::EndgameExport;
use hearts_core::game::match_state::MatchState;
use hearts_core::game::serialization::MatchSnapshot;
use hearts_core::model::player::PlayerPosition;
use std::fs;
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::OnceLock;
#[cfg(windows)]
use windows::Win32::Foundation::HWND;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MESSAGEBOX_STYLE, MessageBoxW,
};

pub enum CliOutcome {
    Handled,
    NotHandled,
}

#[derive(Debug)]
pub enum CliError {
    UnknownCommand(String),
    MissingArgument(&'static str),
    Io(std::io::Error),
    Json(serde_json::Error),
    InvalidSeat(String),
    InvalidValue { flag: &'static str, value: String },
    SimulationFailed(String),
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::UnknownCommand(cmd) => write!(f, "Unknown command: {cmd}"),
            CliError::MissingArgument(arg) => write!(f, "Missing argument: {arg}"),
            CliError::Io(err) => write!(f, "I/O error: {err}"),
            CliError::Json(err) => write!(f, "JSON error: {err}"),
            CliError::InvalidSeat(value) => write!(f, "Invalid seat: {value}"),
            CliError::InvalidValue { flag, value } => {
                write!(f, "Invalid value for {flag}: {value}")
            }
            CliError::SimulationFailed(msg) => write!(f, "Simulation failed: {msg}"),
        }
    }
}

impl From<std::io::Error> for CliError {
    fn from(value: std::io::Error) -> Self {
        CliError::Io(value)
    }
}

/// Result type for DP flip detection: (trick_index, normal_explanation, hard_explanation)
type DpFlipResult = Option<(usize, Option<String>, Option<String>)>;

impl From<serde_json::Error> for CliError {
    fn from(value: serde_json::Error) -> Self {
        CliError::Json(value)
    }
}

pub fn run_cli() -> Result<CliOutcome, CliError> {
    run_cli_with_args(std::env::args().skip(1))
}

pub fn run_cli_with_args(mut args: impl Iterator<Item = String>) -> Result<CliOutcome, CliError> {
    let Some(cmd) = args.next() else {
        return Ok(CliOutcome::NotHandled);
    };
    let _cli_env_guard = EnvRestoreGuard::capture(CLI_MUTATED_ENV_VARS);

    match cmd.as_str() {
        "--show-hard-telemetry" => {
            let mut out_path: Option<PathBuf> = None;
            while let Some(arg) = args.next() {
                if arg == "--out" {
                    let path = args
                        .next()
                        .map(PathBuf::from)
                        .ok_or(CliError::MissingArgument(
                            "--show-hard-telemetry --out <path>",
                        ))?;
                    out_path = Some(path);
                } else {
                    return Err(CliError::UnknownCommand(arg));
                }
            }
            let (path, summary) = crate::telemetry::hard::export(out_path)?;
            println!("Telemetry written to {}", path.display());
            println!(
                "Records: {} | avg entropy {:.4} | cache hit rate {:.2}%",
                summary.record_count,
                summary.avg_entropy,
                summary.cache_hit_rate * 100.0
            );
            Ok(CliOutcome::Handled)
        }
        "--export-play-dataset" => {
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument(
                    "--export-play-dataset <seat> <seed_start> <count> <difficulty> <out>",
                ),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument(
                    "--export-play-dataset <seat> <seed_start> <count> <difficulty> <out>",
                ),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument(
                    "--export-play-dataset <seat> <seed_start> <count> <difficulty> <out>",
                ),
            )?;
            let difficulty = args.next().and_then(|s| parse_difficulty_opt(&s)).ok_or(
                CliError::MissingArgument(
                    "--export-play-dataset <seat> <seed_start> <count> <difficulty> <out>",
                ),
            )?;
            let out = args
                .next()
                .map(PathBuf::from)
                .ok_or(CliError::MissingArgument(
                    "--export-play-dataset <seat> <seed_start> <count> <difficulty> <out>",
                ))?;
            parse_hard_cli_flags(&mut args)?;
            ensure_parent_dir(&out)?;
            let mut file = std::fs::File::create(&out)?;
            let mut written = 0usize;
            for offset in 0..count {
                let seed = seed_start.wrapping_add(offset);
                let mut controller = crate::controller::GameController::new_with_seed(
                    Some(seed),
                    PlayerPosition::North,
                );
                controller.set_bot_difficulty(difficulty);
                if controller.in_passing_phase() {
                    if let Some(cards) = controller.simple_pass_for(seat) {
                        let _ = controller.submit_pass(seat, cards);
                    }
                    let _ = controller.submit_auto_passes_for_others(seat);
                    let _ = controller.resolve_passes();
                }
                let mut guard = 0u32;
                while controller.expected_to_play() != seat {
                    if controller.autoplay_one(seat).is_none() {
                        break;
                    }
                    guard += 1;
                    if guard > 600 {
                        break;
                    }
                }
                if controller.expected_to_play() != seat {
                    return Err(CliError::SimulationFailed(format!(
                        "failed to reach {seat:?}'s turn for seed {seed}"
                    )));
                }
                if let Some(sample) = crate::dataset::collect_play_sample(&controller, seat, seed) {
                    let line = serde_json::to_string(&sample)?;
                    use std::io::Write as _;
                    writeln!(file, "{}", line)?;
                    written += 1;
                }
            }
            println!("Wrote {} play samples to {}", written, out.display());
            Ok(CliOutcome::Handled)
        }
        "--export-endgame" => {
            let seed = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--export-endgame <seed> <seat> <out>"),
            )?;
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--export-endgame <seed> <seat> <out>"),
            )?;
            let out = args
                .next()
                .map(PathBuf::from)
                .ok_or(CliError::MissingArgument(
                    "--export-endgame <seed> <seat> <out>",
                ))?;
            if let Some(extra) = args.next() {
                return Err(CliError::UnknownCommand(extra));
            }

            let mut controller =
                crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
            if controller.in_passing_phase() {
                if let Some(cards) = controller.simple_pass_for(seat) {
                    let _ = controller.submit_pass(seat, cards);
                }
                let _ = controller.submit_auto_passes_for_others(seat);
                let _ = controller.resolve_passes();
            }
            let mut guard = 0u32;
            let mut reached = false;
            loop {
                if guard > 600 {
                    break;
                }
                guard += 1;
                let to_play = controller.expected_to_play();
                let round = controller.bot_context(seat).round;
                let mut ok_small = true;
                for s in [
                    PlayerPosition::North,
                    PlayerPosition::East,
                    PlayerPosition::South,
                    PlayerPosition::West,
                ] {
                    if round.hand(s).len() > 3 {
                        ok_small = false;
                        break;
                    }
                }
                if ok_small && to_play == seat {
                    reached = true;
                    break;
                }
                if controller.autoplay_one(to_play.next()).is_none() {
                    break;
                }
            }
            if !reached {
                return Err(CliError::SimulationFailed(format!(
                    "failed to reach <=3-card endgame for {seat:?} on seed {seed}"
                )));
            }
            let export = EndgameExport::capture(&controller, seat, Some(seed));
            ensure_parent_dir(&out)?;
            let json = serde_json::to_string_pretty(&export)?;
            std::fs::write(&out, json)?;
            println!("Wrote endgame snapshot to {}", out.display());
            Ok(CliOutcome::Handled)
        }
        "--compare-dp-once" => {
            // Usage: --compare-dp-once <seed> <seat> [Hard flags]
            let seed = args
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(CliError::MissingArgument("--compare-dp-once <seed> <seat>"))?;
            let seat = args
                .next()
                .map(|s| parse_seat(&s))
                .transpose()?
                .ok_or(CliError::MissingArgument("--compare-dp-once <seed> <seat>"))?;
            // Collect optional hard flags
            let mut tail_tokens: Vec<String> = Vec::new();
            while let Some(flag) = args.next() {
                if is_shared_cli_flag(flag.as_str()) {
                    let needs = shared_flag_needs_value(flag.as_str());
                    tail_tokens.push(flag);
                    if needs {
                        let v = args
                            .next()
                            .ok_or(CliError::MissingArgument("shared flag value"))?;
                        tail_tokens.push(v);
                    }
                } else {
                    return Err(CliError::UnknownCommand(flag));
                }
            }
            parse_hard_cli_flags(&mut tail_tokens.into_iter())?;

            if let Some((legal_count, off, on)) = seek_dp_flip_for(seed, seat)? {
                println!("dp-legal:{}", legal_count);
                println!("dp-off:{}", off.unwrap_or_else(|| "(none)".to_string()));
                println!("dp-on:{}", on.unwrap_or_else(|| "(none)".to_string()));
            } else {
                println!("dp-no-position");
            }
            Ok(CliOutcome::Handled)
        }
        "--seek-dp-flip" => {
            // Usage: --seek-dp-flip <seat> <seed_start> <count> [--out <path>] [Hard flags]
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--seek-dp-flip <seat> <seed_start> <count>"),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--seek-dp-flip <seat> <seed_start> <count>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--seek-dp-flip <seat> <seed_start> <count>"),
            )?;
            // Optional flags: --out <path> then Hard flags
            let mut out_path: Option<std::path::PathBuf> = None;
            let mut tail_tokens: Vec<String> = Vec::new();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--out" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--out <path>"))?;
                        out_path = Some(std::path::PathBuf::from(p));
                    }
                    other if is_shared_cli_flag(other) => {
                        tail_tokens.push(other.to_string());
                        if shared_flag_needs_value(other) {
                            let v = args
                                .next()
                                .ok_or(CliError::MissingArgument("shared flag value"))?;
                            tail_tokens.push(v);
                        }
                    }
                    other => return Err(CliError::UnknownCommand(other.to_string())),
                }
            }
            parse_hard_cli_flags(&mut tail_tokens.into_iter())?;

            let mut rows = Vec::new();
            rows.push("seed,seat,legal,top_off,top_on".to_string());
            for i in 0..count {
                let seed = seed_start.wrapping_add(i);
                if let Some((legal_count, off, on)) = seek_dp_flip_for(seed, seat)? {
                    rows.push(format!(
                        "{}, {:?}, {}, {}, {}",
                        seed,
                        seat,
                        legal_count,
                        off.unwrap_or_else(|| "(none)".to_string()),
                        on.unwrap_or_else(|| "(none)".to_string())
                    ));
                }
            }
            if let Some(path) = out_path {
                ensure_parent_dir(&path)?;
                std::fs::write(&path, format!("{}\n", rows.join("\n"))).map_err(CliError::Io)?;
                println!("Wrote DP flip seek CSV to {}", path.display());
            } else {
                for line in rows {
                    println!("{}", line);
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--show-weights" => {
            // Optional: --out <path>
            let mut out: Option<std::path::PathBuf> = None;
            if let Some(flag) = args.next() {
                if flag == "--out" {
                    let p = args
                        .next()
                        .ok_or(CliError::MissingArgument("--show-weights --out <path>"))?;
                    out = Some(std::path::PathBuf::from(p));
                } else {
                    return Err(CliError::UnknownCommand(flag));
                }
            }
            if let Some(extra) = args.next() {
                return Err(CliError::UnknownCommand(extra));
            }
            let norm = crate::bot::debug_weights_string();
            let hard = crate::bot::debug_hard_weights_string();
            let msg = format!(
                "AI Weights (Normal): {}\nAI Weights (Hard):   {}",
                norm, hard
            );
            if let Some(path) = out {
                ensure_parent_dir(&path)?;
                std::fs::write(&path, &msg).map_err(CliError::Io)?;
                println!("Wrote weights to {}", path.display());
            } else {
                println!("{}", msg);
                show_info_box("AI Weights", &msg);
            }
            Ok(CliOutcome::Handled)
        }
        "--explain-once" => {
            let seed = args
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(CliError::MissingArgument("--explain-once <seed> <seat>"))?;
            let seat = args
                .next()
                .map(|s| parse_seat(&s))
                .transpose()?
                .ok_or(CliError::MissingArgument("--explain-once <seed> <seat>"))?;
            let mut rest = args.peekable();
            let difficulty = parse_optional_difficulty(&mut rest)?;
            parse_hard_cli_flags(&mut rest)?;

            let mut controller =
                crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
            if let Some(d) = difficulty {
                controller.set_bot_difficulty(d);
            }
            // Resolve passes if any
            if controller.in_passing_phase() {
                if let Some(cards) = controller.simple_pass_for(seat) {
                    let _ = controller.submit_pass(seat, cards);
                }
                let _ = controller.submit_auto_passes_for_others(seat);
                let _ = controller.resolve_passes();
            }
            // Autoplay until target seat turn
            while !controller.in_passing_phase() && controller.expected_to_play() != seat {
                if controller.autoplay_one(seat).is_none() {
                    break;
                }
            }
            if controller.expected_to_play() != seat {
                return Err(CliError::SimulationFailed(format!(
                    "failed to reach {seat:?}'s turn for seed {seed}"
                )));
            }
            let legal = controller.legal_moves(seat);
            if legal.is_empty() {
                println!("No legal moves for {:?}", seat);
                return Ok(CliOutcome::Handled);
            }
            let explained = controller.explain_candidates_for(seat);
            println!("Explain {:?} (seed {}):", seat, seed);
            println!(
                "  {} candidates (difficulty={:?})",
                explained.len(),
                controller.bot_difficulty()
            );
            // Show Hard planner stats if available
            if matches!(
                controller.bot_difficulty(),
                crate::bot::BotDifficulty::FutureHard | crate::bot::BotDifficulty::SearchLookahead
            ) {
                if let Some(flags) = hard_flags_summary() {
                    println!("  hard-flags: {}", flags);
                }
                if let Some(stats) = crate::bot::search::last_stats() {
                    println!(
                        "  hard-stats: scanned={} elapsed={}ms",
                        stats.scanned, stats.elapsed_ms
                    );
                    if debug_enabled() {
                        println!(
                            "    tier={:?} leverage={} util={}% limits: topk={} nextM={} ab={}",
                            stats.tier,
                            stats.leverage_score,
                            stats.utilization,
                            stats.limits_in_effect.phaseb_topk,
                            stats.limits_in_effect.next_probe_m,
                            stats.limits_in_effect.ab_margin,
                        );
                        println!(
                            "    cont_cap={} cont_scale_permil={} wide_boost_feed_permil={} wide_boost_self_permil={} next3_tiny_hits={} endgame_dp_hits={} planner_nudge_hits={}",
                            stats.cont_cap,
                            stats.continuation_scale_permil,
                            stats.wide_boost_feed_permil,
                            stats.wide_boost_self_permil,
                            stats.next3_tiny_hits,
                            stats.endgame_dp_hits,
                            stats.planner_nudge_hits
                        );
                        if let Some(ref summary) = stats.planner_nudge_trace
                            && !summary.is_empty()
                        {
                            println!(
                                "    planner_nudge_guard={}",
                                format_nudge_trace_summary(Some(summary))
                            );
                        }
                    }
                }
            }
            for (card, score) in explained.iter() {
                println!("  {} => {}", card, score);
            }
            // Optional verbose breakdown for Hard when debug logs are enabled
            if matches!(
                controller.bot_difficulty(),
                crate::bot::BotDifficulty::FutureHard | crate::bot::BotDifficulty::SearchLookahead
            ) && debug_enabled()
            {
                let legal = controller.legal_moves(seat);
                let ctx = controller.bot_context(seat);
                let verbose = crate::bot::PlayPlannerHard::explain_candidates_verbose(&legal, &ctx);
                println!("  hard-verbose (card base cont total):");
                for (c, b, cont, t) in verbose {
                    println!("    {} {} {} {}", c, b, cont, t);
                }
                if std::env::var("MDH_HARD_VERBOSE_CONT")
                    .map(|v| {
                        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
                    })
                    .unwrap_or(false)
                {
                    let parts =
                        crate::bot::PlayPlannerHard::explain_candidates_verbose_parts(&legal, &ctx);
                    println!("  hard-verbose-parts:");
                    for (c, b, p, t) in parts {
                        let cont_sum = p.feed
                            + p.self_capture
                            + p.next_start
                            + p.next_probe
                            + p.qs_risk
                            + p.ctrl_hearts
                            + p.ctrl_handoff
                            + p.moon_relief
                            + p.capped_delta;
                        println!(
                            "    {} {} {} {} | feed={} self={} start={} probe={} qs={} hearts={} handoff={} moon_relief={} cap={}",
                            c,
                            b,
                            cont_sum,
                            t,
                            p.feed,
                            p.self_capture,
                            p.next_start,
                            p.next_probe,
                            p.qs_risk,
                            p.ctrl_hearts,
                            p.ctrl_handoff,
                            p.moon_relief,
                            p.capped_delta
                        );
                    }
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--explain-batch" => {
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--explain-batch <seat> <seed_start> <count>"),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--explain-batch <seat> <seed_start> <count>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--explain-batch <seat> <seed_start> <count>"),
            )?;
            let mut rest = args.peekable();
            let difficulty = parse_optional_difficulty(&mut rest)?;
            parse_hard_cli_flags(&mut rest)?;

            for i in 0..count {
                let seed = seed_start.wrapping_add(i);
                let mut controller = crate::controller::GameController::new_with_seed(
                    Some(seed),
                    PlayerPosition::North,
                );
                if let Some(d) = difficulty {
                    controller.set_bot_difficulty(d);
                }
                if controller.in_passing_phase() {
                    if let Some(cards) = controller.simple_pass_for(seat) {
                        let _ = controller.submit_pass(seat, cards);
                    }
                    let _ = controller.submit_auto_passes_for_others(seat);
                    let _ = controller.resolve_passes();
                }
                while !controller.in_passing_phase() && controller.expected_to_play() != seat {
                    if controller.autoplay_one(seat).is_none() {
                        break;
                    }
                }
                if controller.expected_to_play() != seat {
                    return Err(CliError::SimulationFailed(format!(
                        "failed to reach {seat:?}'s turn for seed {seed}"
                    )));
                }
                let explained = controller.explain_candidates_for(seat);
                println!("Explain {:?} (seed {}):", seat, seed);
                println!(
                    "  {} candidates (difficulty={:?})",
                    explained.len(),
                    controller.bot_difficulty()
                );
                if matches!(
                    controller.bot_difficulty(),
                    crate::bot::BotDifficulty::FutureHard
                        | crate::bot::BotDifficulty::SearchLookahead
                ) {
                    if let Some(flags) = hard_flags_summary() {
                        println!("  hard-flags: {}", flags);
                    }
                    if let Some(stats) = crate::bot::search::last_stats() {
                        println!(
                            "  hard-stats: scanned={} elapsed={}ms",
                            stats.scanned, stats.elapsed_ms
                        );
                        if debug_enabled() {
                            println!(
                                "    tier={:?} leverage={} util={}% limits: topk={} nextM={} ab={}",
                                stats.tier,
                                stats.leverage_score,
                                stats.utilization,
                                stats.limits_in_effect.phaseb_topk,
                                stats.limits_in_effect.next_probe_m,
                                stats.limits_in_effect.ab_margin,
                            );
                            println!(
                                "    cont_cap={} cont_scale_permil={} wide_boost_feed_permil={} wide_boost_self_permil={} endgame_dp_hits={} planner_nudge_hits={}",
                                stats.cont_cap,
                                stats.continuation_scale_permil,
                                stats.wide_boost_feed_permil,
                                stats.wide_boost_self_permil,
                                stats.endgame_dp_hits,
                                stats.planner_nudge_hits
                            );
                            if let Some(ref summary) = stats.planner_nudge_trace
                                && !summary.is_empty()
                            {
                                println!(
                                    "    planner_nudge_guard={}",
                                    format_nudge_trace_summary(Some(summary))
                                );
                            }
                        }
                    }
                }
                for (card, score) in explained.iter() {
                    println!("  {} => {}", card, score);
                }
                if matches!(
                    controller.bot_difficulty(),
                    crate::bot::BotDifficulty::FutureHard
                        | crate::bot::BotDifficulty::SearchLookahead
                ) && debug_enabled()
                {
                    let legal = controller.legal_moves(seat);
                    let ctx = controller.bot_context(seat);
                    let verbose =
                        crate::bot::PlayPlannerHard::explain_candidates_verbose(&legal, &ctx);
                    println!("  hard-verbose (card base cont total):");
                    for (c, b, cont, t) in verbose {
                        println!("    {} {} {} {}", c, b, cont, t);
                    }
                    if std::env::var("MDH_HARD_VERBOSE_CONT")
                        .map(|v| {
                            v == "1"
                                || v.eq_ignore_ascii_case("true")
                                || v.eq_ignore_ascii_case("on")
                        })
                        .unwrap_or(false)
                    {
                        let parts = crate::bot::PlayPlannerHard::explain_candidates_verbose_parts(
                            &legal, &ctx,
                        );
                        println!("  hard-verbose-parts:");
                        for (c, b, p, t) in parts {
                            let cont_sum = p.feed
                                + p.self_capture
                                + p.next_start
                                + p.next_probe
                                + p.qs_risk
                                + p.ctrl_hearts
                                + p.ctrl_handoff
                                + p.moon_relief
                                + p.capped_delta;
                            println!(
                                "    {} {} {} {} | feed={} self={} start={} probe={} qs={} hearts={} handoff={} moon_relief={} cap={}",
                                c,
                                b,
                                cont_sum,
                                t,
                                p.feed,
                                p.self_capture,
                                p.next_start,
                                p.next_probe,
                                p.qs_risk,
                                p.ctrl_hearts,
                                p.ctrl_handoff,
                                p.moon_relief,
                                p.capped_delta
                            );
                        }
                    }
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--export-snapshot" => {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or(CliError::MissingArgument(
                    "--export-snapshot <path> [seed] [seat]",
                ))?;
            let seed = match args.next() {
                Some(raw) => raw.parse::<u64>().map_err(|_| CliError::InvalidValue {
                    flag: "seed",
                    value: raw,
                })?,
                None => rand::random(),
            };
            let seat = match args.next() {
                Some(raw) => parse_seat(&raw)?,
                None => PlayerPosition::North,
            };
            if let Some(extra) = args.next() {
                return Err(CliError::UnknownCommand(extra));
            }
            export_snapshot(path, seed, seat)?;
            Ok(CliOutcome::Handled)
        }
        "--export-seed" => {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or(CliError::MissingArgument(
                    "--export-seed <path> [seed] [seat]",
                ))?;
            let seed = match args.next() {
                Some(raw) => raw.parse::<u64>().map_err(|_| CliError::InvalidValue {
                    flag: "seed",
                    value: raw,
                })?,
                None => rand::random(),
            };
            let seat = match args.next() {
                Some(raw) => parse_seat(&raw)?,
                None => PlayerPosition::North,
            };
            if let Some(extra) = args.next() {
                return Err(CliError::UnknownCommand(extra));
            }
            export_seed_snapshot(path, seed, seat)?;
            Ok(CliOutcome::Handled)
        }
        "--import-snapshot" => {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or(CliError::MissingArgument(
                    "--import-snapshot <path> [--legacy-ok]",
                ))?;
            let mut legacy_ok = false;
            for flag in args.by_ref() {
                match flag.as_str() {
                    "--legacy-ok" => legacy_ok = true,
                    other => return Err(CliError::UnknownCommand(other.to_string())),
                }
            }
            import_snapshot(path, legacy_ok)?;
            Ok(CliOutcome::Handled)
        }
        "--explain-snapshot" => {
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or(CliError::MissingArgument(
                    "--explain-snapshot <path> <seat>",
                ))?;
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--explain-snapshot <path> <seat>"),
            )?;
            parse_hard_cli_flags(&mut args)?;
            let json = fs::read_to_string(&path)?;
            let snapshot = MatchSnapshot::from_json(&json)?;
            let match_state =
                snapshot
                    .clone()
                    .try_restore_full()
                    .map_err(|msg| CliError::InvalidValue {
                        flag: "--explain-snapshot",
                        value: msg,
                    })?;
            let controller = crate::controller::GameController::new_from_match_state(match_state);
            let legal = controller.legal_moves(seat);
            if legal.is_empty() {
                println!("No legal moves for {:?}", seat);
                return Ok(CliOutcome::Handled);
            }
            let explained = controller.explain_candidates_for(seat);
            println!("Explain {:?} from snapshot {}:", seat, path.display());
            println!(
                "  {} candidates (difficulty={:?})",
                explained.len(),
                controller.bot_difficulty()
            );
            if matches!(
                controller.bot_difficulty(),
                crate::bot::BotDifficulty::FutureHard | crate::bot::BotDifficulty::SearchLookahead
            ) {
                if let Some(flags) = hard_flags_summary() {
                    println!("  hard-flags: {}", flags);
                }
                if let Some(stats) = crate::bot::search::last_stats() {
                    println!(
                        "  hard-stats: scanned={} elapsed={}ms",
                        stats.scanned, stats.elapsed_ms
                    );
                }
            }
            for (card, score) in explained.iter() {
                println!("  {} => {}", card, score);
            }
            if matches!(
                controller.bot_difficulty(),
                crate::bot::BotDifficulty::FutureHard | crate::bot::BotDifficulty::SearchLookahead
            ) && debug_enabled()
            {
                let legal = controller.legal_moves(seat);
                let ctx = controller.bot_context(seat);
                let verbose = crate::bot::PlayPlannerHard::explain_candidates_verbose(&legal, &ctx);
                println!("  hard-verbose (card base cont total):");
                for (c, b, cont, t) in verbose {
                    println!("    {} {} {} {}", c, b, cont, t);
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--explain-pass-once" => {
            let seed = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--explain-pass-once <seed> <seat>"),
            )?;
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--explain-pass-once <seed> <seat>"),
            )?;
            if let Some(extra) = args.next() {
                return Err(CliError::UnknownCommand(extra));
            }

            let controller =
                crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
            if !controller.in_passing_phase() {
                println!("Round is not in passing phase for seed {}.", seed);
                return Ok(CliOutcome::Handled);
            }
            let hand_vec: Vec<_> = controller.hand(seat);
            let ctx = controller.bot_context(seat);
            if let Some(picks) = crate::bot::PassPlanner::choose(
                &hearts_core::model::hand::Hand::with_cards(hand_vec.clone()),
                &ctx,
            ) {
                println!("Explain-pass {:?} (seed {}):", seat, seed);
                println!(
                    "  Hand: {}",
                    hand_vec
                        .iter()
                        .map(|c| c.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                println!("  Picks: {}, {}, {}", picks[0], picks[1], picks[2]);
            } else {
                println!("Not enough cards to pass for {:?}", seat);
            }
            Ok(CliOutcome::Handled)
        }
        "--explain-pass-batch" => {
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--explain-pass-batch <seat> <seed_start> <count>"),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--explain-pass-batch <seat> <seed_start> <count>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--explain-pass-batch <seat> <seed_start> <count>"),
            )?;
            if let Some(extra) = args.next() {
                return Err(CliError::UnknownCommand(extra));
            }

            for i in 0..count {
                let seed = seed_start.wrapping_add(i);
                let controller = crate::controller::GameController::new_with_seed(
                    Some(seed),
                    PlayerPosition::North,
                );
                if !controller.in_passing_phase() {
                    println!("[seed {}] Not in passing phase", seed);
                    continue;
                }
                let hand_vec: Vec<_> = controller.hand(seat);
                let ctx = controller.bot_context(seat);
                if let Some(picks) = crate::bot::PassPlanner::choose(
                    &hearts_core::model::hand::Hand::with_cards(hand_vec.clone()),
                    &ctx,
                ) {
                    println!("Explain-pass {:?} (seed {}):", seat, seed);
                    println!(
                        "  Hand: {}",
                        hand_vec
                            .iter()
                            .map(|c| c.to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    println!("  Picks: {}, {}, {}", picks[0], picks[1], picks[2]);
                } else {
                    println!("[seed {}] Not enough cards to pass for {:?}", seed, seat);
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--compare-once" => {
            let seed = args
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(CliError::MissingArgument("--compare-once <seed> <seat>"))?;
            let seat = args
                .next()
                .map(|s| parse_seat(&s))
                .transpose()?
                .ok_or(CliError::MissingArgument("--compare-once <seed> <seat>"))?;
            parse_hard_cli_flags(&mut args)?;

            // Advance a single controller to `seat`'s turn, then evaluate both difficulties
            // on the exact same board position.
            let mut controller =
                crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
            controller.set_bot_difficulty(crate::bot::BotDifficulty::NormalHeuristic);
            if controller.in_passing_phase() {
                if let Some(cards) = controller.simple_pass_for(seat) {
                    let _ = controller.submit_pass(seat, cards);
                }
                let _ = controller.submit_auto_passes_for_others(seat);
                let _ = controller.resolve_passes();
            }
            while !controller.in_passing_phase() && controller.expected_to_play() != seat {
                if controller.autoplay_one(seat).is_none() {
                    break;
                }
            }
            if controller.expected_to_play() != seat {
                return Err(CliError::SimulationFailed(format!(
                    "failed to reach {seat:?}'s turn for seed {seed}"
                )));
            }
            let normal_expl = controller.explain_candidates_for(seat);
            let normal_top = normal_expl.first().map(|(c, _)| *c);

            controller.set_bot_difficulty(crate::bot::BotDifficulty::FutureHard);
            let hard_expl = controller.explain_candidates_for(seat);
            let hard_top = hard_expl.first().map(|(c, _)| *c);

            println!("Compare {:?} (seed {}):", seat, seed);
            println!(
                "  Normal: top={:?} candidates={}",
                normal_top,
                normal_expl.len()
            );
            println!(
                "  Hard:   top={:?} candidates={}",
                hard_top,
                hard_expl.len()
            );
            if let Some(flags) = hard_flags_summary() {
                println!("  hard-flags: {}", flags);
            }
            if let Some(stats) = crate::bot::search::last_stats() {
                println!(
                    "  Hard stats: scanned={} elapsed={}ms",
                    stats.scanned, stats.elapsed_ms
                );
            }
            if debug_enabled() {
                let legal = controller.legal_moves(seat);
                let ctx = controller.bot_context(seat);
                let verbose = crate::bot::PlayPlannerHard::explain_candidates_verbose(&legal, &ctx);
                println!("  hard-verbose (card base cont total):");
                for (c, b, cont, t) in verbose {
                    println!("    {} {} {} {}", c, b, cont, t);
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--compare-batch" => {
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--compare-batch <seat> <seed_start> <count>"),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--compare-batch <seat> <seed_start> <count>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--compare-batch <seat> <seed_start> <count>"),
            )?;

            let remaining: Vec<String> = args.collect();
            let mut idx = 0usize;
            let mut diffs: Vec<crate::bot::BotDifficulty> = Vec::new();
            while idx < remaining.len()
                && diffs.len() < 2
                && !remaining[idx].starts_with("--")
                && !remaining[idx].is_empty()
            {
                let token = &remaining[idx];
                let diff = parse_difficulty_opt(token).ok_or_else(|| CliError::InvalidValue {
                    flag: "difficulty",
                    value: token.clone(),
                })?;
                diffs.push(diff);
                idx += 1;
            }

            let diff_a = diffs
                .first()
                .copied()
                .unwrap_or(crate::bot::BotDifficulty::NormalHeuristic);
            let diff_b = diffs
                .get(1)
                .copied()
                .unwrap_or(crate::bot::BotDifficulty::FutureHard);

            let mut out_path: Option<PathBuf> = None;
            let mut only_disagree = false;
            let mut shared_tail: Vec<String> = Vec::new();
            while idx < remaining.len() {
                let flag = &remaining[idx];
                match flag.as_str() {
                    "--out" => {
                        idx += 1;
                        let path = remaining
                            .get(idx)
                            .ok_or(CliError::MissingArgument(
                                "--compare-batch <seat> <seed_start> <count> --out <path>",
                            ))?
                            .clone();
                        out_path = Some(PathBuf::from(path));
                    }
                    "--only-disagree" => {
                        only_disagree = true;
                    }
                    other if is_shared_cli_flag(other) => {
                        shared_tail.push(other.to_string());
                        if shared_flag_needs_value(other) {
                            idx += 1;
                            let val = remaining
                                .get(idx)
                                .ok_or(CliError::MissingArgument("shared flag value"))?
                                .clone();
                            shared_tail.push(val);
                        }
                    }
                    other => return Err(CliError::UnknownCommand(other.to_string())),
                }
                idx += 1;
            }
            parse_hard_cli_flags(&mut shared_tail.into_iter())?;

            let mut buffer = String::new();
            buffer.push_str(
                "seed,seat,diffA,diffB,diffA_top,diffB_top,agree,diffB_scanned,diffB_elapsed_ms\n",
            );
            for i in 0..count {
                let seed = seed_start.wrapping_add(i);

                let mut controller = crate::controller::GameController::new_with_seed(
                    Some(seed),
                    PlayerPosition::North,
                );
                controller.set_bot_difficulty(diff_a);
                if controller.in_passing_phase() {
                    if let Some(cards) = controller.simple_pass_for(seat) {
                        let _ = controller.submit_pass(seat, cards);
                    }
                    let _ = controller.submit_auto_passes_for_others(seat);
                    let _ = controller.resolve_passes();
                }
                while !controller.in_passing_phase() && controller.expected_to_play() != seat {
                    if controller.autoplay_one(seat).is_none() {
                        break;
                    }
                }
                if controller.expected_to_play() != seat {
                    return Err(CliError::SimulationFailed(format!(
                        "failed to reach {seat:?}'s turn for seed {seed}"
                    )));
                }
                let diff_a_top = controller
                    .explain_candidates_for(seat)
                    .first()
                    .map(|(c, _)| c.to_string())
                    .unwrap_or_else(|| "(none)".to_string());

                controller.set_bot_difficulty(diff_b);
                let diff_b_top_card = controller
                    .explain_candidates_for(seat)
                    .first()
                    .map(|(c, _)| *c);
                let diff_b_top = diff_b_top_card
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "(none)".to_string());
                let agree = diff_a_top == diff_b_top;
                let (scanned, elapsed) = if matches!(
                    diff_b,
                    crate::bot::BotDifficulty::FutureHard
                        | crate::bot::BotDifficulty::SearchLookahead
                ) {
                    crate::bot::search::last_stats()
                        .map(|s| (s.scanned, s.elapsed_ms))
                        .unwrap_or((0usize, 0u32))
                } else {
                    (0usize, 0u32)
                };
                if !only_disagree || !agree {
                    use std::fmt::Write as _;
                    let _ = writeln!(
                        &mut buffer,
                        "{}, {:?}, {:?}, {:?}, {}, {}, {}, {}, {}",
                        seed, seat, diff_a, diff_b, diff_a_top, diff_b_top, agree, scanned, elapsed
                    );
                }
            }
            if let Some(path) = out_path {
                ensure_parent_dir(&path)?;
                std::fs::write(&path, &buffer)?;
                println!("Wrote compare CSV to {}", path.display());
            } else {
                print!("{}", buffer);
            }
            Ok(CliOutcome::Handled)
        }
        "--explain-json" => {
            let seed = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--explain-json <seed> <seat> <path> [difficulty]"),
            )?;
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--explain-json <seed> <seat> <path> [difficulty]"),
            )?;
            let path = args
                .next()
                .map(PathBuf::from)
                .ok_or(CliError::MissingArgument(
                    "--explain-json <seed> <seat> <path> [difficulty]",
                ))?;
            let mut rest = args.peekable();
            let difficulty = parse_optional_difficulty(&mut rest)?;
            parse_hard_cli_flags(&mut rest)?;

            let mut controller =
                crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
            if let Some(d) = difficulty {
                controller.set_bot_difficulty(d);
            }
            if controller.in_passing_phase() {
                if let Some(cards) = controller.simple_pass_for(seat) {
                    let _ = controller.submit_pass(seat, cards);
                }
                let _ = controller.submit_auto_passes_for_others(seat);
                let _ = controller.resolve_passes();
            }
            while !controller.in_passing_phase() && controller.expected_to_play() != seat {
                if controller.autoplay_one(seat).is_none() {
                    break;
                }
            }
            if controller.expected_to_play() != seat {
                return Err(CliError::SimulationFailed(format!(
                    "failed to reach {seat:?}'s turn for seed {seed}"
                )));
            }
            let explained = controller.explain_candidates_for(seat);
            let diff = format!("{:?}", controller.bot_difficulty());
            let mut stats_obj = serde_json::Value::Null;
            if matches!(
                controller.bot_difficulty(),
                crate::bot::BotDifficulty::FutureHard | crate::bot::BotDifficulty::SearchLookahead
            ) && let Some(stats) = crate::bot::search::last_stats()
            {
                let mut stats_map = serde_json::Map::new();
                stats_map.insert("scanned".into(), stats.scanned.into());
                stats_map.insert("elapsed_ms".into(), stats.elapsed_ms.into());
                stats_map.insert("tier".into(), format!("{:?}", stats.tier).into());
                stats_map.insert("leverage".into(), stats.leverage_score.into());
                stats_map.insert("utilization".into(), stats.utilization.into());
                stats_map.insert(
                    "limits".into(),
                    serde_json::json!({
                        "topk": stats.limits_in_effect.phaseb_topk,
                        "nextM": stats.limits_in_effect.next_probe_m,
                        "ab": stats.limits_in_effect.ab_margin
                    }),
                );
                stats_map.insert("cont_cap".into(), stats.cont_cap.into());
                stats_map.insert(
                    "continuation_scale_permil".into(),
                    stats.continuation_scale_permil.into(),
                );
                stats_map.insert(
                    "wide_boost_feed_permil".into(),
                    stats.wide_boost_feed_permil.into(),
                );
                stats_map.insert(
                    "wide_boost_self_permil".into(),
                    stats.wide_boost_self_permil.into(),
                );
                stats_map.insert("next3_tiny_hits".into(), stats.next3_tiny_hits.into());
                stats_map.insert("endgame_dp_hits".into(), stats.endgame_dp_hits.into());
                stats_map.insert("planner_nudge_hits".into(), stats.planner_nudge_hits.into());
                if let Some(summary) = stats.planner_nudge_trace.as_ref()
                    && !summary.is_empty()
                {
                    let arr: Vec<_> = summary
                        .iter()
                        .map(|(reason, count)| {
                            serde_json::json!({
                                "reason": reason,
                                "count": count
                            })
                        })
                        .collect();
                    stats_map.insert("planner_nudge_guard".into(), arr.into());
                }
                if let Some(bias) = stats.mix_hint_bias {
                    let mut bias_map = serde_json::Map::new();
                    bias_map.insert(
                        "snnh_feed_bonus_hits".into(),
                        bias.snnh_feed_bonus_hits.into(),
                    );
                    bias_map.insert(
                        "snnh_capture_guard_hits".into(),
                        bias.snnh_capture_guard_hits.into(),
                    );
                    bias_map.insert(
                        "shsh_feed_bonus_hits".into(),
                        bias.shsh_feed_bonus_hits.into(),
                    );
                    bias_map.insert(
                        "shsh_capture_guard_hits".into(),
                        bias.shsh_capture_guard_hits.into(),
                    );
                    stats_map.insert("mix_hint_bias".into(), bias_map.into());
                }
                if let Some(delta) = stats.controller_bias_delta {
                    stats_map.insert("controller_bias_delta".into(), delta.into());
                }
                stats_obj = serde_json::Value::Object(stats_map);
            }
            let weights = match controller.bot_difficulty() {
                crate::bot::BotDifficulty::FutureHard
                | crate::bot::BotDifficulty::SearchLookahead => serde_json::json!({
                    "normal": crate::bot::debug_weights_string(),
                    "hard": crate::bot::debug_hard_weights_string(),
                }),
                _ => serde_json::json!({
                    "normal": crate::bot::debug_weights_string(),
                }),
            };
            let verbose = if matches!(
                controller.bot_difficulty(),
                crate::bot::BotDifficulty::FutureHard | crate::bot::BotDifficulty::SearchLookahead
            ) {
                let legal = controller.legal_moves(seat);
                let ctx = controller.bot_context(seat);
                let v = crate::bot::PlayPlannerHard::explain_candidates_verbose(&legal, &ctx);
                serde_json::json!(
                    v.iter()
                        .map(|(c, base, cont, total)| serde_json::json!({
                            "card": c.to_string(),
                            "base": base,
                            "cont": cont,
                            "total": total
                        }))
                        .collect::<Vec<_>>()
                )
            } else {
                serde_json::Value::Null
            };
            let json = serde_json::json!({
                "seed": seed,
                "seat": format!("{:?}", seat),
                "difficulty": diff,
                "candidates": explained.iter().map(|(c,s)| serde_json::json!({"card": c.to_string(), "score": s})).collect::<Vec<_>>(),
                "hard_stats": stats_obj,
                "weights": weights,
                "candidates_verbose": verbose,
            });
            ensure_parent_dir(&path)?;
            std::fs::write(&path, serde_json::to_string_pretty(&json)?)?;
            println!("Wrote explain JSON to {}", path.display());
            Ok(CliOutcome::Handled)
        }
        "--bench-check" => {
            // Usage: --bench-check <difficulty> <seat> <seed_start> <count>
            let diff_str = args.next().ok_or(CliError::MissingArgument(
                "--bench-check <difficulty> <seat> <seed_start> <count>",
            ))?;
            let difficulty =
                parse_difficulty_opt(&diff_str).ok_or(CliError::UnknownCommand(diff_str))?;
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--bench-check <difficulty> <seat> <seed_start> <count>"),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--bench-check <difficulty> <seat> <seed_start> <count>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--bench-check <difficulty> <seat> <seed_start> <count>"),
            )?;

            // Optional Hard flags
            parse_hard_cli_flags(&mut args)?;

            let mut samples: Vec<u128> = Vec::new();
            for i in 0..count {
                let seed = seed_start.wrapping_add(i);
                let mut controller = crate::controller::GameController::new_with_seed(
                    Some(seed),
                    PlayerPosition::North,
                );
                controller.set_bot_difficulty(difficulty);
                if controller.in_passing_phase() {
                    if let Some(cards) = controller.simple_pass_for(seat) {
                        let _ = controller.submit_pass(seat, cards);
                    }
                    let _ = controller.submit_auto_passes_for_others(seat);
                    let _ = controller.resolve_passes();
                }
                while !controller.in_passing_phase() && controller.expected_to_play() != seat {
                    if controller.autoplay_one(seat).is_none() {
                        break;
                    }
                }
                if controller.expected_to_play() != seat {
                    return Err(CliError::SimulationFailed(format!(
                        "failed to reach {seat:?}'s turn for seed {seed}"
                    )));
                }
                let t0 = web_time::Instant::now();
                let _ = controller.explain_candidates_for(seat);
                let dt = t0.elapsed();
                samples.push(dt.as_micros());
            }
            samples.sort();
            let n = samples.len() as u128;
            let sum: u128 = samples.iter().copied().sum();
            let avg = sum.checked_div(n).unwrap_or(0) as u64;
            let p95 = if samples.is_empty() {
                0u64
            } else {
                let idx = ((samples.len() as f64) * 0.95).ceil() as usize - 1;
                samples[idx].min(u128::from(u64::MAX)) as u64
            };
            println!(
                "bench-check difficulty={:?} seat={:?} count={} avg_us={} p95_us={}",
                difficulty,
                seat,
                samples.len(),
                avg,
                p95
            );
            let thr = match difficulty {
                crate::bot::BotDifficulty::FutureHard
                | crate::bot::BotDifficulty::SearchLookahead => {
                    std::env::var("MDH_BENCH_WARN_US_HARD")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                }
                _ => std::env::var("MDH_BENCH_WARN_US_HEUR")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok()),
            };
            if let Some(threshold) = thr
                && p95 > threshold
            {
                eprintln!(
                    "WARNING: p95_us={} exceeds threshold {} (difficulty={:?})",
                    p95, threshold, difficulty
                );
            }
            Ok(CliOutcome::Handled)
        }
        "--match-batch" => {
            // Usage: --match-batch <seat> <seed_start> <count> [difficultyA difficultyB] [--out <path>] [Hard flags]
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--match-batch <seat> <seed_start> <count>"),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--match-batch <seat> <seed_start> <count>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--match-batch <seat> <seed_start> <count>"),
            )?;

            // Optional difficulties (default A=normal, B=hard); never swallow --flags.
            let mut rest = args.peekable();
            let mut diffs: Vec<crate::bot::BotDifficulty> = Vec::new();
            while diffs.len() < 2
                && rest
                    .peek()
                    .is_some_and(|s| !s.starts_with("--") && !s.is_empty())
            {
                let token = rest.next().unwrap();
                let diff = parse_difficulty_opt(&token).ok_or(CliError::InvalidValue {
                    flag: "difficulty",
                    value: token,
                })?;
                diffs.push(diff);
            }
            let diff_a = diffs
                .first()
                .copied()
                .unwrap_or(crate::bot::BotDifficulty::NormalHeuristic);
            let diff_b = diffs
                .get(1)
                .copied()
                .unwrap_or(crate::bot::BotDifficulty::FutureHard);

            // Optional flags: --out <path>, --stats, plus Hard flags
            let mut out_path: Option<std::path::PathBuf> = None;
            let mut telemetry_out: Option<std::path::PathBuf> = None;
            let mut include_stats: bool = false;
            let mut tail_tokens: Vec<String> = Vec::new();
            while let Some(flag) = rest.next() {
                match flag.as_str() {
                    "--out" => {
                        let p = rest
                            .next()
                            .ok_or(CliError::MissingArgument("--out <path>"))?;
                        out_path = Some(std::path::PathBuf::from(p));
                    }
                    "--telemetry-out" => {
                        let p = rest
                            .next()
                            .ok_or(CliError::MissingArgument("--telemetry-out <path>"))?;
                        telemetry_out = Some(std::path::PathBuf::from(p));
                    }
                    "--stats" => {
                        include_stats = true;
                    }
                    other if is_shared_cli_flag(other) => {
                        tail_tokens.push(other.to_string());
                        if shared_flag_needs_value(other) {
                            let v = rest
                                .next()
                                .ok_or(CliError::MissingArgument("shared flag value"))?;
                            tail_tokens.push(v);
                        }
                    }
                    other => return Err(CliError::UnknownCommand(other.to_string())),
                }
            }
            parse_hard_cli_flags(&mut tail_tokens.into_iter())?;

            if telemetry_out.is_some() {
                crate::telemetry::hard::reset();
            }

            let mut rows = Vec::new();
            if include_stats {
                rows.push(
                    "seed,seat,diffA,diffB,a_pen,b_pen,delta,scanned,elapsed_ms,dp_hits,nudge_hits,nudge_guard"
                        .to_string(),
                );
            } else {
                rows.push("seed,seat,diffA,diffB,a_pen,b_pen,delta".to_string());
            }
            for i in 0..count {
                let seed = seed_start.wrapping_add(i);
                let a_res = simulate_one_round(seed, seat, diff_a)?;
                let b_res = simulate_one_round(seed, seat, diff_b)?;
                let delta = (b_res.penalty as i32) - (a_res.penalty as i32);
                if include_stats {
                    let nudge_trace = b_res.format_nudge_trace();
                    rows.push(format!(
                        "{}, {:?}, {:?}, {:?}, {}, {}, {}, {}, {}, {}, {}, {}",
                        seed,
                        seat,
                        diff_a,
                        diff_b,
                        a_res.penalty,
                        b_res.penalty,
                        delta,
                        b_res.scanned,
                        b_res.elapsed_ms,
                        b_res.endgame_dp_hits,
                        b_res.nudge_hits,
                        nudge_trace
                    ));
                } else {
                    rows.push(format!(
                        "{}, {:?}, {:?}, {:?}, {}, {}, {}",
                        seed, seat, diff_a, diff_b, a_res.penalty, b_res.penalty, delta
                    ));
                }
            }
            let wrote_to_file = out_path.is_some();
            if let Some(path) = out_path {
                ensure_parent_dir(&path)?;
                std::fs::write(&path, format!("{}\n", rows.join("\n"))).map_err(CliError::Io)?;
                println!("Wrote match CSV to {}", path.display());
            } else {
                for line in rows {
                    println!("{}", line);
                }
            }
            if let Some(path) = telemetry_out {
                ensure_parent_dir(&path)?;
                let (path, summary) =
                    crate::telemetry::hard::export(Some(path)).map_err(CliError::Io)?;
                let telemetry_line = format!(
                    "Telemetry written to {} (records: {})",
                    path.display(),
                    summary.record_count
                );
                if wrote_to_file {
                    println!("{telemetry_line}");
                } else {
                    eprintln!("{telemetry_line}");
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--match-mixed" => {
            // Usage: --match-mixed <seat> <seed_start> <count> <mix> [--dir <left|right|across|hold|cycle>] [--out <path>] [--telemetry-out <path>] [--stats] [Hard flags]
            // <mix> is a 4-char string in order N,E,S,W using: e|n|h|s (easy|normal|hard|search)
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--match-mixed <seat> <seed_start> <count> <mix>"),
            )?;
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--match-mixed <seat> <seed_start> <count> <mix>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--match-mixed <seat> <seed_start> <count> <mix>"),
            )?;
            let mix = args.next().ok_or(CliError::MissingArgument(
                "--match-mixed requires <mix> (e|n|h|s for N,E,S,W)",
            ))?;
            let diffs = parse_mix("--match-mixed", &mix)?;

            // Optional flags: --dir <mode>, --out <path>, --telemetry-out <path>, --stats, plus Hard flags
            let mut dir_mode =
                PassingDirMode::Fixed(hearts_core::model::passing::PassingDirection::Left);
            let mut out_path: Option<std::path::PathBuf> = None;
            let mut telemetry_out: Option<std::path::PathBuf> = None;
            let mut include_stats: bool = false;
            let mut tail_tokens: Vec<String> = Vec::new();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--dir" => {
                        let raw = args.next().ok_or(CliError::MissingArgument(
                            "--dir <left|right|across|hold|cycle>",
                        ))?;
                        dir_mode = PassingDirMode::parse(&raw)?;
                    }
                    "--out" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--out <path>"))?;
                        out_path = Some(std::path::PathBuf::from(p));
                    }
                    "--telemetry-out" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--telemetry-out <path>"))?;
                        telemetry_out = Some(std::path::PathBuf::from(p));
                    }
                    "--stats" => {
                        include_stats = true;
                    }
                    other if is_shared_cli_flag(other) => {
                        tail_tokens.push(other.to_string());
                        if shared_flag_needs_value(other) {
                            let v = args
                                .next()
                                .ok_or(CliError::MissingArgument("shared flag value"))?;
                            tail_tokens.push(v);
                        }
                    }
                    other => return Err(CliError::UnknownCommand(other.to_string())),
                }
            }
            parse_hard_cli_flags(&mut tail_tokens.into_iter())?;

            if telemetry_out.is_some() {
                crate::telemetry::hard::reset();
            }

            let mut rows = Vec::new();
            if include_stats {
                rows.push(
                    "seed,seat,mix,pen,scanned,elapsed_ms,dp_hits,nudge_hits,nudge_guard"
                        .to_string(),
                );
            } else {
                rows.push("seed,seat,mix,pen".to_string());
            }
            for i in 0..count {
                let seed = seed_start.wrapping_add(i);
                let dir = dir_mode.direction_for_index(i);
                let res = simulate_one_round_mixed_with_direction(seed, seat, diffs, dir)?;
                if include_stats {
                    let nudge_trace = res.format_nudge_trace();
                    rows.push(format!(
                        "{}, {:?}, {}, {}, {}, {}, {}, {}, {}",
                        seed,
                        seat,
                        mix,
                        res.penalty,
                        res.scanned,
                        res.elapsed_ms,
                        res.endgame_dp_hits,
                        res.nudge_hits,
                        nudge_trace
                    ));
                } else {
                    rows.push(format!("{}, {:?}, {}, {}", seed, seat, mix, res.penalty));
                }
            }
            let wrote_to_file = out_path.is_some();
            if let Some(path) = out_path {
                ensure_parent_dir(&path)?;
                std::fs::write(&path, format!("{}\n", rows.join("\n"))).map_err(CliError::Io)?;
                println!("Wrote mixed-match CSV to {}", path.display());
            } else {
                for line in rows {
                    println!("{}", line);
                }
            }
            if let Some(path) = telemetry_out {
                ensure_parent_dir(&path)?;
                let (path, summary) =
                    crate::telemetry::hard::export(Some(path)).map_err(CliError::Io)?;
                let telemetry_line = format!(
                    "Telemetry written to {} (records: {})",
                    path.display(),
                    summary.record_count
                );
                if wrote_to_file {
                    println!("{telemetry_line}");
                } else {
                    eprintln!("{telemetry_line}");
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--match-mixed-file" => {
            // Usage: --match-mixed-file <seat> <mix> --seeds-file <path> [--dir <left|right|across|hold|cycle>] [--out <path>] [Hard flags]
            let seat = args.next().map(|s| parse_seat(&s)).transpose()?.ok_or(
                CliError::MissingArgument("--match-mixed-file <seat> <mix> --seeds-file <path>"),
            )?;
            let mix = args.next().ok_or(CliError::MissingArgument(
                "--match-mixed-file requires <mix> (e|n|h|s for N,E,S,W)",
            ))?;
            let diffs = parse_mix("--match-mixed-file", &mix)?;

            // Optional flags: --seeds-file <path>, --dir <mode>, --out <path>, --telemetry-out <path>, --stats, then Hard flags
            let mut dir_mode =
                PassingDirMode::Fixed(hearts_core::model::passing::PassingDirection::Left);
            let mut seeds_path: Option<std::path::PathBuf> = None;
            let mut out_path: Option<std::path::PathBuf> = None;
            let mut telemetry_out: Option<std::path::PathBuf> = None;
            let mut include_stats: bool = false;
            let mut tail_tokens: Vec<String> = Vec::new();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--dir" => {
                        let raw = args.next().ok_or(CliError::MissingArgument(
                            "--dir <left|right|across|hold|cycle>",
                        ))?;
                        dir_mode = PassingDirMode::parse(&raw)?;
                    }
                    "--seeds-file" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--seeds-file <path>"))?;
                        seeds_path = Some(std::path::PathBuf::from(p));
                    }
                    "--out" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--out <path>"))?;
                        out_path = Some(std::path::PathBuf::from(p));
                    }
                    "--telemetry-out" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--telemetry-out <path>"))?;
                        telemetry_out = Some(std::path::PathBuf::from(p));
                    }
                    "--stats" => {
                        include_stats = true;
                    }
                    other if is_shared_cli_flag(other) => {
                        tail_tokens.push(other.to_string());
                        if shared_flag_needs_value(other) {
                            let v = args
                                .next()
                                .ok_or(CliError::MissingArgument("shared flag value"))?;
                            tail_tokens.push(v);
                        }
                    }
                    other => return Err(CliError::UnknownCommand(other.to_string())),
                }
            }
            let seeds_path = seeds_path.ok_or(CliError::MissingArgument("--seeds-file <path>"))?;
            parse_hard_cli_flags(&mut tail_tokens.into_iter())?;

            if telemetry_out.is_some() {
                crate::telemetry::hard::reset();
            }

            let mut rows = Vec::new();
            if include_stats {
                rows.push(
                    "seed,seat,mix,pen,scanned,elapsed_ms,dp_hits,nudge_hits,nudge_guard"
                        .to_string(),
                );
            } else {
                rows.push("seed,seat,mix,pen".to_string());
            }
            let content = std::fs::read_to_string(&seeds_path).map_err(CliError::Io)?;
            let mut seed_idx: u64 = 0;
            for line in content.lines() {
                let s = line.trim();
                if s.is_empty() {
                    continue;
                }
                if let Ok(seed) = s.parse::<u64>() {
                    let dir = dir_mode.direction_for_index(seed_idx);
                    seed_idx += 1;
                    let res = simulate_one_round_mixed_with_direction(seed, seat, diffs, dir)?;
                    if include_stats {
                        let nudge_trace = res.format_nudge_trace();
                        rows.push(format!(
                            "{}, {:?}, {}, {}, {}, {}, {}, {}, {}",
                            seed,
                            seat,
                            mix,
                            res.penalty,
                            res.scanned,
                            res.elapsed_ms,
                            res.endgame_dp_hits,
                            res.nudge_hits,
                            nudge_trace
                        ));
                    } else {
                        rows.push(format!("{}, {:?}, {}, {}", seed, seat, mix, res.penalty));
                    }
                }
            }
            let wrote_to_file = out_path.is_some();
            if let Some(path) = out_path {
                ensure_parent_dir(&path)?;
                std::fs::write(&path, format!("{}\n", rows.join("\n"))).map_err(CliError::Io)?;
                println!("Wrote mixed-match CSV to {}", path.display());
            } else {
                for line in rows {
                    println!("{}", line);
                }
            }
            if let Some(path) = telemetry_out {
                ensure_parent_dir(&path)?;
                let (path, summary) =
                    crate::telemetry::hard::export(Some(path)).map_err(CliError::Io)?;
                let telemetry_line = format!(
                    "Telemetry written to {} (records: {})",
                    path.display(),
                    summary.record_count
                );
                if wrote_to_file {
                    println!("{telemetry_line}");
                } else {
                    eprintln!("{telemetry_line}");
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--match-full" => {
            // Usage: --match-full <seed_start> <count> <mix> [--out <path>] [--telemetry-out <path>] [Hard flags]
            // <mix> is a 4-char string in order N,E,S,W using: e|n|h|s (easy|normal|hard|search)
            let seed_start = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--match-full <seed_start> <count> <mix>"),
            )?;
            let count = args.next().and_then(|s| s.parse::<u64>().ok()).ok_or(
                CliError::MissingArgument("--match-full <seed_start> <count> <mix>"),
            )?;
            let mix = args.next().ok_or(CliError::MissingArgument(
                "--match-full requires <mix> (e|n|h|s for N,E,S,W)",
            ))?;
            let diffs = parse_mix("--match-full", &mix)?;

            let mut out_path: Option<std::path::PathBuf> = None;
            let mut telemetry_out: Option<std::path::PathBuf> = None;
            let mut tail_tokens: Vec<String> = Vec::new();
            while let Some(flag) = args.next() {
                match flag.as_str() {
                    "--out" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--out <path>"))?;
                        out_path = Some(std::path::PathBuf::from(p));
                    }
                    "--telemetry-out" => {
                        let p = args
                            .next()
                            .ok_or(CliError::MissingArgument("--telemetry-out <path>"))?;
                        telemetry_out = Some(std::path::PathBuf::from(p));
                    }
                    other if is_shared_cli_flag(other) => {
                        tail_tokens.push(other.to_string());
                        if shared_flag_needs_value(other) {
                            let v = args
                                .next()
                                .ok_or(CliError::MissingArgument("shared flag value"))?;
                            tail_tokens.push(v);
                        }
                    }
                    other => return Err(CliError::UnknownCommand(other.to_string())),
                }
            }
            parse_hard_cli_flags(&mut tail_tokens.into_iter())?;

            if telemetry_out.is_some() {
                crate::telemetry::hard::reset();
            }

            let mut rows = Vec::with_capacity((count as usize).saturating_add(1));
            rows.push(
                "seed,mix,rounds,winner,north_score,east_score,south_score,west_score,moons"
                    .to_string(),
            );
            let mut wins = [0u64; 4];
            let mut score_sums = [0u64; 4];
            let mut total_rounds: u64 = 0;
            let mut total_moons: u64 = 0;

            for i in 0..count {
                let seed = seed_start.wrapping_add(i);
                let res = simulate_full_match(seed, diffs)?;
                wins[res.winner.index()] += 1;
                for s in 0..4 {
                    score_sums[s] += u64::from(res.scores[s]);
                }
                total_rounds += u64::from(res.rounds);
                total_moons += u64::from(res.moons);
                rows.push(format!(
                    "{},{},{},{:?},{},{},{},{},{}",
                    seed,
                    mix,
                    res.rounds,
                    res.winner,
                    res.scores[0],
                    res.scores[1],
                    res.scores[2],
                    res.scores[3],
                    res.moons
                ));
            }

            let wrote_to_file = out_path.is_some();
            if let Some(path) = out_path {
                ensure_parent_dir(&path)?;
                std::fs::write(&path, format!("{}\n", rows.join("\n"))).map_err(CliError::Io)?;
                println!("Wrote full-match CSV to {}", path.display());
            } else {
                for line in &rows {
                    println!("{}", line);
                }
            }
            let denom = if count == 0 { 1.0 } else { count as f64 };
            let pct = |w: u64| {
                if count == 0 {
                    0.0
                } else {
                    (w as f64) * 100.0 / denom
                }
            };
            let avg = |sum: u64| {
                if count == 0 {
                    0.0
                } else {
                    (sum as f64) / denom
                }
            };
            let summary_line = format!(
                "Summary ({count} matches, mix={mix}): wins N={} ({:.1}%) E={} ({:.1}%) S={} ({:.1}%) W={} ({:.1}%) | avg_scores N={:.2} E={:.2} S={:.2} W={:.2} | avg_rounds={:.2} | moons={}",
                wins[0],
                pct(wins[0]),
                wins[1],
                pct(wins[1]),
                wins[2],
                pct(wins[2]),
                wins[3],
                pct(wins[3]),
                avg(score_sums[0]),
                avg(score_sums[1]),
                avg(score_sums[2]),
                avg(score_sums[3]),
                avg(total_rounds),
                total_moons
            );
            if wrote_to_file {
                println!("{summary_line}");
            } else {
                eprintln!("{summary_line}");
            }
            if let Some(path) = telemetry_out {
                ensure_parent_dir(&path)?;
                let (path, summary) =
                    crate::telemetry::hard::export(Some(path)).map_err(CliError::Io)?;
                let telemetry_line = format!(
                    "Telemetry written to {} (records: {})",
                    path.display(),
                    summary.record_count
                );
                if wrote_to_file {
                    println!("{telemetry_line}");
                } else {
                    eprintln!("{telemetry_line}");
                }
            }
            Ok(CliOutcome::Handled)
        }
        "--version" | "-V" => {
            println!("mdhearts {}", env!("CARGO_PKG_VERSION"));
            Ok(CliOutcome::Handled)
        }
        "--help" | "-h" => {
            let help = "Available commands:\n  --export-snapshot <path> [seed] [seat]\n  --export-seed <path> [seed] [seat]\n  --import-snapshot <path> [--legacy-ok]\n  --show-weights [--out <path>]\n  --show-hard-telemetry [--out <path>]\n  --export-play-dataset <seat> <seed_start> <count> <difficulty> <out> [Hard flags]\n  --export-endgame <seed> <seat> <out>\n  --explain-once <seed> <seat> [difficulty] [Hard flags]\n  --explain-batch <seat> <seed_start> <count> [difficulty] [Hard flags]\n  --explain-snapshot <path> <seat> [Hard flags]\n  --explain-pass-once <seed> <seat>\n  --explain-pass-batch <seat> <seed_start> <count>\n  --compare-once <seed> <seat> [Hard flags]\n  --compare-batch <seat> <seed_start> <count> [difficultyA difficultyB] [--out <path>] [--only-disagree] [Hard flags]\n  --compare-dp-once <seed> <seat> [Hard flags]\n  --seek-dp-flip <seat> <seed_start> <count> [--out <path>] [Hard flags]\n  --explain-json <seed> <seat> <path> [difficulty] [Hard flags]\n  --bench-check <difficulty> <seat> <seed_start> <count> [Hard flags]\n  --match-batch <seat> <seed_start> <count> [difficultyA difficultyB] [--out <path>] [--telemetry-out <path>] [--stats] [Hard flags]\n  --match-mixed <seat> <seed_start> <count> <mix> [--dir <left|right|across|hold|cycle>] [--out <path>] [--telemetry-out <path>] [--stats] [Hard flags]\n  --match-mixed-file <seat> <mix> --seeds-file <path> [--dir <left|right|across|hold|cycle>] [--out <path>] [--telemetry-out <path>] [--stats] [Hard flags]\n  --match-full <seed_start> <count> <mix> [--out <path>] [--telemetry-out <path>] [Hard flags]\n  --version | -V\n  --help | -h\n\nThink & Hard flags (can follow many commands):\n  --think-limit-ms <ms>            Per-move think budget in milliseconds (0 = unlimited)\n  --think-limit <5s|10s|15s|unlimited> Preset per-move think limit\n  --think-limit-unlimited          Disable per-move think limit\n  --think-limit-reset              Reset per-move think limit to default\n  --hard-deterministic             Enable deterministic mode (step-capped)\n  --hard-steps <n>                 Deterministic step cap for Hard\n  --hard-phaseb-topk <k>           Top-K candidates for continuation scoring\n  --hard-branch-limit <n>          Candidate branch limit (base ordering)\n  --hard-next-branch-limit <n>     Next-trick probe branch limit\n  --hard-time-cap-ms <ms>          Wall-clock cap (non-deterministic mode)\n  --hard-cutoff <margin>           Early cutoff margin for choose()\n  --hard-cont-boost-gap <n>        Gap threshold to boost continuation in near ties\n  --hard-cont-boost-factor <n>     Multiplier applied to continuation in near ties\n  --hard-det | --hard-det-enable   Enable determinization sampling (env-gated)\n  --hard-det-k <n>                 Number of determinization samples (K)\n  --hard-det-probe                 Widen next-trick probe under determinization\n  --hard-verbose                   Print verbose continuation parts (requires MDH_DEBUG_LOGS=1)";
            println!("{help}");
            show_info_box("mdhearts CLI", help);
            Ok(CliOutcome::Handled)
        }
        other => Err(CliError::UnknownCommand(other.to_string())),
    }
}

fn ensure_parent_dir(path: &std::path::Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn export_snapshot(path: PathBuf, seed: u64, seat: PlayerPosition) -> Result<(), CliError> {
    let state = MatchState::with_seed(seat, seed);
    let json = MatchSnapshot::to_json_full(&state)?;
    ensure_parent_dir(&path)?;
    fs::write(&path, json)?;

    let message = format!(
        "Snapshot saved to {}\nSeed: {}\nSeat: {:?}\nFormat: full-state",
        path.display(),
        seed,
        seat
    );
    println!("{message}");
    show_info_box("Snapshot Exported", &message);
    Ok(())
}

fn export_seed_snapshot(path: PathBuf, seed: u64, seat: PlayerPosition) -> Result<(), CliError> {
    let state = MatchState::with_seed(seat, seed);
    let json = MatchSnapshot::to_json(&state)?;
    ensure_parent_dir(&path)?;
    fs::write(&path, json)?;

    let message = format!(
        "Seed snapshot saved to {}\nSeed: {}\nSeat: {:?}\nFormat: legacy (seed-only)",
        path.display(),
        seed,
        seat
    );
    println!("{message}");
    show_info_box("Snapshot Exported", &message);
    Ok(())
}

fn import_snapshot(path: PathBuf, legacy_ok: bool) -> Result<(), CliError> {
    if !path.exists() {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Snapshot not found: {}", path.display()),
        )));
    }

    let json = fs::read_to_string(&path)?;
    let snapshot = MatchSnapshot::from_json(&json)?;
    let is_legacy = snapshot.round.is_none();
    if is_legacy && !legacy_ok {
        return Err(CliError::InvalidValue {
            flag: "--import-snapshot",
            value: "legacy snapshot (missing round data); rerun with --legacy-ok or re-export using --export-snapshot".into(),
        });
    }
    let restored = snapshot
        .clone()
        .try_restore_full()
        .map_err(|msg| CliError::InvalidValue {
            flag: "--import-snapshot",
            value: msg,
        })?;
    let message = format!(
        "Snapshot loaded from {}\nSeed: {}\nPassing: {}\nScores: {:?}\nFormat: {}",
        path.display(),
        restored.seed(),
        restored.passing_direction().as_str(),
        restored.scores().standings(),
        if is_legacy { "legacy" } else { "full-state" }
    );
    println!("{message}");
    show_info_box("Snapshot Loaded", &message);
    Ok(())
}

fn parse_seat(input: &str) -> Result<PlayerPosition, CliError> {
    let normalized = input.to_ascii_lowercase();
    match normalized.as_str() {
        "north" | "n" => Ok(PlayerPosition::North),
        "east" | "e" => Ok(PlayerPosition::East),
        "south" | "s" => Ok(PlayerPosition::South),
        "west" | "w" => Ok(PlayerPosition::West),
        other => Err(CliError::InvalidSeat(other.to_string())),
    }
}

fn parse_difficulty_opt(input: &str) -> Option<crate::bot::BotDifficulty> {
    match input.to_ascii_lowercase().as_str() {
        "easy" | "legacy" => Some(crate::bot::BotDifficulty::EasyLegacy),
        "normal" | "default" => Some(crate::bot::BotDifficulty::NormalHeuristic),
        "hard" | "future" => Some(crate::bot::BotDifficulty::FutureHard),
        "search" | "lookahead" => Some(crate::bot::BotDifficulty::SearchLookahead),
        _ => None,
    }
}

fn parse_optional_difficulty(
    args: &mut std::iter::Peekable<impl Iterator<Item = String>>,
) -> Result<Option<crate::bot::BotDifficulty>, CliError> {
    if args
        .peek()
        .is_some_and(|s| !s.starts_with("--") && !s.is_empty())
    {
        let token = args.next().unwrap();
        let diff = parse_difficulty_opt(&token).ok_or(CliError::InvalidValue {
            flag: "difficulty",
            value: token,
        })?;
        Ok(Some(diff))
    } else {
        Ok(None)
    }
}

#[cfg(windows)]
pub fn show_error_box(message: &str) {
    if !popups_enabled() {
        eprintln!("{message}");
        return;
    }
    show_box("mdhearts CLI", message, MB_ICONERROR | MB_OK);
}

#[cfg(not(windows))]
pub fn show_error_box(message: &str) {
    eprintln!("{message}");
}

#[cfg(windows)]
fn show_info_box(title: &str, message: &str) {
    if !popups_enabled() {
        return;
    }
    show_box(title, message, MB_ICONINFORMATION | MB_OK);
}

#[cfg(not(windows))]
fn show_info_box(_title: &str, _message: &str) {}

#[cfg(windows)]
fn show_box(title: &str, message: &str, flags: MESSAGEBOX_STYLE) {
    let title_wide = encode_wide(title);
    let message_wide = encode_wide(message);
    unsafe {
        MessageBoxW(
            Some(HWND::default()),
            windows::core::PCWSTR(message_wide.as_ptr()),
            windows::core::PCWSTR(title_wide.as_ptr()),
            flags,
        );
    }
}

#[cfg(windows)]
fn popups_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("MDH_CLI_POPUPS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on"))
            .unwrap_or(false)
    })
}

#[cfg(windows)]
fn encode_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

const HARD_FLAGS_NEED_VALUE: [&str; 9] = [
    "--hard-steps",
    "--hard-det-k",
    "--hard-phaseb-topk",
    "--hard-branch-limit",
    "--hard-next-branch-limit",
    "--hard-time-cap-ms",
    "--hard-cutoff",
    "--hard-cont-boost-gap",
    "--hard-cont-boost-factor",
];

const THINK_FLAGS_NEED_VALUE: [&str; 2] = ["--think-limit-ms", "--think-limit"];

fn shared_flag_needs_value(flag: &str) -> bool {
    HARD_FLAGS_NEED_VALUE.contains(&flag) || THINK_FLAGS_NEED_VALUE.contains(&flag)
}

fn is_shared_cli_flag(flag: &str) -> bool {
    flag.starts_with("--hard-") || flag.starts_with("--think-")
}

fn parse_hard_cli_flags(args: &mut impl Iterator<Item = String>) -> Result<(), CliError> {
    fn parse_num<T: std::str::FromStr>(
        args: &mut impl Iterator<Item = String>,
        flag: &'static str,
        usage: &'static str,
    ) -> Result<T, CliError> {
        let raw = args.next().ok_or(CliError::MissingArgument(usage))?;
        raw.parse::<T>()
            .map_err(|_| CliError::InvalidValue { flag, value: raw })
    }

    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--think-limit-ms" => {
                let ms: u32 = parse_num(args, "--think-limit-ms", "--think-limit-ms <ms>")?;
                unsafe { std::env::set_var("MDH_THINK_LIMIT_MS", ms.to_string()) }
            }
            "--think-limit" => {
                let raw = args.next().ok_or(CliError::MissingArgument(
                    "--think-limit <5s|10s|15s|unlimited>",
                ))?;
                let preset = match raw.trim().to_ascii_lowercase().as_str() {
                    "5" | "5s" => Some(5_000),
                    "10" | "10s" => Some(10_000),
                    "15" | "15s" => Some(15_000),
                    "unlimited" | "inf" | "infinite" => Some(0),
                    _ => None,
                }
                .ok_or_else(|| CliError::InvalidValue {
                    flag: "--think-limit",
                    value: raw.clone(),
                })?;
                unsafe { std::env::set_var("MDH_THINK_LIMIT_MS", preset.to_string()) }
            }
            "--think-limit-unlimited" | "--think-unlimited" => unsafe {
                std::env::set_var("MDH_THINK_LIMIT_MS", "0")
            },
            "--think-limit-reset" | "--think-limit-default" => unsafe {
                std::env::remove_var("MDH_THINK_LIMIT_MS");
            },
            "--hard-stage1" => unsafe { std::env::set_var("MDH_FEATURE_HARD_STAGE1", "1") },
            "--hard-stage2" => unsafe { std::env::set_var("MDH_FEATURE_HARD_STAGE2", "1") },
            "--hard-stage12" | "--hard-all" => unsafe {
                std::env::set_var("MDH_FEATURE_HARD_STAGE12", "1")
            },
            "--hard-stage12-off" | "--hard-all-off" => unsafe {
                std::env::remove_var("MDH_FEATURE_HARD_STAGE12");
                std::env::remove_var("MDH_FEATURE_HARD_STAGE1");
                std::env::remove_var("MDH_FEATURE_HARD_STAGE2");
            },
            "--hard-deterministic" => unsafe { std::env::set_var("MDH_HARD_DETERMINISTIC", "1") },
            "--hard-steps" => {
                let v: usize = parse_num(args, "--hard-steps", "--hard-steps <n>")?;
                unsafe { std::env::set_var("MDH_HARD_TEST_STEPS", v.to_string()) }
            }
            "--hard-det" | "--hard-det-enable" => unsafe {
                std::env::set_var("MDH_HARD_DET_ENABLE", "1")
            },
            "--hard-det-k" => {
                let v: usize = parse_num(args, "--hard-det-k", "--hard-det-k <n>")?;
                unsafe { std::env::set_var("MDH_HARD_DET_SAMPLE_K", v.to_string()) }
            }
            "--hard-det-probe" => unsafe { std::env::set_var("MDH_HARD_DET_PROBE_WIDE_LIKE", "1") },
            "--hard-phaseb-topk" => {
                let v: usize = parse_num(args, "--hard-phaseb-topk", "--hard-phaseb-topk <k>")?;
                unsafe { std::env::set_var("MDH_HARD_PHASEB_TOPK", v.to_string()) }
            }
            "--hard-branch-limit" => {
                let v: usize = parse_num(args, "--hard-branch-limit", "--hard-branch-limit <n>")?;
                unsafe { std::env::set_var("MDH_HARD_BRANCH_LIMIT", v.to_string()) }
            }
            "--hard-next-branch-limit" => {
                let v: usize = parse_num(
                    args,
                    "--hard-next-branch-limit",
                    "--hard-next-branch-limit <n>",
                )?;
                unsafe { std::env::set_var("MDH_HARD_NEXT_BRANCH_LIMIT", v.to_string()) }
            }
            "--hard-time-cap-ms" => {
                let v: u64 = parse_num(args, "--hard-time-cap-ms", "--hard-time-cap-ms <ms>")?;
                unsafe { std::env::set_var("MDH_HARD_TIME_CAP_MS", v.to_string()) }
            }
            "--hard-cutoff" => {
                let v: i32 = parse_num(args, "--hard-cutoff", "--hard-cutoff <margin>")?;
                unsafe { std::env::set_var("MDH_HARD_EARLY_CUTOFF_MARGIN", v.to_string()) }
            }
            "--hard-cont-boost-gap" => {
                let v: i32 = parse_num(args, "--hard-cont-boost-gap", "--hard-cont-boost-gap <n>")?;
                unsafe { std::env::set_var("MDH_HARD_CONT_BOOST_GAP", v.to_string()) }
            }
            "--hard-cont-boost-factor" => {
                let v: i32 = parse_num(
                    args,
                    "--hard-cont-boost-factor",
                    "--hard-cont-boost-factor <n>",
                )?;
                unsafe { std::env::set_var("MDH_HARD_CONT_BOOST_FACTOR", v.to_string()) }
            }
            "--hard-verbose" => unsafe { std::env::set_var("MDH_HARD_VERBOSE_CONT", "1") },
            other => {
                return Err(CliError::UnknownCommand(other.to_string()));
            }
        }
    }
    Ok(())
}

const CLI_MUTATED_ENV_VARS: &[&str] = &[
    "MDH_THINK_LIMIT_MS",
    "MDH_FEATURE_HARD_STAGE1",
    "MDH_FEATURE_HARD_STAGE2",
    "MDH_FEATURE_HARD_STAGE12",
    "MDH_HARD_DETERMINISTIC",
    "MDH_HARD_TEST_STEPS",
    "MDH_HARD_DET_ENABLE",
    "MDH_HARD_DET_SAMPLE_K",
    "MDH_HARD_DET_PROBE_WIDE_LIKE",
    "MDH_HARD_PHASEB_TOPK",
    "MDH_HARD_BRANCH_LIMIT",
    "MDH_HARD_NEXT_BRANCH_LIMIT",
    "MDH_HARD_TIME_CAP_MS",
    "MDH_HARD_EARLY_CUTOFF_MARGIN",
    "MDH_HARD_CONT_BOOST_GAP",
    "MDH_HARD_CONT_BOOST_FACTOR",
    "MDH_HARD_VERBOSE_CONT",
];

pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

thread_local! {
    static ENV_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct EnvRestoreGuard {
    entries: Vec<(&'static str, Option<String>)>,
    _lock: Option<std::sync::MutexGuard<'static, ()>>,
}

impl EnvRestoreGuard {
    fn capture(keys: &[&'static str]) -> Self {
        let lock = ENV_LOCK_DEPTH.with(|depth| {
            let cur = depth.get();
            let guard = if cur == 0 {
                Some(ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
            } else {
                None
            };
            depth.set(cur + 1);
            guard
        });
        let entries = keys.iter().map(|&k| (k, std::env::var(k).ok())).collect();
        Self {
            entries,
            _lock: lock,
        }
    }
}

impl Drop for EnvRestoreGuard {
    fn drop(&mut self) {
        for (k, prev) in &self.entries {
            if std::env::var(k).ok() == *prev {
                continue;
            }
            unsafe {
                match prev {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
        ENV_LOCK_DEPTH.with(|depth| {
            depth.set(depth.get().saturating_sub(1));
        });
    }
}

fn seek_dp_flip_for(seed: u64, target_seat: PlayerPosition) -> Result<DpFlipResult, CliError> {
    let mut controller =
        crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
    controller.set_bot_difficulty(crate::bot::BotDifficulty::FutureHard);
    // Resolve passing
    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(target_seat) {
            let _ = controller.submit_pass(target_seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(target_seat);
        let _ = controller.resolve_passes();
    }
    // Autoplay until it is target's turn and all hands have <= 3 cards
    let mut guard = 0u32;
    loop {
        if guard > 300 {
            return Ok(None);
        }
        guard += 1;
        let to_play = controller.expected_to_play();
        // Check hand sizes
        let round = controller.bot_context(target_seat).round;
        let mut ok_small = true;
        for s in [
            PlayerPosition::North,
            PlayerPosition::East,
            PlayerPosition::South,
            PlayerPosition::West,
        ] {
            if round.hand(s).len() > 3 {
                ok_small = false;
                break;
            }
        }
        if ok_small && to_play == target_seat {
            break;
        }
        if controller.autoplay_one(to_play.next()).is_none() {
            return Ok(None);
        }
    }
    // Build legal set and context
    let legal = controller.legal_moves(target_seat);
    if legal.is_empty() {
        return Ok(None);
    }
    let ctx = controller.bot_context(target_seat);
    let _env_guard =
        EnvRestoreGuard::capture(&["MDH_ENDGAME_SOLVER_ENABLED", "MDH_HARD_ENDGAME_DP_ENABLE"]);
    // Toggle endgame solver & micro-DP off, pick choose() top
    unsafe {
        std::env::set_var("MDH_ENDGAME_SOLVER_ENABLED", "0");
        std::env::set_var("MDH_HARD_ENDGAME_DP_ENABLE", "0");
    }
    let off_top = crate::bot::PlayPlannerHard::choose(&legal, &ctx).map(|c| c.to_string());
    // Toggle endgame solver & micro-DP on, pick choose() top
    unsafe {
        std::env::set_var("MDH_ENDGAME_SOLVER_ENABLED", "1");
        std::env::set_var("MDH_HARD_ENDGAME_DP_ENABLE", "1");
    }
    let on_top = crate::bot::PlayPlannerHard::choose(&legal, &ctx).map(|c| c.to_string());
    if off_top != on_top {
        return Ok(Some((legal.len(), off_top, on_top)));
    }
    Ok(None)
}

fn round_score_delta_for_seat(penalties: [u8; 4], seat: PlayerPosition) -> u8 {
    let mut board = hearts_core::model::score::ScoreBoard::new();
    board.apply_hand(penalties);
    board.score(seat) as u8
}

struct RoundSimOutcome {
    penalty: u8,
    scanned: usize,
    elapsed_ms: u32,
    endgame_dp_hits: usize,
    nudge_hits: usize,
    nudge_trace: std::collections::BTreeMap<String, usize>,
}

impl RoundSimOutcome {
    fn format_nudge_trace(&self) -> String {
        if self.nudge_trace.is_empty() {
            String::new()
        } else {
            self.nudge_trace
                .iter()
                .map(|(reason, count)| format!("{reason}:{count}"))
                .collect::<Vec<_>>()
                .join("|")
        }
    }
}

fn accumulate_move_stats(
    active_diff: crate::bot::BotDifficulty,
    had_choice: bool,
    scanned: &mut usize,
    elapsed_ms: &mut u32,
    endgame_dp_hits: &mut usize,
    nudge_hits: &mut usize,
    nudge_trace: &mut std::collections::BTreeMap<String, usize>,
) {
    if !had_choice
        || !matches!(
            active_diff,
            crate::bot::BotDifficulty::FutureHard | crate::bot::BotDifficulty::SearchLookahead
        )
    {
        return;
    }
    if let Some(st) = crate::bot::search::last_stats() {
        *scanned = scanned.saturating_add(st.scanned);
        *elapsed_ms = elapsed_ms.saturating_add(st.elapsed_ms);
        *endgame_dp_hits = endgame_dp_hits.saturating_add(st.endgame_dp_hits);
        *nudge_hits = nudge_hits.saturating_add(st.planner_nudge_hits);
        if let Some(ref trace) = st.planner_nudge_trace {
            for (reason, count) in trace {
                *nudge_trace.entry(reason.clone()).or_insert(0) += *count;
            }
        }
    }
}

fn simulate_one_round(
    seed: u64,
    seat: PlayerPosition,
    difficulty: crate::bot::BotDifficulty,
) -> Result<RoundSimOutcome, CliError> {
    let mut controller =
        crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
    controller.set_bot_difficulty(difficulty);
    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }
    let mut scanned = 0usize;
    let mut elapsed_ms = 0u32;
    let mut endgame_dp_hits = 0usize;
    let mut nudge_hits = 0usize;
    let mut nudge_trace = std::collections::BTreeMap::new();
    while !controller.is_round_ready_for_scoring() {
        let to_play = controller.expected_to_play();
        let had_choice = controller.legal_moves(to_play).len() > 1;
        if !matches!(
            controller.autoplay_one_with_status(to_play.next()),
            crate::controller::AutoplayOutcome::Played(_, _)
        ) {
            break;
        }
        accumulate_move_stats(
            difficulty,
            had_choice,
            &mut scanned,
            &mut elapsed_ms,
            &mut endgame_dp_hits,
            &mut nudge_hits,
            &mut nudge_trace,
        );
    }
    if !controller.is_round_ready_for_scoring() {
        return Err(CliError::SimulationFailed(format!(
            "round did not complete for seed {seed} ({difficulty:?})"
        )));
    }
    Ok(RoundSimOutcome {
        penalty: round_score_delta_for_seat(controller.penalties_this_round(), seat),
        scanned,
        elapsed_ms,
        endgame_dp_hits,
        nudge_hits,
        nudge_trace,
    })
}

fn parse_mix(
    cmd_label: &'static str,
    mix: &str,
) -> Result<[crate::bot::BotDifficulty; 4], CliError> {
    if mix.chars().count() != 4 {
        return Err(CliError::UnknownCommand(format!(
            "{cmd_label} <mix> must be 4 chars (N,E,S,W)"
        )));
    }
    let mut diffs = [crate::bot::BotDifficulty::NormalHeuristic; 4];
    for (i, c) in mix.chars().enumerate() {
        let d = match c {
            'e' | 'E' => crate::bot::BotDifficulty::EasyLegacy,
            'n' | 'N' => crate::bot::BotDifficulty::NormalHeuristic,
            'h' | 'H' => crate::bot::BotDifficulty::FutureHard,
            's' | 'S' => crate::bot::BotDifficulty::SearchLookahead,
            _ => {
                return Err(CliError::UnknownCommand(format!(
                    "{cmd_label} invalid mix char (use e|n|h|s)"
                )));
            }
        };
        diffs[i] = d;
    }
    Ok(diffs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassingDirMode {
    Fixed(hearts_core::model::passing::PassingDirection),
    Cycle,
}

impl PassingDirMode {
    fn parse(raw: &str) -> Result<Self, CliError> {
        use hearts_core::model::passing::PassingDirection;
        match raw.trim().to_ascii_lowercase().as_str() {
            "left" | "l" => Ok(Self::Fixed(PassingDirection::Left)),
            "right" | "r" => Ok(Self::Fixed(PassingDirection::Right)),
            "across" | "a" => Ok(Self::Fixed(PassingDirection::Across)),
            "hold" | "h" | "none" => Ok(Self::Fixed(PassingDirection::Hold)),
            "cycle" | "all" | "rotate" => Ok(Self::Cycle),
            _ => Err(CliError::InvalidValue {
                flag: "--dir",
                value: raw.to_string(),
            }),
        }
    }

    fn direction_for_index(self, index: u64) -> hearts_core::model::passing::PassingDirection {
        match self {
            Self::Fixed(dir) => dir,
            Self::Cycle => {
                hearts_core::model::passing::PassingDirection::CYCLE[(index % 4) as usize]
            }
        }
    }
}

const MAX_ROUNDS_PER_MATCH: u32 = 40;

struct FullMatchOutcome {
    rounds: u32,
    winner: PlayerPosition,
    scores: [u32; 4],
    moons: u32,
}

fn simulate_full_match(
    seed: u64,
    diffs: [crate::bot::BotDifficulty; 4],
) -> Result<FullMatchOutcome, CliError> {
    let mut controller =
        crate::controller::GameController::new_with_seed(Some(seed), PlayerPosition::North);
    let mut rounds: u32 = 0;
    let mut moons: u32 = 0;

    while !controller.match_over() {
        if rounds >= MAX_ROUNDS_PER_MATCH {
            return Err(CliError::SimulationFailed(format!(
                "full match exceeded {MAX_ROUNDS_PER_MATCH} rounds without finishing for seed {seed} (scores={:?})",
                controller.standings()
            )));
        }
        rounds += 1;

        if controller.in_passing_phase() {
            for pos in PlayerPosition::LOOP.iter().copied() {
                controller.set_bot_difficulty(diffs[pos.index()]);
                let cards = controller.simple_pass_for(pos).ok_or_else(|| {
                    CliError::SimulationFailed(format!(
                        "failed to select pass for {pos:?} on seed {seed} round {rounds}"
                    ))
                })?;
                controller.submit_pass(pos, cards).map_err(|err| {
                    CliError::SimulationFailed(format!(
                        "failed to submit pass for {pos:?} on seed {seed} round {rounds}: {err:?}"
                    ))
                })?;
            }
            controller.resolve_passes().map_err(|err| {
                CliError::SimulationFailed(format!(
                    "failed to resolve passes on seed {seed} round {rounds}: {err:?}"
                ))
            })?;
        }

        while !controller.is_round_ready_for_scoring() {
            let to_play = controller.expected_to_play();
            controller.set_bot_difficulty(diffs[to_play.index()]);
            if !matches!(
                controller.autoplay_one_with_status(to_play.next()),
                crate::controller::AutoplayOutcome::Played(_, _)
            ) {
                return Err(CliError::SimulationFailed(format!(
                    "round {rounds} stalled for {to_play:?} on seed {seed}"
                )));
            }
        }

        if controller.penalties_this_round().contains(&26) {
            moons = moons.saturating_add(1);
        }

        if let Some(winner) = controller.finish_round_if_ready() {
            return Ok(FullMatchOutcome {
                rounds,
                winner,
                scores: controller.standings(),
                moons,
            });
        }
    }

    let winner = controller.match_winner().ok_or_else(|| {
        CliError::SimulationFailed(format!("full match ended without a winner for seed {seed}"))
    })?;
    Ok(FullMatchOutcome {
        rounds,
        winner,
        scores: controller.standings(),
        moons,
    })
}

fn simulate_one_round_mixed_with_direction(
    seed: u64,
    seat: PlayerPosition,
    diffs: [crate::bot::BotDifficulty; 4],
    direction: hearts_core::model::passing::PassingDirection,
) -> Result<RoundSimOutcome, CliError> {
    let mut controller = crate::controller::GameController::new_with_seed_and_direction(
        Some(seed),
        PlayerPosition::North,
        direction,
    );
    // Passing: submit each seat's pass using that seat's own difficulty.
    if controller.in_passing_phase() {
        for pos in PlayerPosition::LOOP.iter().copied() {
            controller.set_bot_difficulty(diffs[pos.index()]);
            if let Some(cards) = controller.simple_pass_for(pos) {
                let _ = controller.submit_pass(pos, cards);
            }
        }
        let _ = controller.resolve_passes();
    }
    let mut scanned = 0usize;
    let mut elapsed_ms = 0u32;
    let mut endgame_dp_hits = 0usize;
    let mut nudge_hits = 0usize;
    let mut nudge_trace = std::collections::BTreeMap::new();
    while !controller.is_round_ready_for_scoring() {
        let to_play = controller.expected_to_play();
        let active_diff = diffs[to_play.index()];
        controller.set_bot_difficulty(active_diff);
        let had_choice = controller.legal_moves(to_play).len() > 1;
        if !matches!(
            controller.autoplay_one_with_status(to_play.next()),
            crate::controller::AutoplayOutcome::Played(_, _)
        ) {
            break;
        }
        accumulate_move_stats(
            active_diff,
            had_choice,
            &mut scanned,
            &mut elapsed_ms,
            &mut endgame_dp_hits,
            &mut nudge_hits,
            &mut nudge_trace,
        );
    }
    if !controller.is_round_ready_for_scoring() {
        return Err(CliError::SimulationFailed(format!(
            "mixed round did not complete for seed {seed} ({direction:?})"
        )));
    }
    Ok(RoundSimOutcome {
        penalty: round_score_delta_for_seat(controller.penalties_this_round(), seat),
        scanned,
        elapsed_ms,
        endgame_dp_hits,
        nudge_hits,
        nudge_trace,
    })
}

fn format_nudge_trace_summary(trace: Option<&Vec<(String, usize)>>) -> String {
    match trace {
        Some(summary) if !summary.is_empty() => summary
            .iter()
            .map(|(reason, count)| format!("{reason}:{count}"))
            .collect::<Vec<_>>()
            .join("|"),
        _ => String::new(),
    }
}

fn hard_flags_summary() -> Option<String> {
    let det = std::env::var("MDH_HARD_DETERMINISTIC").unwrap_or_default();
    let steps = std::env::var("MDH_HARD_TEST_STEPS").unwrap_or_default();
    let topk = std::env::var("MDH_HARD_PHASEB_TOPK").unwrap_or_default();
    let bl = std::env::var("MDH_HARD_BRANCH_LIMIT").unwrap_or_default();
    let nbl = std::env::var("MDH_HARD_NEXT_BRANCH_LIMIT").unwrap_or_default();
    let cap = std::env::var("MDH_HARD_TIME_CAP_MS").unwrap_or_default();
    let cutoff = std::env::var("MDH_HARD_EARLY_CUTOFF_MARGIN").unwrap_or_default();
    let boost_gap = std::env::var("MDH_HARD_CONT_BOOST_GAP").unwrap_or_default();
    let boost_factor = std::env::var("MDH_HARD_CONT_BOOST_FACTOR").unwrap_or_default();
    let stg1 = std::env::var("MDH_FEATURE_HARD_STAGE1").unwrap_or_default();
    let stg2 = std::env::var("MDH_FEATURE_HARD_STAGE2").unwrap_or_default();
    let stg12 = std::env::var("MDH_FEATURE_HARD_STAGE12").unwrap_or_default();
    let parts = vec![
        ("det", det),
        ("steps", steps),
        ("topk", topk),
        ("bl", bl),
        ("nbl", nbl),
        ("capms", cap),
        ("cutoff", cutoff),
        ("boost_gap", boost_gap),
        ("boost_factor", boost_factor),
        ("stg1", stg1),
        ("stg2", stg2),
        ("stg12", stg12),
    ];
    let items: Vec<_> = parts
        .into_iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{}={}", k, v))
        .collect();
    if items.is_empty() {
        None
    } else {
        Some(items.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_score_delta_applies_shoot_the_moon() {
        assert_eq!(
            round_score_delta_for_seat([26, 0, 0, 0], PlayerPosition::North),
            0
        );
        assert_eq!(
            round_score_delta_for_seat([26, 0, 0, 0], PlayerPosition::East),
            26
        );
        assert_eq!(
            round_score_delta_for_seat([13, 5, 8, 0], PlayerPosition::North),
            13
        );
    }

    #[test]
    fn cli_rejects_trailing_args_and_restores_hard_env_vars() {
        assert!(
            run_cli_with_args(["--show-weights", "stray"].map(String::from).into_iter()).is_err()
        );
        assert!(
            run_cli_with_args(
                ["--explain-pass-once", "1", "north", "stray"]
                    .map(String::from)
                    .into_iter()
            )
            .is_err()
        );
        assert!(
            run_cli_with_args(
                ["--explain-pass-batch", "north", "1", "1", "stray"]
                    .map(String::from)
                    .into_iter()
            )
            .is_err()
        );

        let _guard = EnvRestoreGuard::capture(&["MDH_HARD_TEST_STEPS"]);
        let before = std::env::var("MDH_HARD_TEST_STEPS").ok();
        let res = run_cli_with_args(
            [
                "--explain-once",
                "42",
                "south",
                "normal",
                "--hard-steps",
                "77",
            ]
            .map(String::from)
            .into_iter(),
        );
        assert!(matches!(res, Ok(CliOutcome::Handled)));
        assert_eq!(std::env::var("MDH_HARD_TEST_STEPS").ok(), before);
    }

    #[test]
    fn cli_validates_legacy_snapshots_on_import_and_explain() {
        let path = std::env::temp_dir().join(format!(
            "mdhearts_invalid_legacy_snap_{}.json",
            std::process::id()
        ));
        let invalid_legacy = r#"{
            "seed": 7,
            "round_number": 0,
            "passing_direction": "BogusDir",
            "scores": [0, 0, 0, 0],
            "round_starting_player": "North"
        }"#;
        fs::write(&path, invalid_legacy).expect("write invalid legacy snapshot");
        let path_str = path.to_string_lossy().into_owned();

        let import_res = run_cli_with_args(
            ["--import-snapshot", path_str.as_str(), "--legacy-ok"]
                .map(String::from)
                .into_iter(),
        );
        assert!(
            matches!(import_res, Err(CliError::InvalidValue { .. })),
            "invalid legacy snapshot must fail --import-snapshot --legacy-ok"
        );

        let explain_res = run_cli_with_args(
            ["--explain-snapshot", path_str.as_str(), "north"]
                .map(String::from)
                .into_iter(),
        );
        assert!(
            matches!(explain_res, Err(CliError::InvalidValue { .. })),
            "invalid legacy snapshot must fail --explain-snapshot"
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn match_mixed_rejects_multibyte_utf8_wrong_char_count() {
        // "éab" is 4 UTF-8 bytes but only 3 chars; must be rejected by the 4-char check.
        let mixed = run_cli_with_args(
            ["--match-mixed", "north", "1", "1", "éab"]
                .map(String::from)
                .into_iter(),
        );
        assert!(
            matches!(mixed, Err(CliError::UnknownCommand(ref msg)) if msg.contains("must be 4 chars")),
            "expected 4-char rejection for --match-mixed"
        );

        let mixed_file = run_cli_with_args(
            ["--match-mixed-file", "north", "éab"]
                .map(String::from)
                .into_iter(),
        );
        assert!(
            matches!(mixed_file, Err(CliError::UnknownCommand(ref msg)) if msg.contains("must be 4 chars")),
            "expected 4-char rejection for --match-mixed-file"
        );
    }

    #[test]
    fn match_full_plays_complete_100pt_matches_deterministically() {
        let path1 =
            std::env::temp_dir().join(format!("mdhearts_match_full_1_{}.csv", std::process::id()));
        let path2 =
            std::env::temp_dir().join(format!("mdhearts_match_full_2_{}.csv", std::process::id()));
        let p1 = path1.to_string_lossy().into_owned();
        let p2 = path2.to_string_lossy().into_owned();

        let res1 = run_cli_with_args(
            ["--match-full", "100", "2", "enen", "--out", p1.as_str()]
                .map(String::from)
                .into_iter(),
        );
        assert!(matches!(res1, Ok(CliOutcome::Handled)));

        let res2 = run_cli_with_args(
            ["--match-full", "100", "2", "enen", "--out", p2.as_str()]
                .map(String::from)
                .into_iter(),
        );
        assert!(matches!(res2, Ok(CliOutcome::Handled)));

        let csv1 = fs::read_to_string(&path1).expect("read match-full csv 1");
        let csv2 = fs::read_to_string(&path2).expect("read match-full csv 2");
        assert_eq!(csv1, csv2, "--match-full must be deterministic across runs");
        assert!(csv1.ends_with('\n'), "CSV must have trailing newline");

        let lines: Vec<&str> = csv1.lines().collect();
        assert_eq!(lines.len(), 3, "expected header + 2 match rows");
        assert_eq!(
            lines[0],
            "seed,mix,rounds,winner,north_score,east_score,south_score,west_score,moons"
        );
        for (idx, line) in lines.iter().skip(1).enumerate() {
            let cols: Vec<&str> = line.split(',').collect();
            assert_eq!(cols.len(), 9, "expected 9 columns in row: {line}");
            assert_eq!(cols[0].parse::<u64>().unwrap(), 100 + idx as u64);
            assert_eq!(cols[1], "enen");
            let rounds: u32 = cols[2].parse().unwrap();
            assert!(
                (4..=MAX_ROUNDS_PER_MATCH).contains(&rounds),
                "unexpected round count {rounds}"
            );
            let scores: [u32; 4] = [
                cols[4].parse().unwrap(),
                cols[5].parse().unwrap(),
                cols[6].parse().unwrap(),
                cols[7].parse().unwrap(),
            ];
            assert!(
                scores.iter().any(|&s| s >= 100),
                "match must reach >= 100 points: {scores:?}"
            );
            let min_score = *scores.iter().min().unwrap();
            assert_eq!(
                scores.iter().filter(|&&s| s == min_score).count(),
                1,
                "finished match must have unique lowest-score winner: {scores:?}"
            );
        }

        let _ = fs::remove_file(&path1);
        let _ = fs::remove_file(&path2);
    }

    #[test]
    fn match_mixed_supports_dir_cycle_and_hold() {
        let path_cycle = std::env::temp_dir().join(format!(
            "mdhearts_match_mixed_cycle_{}.csv",
            std::process::id()
        ));
        let path_left = std::env::temp_dir().join(format!(
            "mdhearts_match_mixed_left_{}.csv",
            std::process::id()
        ));
        let pc = path_cycle.to_string_lossy().into_owned();
        let pl = path_left.to_string_lossy().into_owned();

        let res_cycle = run_cli_with_args(
            [
                "--match-mixed",
                "south",
                "200",
                "4",
                "nnnn",
                "--dir",
                "cycle",
                "--out",
                pc.as_str(),
            ]
            .map(String::from)
            .into_iter(),
        );
        assert!(matches!(res_cycle, Ok(CliOutcome::Handled)));

        let res_left = run_cli_with_args(
            [
                "--match-mixed",
                "south",
                "200",
                "4",
                "nnnn",
                "--dir",
                "left",
                "--out",
                pl.as_str(),
            ]
            .map(String::from)
            .into_iter(),
        );
        assert!(matches!(res_left, Ok(CliOutcome::Handled)));

        let csv_cycle = fs::read_to_string(&path_cycle).expect("read cycle csv");
        let csv_left = fs::read_to_string(&path_left).expect("read left csv");
        assert_eq!(csv_cycle.lines().count(), 5, "header + 4 rows");
        assert_eq!(csv_left.lines().count(), 5, "header + 4 rows");
        // Seed 200 (index 0) uses Left in both cycle and left modes, so row 1 must match.
        assert_eq!(
            csv_cycle.lines().nth(1),
            csv_left.lines().nth(1),
            "index 0 in cycle mode should match left mode"
        );

        // Hold direction must also run cleanly (no passing phase).
        let res_hold = run_cli_with_args(
            [
                "--match-mixed",
                "north",
                "203",
                "1",
                "enen",
                "--dir",
                "hold",
            ]
            .map(String::from)
            .into_iter(),
        );
        assert!(matches!(res_hold, Ok(CliOutcome::Handled)));

        // Invalid --dir value must be rejected.
        let res_bad = run_cli_with_args(
            [
                "--match-mixed",
                "north",
                "200",
                "1",
                "nnnn",
                "--dir",
                "diagonal",
            ]
            .map(String::from)
            .into_iter(),
        );
        assert!(matches!(
            res_bad,
            Err(CliError::InvalidValue { flag: "--dir", .. })
        ));

        let _ = fs::remove_file(&path_cycle);
        let _ = fs::remove_file(&path_left);
    }
}
