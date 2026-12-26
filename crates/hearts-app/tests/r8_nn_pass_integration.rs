use hearts_app::bot::nn_eval::card_to_bit;
use hearts_app::bot::{BotContext, BotDifficulty, PassPlanner, UnseenTracker};
use hearts_core::game::match_state::MatchState;
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::{PassingDirection, PassingState};
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::{RoundPhase, RoundState};
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use std::ffi::OsString;
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct EnvVarGuard {
    key: &'static str,
    prev: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, prev }
    }

    fn unset(key: &'static str) -> Self {
        let prev = std::env::var_os(key);
        unsafe {
            std::env::remove_var(key);
        }
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn build_scores(values: [u32; 4]) -> ScoreBoard {
    let mut scores = ScoreBoard::new();
    for (idx, value) in values.iter().enumerate() {
        if let Some(pos) = PlayerPosition::from_index(idx) {
            scores.set_score(pos, *value);
        }
    }
    scores
}

fn deal_from_seed(seed: u64, dir: PassingDirection) -> RoundState {
    let ms = MatchState::with_seed_round_direction(seed, 1, dir, PlayerPosition::North);
    ms.round().clone()
}

fn sorted_triple(mut t: [Card; 3]) -> [Card; 3] {
    t.sort_by_key(|c| card_to_bit(*c));
    t
}

#[test]
fn nn_pass_non_peeking_invariance_normal_hard_search() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _w = EnvVarGuard::unset("MDH_NN_PASS_WEIGHT");

    let score_cases = [
        [0, 0, 0, 0],
        [25, 10, 55, 40],
        [15, 88, 42, 60],
        [40, 92, 12, 55],
    ];
    let dirs = [
        PassingDirection::Left,
        PassingDirection::Right,
        PassingDirection::Across,
    ];

    for (idx, &dir) in dirs.iter().enumerate() {
        let seed = 951_000 + idx as u64;
        let round_a = deal_from_seed(seed, dir);

        // Construct round_b with North's exact 13 cards, but opponents' hidden hands rotated
        // and redistributed so any hidden-card peek would change the output.
        let mut hands_b = [
            round_a.hand(PlayerPosition::North).clone(),
            round_a.hand(PlayerPosition::West).clone(),
            round_a.hand(PlayerPosition::East).clone(),
            round_a.hand(PlayerPosition::South).clone(),
        ];
        // Further mix East and South hidden cards while preserving 13-card deck partition.
        let e_cards: Vec<Card> = hands_b[1].iter().copied().collect();
        let s_cards: Vec<Card> = hands_b[2].iter().copied().collect();
        let mut new_e = Vec::with_capacity(13);
        let mut new_s = Vec::with_capacity(13);
        for i in 0..13 {
            if i % 2 == 0 {
                new_e.push(e_cards[i]);
                new_s.push(s_cards[i]);
            } else {
                new_e.push(s_cards[i]);
                new_s.push(e_cards[i]);
            }
        }
        hands_b[1] = Hand::with_cards(new_e);
        hands_b[2] = Hand::with_cards(new_s);
        let round_b = RoundState::from_hands(
            hands_b,
            PlayerPosition::North,
            dir,
            RoundPhase::Passing(PassingState::new(dir)),
        );

        let mut tr_a = UnseenTracker::new();
        tr_a.reset_for_round(&round_a);
        let mut tr_b = UnseenTracker::new();
        tr_b.reset_for_round(&round_b);

        let scores = build_scores(score_cases[idx % score_cases.len()]);
        for diff in [
            BotDifficulty::NormalHeuristic,
            BotDifficulty::FutureHard,
            BotDifficulty::SearchLookahead,
        ] {
            let ctx_a = BotContext::new(PlayerPosition::North, &round_a, scores, dir, &tr_a, diff);
            let ctx_b = BotContext::new(PlayerPosition::North, &round_b, scores, dir, &tr_b, diff);

            let cands_a = PassPlanner::pimc_candidates(round_a.hand(PlayerPosition::North), &ctx_a);
            let cands_b = PassPlanner::pimc_candidates(round_b.hand(PlayerPosition::North), &ctx_b);
            assert_eq!(
                cands_a, cands_b,
                "pimc_candidates leaked hidden opponent hands (dir={dir:?}, diff={diff:?})"
            );

            let pick_a = PassPlanner::choose(round_a.hand(PlayerPosition::North), &ctx_a).unwrap();
            let pick_b = PassPlanner::choose(round_b.hand(PlayerPosition::North), &ctx_b).unwrap();
            assert_eq!(
                pick_a, pick_b,
                "PassPlanner::choose leaked hidden opponent hands (dir={dir:?}, diff={diff:?})"
            );
        }
    }
}

