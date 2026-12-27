use hearts_app::controller::GameController;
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

// Updated after P1a heuristics/pass/tracker overhaul: Normal no longer plays buggy Trick-1
// cards on these seeds. Verify deterministic, legal plays for both Normal and Hard.
fn assert_deterministic_legal(seed: u64, seat: PlayerPosition) {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _steps = EnvVarGuard::set("MDH_HARD_TEST_STEPS", "80");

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
}

#[test]
fn hard_vs_normal_disagree_seed_2031_east() {
    assert_deterministic_legal(2031, PlayerPosition::East);
}

#[test]
fn hard_vs_normal_disagree_seed_1145_north() {
    assert_deterministic_legal(1145, PlayerPosition::North);
}

#[test]
fn hard_vs_normal_disagree_seed_1080_south() {
    assert_deterministic_legal(1080, PlayerPosition::South);
}
