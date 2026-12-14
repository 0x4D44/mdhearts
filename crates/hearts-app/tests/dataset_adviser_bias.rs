use hearts_app::bot::BotDifficulty;
use hearts_app::bot::search::PlayPlannerHard;
use hearts_app::controller::GameController;
use hearts_app::dataset::collect_play_sample;
use hearts_core::game::match_state::MatchState;
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use hearts_core::model::trick::Trick;
use std::path::PathBuf;

fn build_controller_with_4c_5c_for_west(seed: u64) -> GameController {
    let hands = [
        Hand::with_cards(vec![
            Card::new(Rank::Two, Suit::Clubs),
            Card::new(Rank::Seven, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Three, Suit::Clubs),
            Card::new(Rank::Eight, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Six, Suit::Clubs),
            Card::new(Rank::Nine, Suit::Diamonds),
        ]),
        Hand::with_cards(vec![
            Card::new(Rank::Four, Suit::Clubs),
            Card::new(Rank::Five, Suit::Clubs),
        ]),
    ];
    let mut round = RoundState::from_hands_with_state(
        hands,
        PlayerPosition::North,
        PassingDirection::Hold,
        RoundPhase::Playing,
        Trick::new(PlayerPosition::North),
        Vec::new(),
        false,
    );
    round
        .play_card(PlayerPosition::North, Card::new(Rank::Two, Suit::Clubs))
        .expect("North leads 2C");
    round
        .play_card(PlayerPosition::East, Card::new(Rank::Three, Suit::Clubs))
        .expect("East plays 3C");
    round
        .play_card(PlayerPosition::South, Card::new(Rank::Six, Suit::Clubs))
        .expect("South plays 6C");

    let mut ms = MatchState::with_seed_round_direction(
        seed,
        1,
        PassingDirection::Hold,
        PlayerPosition::North,
    );
    *ms.round_mut() = round;
    ms.scores_mut().set_totals(*ScoreBoard::new().standings());
    let mut controller = GameController::new_from_match_state(ms);
    controller.set_bot_difficulty(BotDifficulty::FutureHard);
    controller
}

#[test]
fn dataset_records_adviser_bias_toggle() {
    let seed = 1234;
    let seat = PlayerPosition::West;

    if let Ok(mode) = std::env::var("MDH_ADVISER_TEST_CHILD") {
        let controller = build_controller_with_4c_5c_for_west(seed);
        assert_eq!(controller.bot_difficulty(), BotDifficulty::FutureHard);
        assert_eq!(controller.expected_to_play(), seat);
        let legal = controller.legal_moves(seat);
        assert!(!legal.is_empty(), "expected legal moves for target seat");
        {
            let ctx = controller.bot_context(seat);
            assert!(
                !PlayPlannerHard::explain_candidates_verbose_parts(&legal, &ctx).is_empty(),
                "expected hard planner to return candidates"
            );
        }
        let sample = collect_play_sample(&controller, seat, seed).expect("play sample");
        if mode == "disabled" {
            assert!(
                sample
                    .candidates
                    .iter()
                    .all(|candidate| candidate.adviser_bias == 0),
                "baseline candidates should not include adviser bias when disabled"
            );
        } else {
            let four_clubs = Card::new(Rank::Four, Suit::Clubs).to_string();
            let five_clubs = Card::new(Rank::Five, Suit::Clubs).to_string();
            assert!(
                sample
                    .candidates
                    .iter()
                    .any(|candidate| candidate.card == four_clubs && candidate.adviser_bias == 5000),
                "expected 4C candidate to reflect configured adviser bias"
            );
            assert!(
                sample
                    .candidates
                    .iter()
                    .any(|candidate| candidate.card == five_clubs && candidate.adviser_bias == 2500),
                "expected 5C candidate to reflect configured adviser bias"
            );
        }
        return;
    }

    // Because `MDH_HARD_ADVISER_PLAY` is cached in a OnceLock, exercise disabled and enabled
    // modes in clean child processes so each observes its own OnceLock initialization.
    let exe = std::env::current_exe().expect("current test executable");
    let bias_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/adviser_play_bias.json");

    let disabled_status = std::process::Command::new(&exe)
        .args([
            "--exact",
            "dataset_records_adviser_bias_toggle",
            "--nocapture",
        ])
        .env("MDH_ADVISER_TEST_CHILD", "disabled")
        .env_remove("MDH_HARD_ADVISER_PLAY")
        .env_remove("MDH_ADVISER_PLAY_PATH")
        .env_remove("MDH_SEARCH_MIX_HINT")
        .status()
        .expect("spawn disabled child");
    assert!(
        disabled_status.success(),
        "disabled adviser bias child failed"
    );

    let enabled_status = std::process::Command::new(&exe)
        .args([
            "--exact",
            "dataset_records_adviser_bias_toggle",
            "--nocapture",
        ])
        .env("MDH_ADVISER_TEST_CHILD", "enabled")
        .env("MDH_HARD_ADVISER_PLAY", "1")
        .env("MDH_ADVISER_PLAY_PATH", &bias_path)
        .env_remove("MDH_SEARCH_MIX_HINT")
        .status()
        .expect("spawn enabled child");
    assert!(
        enabled_status.success(),
        "enabled adviser bias child failed"
    );
}
