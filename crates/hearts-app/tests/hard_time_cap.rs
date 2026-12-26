use hearts_app::bot::BotDifficulty;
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

#[test]
fn hard_time_cap_respected_smoke() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Set the minimum clamped time cap (5ms in search_deep::difficulty_time_cap_ms)
    // and clear higher-priority overrides so the cap is genuinely exercised.
    let _det = EnvVarGuard::remove("MDH_HARD_DETERMINISTIC");
    let _search_cap = EnvVarGuard::remove("MDH_SEARCH_TIME_MS");
    let _cap = EnvVarGuard::set("MDH_HARD_TIME_CAP_MS", "5");
    let _branch = EnvVarGuard::set("MDH_HARD_BRANCH_LIMIT", "12");

    let seed = 24680u64;
    let seat = PlayerPosition::North;
    let mut controller = GameController::new_with_seed(Some(seed), PlayerPosition::North);
    controller.set_bot_difficulty(BotDifficulty::FutureHard);

    // Resolve passing if needed and play up to our seat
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
    // Trigger Hard explain which records stats
    let explained = controller.explain_candidates_for(seat);
    assert!(!explained.is_empty());
    assert!(
        explained.len() <= 12,
        "explained {} exceeds branch limit",
        explained.len()
    );
    if let Some(stats) = hearts_app::bot::search::last_stats() {
        // CI-safe bound verifying the 5ms cap prevents runaway search even on debug/Windows CI
        assert!(
            stats.elapsed_ms <= 250,
            "elapsed {}ms exceeds CI-safe cap window",
            stats.elapsed_ms
        );
        assert!(
            stats.scanned <= 12,
            "scanned {} exceeds branch limit",
            stats.scanned
        );
    } else {
        panic!("no hard stats recorded");
    }
}
