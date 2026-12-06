//! Game loop and duplicate-format evaluation.
//!
//! Duplicate format: every deal seed is played as four full games with the test bot
//! rotated through all four seats against three copies of the field bot, so card luck
//! cancels out. Per seed we compute the test bot's points per round minus the field's
//! points per round (negative = better) and its win share; means and 95% confidence
//! intervals are taken over seeds (seeds are independent).

use hearts_ai::Bot;
use hearts_core::{Action, Event, Game, Rules, Seat, rng::mix_seed};
use std::time::Instant;

/// Creates a bot from a seed.
pub type Factory = dyn Fn(u64) -> Box<dyn Bot> + Sync;

/// What happened in one full game.
#[derive(Debug, Clone, Default)]
pub struct GameResult {
    pub scores: [i32; 4],
    pub rounds: u32,
    pub winners: Vec<Seat>,
    pub moons: [u32; 4],
    pub plays: [u64; 4],
    pub think_ns: [u64; 4],
}

/// Plays one full game. `bots[i]` sits in seat `i`.
pub fn play_game(bots: &mut [Box<dyn Bot>], rules: Rules, seed: u64) -> GameResult {
    let mut g = Game::new(rules, seed);
    let mut res = GameResult::default();
    while !g.is_over() {
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        let bot = &mut bots[seat.index()];
        let t = Instant::now();
        let action = if v.is_my_turn() {
            let card = bot.choose_play(&v);
            res.plays[seat.index()] += 1;
            Action::Play { seat, card }
        } else {
            Action::Pass {
                seat,
                cards: bot.choose_pass(&v),
            }
        };
        res.think_ns[seat.index()] += t.elapsed().as_nanos() as u64;
        for e in g.apply(action).expect("bots must play legally") {
            if let Event::RoundScored(r) = e {
                res.rounds += 1;
                if let Some(m) = r.score.moon {
                    res.moons[m.index()] += 1;
                }
            }
        }
    }
    let out = g.outcome().expect("game over");
    res.scores = out.scores;
    res.winners = out.winners.clone();
    res
}

/// Per-seed duplicate result (four games).
#[derive(Debug, Clone, Default)]
pub struct SeedResult {
    /// Test points/round minus field points/round.
    pub delta: f64,
    pub test_ppr: f64,
    pub field_ppr: f64,
    /// Mean win share of the test bot over the four games (ties split).
    pub win: f64,
    pub moons: u32,
    pub rounds: u32,
    pub plays: u64,
    pub think_ns: u64,
}

/// Plays one seed in duplicate format.
pub fn duplicate_seed(test: &Factory, field: &Factory, rules: Rules, seed: u64) -> SeedResult {
    let mut test_pts = 0i64;
    let mut field_pts = 0i64;
    let mut rounds = 0u32;
    let mut r = SeedResult::default();
    for k in 0..4 {
        let mut bots: Vec<Box<dyn Bot>> = (0..4)
            .map(|s| {
                let bseed = mix_seed(seed, (k * 4 + s) as u64 + 1);
                if s == k { test(bseed) } else { field(bseed) }
            })
            .collect();
        let g = play_game(&mut bots, rules, seed);
        rounds += g.rounds;
        for (s, &pts) in g.scores.iter().enumerate() {
            if s == k {
                test_pts += pts as i64;
            } else {
                field_pts += pts as i64;
            }
        }
        let me = Seat::from_index(k);
        if g.winners.contains(&me) {
            r.win += 1.0 / g.winners.len() as f64 / 4.0;
        }
        r.moons += g.moons[k];
        r.plays += g.plays[k];
        r.think_ns += g.think_ns[k];
    }
    r.rounds = rounds;
    r.test_ppr = test_pts as f64 / rounds as f64;
    r.field_ppr = field_pts as f64 / (3.0 * rounds as f64);
    r.delta = r.test_ppr - r.field_ppr;
    r
}

