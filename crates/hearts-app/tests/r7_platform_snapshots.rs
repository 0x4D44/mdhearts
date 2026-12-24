use assert_cmd::Command;
use hearts_app::bot::{MoonState, UnseenTracker};
use hearts_app::controller::GameController;
use hearts_app::endgame_export::EndgameExport;
use hearts_core::game::match_state::MatchState;
use hearts_core::game::serialization::MatchSnapshot;
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;
use std::fs;

fn all_cards() -> Vec<Card> {
    let mut cards = Vec::with_capacity(52);
    for suit in Suit::ALL {
        for rank in Rank::ORDERED {
            cards.push(Card::new(rank, suit));
        }
    }
    cards
}

/// M2: Live play vs mid-round snapshot restore must produce bit-for-bit identical
/// `card_weight` and `known_holder` across Left, Right, and Across passing rounds
/// (including after some passed cards have already been played).
#[test]
fn mid_play_snapshot_restore_preserves_private_pass_knowledge_bit_exact() {
    let directions = [
        (PassingDirection::Left, 20261224_u64),
        (PassingDirection::Right, 20261225_u64),
        (PassingDirection::Across, 20261226_u64),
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

        // Play 4 full tricks + 2 plays into trick 5 (mid-trick, mid-round).
        for _ in 0..18 {
            let seat = live.expected_to_play();
            let legal = live.legal_moves(seat);
            assert!(!legal.is_empty());
            live.play(seat, legal[0]).expect("legal play");
        }

        // Capture full snapshot via JSON round-trip and restore into a fresh GameController.
        let json = MatchSnapshot::to_json_full(live.match_state()).expect("serialize full");
        let restored_match = MatchSnapshot::from_json(&json)
            .expect("deserialize snapshot")
            .try_restore_full()
            .expect("restore full match");
        let restored = GameController::new_from_match_state(restored_match);

        // Verify at least one still-unplayed passed card exists so known_holder is actively tested,
        // and verify bit-exact parity for every (observer, seat, card) triple.
        let mut observed_known_holders = 0usize;
        let mut observed_private_weight_effect = 0usize;
        for observer in PlayerPosition::LOOP {
            let live_ctx = live.bot_context(observer);
            let rest_ctx = restored.bot_context(observer);
            for card in all_cards() {
                let lh = live_ctx.tracker.known_holder(observer, card);
                let rh = rest_ctx.tracker.known_holder(observer, card);
                assert_eq!(
                    lh, rh,
                    "known_holder mismatch for dir={dir:?} observer={observer:?} card={card}"
                );
                if lh.is_some() {
                    observed_known_holders += 1;
                }

                for seat in PlayerPosition::LOOP {
                    let lw = live_ctx.tracker.card_weight(observer, seat, card);
                    let rw = rest_ctx.tracker.card_weight(observer, seat, card);
                    assert_eq!(
                        lw.to_bits(),
                        rw.to_bits(),
                        "card_weight mismatch for dir={dir:?} observer={observer:?} seat={seat:?} card={card}: live={lw} restored={rw}"
                    );
                    if seat != observer
                        && live_ctx.tracker.card_weight(seat, seat, card).to_bits() != lw.to_bits()
                    {
                        observed_private_weight_effect += 1;
                    }
                }
            }
        }
        assert!(
            observed_known_holders > 0,
            "expected still-unplayed passed cards mid-round for dir={dir:?}"
        );
        assert!(
            observed_private_weight_effect > 0,
            "expected private pass-receipt weight modulation for dir={dir:?}"
        );
    }
}