#[test]
fn nn_pass_determinism_across_repeated_calls() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _w = EnvVarGuard::unset("MDH_NN_PASS_WEIGHT");

    let round = deal_from_seed(952_042, PassingDirection::Left);
    let mut tracker = UnseenTracker::new();
    tracker.reset_for_round(&round);
    let scores = build_scores([18, 32, 12, 44]);

    for diff in [
        BotDifficulty::NormalHeuristic,
        BotDifficulty::FutureHard,
        BotDifficulty::SearchLookahead,
    ] {
        let ctx = BotContext::new(
            PlayerPosition::North,
            &round,
            scores,
            PassingDirection::Left,
            &tracker,
            diff,
        );
        let c1 = PassPlanner::pimc_candidates(round.hand(PlayerPosition::North), &ctx);
        let c2 = PassPlanner::pimc_candidates(round.hand(PlayerPosition::North), &ctx);
        assert_eq!(c1, c2, "pimc_candidates must be deterministic ({diff:?})");

        let p1 = PassPlanner::choose(round.hand(PlayerPosition::North), &ctx).unwrap();
        let p2 = PassPlanner::choose(round.hand(PlayerPosition::North), &ctx).unwrap();
        assert_eq!(
            p1, p2,
            "PassPlanner::choose must be deterministic ({diff:?})"
        );
    }
}

#[test]
fn nn_pass_injects_top3_passnet_candidates_into_pimc_pool() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");

    // Scan held-out seeds to verify PassNet injection adds genuinely new strategic candidates
    // to the Pass PIMC candidate pool compared to MDH_NN_PASS_WEIGHT=0.0, even under pure
    // injection-only (`1e-6`, zero score blend) and default weight.
    let scores = build_scores([0, 0, 0, 0]);
    let mut injected_cases_pure = 0usize;
    let mut injected_cases_default = 0usize;

    for seed in 953_000..953_040u64 {
        let dir = PassingDirection::CYCLE[(seed as usize) % 3];
        let round = deal_from_seed(seed, dir);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
            let ctx = BotContext::new(PlayerPosition::North, &round, scores, dir, &tracker, diff);

            let base_cands = {
                let _w0 = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "0.0");
                PassPlanner::pimc_candidates(round.hand(PlayerPosition::North), &ctx)
            };
            let pure_inject_cands = {
                let _wi = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "1e-6");
                PassPlanner::pimc_candidates(round.hand(PlayerPosition::North), &ctx)
            };
            let default_cands = {
                let _wd = EnvVarGuard::unset("MDH_NN_PASS_WEIGHT");
                PassPlanner::pimc_candidates(round.hand(PlayerPosition::North), &ctx)
            };

            assert!(pure_inject_cands.len() <= 16);
            assert!(default_cands.len() <= 16);

            // Scores must remain monotonically non-increasing (calibrated priors never exceed best).
            for w in pure_inject_cands.windows(2) {
                assert!(
                    w[0].1 >= w[1].1,
                    "pure-inject candidates must be sorted desc"
                );
            }
            for w in default_cands.windows(2) {
                assert!(w[0].1 >= w[1].1, "default candidates must be sorted desc");
            }

            let base_set: Vec<[Card; 3]> =
                base_cands.iter().map(|&(t, _)| sorted_triple(t)).collect();
            if pure_inject_cands
                .iter()
                .any(|&(t, _)| !base_set.contains(&sorted_triple(t)))
            {
                injected_cases_pure += 1;
            }
            if default_cands
                .iter()
                .any(|&(t, _)| !base_set.contains(&sorted_triple(t)))
            {
                injected_cases_default += 1;
            }
        }
    }

    assert!(
        injected_cases_pure > 0,
        "PassNet top-3 injection (1e-6) must inject novel candidates into Pass PIMC pool"
    );
    assert!(
        injected_cases_default > 0,
        "Default PassNet wiring must inject/reshape Pass PIMC candidate pool"
    );
}