/// Mean and 95% CI half-width.
pub fn mean_ci(xs: &[f64]) -> (f64, f64) {
    let n = xs.len() as f64;
    if xs.is_empty() {
        return (0.0, 0.0);
    }
    let m = xs.iter().sum::<f64>() / n;
    if xs.len() < 2 {
        return (m, f64::NAN);
    }
    let var = xs.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (n - 1.0);
    (m, 1.96 * (var / n).sqrt())
}

/// Summary of a duplicate evaluation.
#[derive(Debug, Clone)]
pub struct Report {
    pub seeds: usize,
    pub delta: (f64, f64),
    pub win: (f64, f64),
    pub test_ppr: f64,
    pub field_ppr: f64,
    pub moons_per_100_rounds: f64,
    pub ms_per_move: f64,
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "seeds={} games={} | delta ppr {:+.3} ± {:.3} | win {:.1}% ± {:.1} | test ppr {:.3} field ppr {:.3} | moons/100r {:.2} | {:.3} ms/move",
            self.seeds,
            self.seeds * 4,
            self.delta.0,
            self.delta.1,
            self.win.0 * 100.0,
            self.win.1 * 100.0,
            self.test_ppr,
            self.field_ppr,
            self.moons_per_100_rounds,
            self.ms_per_move
        )
    }
}

/// Runs a duplicate evaluation over `count` seeds starting at `start`, on `threads`
/// threads (results are identical for any thread count).
pub fn duplicate(
    test: &Factory,
    field: &Factory,
    rules: Rules,
    start: u64,
    count: usize,
    threads: usize,
) -> Report {
    let threads = threads.clamp(1, count.max(1));
    let mut results: Vec<SeedResult> = vec![SeedResult::default(); count];
    std::thread::scope(|scope| {
        for (t, chunk) in results.chunks_mut(count.div_ceil(threads)).enumerate() {
            let base = t * count.div_ceil(threads);
            scope.spawn(move || {
                for (i, slot) in chunk.iter_mut().enumerate() {
                    *slot = duplicate_seed(test, field, rules, start + (base + i) as u64);
                }
            });
        }
    });
    let deltas: Vec<f64> = results.iter().map(|r| r.delta).collect();
    let wins: Vec<f64> = results.iter().map(|r| r.win).collect();
    let rounds: u64 = results.iter().map(|r| r.rounds as u64).sum();
    let plays: u64 = results.iter().map(|r| r.plays).sum();
    let ns: u64 = results.iter().map(|r| r.think_ns).sum();
    let test_ppr = results.iter().map(|r| r.test_ppr).sum::<f64>() / count as f64;
    let field_ppr = results.iter().map(|r| r.field_ppr).sum::<f64>() / count as f64;
    Report {
        seeds: count,
        delta: mean_ci(&deltas),
        win: mean_ci(&wins),
        test_ppr,
        field_ppr,
        moons_per_100_rounds: results.iter().map(|r| r.moons as f64).sum::<f64>() * 100.0
            / rounds.max(1) as f64,
        ms_per_move: ns as f64 / 1e6 / plays.max(1) as f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_ai::RandomBot;

    #[test]
    fn self_play_is_near_zero_and_deterministic() {
        let f: &Factory = &|s| Box::new(RandomBot::new(s));
        let a = duplicate(f, f, Rules::default(), 1, 6, 2);
        let b = duplicate(f, f, Rules::default(), 1, 6, 1);
        assert_eq!(a.delta, b.delta);
        assert!(a.delta.0.abs() < 5.0);
        assert!(a.win.0 > 0.0 && a.win.0 < 1.0);
    }

    #[test]
    fn mean_ci_basic() {
        let (m, ci) = mean_ci(&[1.0, 2.0, 3.0]);
        assert_eq!(m, 2.0);
        assert!((ci - 1.96 / 3f64.sqrt()).abs() < 1e-9);
    }
}
