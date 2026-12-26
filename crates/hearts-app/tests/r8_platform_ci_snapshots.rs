use assert_cmd::Command;
use hearts_app::controller::GameController;
use hearts_app::endgame_export::EndgameExport;
use hearts_core::model::card::Card;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::suit::Suit;
use rand::SeedableRng;
use rand::rngs::SmallRng;
use std::fs;
use std::path::PathBuf;

fn all_cards() -> Vec<Card> {
    let mut cards = Vec::with_capacity(52);
    for suit in Suit::ALL {
        for rank in Rank::ORDERED {
            cards.push(Card::new(rank, suit));
        }
    }
    cards
}

/// P2: EndgameExport::capture -> JSON -> rehydrate must preserve `resolved_passes` and reproduce
/// live `card_weight`, `known_holder`, and `sample_world` post-pass state across Left/Right/Across
/// rounds, while keeping legacy exports without `resolved_passes` backward-compatible and rejecting
/// malformed `resolved_passes`.
#[test]
fn endgame_export_resolved_passes_preserves_post_pass_tracker_and_sampling_parity() {
    let directions = [
        (PassingDirection::Left, 20261231_u64),
        (PassingDirection::Right, 20261232_u64),
        (PassingDirection::Across, 20261233_u64),
    ];

    for (dir, seed) in directions {
        let mut live =
            GameController::new_with_seed_and_direction(Some(seed), PlayerPosition::North, dir);
        assert!(live.in_passing_phase());

        for seat in PlayerPosition::LOOP {
            let pass = live.simple_pass_for(seat).expect("pass selection");
            live.submit_pass(seat, pass).expect("submit pass");
        }
        live.resolve_passes().expect("resolve passes");
        assert!(!live.in_passing_phase());

        // Play 3 full tricks + 2 plays into trick 4 (mid-trick, mid-round).
        for _ in 0..14 {
            let seat = live.expected_to_play();
            let legal = live.legal_moves(seat);
            assert!(!legal.is_empty());
            live.play(seat, legal[0]).expect("legal play");
        }

        let export = EndgameExport::capture(&live, PlayerPosition::North, Some(seed));
        assert!(
            export.resolved_passes.is_some(),
            "EndgameExport::capture must record resolved_passes on {dir:?}"
        );

        let json = serde_json::to_string(&export).expect("serialize EndgameExport");
        let loaded: EndgameExport = serde_json::from_str(&json).expect("deserialize EndgameExport");
        let rehydrated = loaded
            .rehydrate()
            .expect("rehydrate EndgameExport with resolved_passes");

        assert_eq!(
            rehydrated.round.resolved_passes(),
            live.match_state().round().resolved_passes(),
            "rehydrated round.resolved_passes mismatch for {dir:?}"
        );

        let mut observed_known_holders = 0usize;
        let mut observed_private_weight_effect = 0usize;
        for observer in PlayerPosition::LOOP {
            let live_ctx = live.bot_context(observer);
            for card in all_cards() {
                let lh = live_ctx.tracker.known_holder(observer, card);
                let rh = rehydrated.tracker.known_holder(observer, card);
                assert_eq!(
                    lh, rh,
                    "known_holder mismatch for dir={dir:?} observer={observer:?} card={card}"
                );
                if lh.is_some() {
                    observed_known_holders += 1;
                }
                for seat in PlayerPosition::LOOP {
                    let lw = live_ctx.tracker.card_weight(observer, seat, card);
                    let rw = rehydrated.tracker.card_weight(observer, seat, card);
                    assert_eq!(
                        lw.to_bits(),
                        rw.to_bits(),
                        "card_weight mismatch for dir={dir:?} observer={observer:?} seat={seat:?} card={card}: live={lw} rehydrated={rw}"
                    );
                    if seat != observer
                        && live_ctx.tracker.card_weight(seat, seat, card).to_bits() != lw.to_bits()
                    {
                        observed_private_weight_effect += 1;
                    }
                }
            }

            // Deterministically sample worlds from both trackers and verify identical output.
            let mut rng_live =
                SmallRng::seed_from_u64(0x5EED_1234 ^ seed ^ observer.index() as u64);
            let mut rng_reh = SmallRng::seed_from_u64(0x5EED_1234 ^ seed ^ observer.index() as u64);
            for sample_idx in 0..5 {
                let w_live = live_ctx
                    .tracker
                    .sample_world(&mut rng_live, observer, live_ctx.round);
                let w_reh =
                    rehydrated
                        .tracker
                        .sample_world(&mut rng_reh, observer, &rehydrated.round);
                assert_eq!(
                    w_live.hands, w_reh.hands,
                    "sample_world hands mismatch for dir={dir:?} observer={observer:?} sample={sample_idx}"
                );
            }
        }
        assert!(
            observed_known_holders > 0,
            "expected at least one still-unplayed passed card for {dir:?}"
        );
        assert!(
            observed_private_weight_effect > 0,
            "expected private pass-receipt weight modulation for {dir:?}"
        );

        // Legacy JSON without `resolved_passes` remains 100% backward-compatible.
        let mut legacy: EndgameExport = serde_json::from_str(&json).unwrap();
        legacy.resolved_passes = None;
        let legacy_json = serde_json::to_string(&legacy).unwrap();
        assert!(
            !legacy_json.contains("resolved_passes"),
            "None resolved_passes should be skipped during serialization"
        );
        let rehydrated_legacy = serde_json::from_str::<EndgameExport>(&legacy_json)
            .unwrap()
            .rehydrate()
            .expect("legacy EndgameExport without resolved_passes must rehydrate");
        assert_eq!(rehydrated_legacy.round.resolved_passes(), None);
    }

    // Validation rejections for malformed `resolved_passes`.
    let mut ctrl = GameController::new_with_seed_and_direction(
        Some(20261234),
        PlayerPosition::North,
        PassingDirection::Left,
    );
    let passing_export = EndgameExport::capture(&ctrl, PlayerPosition::North, Some(20261234));
    assert_eq!(passing_export.resolved_passes, None);

    for seat in PlayerPosition::LOOP {
        let pass = ctrl.simple_pass_for(seat).unwrap();
        ctrl.submit_pass(seat, pass).unwrap();
    }
    ctrl.resolve_passes().unwrap();
    let playing_export = EndgameExport::capture(&ctrl, PlayerPosition::North, Some(20261234));
    let playing_json = serde_json::to_string(&playing_export).unwrap();

    // 1. Reject resolved_passes on Passing phase.
    let mut bad_passing: EndgameExport =
        serde_json::from_str(&serde_json::to_string(&passing_export).unwrap()).unwrap();
    bad_passing.resolved_passes = playing_export.resolved_passes.clone();
    assert!(
        bad_passing.rehydrate().is_err(),
        "resolved_passes on Passing phase must be rejected"
    );

    // 2. Reject resolved_passes on Hold direction.
    let hold_ctrl = GameController::new_with_seed_and_direction(
        Some(20261235),
        PlayerPosition::North,
        PassingDirection::Hold,
    );
    let mut bad_hold = EndgameExport::capture(&hold_ctrl, PlayerPosition::North, Some(20261235));
    assert_eq!(bad_hold.resolved_passes, None);
    bad_hold.resolved_passes = playing_export.resolved_passes.clone();
    assert!(
        bad_hold.rehydrate().is_err(),
        "resolved_passes on Hold round must be rejected"
    );

    // 3. Reject invalid card code in resolved_passes.
    let mut bad_card: EndgameExport = serde_json::from_str(&playing_json).unwrap();
    bad_card.resolved_passes.as_mut().unwrap()[0][0] = "ZZ".to_string();
    assert!(
        bad_card.rehydrate().is_err(),
        "invalid card in resolved_passes must be rejected"
    );

    // 4. Reject duplicate card across the 12 resolved_passes cards.
    let mut dup_card: EndgameExport = serde_json::from_str(&playing_json).unwrap();
    let rp = dup_card.resolved_passes.as_mut().unwrap();
    rp[1][0] = rp[0][0].clone();
    assert!(
        dup_card.rehydrate().is_err(),
        "duplicate card in resolved_passes must be rejected"
    );

    // 5. Reject card not belonging to recipient's post-pass hand.
    let mut wrong_recipient: EndgameExport = serde_json::from_str(&playing_json).unwrap();
    wrong_recipient.resolved_passes.as_mut().unwrap().swap(0, 2);
    assert!(
        wrong_recipient.rehydrate().is_err(),
        "resolved_passes card not in recipient's post-pass hand must be rejected"
    );
}

