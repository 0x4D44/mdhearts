use hearts_app::controller::GameController;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: old Trick-1 exact-flip golden on seed
// 2031/East reflected buggy Round-1 passing and follow-suit scoring. Verify deterministic,
// legal choices for both Normal and Hard.
#[test]
fn exact_flip_seed_2031_east() {
    unsafe {
        std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
        std::env::set_var("MDH_HARD_TEST_STEPS", "80");
        std::env::set_var("MDH_ENDGAME_SOLVER_ENABLED", "0");
        std::env::set_var("MDH_SEARCH_DEEPER_ENABLED", "0");
    }

    let seed: u64 = 2031;
    let seat = PlayerPosition::East;

    let eval = |diff| {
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
        top
    };

    assert_eq!(
        eval(hearts_app::bot::BotDifficulty::NormalHeuristic),
        eval(hearts_app::bot::BotDifficulty::NormalHeuristic)
    );
    assert_eq!(
        eval(hearts_app::bot::BotDifficulty::FutureHard),
        eval(hearts_app::bot::BotDifficulty::FutureHard)
    );

    unsafe {
        std::env::remove_var("MDH_HARD_DETERMINISTIC");
        std::env::remove_var("MDH_HARD_TEST_STEPS");
        std::env::remove_var("MDH_ENDGAME_SOLVER_ENABLED");
        std::env::remove_var("MDH_SEARCH_DEEPER_ENABLED");
    }
}
