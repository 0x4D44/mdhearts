use crate::bot::UnseenTracker;
use crate::bot::search::Stats as SearchStats;
use hearts_core::model::player::PlayerPosition;
use parking_lot::RwLock;
use serde::Serialize;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use web_time::{SystemTime, UNIX_EPOCH};

static HARD_SINK: OnceLock<TelemetrySink> = OnceLock::new();
static EXPORT_COUNTER: AtomicU64 = AtomicU64::new(1);

const DEFAULT_RECORD_CAPACITY: usize = 512;

#[derive(Debug)]
pub struct TelemetrySink {
    record_capacity: usize,
    file_retention: usize,
    records: RwLock<Vec<HardTelemetryRecord>>,
    decision_counter: AtomicU64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardTelemetryRecord {
    pub timestamp_ms: u128,
    pub decision_index: u64,
    pub seat: String,
    pub belief_entropy: [f32; 4],
    pub belief_cache_size: usize,
    pub belief_cache_capacity: usize,
    pub belief_cache_hits: usize,
    pub belief_cache_misses: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub difficulty: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub think_limit_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timed_out: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_stats: Option<SearchTelemetrySnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller_bias_delta: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchTelemetrySnapshot {
    pub scanned: usize,
    pub scanned_phase_a: usize,
    pub scanned_phase_b: usize,
    pub scanned_phase_c: usize,
    pub tier: Option<String>,
    pub utilization: Option<u8>,
    pub phaseb_topk: Option<u32>,
    pub next_probe_m: Option<u32>,
    pub ab_margin: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation_scale_permil: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth2_samples: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mix_hint_bias: Option<MixHintBiasSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controller_bias_delta: Option<i32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MixHintBiasSnapshot {
    pub snnh_feed_bonus_hits: u32,
    pub snnh_capture_guard_hits: u32,
    pub shsh_feed_bonus_hits: u32,
    pub shsh_capture_guard_hits: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardTelemetrySummary {
    pub record_count: usize,
    pub avg_entropy: f32,
    pub cache_hit_rate: f32,
}

/// Bundles post-decision telemetry data to reduce function parameter counts.
pub struct PostDecisionData<'a> {
    pub think_limit_ms: Option<u32>,
    pub elapsed_ms: u32,
    pub timed_out: bool,
    pub fallback: Option<&'a str>,
    pub search_stats: Option<SearchTelemetrySnapshot>,
    pub controller_bias_delta: Option<i32>,
}

impl TelemetrySink {
    #[allow(dead_code)]
    pub fn new(record_capacity: usize) -> Self {
        Self::with_limits(record_capacity, record_capacity)
    }

    pub fn with_limits(record_capacity: usize, file_retention: usize) -> Self {
        Self {
            record_capacity: record_capacity.max(1),
            file_retention: file_retention.max(1),
            records: RwLock::new(Vec::new()),
            decision_counter: AtomicU64::new(1),
        }
    }

    pub fn next_decision_index(&self) -> u64 {
        self.decision_counter.fetch_add(1, Ordering::Relaxed)
    }

    pub fn push(&self, record: HardTelemetryRecord) {
        let mut records = self.records.write();
        records.push(record);
        if records.len() > self.record_capacity {
            let overflow = records.len() - self.record_capacity;
            records.drain(0..overflow);
        }
    }

    pub fn snapshot(&self) -> Vec<HardTelemetryRecord> {
        self.records.read().clone()
    }

    pub fn clear(&self) {
        self.records.write().clear();
        self.decision_counter.store(1, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn summarize(&self) -> HardTelemetrySummary {
        HardTelemetrySummary::from_records(&self.snapshot())
    }

    pub fn export_ndjson(
        &self,
        destination: Option<PathBuf>,
    ) -> io::Result<(PathBuf, HardTelemetrySummary)> {
        let records = self.snapshot();
        let summary = HardTelemetrySummary::from_records(&records);
        let is_managed_destination = destination.is_none();
        let target = resolve_destination(destination)?;
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        {
            let mut file = File::create(&target)?;
            for record in &records {
                let json = serde_json::to_string(record).map_err(io::Error::other)?;
                writeln!(file, "{json}")?;
            }
        }
        if is_managed_destination
            && let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            enforce_retention(parent, self.file_retention)?;
        }
        Ok((target, summary))
    }
}

impl HardTelemetryRecord {
    pub fn from_tracker(
        seat: PlayerPosition,
        tracker: &UnseenTracker,
        difficulty: Option<crate::bot::BotDifficulty>,
        phase: Option<&str>,
    ) -> Self {
        let decision_index = hard::next_decision_index();
        Self::from_tracker_with_index(decision_index, seat, tracker, difficulty, phase)
    }

    fn from_tracker_with_index(
        decision_index: u64,
        seat: PlayerPosition,
        tracker: &UnseenTracker,
        difficulty: Option<crate::bot::BotDifficulty>,
        phase: Option<&str>,
    ) -> Self {
        let timestamp_ms = now_millis();
        let entropy = tracker.belief_entropy();
        let metrics = tracker.belief_cache_metrics();
        HardTelemetryRecord {
            timestamp_ms,
            decision_index,
            seat: seat.to_string(),
            belief_entropy: entropy,
            belief_cache_size: metrics.size,
            belief_cache_capacity: metrics.capacity,
            belief_cache_hits: metrics.hits,
            belief_cache_misses: metrics.misses,
            difficulty: difficulty.map(|d| format!("{:?}", d)),
            phase: phase.map(|p| p.to_string()),
            think_limit_ms: None,
            elapsed_ms: None,
            timed_out: None,
            search_stats: None,
            fallback: None,
            notes: None,
            controller_bias_delta: None,
        }
    }
}

impl SearchTelemetrySnapshot {
    pub fn from_stats(stats: &SearchStats) -> Self {
        let tier = Some(format!("{:?}", stats.tier));
        let limits = stats.limits_in_effect;
        SearchTelemetrySnapshot {
            scanned: stats.scanned,
            scanned_phase_a: stats.scanned_phase_a,
            scanned_phase_b: stats.scanned_phase_b,
            scanned_phase_c: stats.scanned_phase_c,
            tier,
            utilization: Some(stats.utilization),
            phaseb_topk: Some(limits.phaseb_topk as u32),
            next_probe_m: Some(limits.next_probe_m as u32),
            ab_margin: Some(limits.ab_margin),
            continuation_scale_permil: Some(stats.continuation_scale_permil),
            depth2_samples: Some(stats.depth2_samples),
            mix_hint_bias: stats.mix_hint_bias.map(MixHintBiasSnapshot::from),
            controller_bias_delta: stats.controller_bias_delta,
        }
    }
}

impl From<crate::bot::play::MixHintBiasStats> for MixHintBiasSnapshot {
    fn from(stats: crate::bot::play::MixHintBiasStats) -> Self {
        Self {
            snnh_feed_bonus_hits: stats.snnh_feed_bonus_hits,
            snnh_capture_guard_hits: stats.snnh_capture_guard_hits,
            shsh_feed_bonus_hits: stats.shsh_feed_bonus_hits,
            shsh_capture_guard_hits: stats.shsh_capture_guard_hits,
        }
    }
}

impl HardTelemetrySummary {
    pub fn from_records(records: &[HardTelemetryRecord]) -> Self {
        if records.is_empty() {
            return Self {
                record_count: 0,
                avg_entropy: 0.0,
                cache_hit_rate: 0.0,
            };
        }
        let record_count = records.len();
        let mut entropy_sum = 0.0f32;
        let mut hit_total: f32 = 0.0;
        let mut miss_total: f32 = 0.0;
        let mut prev_hits: usize = 0;
        let mut prev_misses: usize = 0;
        for record in records {
            entropy_sum += record.belief_entropy.iter().copied().sum::<f32>() / 4.0;
            let (delta_hits, delta_misses) = if record.belief_cache_hits >= prev_hits
                && record.belief_cache_misses >= prev_misses
            {
                (
                    record.belief_cache_hits - prev_hits,
                    record.belief_cache_misses - prev_misses,
                )
            } else {
                // Tracker counters reset between rounds or sessions.
                (record.belief_cache_hits, record.belief_cache_misses)
            };
            hit_total += delta_hits as f32;
            miss_total += delta_misses as f32;
            prev_hits = record.belief_cache_hits;
            prev_misses = record.belief_cache_misses;
        }
        let avg_entropy = entropy_sum / record_count as f32;
        let cache_hit_rate = if (hit_total + miss_total) > f32::EPSILON {
            hit_total / (hit_total + miss_total)
        } else {
            0.0
        };
        Self {
            record_count,
            avg_entropy,
            cache_hit_rate,
        }
    }
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn resolve_destination(destination: Option<PathBuf>) -> io::Result<PathBuf> {
    match destination {
        Some(path) => {
            if path.is_dir() {
                Ok(path.join(default_filename()))
            } else if path.is_file() || path.extension().is_some() {
                Ok(path)
            } else {
                let dir = path;
                Ok(dir.join(default_filename()))
            }
        }
        None => {
            let dir = default_output_dir();
            Ok(dir.join(default_filename()))
        }
    }
}

fn default_output_dir() -> PathBuf {
    PathBuf::from("designs").join("tuning").join("telemetry")
}

fn default_filename() -> String {
    let seq = EXPORT_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("hard_{}_{seq}.ndjson", now_millis())
}

fn is_managed_telemetry_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("hard_"))
        .and_then(|rest| rest.strip_suffix(".ndjson"))
        .is_some_and(|stem| !stem.is_empty())
}

fn enforce_retention(dir: &Path, retention: usize) -> io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?
        .filter_map(|entry| {
            entry.ok().and_then(|e| {
                let path = e.path();
                if path.is_file() && is_managed_telemetry_file(&path) {
                    e.metadata()
                        .ok()
                        .and_then(|meta| meta.modified().ok())
                        .map(|modified| (modified, path))
                } else {
                    None
                }
            })
        })
        .collect();
    if entries.len() <= retention {
        return Ok(());
    }
    entries.sort_by_key(|a| a.0);
    let excess = entries.len().saturating_sub(retention);
    if excess == 0 {
        return Ok(());
    }
    for (_, path) in entries.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
    Ok(())
}

pub mod hard {
    pub use super::SearchTelemetrySnapshot;
    use super::*;
    use std::cell::RefCell;
    use std::sync::Arc;

    thread_local! {
        static THREAD_LOCAL_SINK: RefCell<Option<Arc<TelemetrySink>>> = const { RefCell::new(None) };
    }

    pub fn sink() -> &'static TelemetrySink {
        HARD_SINK.get_or_init(|| {
            TelemetrySink::with_limits(default_record_capacity(), default_retention())
        })
    }

    fn default_retention() -> usize {
        std::env::var("MDH_HARD_TELEMETRY_KEEP")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(20)
    }

    fn default_record_capacity() -> usize {
        std::env::var("MDH_HARD_TELEMETRY_MAX_RECORDS")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_RECORD_CAPACITY)
    }

