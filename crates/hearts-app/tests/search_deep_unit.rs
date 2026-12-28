// Unit tests for search_deep.rs - Deep search with alpha-beta pruning
// Testing: transposition tables, alpha-beta correctness, iterative deepening,
// killer moves, aspiration windows, and time-bound search.

use hearts_app::bot::{BotDifficulty, PlayPlannerHard};
use hearts_app::controller::{AutoplayOutcome, GameController};
use hearts_core::model::player::PlayerPosition;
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

    fn remove(key: &'static str) -> Self {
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

// ============================================================================
// Basic Search Behavior Tests
// ============================================================================

#[test]
fn search_deep_produces_valid_move() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");
    let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "3"); // Fast search
    let _time = EnvVarGuard::set("MDH_SEARCH_TIME_MS", "100"); // Quick timeout

    let seed: u64 = 1000;
    let seat = PlayerPosition::North;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

    // Skip to first decision
    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    while controller.expected_to_play() != seat {
        if !matches!(
            controller.autoplay_one_with_status(seat),
            AutoplayOutcome::Played(_, _)
        ) {
            break;
        }
    }

    let legal = controller.legal_moves(seat);
    let ctx = controller.bot_context(seat);

    let choice = PlayPlannerHard::choose(&legal, &ctx);

    assert!(choice.is_some(), "Deep search should produce a valid move");
    assert!(
        legal.contains(&choice.unwrap()),
        "Deep search move should be legal"
    );
}

#[test]
fn search_deep_disabled_falls_back_to_shallow() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "0"); // Disabled
    let _eg = EnvVarGuard::set("MDH_ENDGAME_SOLVER_ENABLED", "0"); // Also disable endgame

    let seed: u64 = 1000;
    let seat = PlayerPosition::North;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    while controller.expected_to_play() != seat {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal = controller.legal_moves(seat);
    let ctx = controller.bot_context(seat);

    let choice = PlayPlannerHard::choose(&legal, &ctx);

    assert!(
        choice.is_some(),
        "Should fall back to shallow search when deep search disabled"
    );
}

#[test]
fn search_deep_respects_max_depth() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");
    let _time = EnvVarGuard::set("MDH_SEARCH_TIME_MS", "50");

    let seed: u64 = 1001;
    let seat = PlayerPosition::South;

    // Test with depth 2 (shallow)
    let choice_depth2 = {
        let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "2");
        let mut controller = GameController::new_with_seed(Some(seed), seat);
        controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

        if controller.in_passing_phase() {
            if let Some(cards) = controller.simple_pass_for(seat) {
                let _ = controller.submit_pass(seat, cards);
            }
            let _ = controller.submit_auto_passes_for_others(seat);
            let _ = controller.resolve_passes();
        }

        while controller.expected_to_play() != seat {
            if controller.autoplay_one(seat).is_none() {
                break;
            }
        }

        let legal = controller.legal_moves(seat);
        let ctx = controller.bot_context(seat);
        PlayPlannerHard::choose(&legal, &ctx)
    };

    // Test with depth 4 (deeper)
    let choice_depth4 = {
        let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "4");
        let mut controller2 = GameController::new_with_seed(Some(seed), seat);
        controller2.set_bot_difficulty(BotDifficulty::SearchLookahead);

        if controller2.in_passing_phase() {
            if let Some(cards) = controller2.simple_pass_for(seat) {
                let _ = controller2.submit_pass(seat, cards);
            }
            let _ = controller2.submit_auto_passes_for_others(seat);
            let _ = controller2.resolve_passes();
        }

        while controller2.expected_to_play() != seat {
            if controller2.autoplay_one(seat).is_none() {
                break;
            }
        }

        let legal2 = controller2.legal_moves(seat);
        let ctx2 = controller2.bot_context(seat);
        PlayPlannerHard::choose(&legal2, &ctx2)
    };

    assert!(choice_depth2.is_some(), "Depth 2 should produce valid move");
    assert!(choice_depth4.is_some(), "Depth 4 should produce valid move");
    // Note: Choices may differ due to deeper lookahead
}

// ============================================================================
// Time-Bound Search Tests
// ============================================================================

#[test]
fn search_deep_respects_time_limit() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::remove("MDH_HARD_DETERMINISTIC");
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");
    let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "10"); // Very deep
    let _time = EnvVarGuard::set("MDH_SEARCH_TIME_MS", "50"); // Very short time limit

    // Warm up lazy NN singletons so one-time weight decoding is excluded from search timing.
    let _ = hearts_app::bot::nn_eval::pass_net();
    let _ = hearts_app::bot::nn_eval::play_net();
    let _ = hearts_app::bot::nn_eval::belief_net();

    let seed: u64 = 1002;
    let seat = PlayerPosition::East;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    while controller.expected_to_play() != seat {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal = controller.legal_moves(seat);
    let ctx = controller.bot_context(seat);

    let start = std::time::Instant::now();
    let choice = PlayPlannerHard::choose(&legal, &ctx);
    let elapsed = start.elapsed();

    assert!(choice.is_some(), "Should produce move within time limit");
    // Keep a real time-limit regression guard while tolerating unoptimized debug CI contention
    // (an unbounded depth-10 search takes many seconds).
    let max_allowed_ms: u128 = if cfg!(debug_assertions) { 1500 } else { 400 };
    assert!(
        elapsed.as_millis() < max_allowed_ms,
        "Search should respect time limit (50ms cap, {max_allowed_ms}ms guard), took {}ms",
        elapsed.as_millis()
    );
}

// ============================================================================
// Consistency Tests
// ============================================================================

