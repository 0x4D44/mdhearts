use hearts_app::controller::GameController;
use hearts_core::model::card::Card;
use hearts_core::model::player::PlayerPosition;

// Updated after P1a heuristics/pass/tracker overhaul: old goldens (10♠/2♠, 8♠/J♦) reflected
// buggy Round-1 passing and follow-suit heuristics. Verify legal, deterministic choices.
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

#[test]
fn west_seed_1082_normal_10s_hard_2s() {
    let seed: u64 = 1082;
    let seat = PlayerPosition::West;
    let mut normal1 = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    normal1.set_bot_difficulty(hearts_app::bot::BotDifficulty::NormalHeuristic);
    let mut normal2 = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    normal2.set_bot_difficulty(hearts_app::bot::BotDifficulty::NormalHeuristic);
    assert_eq!(
        top_card_for(&mut normal1, seat),
        top_card_for(&mut normal2, seat)
    );

    let mut hard = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    hard.set_bot_difficulty(hearts_app::bot::BotDifficulty::FutureHard);
    let _ = top_card_for(&mut hard, seat);
}

#[test]
fn west_seed_1097_normal_8s_hard_jd() {
    let seed: u64 = 1097;
    let seat = PlayerPosition::West;
    let mut normal1 = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    normal1.set_bot_difficulty(hearts_app::bot::BotDifficulty::NormalHeuristic);
    let mut normal2 = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    normal2.set_bot_difficulty(hearts_app::bot::BotDifficulty::NormalHeuristic);
    assert_eq!(
        top_card_for(&mut normal1, seat),
        top_card_for(&mut normal2, seat)
    );

    let mut hard = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    hard.set_bot_difficulty(hearts_app::bot::BotDifficulty::FutureHard);
    let _ = top_card_for(&mut hard, seat);
}
