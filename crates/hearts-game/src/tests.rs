//! Session-level tests, including regressions for bugs found in the v1 UI.

use crate::*;
use hearts_core::{Action, Card, Event, Phase, Rules, Seat};

fn session(seed: u64) -> Session {
    Session::new(SessionConfig {
        seed,
        ..SessionConfig::default()
    })
}

/// The human follows the hint bot; bots move synchronously. Returns false at game end.
fn human_step(s: &mut Session) -> bool {
    s.run_bots_until_human();
    let Some(turn) = s.human_turn() else {
        return false;
    };
    let reply = s.hint_job().unwrap().run().unwrap();
    let hint = s.accept_hint(&reply).unwrap();
    match turn {
        HumanTurn::Pass => s
            .pass([hint.cards[0], hint.cards[1], hint.cards[2]])
            .unwrap(),
        HumanTurn::Play => s.play(hint.cards[0]).unwrap(),
    };
    true
}

#[test]
fn bots_pass_then_wait_for_the_human() {
    let mut s = session(5);
    assert_eq!(s.human(), Some(Seat::South));
    let events = s.run_bots_until_human();
    assert_eq!(events.len(), 3, "three bot passes");
    assert_eq!(s.human_turn(), Some(HumanTurn::Pass));
    assert!(s.bot_to_act().is_none());
    assert!(s.bot_job().is_none());
}

#[test]
fn human_pass_exchanges_cards_and_play_proceeds() {
    let mut s = session(6);
    s.run_bots_until_human();
    let hand = s.view().unwrap().hand().to_vec();
    let events = s.pass([hand[0], hand[1], hand[2]]).unwrap();
    assert_eq!(
        events,
        vec![Event::Passed {
            seat: Seat::South,
            exchanged: true
        }]
    );
    let v = s.view().unwrap();
    assert_eq!(v.phase(), Phase::Playing);
    assert_eq!(v.passed(), Some([hand[0], hand[1], hand[2]]));
    assert!(v.received().is_some());
    s.run_bots_until_human();
    assert_eq!(s.human_turn(), Some(HumanTurn::Play));
}

#[test]
fn rejects_out_of_turn_and_illegal_moves_without_changing_state() {
    let mut s = session(7);
    let card = s.view().unwrap().hand().first().unwrap();
    // Bots have not all passed yet but the human may pass; playing is not allowed.
    assert_eq!(s.play(card), Err(SessionError::NotYourTurn));
    s.run_bots_until_human();
    let hand = s.view().unwrap().hand().to_vec();
    let before = s.game().record();
    assert!(s.pass([hand[0], hand[0], hand[1]]).is_err());
    assert_eq!(s.game().record(), before);
    s.pass([hand[0], hand[1], hand[2]]).unwrap();
    s.run_bots_until_human();
    let v = s.view().unwrap();
    if let Some(illegal) = (v.hand() - v.legal_plays()).first() {
        let before = s.game().record();
        assert!(matches!(s.play(illegal), Err(SessionError::Game(_))));
        assert_eq!(s.game().record(), before);
    }
}

#[test]
fn undo_returns_to_the_humans_previous_decision() {
    let mut s = session(8);
    assert!(!s.can_undo());
    for _ in 0..4 {
        human_step(&mut s);
    }
    s.run_bots_until_human();
    let hand_now = s.view().unwrap().hand();
    let actions_now = s.game().actions().len();
    let last_human = s
        .game()
        .actions()
        .iter()
        .rposition(|a| a.seat() == Seat::South)
        .unwrap();
    assert!(s.undo());
    assert_eq!(s.game().actions().len(), last_human);
    assert!(
        s.human_turn().is_some(),
        "after undo it is the human's decision"
    );
    assert!(s.game().actions().len() < actions_now);
    assert_ne!(s.view().unwrap().hand(), hand_now);
    // Undo repeatedly all the way back to the first pass decision.
    while s.undo() {}
    assert!(s.game().actions().iter().all(|a| a.seat() != Seat::South));
    assert_eq!(s.human_turn(), Some(HumanTurn::Pass));
}

