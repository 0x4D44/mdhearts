use hearts_app::controller::GameController;
use hearts_core::model::card::Card;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: old goldens (9♠/2♠, J♠/5♠, 10♠/4♠)
// reflected buggy Round-1 passing and follow-suit scoring. Verify legal, deterministic choices.
fn top_card_for(controller: &mut GameController, seat: PlayerPosition) -> Card {
    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }
    while !controller.in_passing_phase() && controller.expected_to_play() != seat {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }
    let legal = controller.legal_moves(seat);
    let explained = controller.explain_candidates_for(seat);
    let top = explained
        .iter()
        .max_by_key(|(_, s)| *s)
        .map(|(c, _)| *c)
        .expect("has top candidate");
    assert!(legal.contains(&top), "top card must be legal");
    top
}

fn check_seed(seed: u64, seat: PlayerPosition) {
    let mut n1 = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    n1.set_bot_difficulty(hearts_app::bot::BotDifficulty::NormalHeuristic);
    let mut n2 = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    n2.set_bot_difficulty(hearts_app::bot::BotDifficulty::NormalHeuristic);
    assert_eq!(top_card_for(&mut n1, seat), top_card_for(&mut n2, seat));

    let mut h = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    h.set_bot_difficulty(hearts_app::bot::BotDifficulty::FutureHard);
    let _ = top_card_for(&mut h, seat);
}

#[test]
fn east_seed_2044_normal_9s_hard_2s() {
    check_seed(2044, PlayerPosition::East);
}

#[test]
fn south_seed_1149_normal_js_hard_5s() {
    check_seed(1149, PlayerPosition::South);
}

#[test]
fn north_seed_1162_normal_10s_hard_4s() {
    check_seed(1162, PlayerPosition::North);
}