    fn with_active_sink<R>(f: impl FnOnce(&TelemetrySink) -> R) -> R {
        THREAD_LOCAL_SINK.with(|cell| {
            if let Some(ref sink) = *cell.borrow() {
                f(sink)
            } else {
                f(sink())
            }
        })
    }

    pub(super) fn next_decision_index() -> u64 {
        with_active_sink(|sink| sink.next_decision_index())
    }

    pub fn reset() {
        with_active_sink(|sink| sink.clear());
    }

    pub fn record_pre_decision(
        seat: PlayerPosition,
        tracker: &UnseenTracker,
        difficulty: crate::bot::BotDifficulty,
    ) {
        with_active_sink(|sink| {
            let record = HardTelemetryRecord::from_tracker_with_index(
                sink.next_decision_index(),
                seat,
                tracker,
                Some(difficulty),
                Some("pre"),
            );
            sink.push(record);
        });
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn record_post_decision(
        seat: PlayerPosition,
        tracker: &UnseenTracker,
        difficulty: crate::bot::BotDifficulty,
        data: PostDecisionData<'_>,
    ) {
        with_active_sink(|sink| {
            let mut record = HardTelemetryRecord::from_tracker_with_index(
                sink.next_decision_index(),
                seat,
                tracker,
                Some(difficulty),
                Some("post"),
            );
            record.think_limit_ms = data.think_limit_ms;
            record.elapsed_ms = Some(data.elapsed_ms);
            record.timed_out = Some(data.timed_out);
            record.fallback = data.fallback.map(|f| f.to_string());
            record.search_stats = data.search_stats;
            record.controller_bias_delta = data.controller_bias_delta;
            sink.push(record);
        });
    }

    pub fn export(destination: Option<PathBuf>) -> io::Result<(PathBuf, HardTelemetrySummary)> {
        with_active_sink(|sink| sink.export_ndjson(destination))
    }

    #[allow(dead_code)]
    pub fn summary() -> HardTelemetrySummary {
        with_active_sink(|sink| sink.summarize())
    }

    pub fn new_scoped_sink() -> Arc<TelemetrySink> {
        Arc::new(TelemetrySink::with_limits(
            default_record_capacity(),
            default_retention(),
        ))
    }

    pub fn with_scoped_sink<F, R>(sink: Arc<TelemetrySink>, f: F) -> R
    where
        F: FnOnce() -> R,
    {
        struct SinkGuard;
        impl Drop for SinkGuard {
            fn drop(&mut self) {
                THREAD_LOCAL_SINK.with(|cell| {
                    let _ = cell.borrow_mut().take();
                });
            }
        }

        THREAD_LOCAL_SINK.with(|cell| {
            assert!(
                cell.borrow().is_none(),
                "nested telemetry capture not supported"
            );
            *cell.borrow_mut() = Some(sink);
        });
        let guard = SinkGuard;
        let result = f();
        drop(guard);
        result
    }

    #[cfg(test)]
    pub fn capture_for_test<F, R>(f: F) -> (R, Vec<HardTelemetryRecord>)
    where
        F: FnOnce() -> R,
    {
        let sink = new_scoped_sink();
        let result = with_scoped_sink(Arc::clone(&sink), f);
        (result, sink.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_handles_empty_records() {
        let summary = HardTelemetrySummary::from_records(&[]);
        assert_eq!(summary.record_count, 0);
        assert_eq!(summary.avg_entropy, 0.0);
        assert_eq!(summary.cache_hit_rate, 0.0);
    }

    #[test]
    fn summary_accumulates_entropy_and_hits() {
        let records = vec![
            HardTelemetryRecord {
                timestamp_ms: 1,
                decision_index: 1,
                seat: "North".to_string(),
                belief_entropy: [1.0, 1.0, 1.0, 1.0],
                belief_cache_size: 2,
                belief_cache_capacity: 4,
                belief_cache_hits: 2,
                belief_cache_misses: 1,
                difficulty: None,
                phase: None,
                think_limit_ms: None,
                elapsed_ms: None,
                timed_out: None,
                search_stats: None,
                fallback: None,
                notes: None,
                controller_bias_delta: None,
            },
            HardTelemetryRecord {
                timestamp_ms: 2,
                decision_index: 2,
                seat: "East".to_string(),
                belief_entropy: [0.5, 0.5, 0.5, 0.5],
                belief_cache_size: 3,
                belief_cache_capacity: 4,
                belief_cache_hits: 1,
                belief_cache_misses: 0,
                difficulty: None,
                phase: None,
                think_limit_ms: None,
                elapsed_ms: None,
                timed_out: None,
                search_stats: None,
                fallback: None,
                notes: None,
                controller_bias_delta: None,
            },
        ];
        let summary = HardTelemetrySummary::from_records(&records);
        assert_eq!(summary.record_count, 2);
        assert!((summary.avg_entropy - 0.75).abs() < 1e-6);
        assert!((summary.cache_hit_rate - (3.0 / 4.0)).abs() < 1e-6);
    }

    #[test]
    fn summary_uses_deltas_for_cumulative_cache_counters() {
        let make = |idx: u64, hits: usize, misses: usize| HardTelemetryRecord {
            timestamp_ms: idx as u128,
            decision_index: idx,
            seat: "North".to_string(),
            belief_entropy: [0.5; 4],
            belief_cache_size: 2,
            belief_cache_capacity: 4,
            belief_cache_hits: hits,
            belief_cache_misses: misses,
            difficulty: None,
            phase: None,
            think_limit_ms: None,
            elapsed_ms: None,
            timed_out: None,
            search_stats: None,
            fallback: None,
            notes: None,
            controller_bias_delta: None,
        };
        // Cumulative within a single round: final counters are 3 hits, 1 miss -> 0.75.
        let records = vec![make(1, 0, 1), make(2, 1, 1), make(3, 3, 1)];
        let summary = HardTelemetrySummary::from_records(&records);
        assert!((summary.cache_hit_rate - 0.75).abs() < 1e-6);
    }

    #[test]
    fn default_filename_is_unique_across_sub_ms_calls() {
        let a = default_filename();
        let b = default_filename();
        assert_ne!(a, b);
        assert!(is_managed_telemetry_file(Path::new(&a)));
        assert!(is_managed_telemetry_file(Path::new(&b)));
    }

    #[test]
    fn telemetry_sink_enforces_retention_on_push() {
        let sink = TelemetrySink::new(2);
        let make_record = |idx: u64| HardTelemetryRecord {
            timestamp_ms: idx as u128,
            decision_index: idx,
            seat: "North".to_string(),
            belief_entropy: [0.0; 4],
            belief_cache_size: 0,
            belief_cache_capacity: 0,
            belief_cache_hits: 0,
            belief_cache_misses: 0,
            difficulty: None,
            phase: None,
            think_limit_ms: None,
            elapsed_ms: None,
            timed_out: None,
            fallback: None,
            search_stats: None,
            notes: None,
            controller_bias_delta: None,
        };
        sink.push(make_record(1));
        sink.push(make_record(2));
        sink.push(make_record(3));
        let snapshot = sink.snapshot();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].decision_index, 2);
        assert_eq!(snapshot[1].decision_index, 3);
    }

    #[test]
    fn test_capture_helper_isolates_records() {
        use crate::bot::{BotDifficulty, UnseenTracker};

        // This test ensures the thread-local capture works
        let (_, records) = hard::capture_for_test(|| {
            let tracker = UnseenTracker::new();
            hard::record_pre_decision(PlayerPosition::North, &tracker, BotDifficulty::FutureHard);
        });

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].seat, "North");

