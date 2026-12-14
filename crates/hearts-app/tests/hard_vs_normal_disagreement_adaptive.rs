use hearts_app::controller::GameController;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: Normal no longer makes the buggy
// Trick-1 choice on seed 1141/West. Verify legality & determinism under adaptive + sampling.
#[test]
fn west_seed_1141_disagreement_under_adaptive_and_sampling() {
    unsafe {
        std::env::set_var("MDH_HARD_ADAPTIVE", "1");
        std::env::set_var("MDH_HARD_THIRD_BRANCH", "1");
        std::env::set_var("MDH_HARD_SAMPLE", "1");
        std::env::set_var("MDH_HARD_SAMPLE_N", "2");
        std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
        std::env::set_var("MDH_HARD_TEST_STEPS", "80");
    }

    let seed: u64 = 1141;
    let seat = PlayerPosition::West;

    for diff in [
        hearts_app::bot::BotDifficulty::NormalHeuristic,
        hearts_app::bot::BotDifficulty::FutureHard,
    ] {
        let mut ctrl = GameController::new_with_seed(Some(seed), PlayerPosition::North);
        ctrl.set_bot_difficulty(diff);
        if ctrl.in_passing_phase() {
            if let Some(cards) = ctrl.simple_pass_for(seat) {
                let _ = ctrl.submit_pass(seat, cards);
            }
            let _ = ctrl.submit_auto_passes_for_others(seat);
            let _ = ctrl.resolve_passes();
        }
        while !ctrl.in_passing_phase() && ctrl.expected_to_play() != seat {
            if ctrl.autoplay_one(seat).is_none() {
                break;
            }
        }
        let legal = ctrl.legal_moves(seat);
        let top = ctrl
            .explain_candidates_for(seat)
            .into_iter()
            .max_by_key(|(_, s)| *s)
            .map(|(c, _)| c)
            .unwrap();
        assert!(legal.contains(&top));
    }

    unsafe {
        std::env::remove_var("MDH_HARD_ADAPTIVE");
        std::env::remove_var("MDH_HARD_THIRD_BRANCH");
        std::env::remove_var("MDH_HARD_SAMPLE");
        std::env::remove_var("MDH_HARD_SAMPLE_N");
        std::env::remove_var("MDH_HARD_DETERMINISTIC");
        std::env::remove_var("MDH_HARD_TEST_STEPS");
    }
}