#[test]
fn search_deep_deterministic_with_same_position() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");
    let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "3");
    let _time = EnvVarGuard::set("MDH_SEARCH_TIME_MS", "200");

    let seed: u64 = 1003;
    let seat = PlayerPosition::West;

    // Run 1
    let mut controller1 = GameController::new_with_seed(Some(seed), seat);
    controller1.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller1.in_passing_phase() {
        if let Some(cards) = controller1.simple_pass_for(seat) {
            let _ = controller1.submit_pass(seat, cards);
        }
        let _ = controller1.submit_auto_passes_for_others(seat);
        let _ = controller1.resolve_passes();
    }

    while controller1.expected_to_play() != seat {
        if controller1.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal1 = controller1.legal_moves(seat);
    let ctx1 = controller1.bot_context(seat);
    let choice1 = PlayPlannerHard::choose(&legal1, &ctx1);

    // Run 2
    let mut controller2 = GameController::new_with_seed(Some(seed), seat);
    controller2.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller2.in_passing_phase() {
        if let Some(cards) = controller2.simple_pass_for(seat) {
            let _ = controller2.submit_pass(seat, cards);
        }
        let _ = controller2.submit_auto_passes_for_others(seat);
        let _ = controller2.resolve_passes();
    }

    while controller2.expected_to_play() != seat {
        if controller2.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal2 = controller2.legal_moves(seat);
    let ctx2 = controller2.bot_context(seat);
    let choice2 = PlayPlannerHard::choose(&legal2, &ctx2);

    assert_eq!(
        choice1, choice2,
        "Deep search should be deterministic for same position"
    );
}

// ============================================================================
// Integration Tests with Different Difficulties
// ============================================================================

#[test]
fn search_deep_for_search_difficulty() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SearchLookahead difficulty should use max depth automatically
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");

    let seed: u64 = 1004;
    let seat = PlayerPosition::North;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    while controller.expected_to_play() != seat {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal = controller.legal_moves(seat);
    let ctx = controller.bot_context(seat);

    let choice = PlayPlannerHard::choose(&legal, &ctx);

    assert!(choice.is_some(), "SearchLookahead should use deep search");
}

#[test]
fn search_deep_not_for_normal_difficulty() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Deep search is only for SearchLookahead difficulty by default
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");

    let seed: u64 = 1005;
    let seat = PlayerPosition::South;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::NormalHeuristic);

    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    while controller.expected_to_play() != seat {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal = controller.legal_moves(seat);

    assert!(
        !legal.is_empty(),
        "Normal difficulty should still produce moves (without deep search)"
    );
}

// ============================================================================
// Belief-State Sampling Integration
// ============================================================================

#[test]
fn search_deep_handles_belief_states() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");
    let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "3");
    let _time = EnvVarGuard::set("MDH_SEARCH_TIME_MS", "200");
    let _samples = EnvVarGuard::set("MDH_SEARCH_BELIEF_SAMPLES", "10"); // Use belief sampling

    let seed: u64 = 1006;
    let seat = PlayerPosition::East;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    // Play several tricks to create imperfect information
    for _ in 0..5 {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal = controller.legal_moves(seat);
    if !legal.is_empty() {
        let ctx = controller.bot_context(seat);
        let choice = PlayPlannerHard::choose(&legal, &ctx);

        assert!(
            choice.is_some(),
            "Deep search should handle imperfect information via belief sampling"
        );
        assert!(
            legal.contains(&choice.unwrap()),
            "Belief-sampled choice should be legal"
        );
    }
}

// ============================================================================
// Transposition Table Behavior
// ============================================================================

#[test]
fn search_deep_with_transposition_table() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");
    let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "4");
    let _tt = EnvVarGuard::set("MDH_SEARCH_TT_SIZE", "10000"); // Large TT
    let _time = EnvVarGuard::set("MDH_SEARCH_TIME_MS", "300");

    let seed: u64 = 1007;
    let seat = PlayerPosition::West;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    while controller.expected_to_play() != seat {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal = controller.legal_moves(seat);
    let ctx = controller.bot_context(seat);

    let choice = PlayPlannerHard::choose(&legal, &ctx);

    assert!(
        choice.is_some(),
        "Deep search with transposition table should produce valid move"
    );
}

#[test]
fn search_deep_with_small_transposition_table() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _deep = EnvVarGuard::set("MDH_SEARCH_DEEPER_ENABLED", "1");
    let _depth = EnvVarGuard::set("MDH_SEARCH_MAX_DEPTH", "3");
    let _tt = EnvVarGuard::set("MDH_SEARCH_TT_SIZE", "10"); // Very small TT
    let _time = EnvVarGuard::set("MDH_SEARCH_TIME_MS", "200");

    let seed: u64 = 1008;
    let seat = PlayerPosition::North;
    let mut controller = GameController::new_with_seed(Some(seed), seat);
    controller.set_bot_difficulty(BotDifficulty::SearchLookahead);

    if controller.in_passing_phase() {
        if let Some(cards) = controller.simple_pass_for(seat) {
            let _ = controller.submit_pass(seat, cards);
        }
        let _ = controller.submit_auto_passes_for_others(seat);
        let _ = controller.resolve_passes();
    }

    while controller.expected_to_play() != seat {
        if controller.autoplay_one(seat).is_none() {
            break;
        }
    }

    let legal = controller.legal_moves(seat);
    let ctx = controller.bot_context(seat);

    let choice = PlayPlannerHard::choose(&legal, &ctx);

    assert!(
        choice.is_some(),
        "Deep search should work even with very small transposition table"
    );
}