#[test]
fn replies_for_an_earlier_position_are_rejected() {
    let mut s = session(9);
    s.run_bots_until_human();
    let hand = s.view().unwrap().hand().to_vec();
    s.pass([hand[0], hand[1], hand[2]]).unwrap();
    let job = s.bot_job().unwrap();
    let reply = job.run().unwrap();
    // The human undoes while the bot is thinking: the reply must not be applied.
    assert!(s.undo());
    assert_eq!(s.apply_reply(&reply), Err(SessionError::Stale));
    // Hints are never applied as moves, and stale hints are dropped.
    s.run_bots_until_human();
    let hint = s.hint_job().unwrap().run().unwrap();
    assert_eq!(s.apply_reply(&hint), Err(SessionError::NotAMove));
    assert!(s.accept_hint(&hint).is_some());
    let hand = s.view().unwrap().hand().to_vec();
    s.pass([hand[0], hand[1], hand[2]]).unwrap();
    assert!(s.accept_hint(&hint).is_none());
}

#[test]
fn hints_use_the_hint_level_and_suggest_legal_cards() {
    let mut s = Session::new(SessionConfig {
        seed: 10,
        hint_difficulty: Difficulty::Hard,
        difficulty: Difficulty::Easy,
        ..SessionConfig::default()
    });
    assert!(s.hint_job().is_some(), "the human may pass straight away");
    s.run_bots_until_human();
    let job = s.hint_job().unwrap();
    assert_eq!(job.difficulty, Difficulty::Hard);
    assert_eq!(job.purpose, Purpose::Hint);
    assert_eq!(job.seat, Seat::South);
    let hint = s.accept_hint(&job.run().unwrap()).unwrap();
    assert_eq!(hint.cards.len(), 3);
    assert!(
        hint.cards
            .iter()
            .all(|c| s.view().unwrap().hand().contains(*c))
    );
    assert!(!hint.reason.is_empty());
    s.pass([hint.cards[0], hint.cards[1], hint.cards[2]])
        .unwrap();
    s.run_bots_until_human();
    let hint = s
        .accept_hint(&s.hint_job().unwrap().run().unwrap())
        .unwrap();
    assert_eq!(hint.cards.len(), 1);
    assert!(s.view().unwrap().legal_plays().contains(hint.cards[0]));
}

/// v1 bug: the UI difficulty differed from the AI's. The job carries the exact level.
#[test]
fn bot_jobs_use_the_selected_difficulty() {
    for d in Difficulty::ALL {
        let s = Session::new(SessionConfig {
            difficulty: d,
            ..SessionConfig::default()
        });
        assert_eq!(s.bot_job().unwrap().difficulty, d);
    }
    let mut s = session(1);
    s.set_difficulty(Difficulty::Expert);
    assert_eq!(s.bot_job().unwrap().difficulty, Difficulty::Expert);
}

/// v1 bug: New Game reset the difficulty to a default.
#[test]
fn new_game_takes_difficulty_and_rules_from_settings() {
    let settings = Settings {
        difficulty: Difficulty::Hard,
        rules: Rules {
            target_score: 50,
            jack_of_diamonds: true,
            ..Rules::default()
        },
        ..Settings::default()
    };
    for seed in [1, 2, 3] {
        let s = Session::new(SessionConfig::from_settings(&settings, seed));
        assert_eq!(s.difficulty(), Difficulty::Hard);
        assert_eq!(s.rules().target_score, 50);
        assert!(s.rules().jack_of_diamonds);
        assert_eq!(s.human(), Some(Seat::South));
    }
}

/// v1 bug: Restart Round wiped the match scores.
#[test]
fn restart_round_keeps_earlier_scores_and_replays_the_same_deal() {
    let mut s = session(11);
    while s.game().round_index() == 0 {
        human_step(&mut s);
    }
    let scores = s.game().scores();
    assert_eq!(scores.iter().sum::<i32>() % 26, 0);
    human_step(&mut s);
    human_step(&mut s);
    assert!(s.can_restart_round());
    assert!(s.restart_round());
    assert_eq!(s.game().round_index(), 1);
    assert_eq!(s.game().scores(), scores);
    assert_eq!(s.score_sheet().rows.len(), 1);
    assert!(s.game().round().completed_tricks().is_empty());
    assert_eq!(s.game().round().hand(Seat::South).len(), 13);
    assert!(!s.can_restart_round());
    assert_eq!(s.game().round(), &hearts_core::deal_round(s.rules(), 11, 1));
}