        // Verify the global sink was NOT touched (this is harder to verify without resetting global,
        // but we assume isolation if capture worked)
    }

    #[test]
    fn test_export_and_retention() {
        let temp_dir = std::env::temp_dir().join("mdhearts_telemetry_test");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let sink = TelemetrySink::with_limits(DEFAULT_RECORD_CAPACITY, 3);
        let make_record = |idx: u64| HardTelemetryRecord {
            timestamp_ms: idx as u128,
            decision_index: idx,
            seat: "West".to_string(),
            belief_entropy: [0.0; 4],
            belief_cache_size: 0,
            belief_cache_capacity: 0,
            belief_cache_hits: 0,
            belief_cache_misses: 0,
            difficulty: None,
            phase: None,
            think_limit_ms: None,
            elapsed_ms: None,
            timed_out: None,
            fallback: None,
            search_stats: None,
            notes: None,
            controller_bias_delta: None,
        };
        // Pushing a full round's worth of records (~104) must not be evicted by file_retention=3.
        for i in 1..=120 {
            sink.push(make_record(i));
        }
        assert_eq!(sink.snapshot().len(), 120);

        // User files and arbitrary --out exports must never be deleted.
        let user_file = temp_dir.join("notes.txt");
        let other_ndjson = temp_dir.join("custom_export.ndjson");
        File::create(&user_file).unwrap();
        File::create(&other_ndjson).unwrap();

        for i in 1..=6 {
            let p = temp_dir.join(format!("hard_{i}.ndjson"));
            File::create(&p).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Exporting to an explicit --out path must NOT run retention on that directory.
        let explicit_out = temp_dir.join("explicit.ndjson");
        let _ = sink.export_ndjson(Some(explicit_out.clone())).unwrap();
        assert!(explicit_out.exists());
        assert!(user_file.exists());
        assert!(other_ndjson.exists());
        let managed_before = fs::read_dir(&temp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| is_managed_telemetry_file(&e.path()))
            .count();
        assert_eq!(managed_before, 6);

        // Direct enforce_retention trims only hard_*.ndjson files and leaves all others intact.
        enforce_retention(&temp_dir, 3).unwrap();
        assert!(user_file.exists(), "user file must never be deleted");
        assert!(
            other_ndjson.exists(),
            "non-hard_*.ndjson file must never be deleted"
        );
        assert!(
            explicit_out.exists(),
            "explicit export file must never be deleted"
        );
        let managed_after = fs::read_dir(&temp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| is_managed_telemetry_file(&e.path()))
            .count();
        assert_eq!(managed_after, 3);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn resolve_destination_preserves_existing_extensionless_file_and_capture_recovers_from_panic() {
        let temp_dir = std::env::temp_dir().join("mdhearts_telemetry_extless_test");
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();
        let extless_file = temp_dir.join("telemetry_out");
        File::create(&extless_file).unwrap();

        let resolved = resolve_destination(Some(extless_file.clone())).unwrap();
        assert_eq!(resolved, extless_file);
        let _ = fs::remove_dir_all(&temp_dir);

        // Panic inside capture_for_test must not poison THREAD_LOCAL_SINK for later calls.
        let panicked = std::panic::catch_unwind(|| {
            hard::capture_for_test(|| -> () {
                panic!("simulated panic inside telemetry capture");
            });
        });
        assert!(panicked.is_err());

        let (_, records) = hard::capture_for_test(|| {
            let tracker = UnseenTracker::new();
            hard::record_pre_decision(
                PlayerPosition::North,
                &tracker,
                crate::bot::BotDifficulty::FutureHard,
            );
        });
        assert_eq!(records.len(), 1);
    }

    #[test]
    fn with_scoped_sink_isolates_worker_thread_records() {
        use std::sync::Arc;
        let sink = hard::new_scoped_sink();
        let worker_sink = Arc::clone(&sink);
        std::thread::spawn(move || {
            hard::with_scoped_sink(worker_sink, || {
                let tracker = UnseenTracker::new();
                hard::record_pre_decision(
                    PlayerPosition::East,
                    &tracker,
                    crate::bot::BotDifficulty::SearchLookahead,
                );
            });
        })
        .join()
        .expect("join worker thread");

        let records = sink.snapshot();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].seat, "East");
    }

    #[test]
    fn scoped_sink_reset_does_not_mutate_other_sink_counters() {
        use std::sync::Arc;
        let sink_a = hard::new_scoped_sink();
        let sink_b = hard::new_scoped_sink();

        hard::with_scoped_sink(Arc::clone(&sink_a), || {
            let tracker = UnseenTracker::new();
            hard::record_pre_decision(
                PlayerPosition::North,
                &tracker,
                crate::bot::BotDifficulty::FutureHard,
            );
            hard::record_pre_decision(
                PlayerPosition::East,
                &tracker,
                crate::bot::BotDifficulty::FutureHard,
            );
        });

        hard::with_scoped_sink(Arc::clone(&sink_b), || {
            let tracker = UnseenTracker::new();
            hard::record_pre_decision(
                PlayerPosition::South,
                &tracker,
                crate::bot::BotDifficulty::FutureHard,
            );
            hard::reset();
            hard::record_pre_decision(
                PlayerPosition::West,
                &tracker,
                crate::bot::BotDifficulty::FutureHard,
            );
        });

        hard::with_scoped_sink(Arc::clone(&sink_a), || {
            let tracker = UnseenTracker::new();
            hard::record_pre_decision(
                PlayerPosition::South,
                &tracker,
                crate::bot::BotDifficulty::FutureHard,
            );
        });

        let a_indices: Vec<u64> = sink_a.snapshot().iter().map(|r| r.decision_index).collect();
        let b_indices: Vec<u64> = sink_b.snapshot().iter().map(|r| r.decision_index).collect();
        assert_eq!(a_indices, vec![1, 2, 3]);
        assert_eq!(b_indices, vec![1]);
    }
}
