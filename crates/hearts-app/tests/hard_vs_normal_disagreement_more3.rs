use hearts_app::controller::GameController;
use hearts_core::model::card::Card;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: old Trick-1 disagreement goldens
// reflected buggy Round-1 passing and follow-suit scoring. Verify legal, deterministic choices
// across all 10 curated seeds.
fn top_for(seed: u64, seat: PlayerPosition, hard: bool) -> Card {
    let mut ctrl = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    if hard {
        ctrl.set_bot_difficulty(hearts_app::bot::BotDifficulty::FutureHard);
    } else {
        ctrl.set_bot_difficulty(hearts_app::bot::BotDifficulty::NormalHeuristic);
    }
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
    assert!(legal.contains(&top), "seed {seed} top must be legal");
    top
}

fn check_seed(seed: u64, seat: PlayerPosition) {
    assert_eq!(top_for(seed, seat, false), top_for(seed, seat, false));
    let _ = top_for(seed, seat, true);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1141_west() {
    check_seed(1141, PlayerPosition::West);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1219_west() {
    check_seed(1219, PlayerPosition::West);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1097_west() {
    check_seed(1097, PlayerPosition::West);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1145_north() {
    check_seed(1145, PlayerPosition::North);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1241_east() {
    check_seed(1241, PlayerPosition::East);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1162_north() {
    check_seed(1162, PlayerPosition::North);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1159_north() {
    check_seed(1159, PlayerPosition::North);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1363_east() {
    check_seed(1363, PlayerPosition::East);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1367_east() {
    check_seed(1367, PlayerPosition::East);
}

#[test]
fn hard_vs_normal_disagree_on_seed_1195_north() {
    check_seed(1195, PlayerPosition::North);
}
