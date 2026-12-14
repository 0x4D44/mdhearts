use hearts_app::cli::{CliOutcome, run_cli_with_args};
use std::env;

#[test]
fn test_cli_help() {
    let args = vec!["--help".to_string()];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
}

#[test]
fn test_cli_unknown_command() {
    let args = vec!["--invalid-command".to_string()];
    let result = run_cli_with_args(args.into_iter());
    assert!(result.is_err());
}

#[test]
fn test_cli_show_weights() {
    let args = vec!["--show-weights".to_string()];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
}

#[test]
fn test_cli_bench_check() {
    // --bench-check <difficulty> <seat> <seed_start> <count>
    let args = vec![
        "--bench-check".to_string(),
        "normal".to_string(),
        "north".to_string(),
        "100".to_string(),
        "1".to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
}

#[test]
fn test_export_snapshot() {
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_snap");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("snap.json");

    let args = vec![
        "--export-snapshot".to_string(),
        path.to_string_lossy().to_string(),
        "123".to_string(),
        "west".to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
    assert!(path.exists());

    // Import it back
    let args_import = vec![
        "--import-snapshot".to_string(),
        path.to_string_lossy().to_string(),
    ];
    let result_import = run_cli_with_args(args_import.into_iter());
    assert!(matches!(result_import, Ok(CliOutcome::Handled)));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_export_seed() {
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_seed");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("seed.json");

    let args = vec![
        "--export-seed".to_string(),
        path.to_string_lossy().to_string(),
        "456".to_string(),
        "east".to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
    assert!(path.exists());

    // Import it back (requires --legacy-ok because seed snapshot is legacy format-ish or handled as such)
    // Actually export-seed creates a MatchSnapshot with no round data.
    let args_import = vec![
        "--import-snapshot".to_string(),
        path.to_string_lossy().to_string(),
        "--legacy-ok".to_string(),
    ];
    let result_import = run_cli_with_args(args_import.into_iter());
    assert!(matches!(result_import, Ok(CliOutcome::Handled)));

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_explain_once() {
    // --explain-once <seed> <seat> [difficulty]
    let args = vec![
        "--explain-once".to_string(),
        "777".to_string(),
        "south".to_string(),
        "normal".to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
}

#[test]
fn test_explain_pass_once() {
    // --explain-pass-once <seed> <seat>
    // Needs a seed where passing happens. Round 1 has passing.
    let args = vec![
        "--explain-pass-once".to_string(),
        "1".to_string(), // Round 1, passing Left
        "north".to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
}

#[test]
fn test_compare_batch() {
    // --compare-batch <seat> <seed_start> <count>
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_compare");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("compare.csv");

    let args = vec![
        "--compare-batch".to_string(),
        "west".to_string(),
        "1000".to_string(),
        "1".to_string(),
        "--out".to_string(),
        path.to_string_lossy().to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
    assert!(path.exists());
    let csv = std::fs::read_to_string(&path).unwrap();
    assert!(
        !csv.contains("\\n"),
        "CSV must contain real newlines, not literal \\n"
    );
    assert_eq!(csv.lines().count(), 2, "expected header + 1 data row");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_match_batch_optional_flags_not_swallowed() {
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_match_batch");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("match.csv");

    let args = vec![
        "--match-batch".to_string(),
        "west".to_string(),
        "100".to_string(),
        "1".to_string(),
        "--out".to_string(),
        path.to_string_lossy().to_string(),
        "--hard-det-k".to_string(),
        "2".to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
    assert!(path.exists(), "--out must not be swallowed as difficulty");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_explain_once_and_json_accept_hard_flags_without_difficulty() {
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_explain_flags");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("explain.json");

    let args_once = vec![
        "--explain-once".to_string(),
        "777".to_string(),
        "south".to_string(),
        "--hard-deterministic".to_string(),
    ];
    assert!(matches!(
        run_cli_with_args(args_once.into_iter()),
        Ok(CliOutcome::Handled)
    ));

    let args_json = vec![
        "--explain-json".to_string(),
        "777".to_string(),
        "south".to_string(),
        path.to_string_lossy().to_string(),
        "--hard-deterministic".to_string(),
    ];
    assert!(matches!(
        run_cli_with_args(args_json.into_iter()),
        Ok(CliOutcome::Handled)
    ));
    assert!(path.exists());

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_export_play_dataset() {
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_dataset");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("dataset.jsonl");

    // --export-play-dataset <seat> <seed_start> <count> <difficulty> <out>
    let args = vec![
        "--export-play-dataset".to_string(),
        "north".to_string(),
        "100".to_string(),
        "1".to_string(),
        "normal".to_string(),
        path.to_string_lossy().to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(matches!(result, Ok(CliOutcome::Handled)));
    assert!(path.exists());

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_import_snapshot_rejects_malformed_snapshot_without_panicking() {
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_bad_snap");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("bad.json");
    let bad_json = r#"{
        "seed": 1,
        "round_number": 1,
        "passing_direction": "Left",
        "scores": [0, 0, 0, 0],
        "round_starting_player": "North",
        "passing_index": 0,
        "round": {
            "hands": [["Q♠"], [], [], []],
            "current_trick": { "leader": "North", "plays": [] },
            "trick_history": [],
            "phase": "Playing",
            "hearts_broken": false,
            "starting_player": "North"
        }
    }"#;
    std::fs::write(&path, bad_json).unwrap();

    let args = vec![
        "--import-snapshot".to_string(),
        path.to_string_lossy().to_string(),
    ];
    let result = run_cli_with_args(args.into_iter());
    assert!(result.is_err(), "malformed snapshot must return Err");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_cli_strict_flag_and_seed_validation() {
    // Unknown trailing token after --explain-once must be rejected (not silently ignored).
    let args_extra = vec![
        "--explain-once".to_string(),
        "42".to_string(),
        "south".to_string(),
        "normal".to_string(),
        "stray-token".to_string(),
    ];
    assert!(run_cli_with_args(args_extra.into_iter()).is_err());

    // Invalid numeric value for --hard-steps must be rejected.
    let args_bad_num = vec![
        "--explain-once".to_string(),
        "42".to_string(),
        "south".to_string(),
        "hard".to_string(),
        "--hard-steps".to_string(),
        "not-a-number".to_string(),
    ];
    assert!(run_cli_with_args(args_bad_num.into_iter()).is_err());

    // Overflowing u32 for --think-limit-ms must be rejected.
    let args_bad_ms = vec![
        "--explain-once".to_string(),
        "42".to_string(),
        "south".to_string(),
        "hard".to_string(),
        "--think-limit-ms".to_string(),
        "999999999999".to_string(),
    ];
    assert!(run_cli_with_args(args_bad_ms.into_iter()).is_err());

    // Invalid seed token on --export-snapshot must fail strictly.
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_bad_seed");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("snap.json");
    let args_bad_seed = vec![
        "--export-snapshot".to_string(),
        path.to_string_lossy().to_string(),
        "not-a-seed".to_string(),
    ];
    assert!(run_cli_with_args(args_bad_seed.into_iter()).is_err());
    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_match_batch_stats_aggregates_round_search_stats() {
    let temp_dir = env::temp_dir().join("mdhearts_cli_test_match_stats");
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    let path = temp_dir.join("match_stats.csv");

    let args = vec![
        "--match-batch".to_string(),
        "west".to_string(),
        "100".to_string(),
        "1".to_string(),
        "normal".to_string(),
        "hard".to_string(),
        "--stats".to_string(),
        "--out".to_string(),
        path.to_string_lossy().to_string(),
    ];
    assert!(matches!(
        run_cli_with_args(args.into_iter()),
        Ok(CliOutcome::Handled)
    ));
    let csv = std::fs::read_to_string(&path).unwrap();
    let data_line = csv.lines().nth(1).expect("data row");
    let cols: Vec<&str> = data_line.split(',').map(|s| s.trim()).collect();
    // columns: seed,seat,diffA,diffB,a_pen,b_pen,delta,scanned,elapsed_ms,dp_hits,nudge_hits,nudge_guard
    let scanned: usize = cols[7].parse().expect("scanned integer");
    assert!(
        scanned > 0,
        "expected aggregated scanned > 0 across Hard round, got row: {data_line}"
    );
    let _ = std::fs::remove_dir_all(&temp_dir);
}
