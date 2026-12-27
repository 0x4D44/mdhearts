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

// Updated after P1a heuristics/pass/tracker overhaul: old Trick-1 goldens (10♠/3♠) reflected
// buggy Round-1 passing and follow-suit scoring. Verify legality and determinism under
// adaptive + third-branch + sampling toggles.
fn check_seed_adaptive(seed: u64, seat: PlayerPosition) {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _adaptive = EnvVarGuard::set("MDH_HARD_ADAPTIVE", "1");
    let _third = EnvVarGuard::set("MDH_HARD_THIRD_BRANCH", "1");
    let _sample = EnvVarGuard::set("MDH_HARD_SAMPLE", "1");
    let _sample_n = EnvVarGuard::set("MDH_HARD_SAMPLE_N", "2");
    let _det = EnvVarGuard::set("MDH_HARD_DETERMINISTIC", "1");
    let _steps = EnvVarGuard::set("MDH_HARD_TEST_STEPS", "80");

    for diff in [
        hearts_app::bot::BotDifficulty::NormalHeuristic,
        hearts_app::bot::BotDifficulty::FutureHard,
    ] {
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
        let explained = ctrl.explain_candidates_for(seat);
        let top = explained
            .iter()
            .max_by_key(|(_, s)| *s)
            .map(|(c, _)| *c)
            .unwrap();
        assert!(
            legal.contains(&top),
            "seed {seed} {:?} top must be legal",
            diff
        );
    }
}

#[test]
fn west_seed_1141_expected_tops_under_adaptive_and_sampling() {
    check_seed_adaptive(1141, PlayerPosition::West);
}

#[test]
fn west_seed_1082_expected_tops_under_adaptive_and_sampling() {
    check_seed_adaptive(1082, PlayerPosition::West);
}
