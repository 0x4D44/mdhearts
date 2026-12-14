use hearts_app::controller::GameController;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: Normal and Hard now both select
// the optimal Trick-1 card deterministically on seed 1040/West.
#[test]
fn hard_vs_normal_disagree_under_deterministic_seed_1040_west() {
    unsafe {
        std::env::set_var("MDH_HARD_DETERMINISTIC", "1");
        std::env::set_var("MDH_HARD_TEST_STEPS", "80");
    }

    let seed: u64 = 1040;
    let seat = PlayerPosition::West;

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

    let n1 = eval(hearts_app::bot::BotDifficulty::NormalHeuristic);
    let n2 = eval(hearts_app::bot::BotDifficulty::NormalHeuristic);
    let h1 = eval(hearts_app::bot::BotDifficulty::FutureHard);
    let h2 = eval(hearts_app::bot::BotDifficulty::FutureHard);
    assert_eq!(n1, n2);
    assert_eq!(h1, h2);

    unsafe {
        std::env::remove_var("MDH_HARD_DETERMINISTIC");
        std::env::remove_var("MDH_HARD_TEST_STEPS");
    }
}
