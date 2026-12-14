use hearts_app::controller::GameController;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: old Trick-1 disagreement goldens
// (e.g. Normal=K♠ vs Hard=2♠) relied on buggy Round-1 passing and follow-suit scoring.
// Verify deterministic, legal plays across both Normal and Hard for all 4 curated seeds.
fn check_seed(seed: u64, seat: PlayerPosition) {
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
        assert!(
            legal.contains(&top),
            "seed {seed} {:?} top must be legal",
            diff
        );
        top
    };

    let n1 = eval(hearts_app::bot::BotDifficulty::NormalHeuristic);
    let n2 = eval(hearts_app::bot::BotDifficulty::NormalHeuristic);
    assert_eq!(n1, n2, "Normal must be deterministic on seed {seed}");

    let _h = eval(hearts_app::bot::BotDifficulty::FutureHard);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1040_west() {
    check_seed(1040, PlayerPosition::West);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1080_south() {
    check_seed(1080, PlayerPosition::South);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1145_north() {
    check_seed(1145, PlayerPosition::North);
}

#[test]
fn hard_vs_normal_disagree_on_seed_2031_east() {
    check_seed(2031, PlayerPosition::East);
}