/// L1: EndgameExport::rehydrate must interleave per-trick MoonState updates during tracker
/// replay so soft_weights reproduce live play when a seat transitions through MoonState mid-round.
#[test]
fn endgame_export_rehydrate_interleaves_moon_state_for_soft_weights_parity() {
    // Construct a legal Hold round from Trick 1:
    // - Tricks 1-4: West wins 4 clean tricks with A♣, K♣, Q♣, J♣ (4 high wins, 0 pts,
    //   16 cards played <= 28) -> update_moon_states_after_trick promotes West to Considering.
    // - Trick 5: West leads A♠ and South discards 2♥ -> West takes 1 sole penalty point
    //   (penalties=1 < 4 so is_moon_defense_active() remains false, while my_total > 0 prevents
    //   clean lost-control abort).
    // - Trick 6: West leads 2♦, North wins 10♦ cleanly -> West stays Considering.
    // - Trick 7: North leads 5♦, East 6♦, South 7♦, West wins 8♦ cleanly in 4th seat!
    //   Live play sees West as Considering (!= Inactive) and SKIPS Rule 3 (so 9♦..A♦ stay 1.0).
    //   Non-interleaved reset_for_round sees West as Inactive and APPLIES Rule 3 (slashing 9♦..A♦
    //   to 0.25).
    // - Trick 8: West leads K♠ and South discards Q♠ -> West reaches 14 sole penalty points and
    //   enters MoonState::Committed!
    let hands = [
        // North (13 cards)
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Clubs),
            Card::new(Rank::Two, Suit::Spades),
            Card::new(Rank::Five, Suit::Spades),
            Card::new(Rank::Seven, Suit::Spades),
            Card::new(Rank::Ten, Suit::Diamonds),
            Card::new(Rank::Five, Suit::Diamonds),
            Card::new(Rank::Nine, Suit::Diamonds),
            Card::new(Rank::Jack, Suit::Diamonds),
            Card::new(Rank::Three, Suit::Hearts),
            Card::new(Rank::Four, Suit::Hearts),
            Card::new(Rank::Five, Suit::Hearts),
        ]),
        // East (13 cards)
        Hand::with_cards(vec![
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Clubs),
            Card::new(Rank::Three, Suit::Spades),
            Card::new(Rank::Six, Suit::Spades),
            Card::new(Rank::Eight, Suit::Spades),
            Card::new(Rank::Three, Suit::Diamonds),
            Card::new(Rank::Six, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Diamonds),
            Card::new(Rank::King, Suit::Diamonds),
            Card::new(Rank::Ace, Suit::Diamonds),
            Card::new(Rank::Queen, Suit::Spades),
            Card::new(Rank::Seven, Suit::Hearts),
        ]),
        // South (13 cards)
        Hand::with_cards(vec![
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Clubs),
            Card::new(Rank::Ten, Suit::Clubs),
            Card::new(Rank::Four, Suit::Spades),
            Card::new(Rank::Six, Suit::Hearts),
            Card::new(Rank::Four, Suit::Diamonds),
            Card::new(Rank::Seven, Suit::Diamonds),
            Card::new(Rank::Two, Suit::Hearts),
            Card::new(Rank::Eight, Suit::Hearts),
            Card::new(Rank::Nine, Suit::Hearts),
            Card::new(Rank::Ten, Suit::Hearts),
            Card::new(Rank::Jack, Suit::Hearts),
            Card::new(Rank::Queen, Suit::Hearts),
        ]),
        // West (13 cards)
        Hand::with_cards(vec![
            Card::new(Rank::Ace, Suit::Clubs),
            Card::new(Rank::King, Suit::Clubs),
            Card::new(Rank::Queen, Suit::Clubs),
            Card::new(Rank::Jack, Suit::Clubs),
            Card::new(Rank::Ace, Suit::Spades),
            Card::new(Rank::King, Suit::Spades),
            Card::new(Rank::Nine, Suit::Spades),
            Card::new(Rank::Ten, Suit::Spades),
            Card::new(Rank::Jack, Suit::Spades),
            Card::new(Rank::Two, Suit::Diamonds),
            Card::new(Rank::Eight, Suit::Diamonds),
            Card::new(Rank::King, Suit::Hearts),
            Card::new(Rank::Ace, Suit::Hearts),
        ]),
    ];

    let round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::North),
        Vec::new(),
        false,
    );
    let mut match_state = MatchState::with_seed_round_direction(
        777,
        4,
        PassingDirection::Hold,
        PlayerPosition::North,
    );
    match_state.set_round(round);
    let mut controller = GameController::new_from_match_state(match_state);

    let script = [
        // Trick 1: N leads 2♣ -> W wins A♣ (high #1, 0 pts)
        (PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs)),
        (PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs)),
        (PlayerPosition::South, Card::new(Rank::Four, Suit::Clubs)),
        (PlayerPosition::West, Card::new(Rank::Ace, Suit::Clubs)),
        // Trick 2: W leads K♣ -> W wins (high #2, 0 pts)
        (PlayerPosition::West, Card::new(Rank::King, Suit::Clubs)),
        (PlayerPosition::North, Card::new(Rank::Five, Suit::Clubs)),
        (PlayerPosition::East, Card::new(Rank::Six, Suit::Clubs)),
        (PlayerPosition::South, Card::new(Rank::Seven, Suit::Clubs)),
        // Trick 3: W leads Q♣ -> W wins (high #3, 0 pts)
        (PlayerPosition::West, Card::new(Rank::Queen, Suit::Clubs)),
        (PlayerPosition::North, Card::new(Rank::Eight, Suit::Clubs)),
        (PlayerPosition::East, Card::new(Rank::Nine, Suit::Clubs)),
        (PlayerPosition::South, Card::new(Rank::Ten, Suit::Clubs)),
        // Trick 4: W leads J♣ -> others discard spades -> W wins (high #4, 0 pts -> Considering!)
        (PlayerPosition::West, Card::new(Rank::Jack, Suit::Clubs)),
        (PlayerPosition::North, Card::new(Rank::Two, Suit::Spades)),
        (PlayerPosition::East, Card::new(Rank::Three, Suit::Spades)),
        (PlayerPosition::South, Card::new(Rank::Four, Suit::Spades)),
        // Trick 5: W leads A♠ -> S is void in Spades and discards 2♥ -> W wins 1 pt, stays Considering!
        (PlayerPosition::West, Card::new(Rank::Ace, Suit::Spades)),
        (PlayerPosition::North, Card::new(Rank::Five, Suit::Spades)),
        (PlayerPosition::East, Card::new(Rank::Six, Suit::Spades)),
        (PlayerPosition::South, Card::new(Rank::Two, Suit::Hearts)),
        // Trick 6: W leads 2♦ -> N wins 10♦ cleanly
        (PlayerPosition::West, Card::new(Rank::Two, Suit::Diamonds)),
        (PlayerPosition::North, Card::new(Rank::Ten, Suit::Diamonds)),
        (PlayerPosition::East, Card::new(Rank::Three, Suit::Diamonds)),
        (PlayerPosition::South, Card::new(Rank::Four, Suit::Diamonds)),
        // Trick 7: N leads 5♦ -> W wins 8♦ cleanly in 4th seat while Considering!
        (PlayerPosition::North, Card::new(Rank::Five, Suit::Diamonds)),
        (PlayerPosition::East, Card::new(Rank::Six, Suit::Diamonds)),
        (
            PlayerPosition::South,
            Card::new(Rank::Seven, Suit::Diamonds),
        ),
        (PlayerPosition::West, Card::new(Rank::Eight, Suit::Diamonds)),
        // Trick 8: W leads K♠ -> E drops Q♠ -> W reaches 15 sole pts -> Committed!
        (PlayerPosition::West, Card::new(Rank::King, Suit::Spades)),
        (PlayerPosition::North, Card::new(Rank::Seven, Suit::Spades)),
        (PlayerPosition::East, Card::new(Rank::Queen, Suit::Spades)),
        (PlayerPosition::South, Card::new(Rank::Six, Suit::Hearts)),
    ];
    for (seat, card) in script {
        controller.play(seat, card).expect("scripted play");
    }

    let live_ctx = controller.bot_context(PlayerPosition::North);
    assert_eq!(
        live_ctx.tracker.moon_state(PlayerPosition::West),
        MoonState::Committed,
        "West must be MoonState::Committed after reaching 15 sole penalty points on Trick 8"
    );

    // Confirm that a non-interleaved plain reset_for_round would diverge on West's 9♦ weight
    // (proving this test genuinely catches non-interleaved replay!).
    let mut plain_tracker = UnseenTracker::new();
    plain_tracker.reset_for_round(live_ctx.round);
    let nine_diamonds = Card::new(Rank::Nine, Suit::Diamonds);
    let live_9d_weight =
        live_ctx
            .tracker
            .card_weight(PlayerPosition::North, PlayerPosition::West, nine_diamonds);
    let plain_9d_weight =
        plain_tracker.card_weight(PlayerPosition::North, PlayerPosition::West, nine_diamonds);
    assert!(
        (live_9d_weight - plain_9d_weight).abs() > 0.5,
        "test fixture must distinguish interleaved vs non-interleaved MoonState replay: live={live_9d_weight}, plain={plain_9d_weight}"
    );

    // Capture and rehydrate via EndgameExport (both with and without explicit moon_states).
    let export = EndgameExport::capture(&controller, PlayerPosition::North, Some(777));
    let rehydrated = export.rehydrate().expect("rehydrate with moon_states");
    assert_eq!(
        rehydrated.tracker.moon_state(PlayerPosition::West),
        MoonState::Committed
    );
    for observer in PlayerPosition::LOOP {
        for seat in PlayerPosition::LOOP {
            for card in all_cards() {
                let lw = live_ctx.tracker.card_weight(observer, seat, card);
                let rw = rehydrated.tracker.card_weight(observer, seat, card);
                assert_eq!(
                    lw.to_bits(),
                    rw.to_bits(),
                    "EndgameExport::rehydrate soft_weights mismatch for observer={observer:?} seat={seat:?} card={card}: live={lw} rehydrated={rw}"
                );
            }
        }
    }

    // Also verify when moon_states is omitted in JSON, interleaved replay still recovers
    // both MoonState::Committed and bit-exact soft_weights.
    let mut export_no_moon: EndgameExport =
        serde_json::from_str(&serde_json::to_string(&export).unwrap()).unwrap();
    export_no_moon.moon_states = None;
    let rehydrated_no_moon = export_no_moon
        .rehydrate()
        .expect("rehydrate without explicit moon_states");
    assert_eq!(
        rehydrated_no_moon.tracker.moon_state(PlayerPosition::West),
        MoonState::Committed
    );
    assert_eq!(
        rehydrated_no_moon
            .tracker
            .card_weight(PlayerPosition::North, PlayerPosition::West, nine_diamonds)
            .to_bits(),
        live_9d_weight.to_bits()
    );
}