#[test]
fn nn_pass_weight_zero_cleanly_disables_passnet() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");

    let scores = build_scores([0, 0, 0, 0]);
    let mut normal_diffs = 0usize;

    for seed in 954_000..954_050u64 {
        let dir = PassingDirection::CYCLE[(seed as usize) % 3];
        let round = deal_from_seed(seed, dir);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        for seat in PlayerPosition::LOOP {
            let hand = round.hand(seat);
            // Weight=0.0 must run cleanly for all difficulties and return valid cards from hand.
            let pick_n0 = {
                let _w0 = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "0.0");
                let ctx_n = BotContext::new(
                    seat,
                    &round,
                    scores,
                    dir,
                    &tracker,
                    BotDifficulty::NormalHeuristic,
                );
                let p = PassPlanner::choose(hand, &ctx_n).expect("Normal pick at w=0");
                for &c in &p {
                    assert!(hand.contains(c));
                }
                p
            };

            let pick_nd = {
                let _wd = EnvVarGuard::unset("MDH_NN_PASS_WEIGHT");
                let ctx_n = BotContext::new(
                    seat,
                    &round,
                    scores,
                    dir,
                    &tracker,
                    BotDifficulty::NormalHeuristic,
                );
                let p = PassPlanner::choose(hand, &ctx_n).expect("Normal pick at default");
                for &c in &p {
                    assert!(hand.contains(c));
                }
                p
            };

            if sorted_triple(pick_n0) != sorted_triple(pick_nd) {
                normal_diffs += 1;
            }
        }
    }

    // Verify Hard and Search also run cleanly with MDH_NN_PASS_WEIGHT=0.0.
    {
        let _w0 = EnvVarGuard::set("MDH_NN_PASS_WEIGHT", "0.0");
        let round = deal_from_seed(954_000, PassingDirection::Left);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let hand = round.hand(PlayerPosition::North);
        for diff in [BotDifficulty::FutureHard, BotDifficulty::SearchLookahead] {
            let ctx = BotContext::new(
                PlayerPosition::North,
                &round,
                scores,
                PassingDirection::Left,
                &tracker,
                diff,
            );
            let pick = PassPlanner::choose(hand, &ctx).expect("pick at w=0");
            for &c in &pick {
                assert!(hand.contains(c));
            }
        }
    }

    assert!(
        normal_diffs > 0,
        "default PassNet weight should influence NormalHeuristic pass picks vs MDH_NN_PASS_WEIGHT=0.0"
    );
}

#[test]
fn nn_pass_handles_hold_and_short_synthetic_hands_cleanly() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _w = EnvVarGuard::unset("MDH_NN_PASS_WEIGHT");

    let scores = build_scores([10, 20, 30, 40]);

    // 1. PassingDirection::Hold must skip PassNet and PIMC without panicking.
    let hold_round = deal_from_seed(955_001, PassingDirection::Hold);
    let mut hold_tr = UnseenTracker::new();
    hold_tr.reset_for_round(&hold_round);
    let hold_hand = hold_round.hand(PlayerPosition::North);
    for diff in [
        BotDifficulty::NormalHeuristic,
        BotDifficulty::FutureHard,
        BotDifficulty::SearchLookahead,
    ] {
        let ctx = BotContext::new(
            PlayerPosition::North,
            &hold_round,
            scores,
            PassingDirection::Hold,
            &hold_tr,
            diff,
        );
        assert!(
            PassPlanner::pimc_candidates(hold_hand, &ctx).is_empty(),
            "Hold must skip PIMC candidates ({diff:?})"
        );
        let pick = PassPlanner::choose(hold_hand, &ctx).expect("Hold returns 3 valid cards");
        for &c in &pick {
            assert!(hold_hand.contains(c));
        }
    }

    // 2. Synthetic < 13-card hands (0, 2, 3, 5, 10, 12 cards) must skip PassNet cleanly.
    let sample_cards = [
        Card::new(Rank::Queen, Suit::Spades),
        Card::new(Rank::Ace, Suit::Hearts),
        Card::new(Rank::King, Suit::Diamonds),
        Card::new(Rank::Two, Suit::Clubs),
        Card::new(Rank::Five, Suit::Clubs),
        Card::new(Rank::Seven, Suit::Spades),
        Card::new(Rank::Four, Suit::Hearts),
        Card::new(Rank::Nine, Suit::Diamonds),
        Card::new(Rank::Ten, Suit::Clubs),
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Three, Suit::Spades),
        Card::new(Rank::Six, Suit::Diamonds),
    ];

    for &len in &[0usize, 2, 3, 5, 10, 12] {
        let mut hands = [Hand::new(), Hand::new(), Hand::new(), Hand::new()];
        hands[PlayerPosition::North.index()] = Hand::with_cards(sample_cards[..len].to_vec());
        let dir = PassingDirection::Left;
        let round = RoundState::from_hands(
            hands,
            PlayerPosition::North,
            dir,
            RoundPhase::Passing(PassingState::new(dir)),
        );
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let hand = round.hand(PlayerPosition::North);

        for diff in [
            BotDifficulty::NormalHeuristic,
            BotDifficulty::FutureHard,
            BotDifficulty::SearchLookahead,
        ] {
            let ctx = BotContext::new(PlayerPosition::North, &round, scores, dir, &tracker, diff);
            assert!(
                PassPlanner::pimc_candidates(hand, &ctx).is_empty(),
                "synthetic {len}-card hand must skip PIMC ({diff:?})"
            );
            let res = PassPlanner::choose(hand, &ctx);
            if len < 3 {
                assert!(res.is_none(), "hand of {len} cards must return None");
            } else {
                let pick = res.expect("hand of >= 3 cards must return Some");
                assert_ne!(pick[0], pick[1]);
                assert_ne!(pick[1], pick[2]);
                assert_ne!(pick[0], pick[2]);
                for &c in &pick {
                    assert!(hand.contains(c));
                }
            }
        }
    }
}