#[test]
fn full_game_records_stats_once_and_freezes_undo() {
    let mut s = Session::new(SessionConfig {
        seed: 12,
        rules: Rules {
            target_score: 40,
            ..Rules::default()
        },
        ..SessionConfig::default()
    });
    assert!(s.take_finished_summary().is_none());
    while human_step(&mut s) {}
    assert!(s.is_over());
    assert!(!s.can_undo());
    assert!(!s.undo());
    assert!(!s.can_restart_round());
    let sheet = s.score_sheet();
    assert_eq!(sheet.totals, s.outcome().unwrap().scores);
    assert!(sheet.in_progress.is_none());
    let saved_before = s.to_saved();
    let summary = s.take_finished_summary().unwrap();
    assert_eq!(summary.scores, s.outcome().unwrap().scores);
    assert_eq!(summary.rounds as usize, sheet.rows.len());
    assert!(s.take_finished_summary().is_none());
    // Restoring a save made after recording does not count the game again...
    let restored =
        Session::restore(&SavedGame::from_json(&s.to_saved().to_json()).unwrap()).unwrap();
    assert!(restored.clone().take_finished_summary().is_none());
    // ...but one saved before recording does.
    assert!(
        Session::restore(&saved_before)
            .unwrap()
            .take_finished_summary()
            .is_some()
    );
    assert!(s.last_trick().is_some());
    assert_eq!(s.tricks_of_round(0).len(), 13);
}

#[test]
fn sessions_are_deterministic() {
    let mut a = session(13);
    let mut b = session(13);
    for _ in 0..20 {
        human_step(&mut a);
        human_step(&mut b);
    }
    assert_eq!(a.game().record(), b.game().record());
}

#[test]
fn save_restore_mid_game_continues_identically() {
    let mut s = session(14);
    for _ in 0..6 {
        human_step(&mut s);
    }
    let saved = SavedGame::from_json(&s.to_saved().to_json()).unwrap();
    let mut back = Session::restore(&saved).unwrap();
    assert_eq!(back.game().record(), s.game().record());
    for _ in 0..6 {
        human_step(&mut s);
        human_step(&mut back);
    }
    assert_eq!(back.game().record(), s.game().record());
    let mut bad = saved.clone();
    bad.format = 42;
    assert_eq!(
        Session::restore(&bad).unwrap_err(),
        SessionError::UnsupportedFormat(42)
    );
    bad.format = SavedGame::FORMAT;
    bad.record.actions.insert(
        0,
        Action::Play {
            seat: Seat::North,
            card: Card::QUEEN_OF_SPADES,
        },
    );
    assert!(Session::restore(&bad).is_err());
}

#[test]
fn fallback_reply_is_a_legal_move() {
    let mut s = session(15);
    for _ in 0..30 {
        if let Some(reply) = s.fallback_reply() {
            assert!(reply.fallback);
            s.apply_reply(&reply).unwrap();
        } else {
            human_step(&mut s);
        }
    }
}

#[test]
fn all_bot_demo_game_finishes() {
    let mut s = Session::new(SessionConfig {
        human: None,
        seed: 16,
        rules: Rules {
            target_score: 30,
            ..Rules::default()
        },
        ..SessionConfig::default()
    });
    assert!(s.view().is_none());
    assert!(s.hint_job().is_none());
    s.run_bots_until_human();
    assert!(s.is_over());
    assert!(s.take_finished_summary().is_none(), "no human, no stats");
    assert_eq!(s.play(Card::TWO_OF_CLUBS), Err(SessionError::NoHuman));
}

#[test]
fn hold_rounds_without_passing_work() {
    let mut s = Session::new(SessionConfig {
        seed: 17,
        rules: Rules {
            passing: false,
            ..Rules::default()
        },
        ..SessionConfig::default()
    });
    s.run_bots_until_human();
    assert_eq!(s.human_turn(), Some(HumanTurn::Play));
    while s.game().round_index() == 0 {
        human_step(&mut s);
    }
    human_step(&mut s);
    assert!(s.restart_round());
    assert_eq!(s.game().actions().len(), 52);
}