/// L2: `--match-full` without `--out` must emit pure CSV on stdout and `Summary (...)` on stderr;
/// with `--out`, `Summary (...)` remains on stdout.
#[test]
#[allow(deprecated)]
fn match_full_clean_csv_stdout_without_out_and_summary_on_stdout_with_out() {
    // 1. Without --out: stdout is pure CSV, stderr has Summary.
    let output = Command::cargo_bin("mdhearts")
        .unwrap()
        .args(["--match-full", "100", "1", "enen"])
        .output()
        .expect("run --match-full without --out");
    assert!(
        output.status.success(),
        "command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "expected header + 1 CSV row on stdout, got:\n{stdout}"
    );
    assert_eq!(
        lines[0],
        "seed,mix,rounds,winner,north_score,east_score,south_score,west_score,moons"
    );
    assert_eq!(
        lines[1].split(',').count(),
        9,
        "expected 9 CSV columns in row: {}",
        lines[1]
    );
    assert!(
        !stdout.contains("Summary ("),
        "stdout must not include Summary line when piping CSV: {stdout}"
    );
    assert!(
        stderr.contains("Summary (1 matches, mix=enen):"),
        "stderr must include Summary line when --out is omitted, got: {stderr}"
    );

    // 2. With --out: stdout includes Wrote + Summary, file has pure CSV.
    let csv_path = std::env::temp_dir().join(format!(
        "mdhearts_r7_match_full_l2_{}.csv",
        std::process::id()
    ));
    let _ = fs::remove_file(&csv_path);
    let output_file = Command::cargo_bin("mdhearts")
        .unwrap()
        .args([
            "--match-full",
            "100",
            "1",
            "enen",
            "--out",
            csv_path.to_str().unwrap(),
        ])
        .output()
        .expect("run --match-full with --out");
    assert!(output_file.status.success());
    let stdout_file = String::from_utf8(output_file.stdout).expect("utf8 stdout");
    let stderr_file = String::from_utf8(output_file.stderr).expect("utf8 stderr");
    assert!(
        stdout_file.contains("Wrote full-match CSV to"),
        "expected confirmation on stdout: {stdout_file}"
    );
    assert!(
        stdout_file.contains("Summary (1 matches, mix=enen):"),
        "expected Summary on stdout when --out is provided: {stdout_file}"
    );
    assert!(
        !stderr_file.contains("Summary ("),
        "Summary should not go to stderr when --out is provided: {stderr_file}"
    );
    let file_csv = fs::read_to_string(&csv_path).expect("read csv file");
    assert_eq!(file_csv.lines().count(), 2);
    let _ = fs::remove_file(&csv_path);
}