struct TempPathGuard(PathBuf);

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn temp_file(tag: &str, ext: &str) -> TempPathGuard {
    let path = std::env::temp_dir().join(format!("mdhearts_r8_{tag}_{}.{ext}", std::process::id()));
    let _ = fs::remove_file(&path);
    TempPathGuard(path)
}

/// P2: `--telemetry-out` status line must go to `stderr` when `--out` is omitted so stdout stays
/// pure CSV across `--match-batch`, `--match-mixed`, and `--match-mixed-file`, while still going
/// to `stdout` when `--out` is supplied (matching `--match-full`).
#[test]
#[allow(deprecated)]
fn telemetry_out_status_line_routes_to_stderr_when_out_omitted_for_match_commands() {
    // 1. --match-batch without --out vs with --out
    {
        let tel_stdout = temp_file("match_batch_tel_no_out", "json");
        let output = Command::cargo_bin("mdhearts")
            .unwrap()
            .args([
                "--match-batch",
                "west",
                "100",
                "1",
                "easy",
                "easy",
                "--telemetry-out",
                tel_stdout.0.to_str().unwrap(),
            ])
            .output()
            .expect("run --match-batch without --out");
        assert!(
            output.status.success(),
            "match-batch failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 2, "expected header + 1 row, got:\n{stdout}");
        assert_eq!(lines[0], "seed,seat,diffA,diffB,a_pen,b_pen,delta");
        assert!(
            !stdout.contains("Telemetry written to"),
            "stdout must stay pure CSV: {stdout}"
        );
        assert!(
            stderr.contains("Telemetry written to"),
            "stderr must contain telemetry status line: {stderr}"
        );
        assert!(tel_stdout.0.exists(), "telemetry file must be created");

        let csv_out = temp_file("match_batch_csv", "csv");
        let tel_file = temp_file("match_batch_tel_with_out", "json");
        let output_file = Command::cargo_bin("mdhearts")
            .unwrap()
            .args([
                "--match-batch",
                "west",
                "100",
                "1",
                "easy",
                "easy",
                "--out",
                csv_out.0.to_str().unwrap(),
                "--telemetry-out",
                tel_file.0.to_str().unwrap(),
            ])
            .output()
            .expect("run --match-batch with --out");
        assert!(output_file.status.success());
        let stdout_file = String::from_utf8(output_file.stdout).expect("utf8 stdout");
        let stderr_file = String::from_utf8(output_file.stderr).expect("utf8 stderr");
        assert!(stdout_file.contains("Wrote match CSV to"));
        assert!(stdout_file.contains("Telemetry written to"));
        assert!(!stderr_file.contains("Telemetry written to"));
        assert_eq!(fs::read_to_string(&csv_out.0).unwrap().lines().count(), 2);
    }

    // 2. --match-mixed without --out vs with --out
    {
        let tel_stdout = temp_file("match_mixed_tel_no_out", "json");
        let output = Command::cargo_bin("mdhearts")
            .unwrap()
            .args([
                "--match-mixed",
                "west",
                "100",
                "1",
                "eeee",
                "--telemetry-out",
                tel_stdout.0.to_str().unwrap(),
            ])
            .output()
            .expect("run --match-mixed without --out");
        assert!(
            output.status.success(),
            "match-mixed failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 2, "expected header + 1 row, got:\n{stdout}");
        assert_eq!(lines[0], "seed,seat,mix,pen");
        assert!(
            !stdout.contains("Telemetry written to"),
            "stdout must stay pure CSV: {stdout}"
        );
        assert!(
            stderr.contains("Telemetry written to"),
            "stderr must contain telemetry status line: {stderr}"
        );
        assert!(tel_stdout.0.exists());

        let csv_out = temp_file("match_mixed_csv", "csv");
        let tel_file = temp_file("match_mixed_tel_with_out", "json");
        let output_file = Command::cargo_bin("mdhearts")
            .unwrap()
            .args([
                "--match-mixed",
                "west",
                "100",
                "1",
                "eeee",
                "--out",
                csv_out.0.to_str().unwrap(),
                "--telemetry-out",
                tel_file.0.to_str().unwrap(),
            ])
            .output()
            .expect("run --match-mixed with --out");
        assert!(output_file.status.success());
        let stdout_file = String::from_utf8(output_file.stdout).expect("utf8 stdout");
        let stderr_file = String::from_utf8(output_file.stderr).expect("utf8 stderr");
        assert!(stdout_file.contains("Wrote mixed-match CSV to"));
        assert!(stdout_file.contains("Telemetry written to"));
        assert!(!stderr_file.contains("Telemetry written to"));
        assert_eq!(fs::read_to_string(&csv_out.0).unwrap().lines().count(), 2);
    }

    // 3. --match-mixed-file without --out vs with --out
    {
        let seeds_file = temp_file("match_mixed_file_seeds", "txt");
        fs::write(&seeds_file.0, "100\n").expect("write seeds file");

        let tel_stdout = temp_file("match_mixed_file_tel_no_out", "json");
        let output = Command::cargo_bin("mdhearts")
            .unwrap()
            .args([
                "--match-mixed-file",
                "west",
                "eeee",
                "--seeds-file",
                seeds_file.0.to_str().unwrap(),
                "--telemetry-out",
                tel_stdout.0.to_str().unwrap(),
            ])
            .output()
            .expect("run --match-mixed-file without --out");
        assert!(
            output.status.success(),
            "match-mixed-file failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 2, "expected header + 1 row, got:\n{stdout}");
        assert_eq!(lines[0], "seed,seat,mix,pen");
        assert!(
            !stdout.contains("Telemetry written to"),
            "stdout must stay pure CSV: {stdout}"
        );
        assert!(
            stderr.contains("Telemetry written to"),
            "stderr must contain telemetry status line: {stderr}"
        );
        assert!(tel_stdout.0.exists());

        let csv_out = temp_file("match_mixed_file_csv", "csv");
        let tel_file = temp_file("match_mixed_file_tel_with_out", "json");
        let output_file = Command::cargo_bin("mdhearts")
            .unwrap()
            .args([
                "--match-mixed-file",
                "west",
                "eeee",
                "--seeds-file",
                seeds_file.0.to_str().unwrap(),
                "--out",
                csv_out.0.to_str().unwrap(),
                "--telemetry-out",
                tel_file.0.to_str().unwrap(),
            ])
            .output()
            .expect("run --match-mixed-file with --out");
        assert!(output_file.status.success());
        let stdout_file = String::from_utf8(output_file.stdout).expect("utf8 stdout");
        let stderr_file = String::from_utf8(output_file.stderr).expect("utf8 stderr");
        assert!(stdout_file.contains("Wrote mixed-match CSV to"));
        assert!(stdout_file.contains("Telemetry written to"));
        assert!(!stderr_file.contains("Telemetry written to"));
        assert_eq!(fs::read_to_string(&csv_out.0).unwrap().lines().count(), 2);
    }
}
