//! Deterministic games and duplicate-format matches between bots.
//!
//! *Duplicate format:* a test bot T plays against three copies of a baseline B. Each
//! deal seed is played four times as a full game, with T rotated through every seat, so
//! every bot gets the same cards. The headline number is T's points per round minus the
//! field's average (negative = T is better), averaged per deal; confidence intervals
//! are over deals. The library is single-threaded and clock-free: callers that want
//! timing pass a clock function (the CLI uses `std::time::Instant`).

use crate::Bot;
use hearts_core::rng::mix_seed;
use hearts_core::{Action, Event, Game, GameRecord, Rules, Seat};
use serde::{Deserialize, Serialize};

/// Builds a bot from a seed.
pub type BotFactory<'a> = &'a (dyn Fn(u64) -> Box<dyn Bot> + Sync);

/// A monotonic clock in seconds, supplied by the caller (optional).
pub type Clock<'a> = Option<&'a dyn Fn() -> f64>;

/// The result of one full game.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameStats {
    pub seed: u64,
    /// Points awarded each round (moon scoring applied).
    pub round_points: Vec<[i32; 4]>,
    pub final_scores: [i32; 4],
    pub winners: Vec<Seat>,
    pub moons: [u32; 4],
    /// Play decisions made by each seat.
    pub moves: [u32; 4],
    /// Seconds spent deciding plays and passes, if a clock was supplied.
    pub think_secs: [f64; 4],
    /// True when the game hit the round cap before anyone reached the target.
    pub capped: bool,
    pub record: GameRecord,
}

impl GameStats {
    pub fn rounds(&self) -> usize {
        self.round_points.len()
    }

    /// Share of the win for `seat` (ties split).
    pub fn win_share(&self, seat: Seat) -> f64 {
        if self.winners.contains(&seat) {
            1.0 / self.winners.len() as f64
        } else {
            0.0
        }
    }
}

/// Plays one game to completion (or `max_rounds`) and returns its statistics.
///
/// # Panics
/// If a bot returns an illegal action: that is a bot bug.
pub fn play_game(
    rules: Rules,
    seed: u64,
    bots: &mut [Box<dyn Bot>; 4],
    clock: Clock<'_>,
    max_rounds: u32,
) -> GameStats {
    let mut g = Game::new(rules, seed);
    let mut stats = GameStats {
        seed,
        round_points: Vec::new(),
        final_scores: [0; 4],
        winners: Vec::new(),
        moons: [0; 4],
        moves: [0; 4],
        think_secs: [0.0; 4],
        capped: false,
        record: g.record(),
    };
    let now = || clock.map_or(0.0, |c| c());
    while !g.is_over() {
        if stats.round_points.len() as u32 >= max_rounds {
            stats.capped = true;
            break;
        }
        let seat = g.awaiting()[0];
        let view = g.view(seat);
        let bot = &mut bots[seat.index()];
        let t0 = now();
        let action = if view.is_my_turn() {
            stats.moves[seat.index()] += 1;
            Action::Play {
                seat,
                card: bot.choose_play(&view),
            }
        } else {
            Action::Pass {
                seat,
                cards: bot.choose_pass(&view),
            }
        };
        stats.think_secs[seat.index()] += now() - t0;
        let events = g
            .apply(action)
            .unwrap_or_else(|e| panic!("{} made an illegal move {action:?}: {e}", bot.name()));
        for e in events {
            if let Event::RoundScored(r) = e {
                stats.round_points.push(r.score.awarded);
                if let Some(m) = r.score.moon {
                    stats.moons[m.index()] += 1;
                }
            }
        }
    }
    stats.final_scores = g.scores();
    stats.winners = match g.outcome() {
        Some(o) => o.winners.clone(),
        None => {
            let low = *stats.final_scores.iter().min().expect("four scores");
            Seat::ALL
                .into_iter()
                .filter(|s| stats.final_scores[s.index()] == low)
                .collect()
        }
    };
    stats.record = g.record();
    stats
}

/// The four games of one duplicate deal; `games[i]` has the test bot in seat `i`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DealResult {
    pub seed: u64,
    pub games: Vec<GameStats>,
}

impl DealResult {
    /// Test bot's points per round minus the field average (negative = better).
    pub fn relative_points_per_round(&self) -> f64 {
        let (mut t, mut field, mut rounds) = (0.0, 0.0, 0usize);
        for (i, g) in self.games.iter().enumerate() {
            for p in &g.round_points {
                t += p[i] as f64;
                field += (p.iter().sum::<i32>() - p[i]) as f64 / 3.0;
            }
            rounds += g.rounds();
        }
        (t - field) / rounds.max(1) as f64
    }

    /// Test bot's average win share over the four games (0.25 = parity).
    pub fn win_rate(&self) -> f64 {
        let n = self.games.len().max(1) as f64;
        self.games
            .iter()
            .enumerate()
            .map(|(i, g)| g.win_share(Seat::from_index(i)))
            .sum::<f64>()
            / n
    }

    pub fn rounds(&self) -> usize {
        self.games.iter().map(GameStats::rounds).sum()
    }

    /// (test moons, field moons) over the four games.
    pub fn moons(&self) -> (u32, u32) {
        let mut t = 0;
        let mut f = 0;
        for (i, g) in self.games.iter().enumerate() {
            for (s, m) in g.moons.iter().enumerate() {
                if s == i { t += m } else { f += m }
            }
        }
        (t, f)
    }

