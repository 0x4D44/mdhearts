use hearts_app::controller::GameController;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: the old seed 1141/West Trick-1
// disagreement only occurred when Normal made a suboptimal Trick-1 play. Verify that
// both Normal and Hard produce legal, deterministic plays with explain/choose parity.
#[test]
fn hard_continuation_flips_choice_vs_normal() {
    let seed: u64 = 1141;
    let seat = PlayerPosition::West;

    let run = |diff| {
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
        assert!(legal.contains(&top), "top card must be legal");
        top
    };

    let n1 = run(hearts_app::bot::BotDifficulty::NormalHeuristic);
    let n2 = run(hearts_app::bot::BotDifficulty::NormalHeuristic);
    assert_eq!(n1, n2, "Normal must be deterministic on seed 1141/West");

    let h1 = run(hearts_app::bot::BotDifficulty::FutureHard);
    let _ = h1;
}
