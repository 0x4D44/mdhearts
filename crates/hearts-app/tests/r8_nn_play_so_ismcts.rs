use hearts_app::bot::nn_eval::PlayEval;
use hearts_app::bot::search_deep::{
    match_win_prob, nn_leaf_utility_for_ctx, nn_leaf_utility_from_eval,
};
use hearts_app::bot::{BotContext, BotDifficulty, PlayPlannerHard, UnseenTracker};
use hearts_core::model::deck::Deck;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use std::sync::{Mutex, OnceLock};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvGuard {
    fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for &(k, v) in pairs {
            saved.push((k, std::env::var_os(k)));
            match v {
                Some(val) => unsafe { std::env::set_var(k, val) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
        Self { saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (k, prev) in self.saved.drain(..) {
            match prev {
                Some(val) => unsafe { std::env::set_var(k, val) },
                None => unsafe { std::env::remove_var(k) },
            }
        }
    }
}

fn synthetic_eval(rem_pen_rel: [f32; 4], moon_prob_rel: [f32; 4]) -> PlayEval {
    PlayEval {
        rem_pen_rel,
        moon_prob_rel,
        policy_logits: [0.0; 52],
    }
}

#[test]
fn r8_nn_leaf_utility_terminal_exactness_round1_and_match() {
    // Even with extreme garbage NN predictions, terminal states (rem_pts == 0 && trick_len == 0)
    // MUST return exact apply_moon_scoring + MET utility.
    let garbage_ev = synthetic_eval([20.0, 20.0, 20.0, 20.0], [0.99, 0.99, 0.99, 0.99]);

    // Round 1 regular terminal
    assert_eq!(
        nn_leaf_utility_from_eval([4, 13, 6, 3], 0, 0, 0, 0, 0, 0, [0; 4], &garbage_ev),
        -400
    );
    assert_eq!(
        nn_leaf_utility_from_eval([4, 13, 6, 3], 0, 0, 0, 0, 0, 1, [0; 4], &garbage_ev),
        -1300
    );

    // Round 1 Shoot-the-Moon terminal: seat 0 shot -> eff = [0, 26, 26, 26]
    assert_eq!(
        nn_leaf_utility_from_eval([26, 0, 0, 0], 0, 0, 0, 0, 0, 0, [0; 4], &garbage_ev),
        0
    );
    assert_eq!(
        nn_leaf_utility_from_eval([26, 0, 0, 0], 0, 0, 0, 0, 0, 2, [0; 4], &garbage_ev),
        -2600
    );

    // Match round regular terminal
    let base = [70, 90, 80, 60];
    let pens = [5, 15, 4, 2];
    let expected_regular = (match_win_prob([75, 105, 84, 62], 3) * 10_000.0).round() as i32 - 4;
    assert_eq!(
        nn_leaf_utility_from_eval(pens, 0, 0, 0, 0, 0, 3, base, &garbage_ev),
        expected_regular
    );

    // Match round moon terminal: seat 0 shoots -> [70, 116, 106, 86], seat 0 is sole winner!
    let expected_moon = (match_win_prob([70, 116, 106, 86], 0) * 10_000.0).round() as i32;
    assert_eq!(expected_moon, 10_000);
    assert_eq!(
        nn_leaf_utility_from_eval([26, 0, 0, 0], 0, 0, 0, 0, 0, 0, base, &garbage_ev),
        expected_moon
    );
}

#[test]
fn r8_nn_leaf_utility_strict_dead_moon_gating_and_conservation() {
    let ev_huge_moon = synthetic_eval([4.0, 2.0, 3.0, 2.0], [0.95, 0.95, 0.95, 0.95]);
    let ev_zero_moon = synthetic_eval([4.0, 2.0, 3.0, 2.0], [0.0, 0.0, 0.0, 0.0]);

    // Case A: Two seats already scored ([14, 1, 0, 0]) -> moon is dead for ALL 4 seats!
    for seat in 0..4u8 {
        assert_eq!(
            nn_leaf_utility_from_eval([14, 1, 0, 0], 11, 0, 0, 0, 0, seat, [0; 4], &ev_huge_moon),
            nn_leaf_utility_from_eval([14, 1, 0, 0], 11, 0, 0, 0, 0, seat, [0; 4], &ev_zero_moon),
            "Round 1 dead-moon gating failed for seat {seat}"
        );
        let base = [45, 60, 75, 50];
        assert_eq!(
            nn_leaf_utility_from_eval([14, 1, 0, 0], 11, 0, 0, 0, 0, seat, base, &ev_huge_moon),
            nn_leaf_utility_from_eval([14, 1, 0, 0], 11, 0, 0, 0, 0, seat, base, &ev_zero_moon),
            "Match dead-moon gating failed for seat {seat}"
        );
    }

    // Case B: Sole taker at 20 pts with 6 remaining -> seat 0's moon IS alive, opponents' are dead!
    let ev_self_moon = synthetic_eval([5.5, 0.2, 0.2, 0.1], [0.80, 0.0, 0.0, 0.0]);
    let ev_self_plus_dead_opp = synthetic_eval([5.5, 0.2, 0.2, 0.1], [0.80, 0.95, 0.95, 0.95]);
    let ev_no_moon = synthetic_eval([5.5, 0.2, 0.2, 0.1], [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(
        nn_leaf_utility_from_eval([20, 0, 0, 0], 6, 0, 0, 0, 0, 0, [0; 4], &ev_self_moon),
        nn_leaf_utility_from_eval(
            [20, 0, 0, 0],
            6,
            0,
            0,
            0,
            0,
            0,
            [0; 4],
            &ev_self_plus_dead_opp
        ),
        "opponents' dead moon probs must be gated to 0 when seat 0 already has 20 pts"
    );
    assert!(
        nn_leaf_utility_from_eval([20, 0, 0, 0], 6, 0, 0, 0, 0, 0, [0; 4], &ev_self_moon)
            > nn_leaf_utility_from_eval([20, 0, 0, 0], 6, 0, 0, 0, 0, 0, [0; 4], &ev_no_moon)
                + 1_500,
        "live self-moon probability (0.80) must strongly raise Round 1 utility"
    );

    // Case C: Seat 0 already played on a dirty trick (trick_pts = 1) and is NOT winning (winner = 1)
    // -> seat 0's moon is mathematically dead even though penalties == [0, 0, 0, 0]!
    let trick_played_mask = (1u8 << 0) | (1u8 << 1); // seats 0 and 1 already played
    let ev_seat0_moon = synthetic_eval([2.0, 8.0, 8.0, 8.0], [0.90, 0.0, 0.0, 0.0]);
    let ev_seat0_zero = synthetic_eval([2.0, 8.0, 8.0, 8.0], [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(
        nn_leaf_utility_from_eval(
            [0, 0, 0, 0],
            26,
            2,
            1,
            1,
            trick_played_mask,
            0,
            [0; 4],
            &ev_seat0_moon
        ),
        nn_leaf_utility_from_eval(
            [0, 0, 0, 0],
            26,
            2,
            1,
            1,
            trick_played_mask,
            0,
            [0; 4],
            &ev_seat0_zero
        ),
        "seat that already played on a dirty trick without winning must have p_moon gated to 0"
    );

    // Conservation check: rescaling rem_pen_rel by 2x leaves normalized remaining penalties identical.
    let ev_a = synthetic_eval([2.0, 4.0, 6.0, 8.0], [0.0; 4]);
    let ev_b = synthetic_eval([4.0, 8.0, 12.0, 16.0], [0.0; 4]);
    assert_eq!(
        nn_leaf_utility_from_eval([2, 2, 1, 1], 20, 0, 0, 0, 0, 0, [0; 4], &ev_a),
        nn_leaf_utility_from_eval([2, 2, 1, 1], 20, 0, 0, 0, 0, 0, [0; 4], &ev_b)
    );
}

#[test]
fn r8_nn_leaf_utility_met_bust_and_win_semantics() {
    // Tightly leading seat 0 at [80, 92, 85, 84] with 10 pts left (dead moon: penalties [1, 5, 5, 5]).
    let base_lead = [80, 92, 85, 84];
    let ev_bust_opp = synthetic_eval([0.0, 9.0, 0.5, 0.5], [0.0; 4]); // seat 1 hits 92+5+9=106 -> seat 0 wins!
    let ev_self_takes = synthetic_eval([9.0, 0.0, 0.5, 0.5], [0.0; 4]); // seat 0 takes 9 -> [90, 97, 90.5, 89.5]!
    let u_bust_opp =
        nn_leaf_utility_from_eval([1, 5, 5, 5], 10, 0, 0, 0, 0, 0, base_lead, &ev_bust_opp);
    let u_self_takes =
        nn_leaf_utility_from_eval([1, 5, 5, 5], 10, 0, 0, 0, 0, 0, base_lead, &ev_self_takes);
    assert!(
        u_bust_opp > 8_500 && u_bust_opp > u_self_takes + 2_500,
        "busting trailing opponent while leading must yield huge MET utility (bust={u_bust_opp}, self={u_self_takes})"
    );

    // Self-bust danger in a close match: seat 0 at [94, 88, 90, 92], penalties = [1, 5, 5, 5], rem = 10.
    let base_danger = [94, 88, 90, 92];
    let ev_self_bust = synthetic_eval([8.0, 1.0, 0.5, 0.5], [0.0; 4]); // seat 0 hits 103 -> loses!
    let ev_self_safe = synthetic_eval([0.0, 4.0, 3.0, 3.0], [0.0; 4]); // seat 0 stays at 95 while seat 1 hits 97, seat 2 hits 98, seat 3 hits 100 -> seat 0 WINS!
    let u_self_bust =
        nn_leaf_utility_from_eval([1, 5, 5, 5], 10, 0, 0, 0, 0, 0, base_danger, &ev_self_bust);
    let u_self_safe =
        nn_leaf_utility_from_eval([1, 5, 5, 5], 10, 0, 0, 0, 0, 0, base_danger, &ev_self_safe);
    assert!(
        u_self_safe > u_self_bust + 5_000 && u_self_bust < 200,
        "avoiding self-bust must strictly beat busting (safe={u_self_safe}, bust={u_self_bust})"
    );

    // Match-clinching self moon: [75, 80, 80, 80], penalties [20, 0, 0, 0], rem = 6.
    let base_moon = [75, 80, 80, 80];
    let ev_moon_yes = synthetic_eval([5.5, 0.2, 0.2, 0.1], [0.80, 0.0, 0.0, 0.0]);
    let ev_moon_no = synthetic_eval([5.5, 0.2, 0.2, 0.1], [0.0, 0.0, 0.0, 0.0]);
    let u_moon_yes =
        nn_leaf_utility_from_eval([20, 0, 0, 0], 6, 0, 0, 0, 0, 0, base_moon, &ev_moon_yes);
    let u_moon_no =
        nn_leaf_utility_from_eval([20, 0, 0, 0], 6, 0, 0, 0, 0, 0, base_moon, &ev_moon_no);
    assert!(
        u_moon_yes > 7_500 && u_moon_yes > u_moon_no + 6_000,
        "match-clinching self moon must yield huge MET utility (yes={u_moon_yes}, no={u_moon_no})"
    );
}

#[test]
fn r8_nn_so_ismcts_non_peeking_invariance_and_determinism() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _env = EnvGuard::set(&[
        ("MDH_HARD_DETERMINISTIC", Some("1")),
        ("MDH_NN_PLAY_LEAF_WEIGHT", None),
        ("MDH_NN_PLAY_POLICY", None),
        ("MDH_NN_PLAY_ITERS", None),
    ]);

    // Play 3 tricks forward on a real deal -> 10-card midgame SO-ISMCTS position.
    let deck = Deck::shuffled_with_seed(19_077);
    let mut round_a = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..12 {
        let to_play = round_a
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| round_a.current_trick().leader());
        let legal = round_a.legal_cards(to_play);
        round_a.play_card(to_play, legal[0]).unwrap();
    }
    let seat = round_a.current_trick().leader();
    let legal = round_a.legal_cards(seat);
    assert!(legal.len() >= 2);

    // Construct twin round_b with rotated hidden opponent hands and identical public state.
    let opps: Vec<PlayerPosition> = PlayerPosition::LOOP
        .iter()
        .copied()
        .filter(|&s| s != seat)
        .collect();
    let mut opp_cards = Vec::new();
    let mut opp_lens = [0usize; 3];
    for (i, &opp) in opps.iter().enumerate() {
        let c = round_a.hand(opp).cards();
        opp_lens[i] = c.len();
        opp_cards.extend_from_slice(c);
    }
    let rot = opp_cards.len() / 2;
    opp_cards.rotate_left(rot);
    let mut twin_hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
    twin_hands[seat.index()] = round_a.hand(seat).clone();
    let mut cursor = 0;
    for (i, &opp) in opps.iter().enumerate() {
        twin_hands[opp.index()] =
            Hand::with_cards(opp_cards[cursor..cursor + opp_lens[i]].to_vec());
        cursor += opp_lens[i];
    }
    let round_b = RoundState::from_hands_with_state(
        twin_hands,
        round_a.starting_player(),
        round_a.passing_direction(),
        RoundPhase::Playing,
        round_a.current_trick().clone(),
        round_a.trick_history().to_vec(),
        round_a.hearts_broken(),
    );

    let mut tracker_a = UnseenTracker::new();
    tracker_a.reset_for_round(&round_a);
    let mut tracker_b = UnseenTracker::new();
    tracker_b.reset_for_round(&round_b);

    for totals in [[0u32; 4], [25, 40, 60, 82]] {
        let mut scores = ScoreBoard::new();
        scores.set_totals(totals);
        let ctx_a = BotContext::new(
            seat,
            &round_a,
            scores,
            PassingDirection::Hold,
            &tracker_a,
            BotDifficulty::SearchLookahead,
        );
        let ctx_b = BotContext::new(
            seat,
            &round_b,
            scores,
            PassingDirection::Hold,
            &tracker_b,
            BotDifficulty::SearchLookahead,
        );

        // Direct nn_leaf_utility_for_ctx non-peeking invariance
        assert_eq!(
            nn_leaf_utility_for_ctx(&ctx_a),
            nn_leaf_utility_for_ctx(&ctx_b),
            "nn_leaf_utility must be invariant to hidden opponent hands (scores={totals:?})"
        );

        // Full neural SO-ISMCTS non-peeking invariance & determinism
        let cand_a1 = PlayPlannerHard::explain_candidates(&legal, &ctx_a);
        let cand_a2 = PlayPlannerHard::explain_candidates(&legal, &ctx_a);
        let cand_b = PlayPlannerHard::explain_candidates(&legal, &ctx_b);
        assert_eq!(
            cand_a1, cand_a2,
            "neural SO-ISMCTS must be 100% deterministic under MDH_HARD_DETERMINISTIC=1"
        );
        assert_eq!(
            cand_a1, cand_b,
            "neural SO-ISMCTS must pick identical scores & card on rotated hidden opponent hands"
        );
    }
}

#[test]
fn r8_nn_leaf_weight_zero_cleanly_disables_nn_leaf() {
    let _lock = env_lock().lock().unwrap_or_else(|e| e.into_inner());

    let deck = Deck::shuffled_with_seed(19_050);
    let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
    for _ in 0..12 {
        let to_play = round
            .current_trick()
            .plays()
            .last()
            .map(|p| p.position.next())
            .unwrap_or_else(|| round.current_trick().leader());
        let legal = round.legal_cards(to_play);
        round.play_card(to_play, legal[0]).unwrap();
    }
    let seat = round.current_trick().leader();
    let legal = round.legal_cards(seat);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let ctx = BotContext::new(
        seat,
        &round,
        ScoreBoard::new(),
        PassingDirection::Hold,
        &tracker,
        BotDifficulty::SearchLookahead,
    );

    let cands_zero_1 = {
        let _g = EnvGuard::set(&[
            ("MDH_HARD_DETERMINISTIC", Some("1")),
            ("MDH_NN_PLAY_LEAF_WEIGHT", Some("0.0")),
            ("MDH_NN_PLAY_POLICY", Some("0.0")),
        ]);
        PlayPlannerHard::explain_candidates(&legal, &ctx)
    };
    let cands_zero_2 = {
        let _g = EnvGuard::set(&[
            ("MDH_HARD_DETERMINISTIC", Some("1")),
            ("MDH_NN_PLAY_LEAF_WEIGHT", Some("off")),
            ("MDH_NN_PLAY_POLICY", Some("off")),
        ]);
        PlayPlannerHard::explain_candidates(&legal, &ctx)
    };
    let cands_pure_nn = {
        let _g = EnvGuard::set(&[
            ("MDH_HARD_DETERMINISTIC", Some("1")),
            ("MDH_NN_PLAY_LEAF_WEIGHT", Some("1.0")),
            ("MDH_NN_PLAY_POLICY", Some("1.0")),
        ]);
        PlayPlannerHard::explain_candidates(&legal, &ctx)
    };

    assert_eq!(
        cands_zero_1, cands_zero_2,
        "MDH_NN_PLAY_LEAF_WEIGHT=0.0 and off must behave identically"
    );
    assert_ne!(
        cands_zero_1, cands_pure_nn,
        "MDH_NN_PLAY_LEAF_WEIGHT=0.0 vs 1.0 should genuinely toggle NN leaf evaluation"
    );
}