    /// (test seconds, test moves, baseline seconds, baseline moves).
    pub fn timing(&self) -> (f64, u32, f64, u32) {
        let mut out = (0.0, 0, 0.0, 0);
        for (i, g) in self.games.iter().enumerate() {
            for s in 0..4 {
                if s == i {
                    out.0 += g.think_secs[s];
                    out.1 += g.moves[s];
                } else {
                    out.2 += g.think_secs[s];
                    out.3 += g.moves[s];
                }
            }
        }
        out
    }
}

/// Seed for the bot in `seat` for a deal (the same for every rotation).
pub fn bot_seed(deal_seed: u64, seat: usize) -> u64 {
    mix_seed(deal_seed ^ 0xB07_5EED, seat as u64 + 1)
}

/// Plays one duplicate deal: four full games with the test bot rotated through the seats.
pub fn play_duplicate(
    rules: Rules,
    deal_seed: u64,
    test: BotFactory<'_>,
    baseline: BotFactory<'_>,
    clock: Clock<'_>,
    max_rounds: u32,
) -> DealResult {
    let games = (0..4)
        .map(|t| {
            let mut bots: [Box<dyn Bot>; 4] = std::array::from_fn(|s| {
                let seed = bot_seed(deal_seed, s);
                if s == t { test(seed) } else { baseline(seed) }
            });
            play_game(rules, deal_seed, &mut bots, clock, max_rounds)
        })
        .collect();
    DealResult {
        seed: deal_seed,
        games,
    }
}

/// A mean with a 95% confidence half-width.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Stat {
    pub mean: f64,
    pub ci95: f64,
}

impl Stat {
    pub fn of(xs: &[f64]) -> Stat {
        let n = xs.len();
        if n == 0 {
            return Stat {
                mean: 0.0,
                ci95: 0.0,
            };
        }
        let mean = xs.iter().sum::<f64>() / n as f64;
        let var = if n > 1 {
            xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1) as f64
        } else {
            0.0
        };
        Stat {
            mean,
            ci95: 1.96 * (var / n as f64).sqrt(),
        }
    }
}

/// Aggregate of a duplicate benchmark.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchSummary {
    pub deals: usize,
    pub games: usize,
    pub rounds: usize,
    /// Test points per round minus field average (negative = better).
    pub relative_points: Stat,
    /// Test win rate (0.25 = parity).
    pub win_rate: Stat,
    /// Moons per 100 rounds by the test bot, and by each field bot on average.
    pub test_moons_per_100: f64,
    pub field_moons_per_100: f64,
    /// Milliseconds per decision (0 when no clock was supplied).
    pub test_ms_per_move: f64,
    pub baseline_ms_per_move: f64,
    pub capped_games: usize,
}

pub fn summarize(results: &[DealResult]) -> BenchSummary {
    let rel: Vec<f64> = results
        .iter()
        .map(DealResult::relative_points_per_round)
        .collect();
    let win: Vec<f64> = results.iter().map(DealResult::win_rate).collect();
    let rounds: usize = results.iter().map(DealResult::rounds).sum();
    let (mut tm, mut fm) = (0u32, 0u32);
    let mut timing = (0.0, 0u32, 0.0, 0u32);
    for r in results {
        let (a, b) = r.moons();
        tm += a;
        fm += b;
        let t = r.timing();
        timing.0 += t.0;
        timing.1 += t.1;
        timing.2 += t.2;
        timing.3 += t.3;
    }
    let per100 = |m: f64| {
        if rounds > 0 {
            100.0 * m / rounds as f64
        } else {
            0.0
        }
    };
    BenchSummary {
        deals: results.len(),
        games: results.iter().map(|r| r.games.len()).sum(),
        rounds,
        relative_points: Stat::of(&rel),
        win_rate: Stat::of(&win),
        test_moons_per_100: per100(tm as f64),
        field_moons_per_100: per100(fm as f64 / 3.0),
        test_ms_per_move: 1000.0 * timing.0 / timing.1.max(1) as f64,
        baseline_ms_per_move: 1000.0 * timing.2 / timing.3.max(1) as f64,
        capped_games: results
            .iter()
            .flat_map(|r| &r.games)
            .filter(|g| g.capped)
            .count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AiConfig, Difficulty, RandomBot, make_bot, make_bot_with};

    #[test]
    fn duplicate_is_deterministic_and_symmetric_for_identical_bots() {
        let f: BotFactory = &|s| Box::new(RandomBot::new(s));
        let a = play_duplicate(Rules::default(), 7, f, f, None, 200);
        let b = play_duplicate(Rules::default(), 7, f, f, None, 200);
        assert_eq!(a, b);
        assert_eq!(a.games.len(), 4);
        let s = summarize(&[a]);
        assert_eq!(s.games, 4);
        assert!(s.rounds > 0);
    }

    #[test]
    fn games_with_every_level_finish() {
        let n: BotFactory = &|s| make_bot_with(&AiConfig::Heuristic(Default::default()), s);
        let e: BotFactory = &|s| make_bot(Difficulty::Easy, s);
        let r = play_duplicate(Rules::default(), 3, e, n, None, 200);
        for g in &r.games {
            assert!(g.final_scores.iter().any(|&x| x >= 100));
            let replay = Game::from_record(&g.record).unwrap();
            assert!(replay.is_over());
        }
    }
}
