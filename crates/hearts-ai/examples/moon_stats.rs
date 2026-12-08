//! Moon-play statistics of a test bot against a field of three bots, duplicate format.
//!
//! ```text
//! cargo run --release -p hearts-ai --example moon_stats -- TEST FIELD DEALS SEED
//! ```
//! `TEST` and `FIELD` are `easy`, `medium`, `normal`, `hard` or inline `AiConfig` JSON.
//! For every round it records whether the test bot chose a moon plan ("attempt"), who
//! shot, and the points it took, then prints totals: attempts and their outcomes,
//! opponent moons, and opponent moon threats (one seat holding every point, at least 10,
//! after some trick) with how they ended. Per-deal results go to stderr.

use hearts_ai::{AiConfig, Bot, Difficulty, HeuristicConfig, make_bot_with};
use hearts_core::{Action, Event, Game, Rules, Seat, rng::mix_seed};

fn parse(spec: &str) -> AiConfig {
    match spec {
        "easy" => AiConfig::for_difficulty(Difficulty::Easy),
        "medium" => AiConfig::Network,
        "normal" => AiConfig::Heuristic(HeuristicConfig::default()),
        "hard" => AiConfig::for_difficulty(Difficulty::Hard),
        json => serde_json::from_str(json).expect("bad AiConfig JSON"),
    }
}

#[derive(Debug, Default)]
struct Totals {
    rounds: u32,
    games: u32,
    wins: f64,
    test_points: i64,
    field_points: i64,
    attempts: u32,
    attempt_moons: u32,
    attempt_fail_points: i64,
    attempt_fail_awarded_rel: f64,
    moons_test: u32,
    moons_test_unplanned: u32,
    moons_opp: u32,
    opp_threats: u32,
    opp_threat_moons: u32,
    threat_blocked_by_test: u32,
    threat_blocked_by_other: u32,
    threat_test_points: i64,
    test_awarded_on_opp_moon: i64,
    late_blocks: u32,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let test = parse(args.get(1).map_or("hard", |s| s.as_str()));
    let field = parse(args.get(2).map_or("medium", |s| s.as_str()));
    let deals: u64 = args.get(3).map_or(20, |s| s.parse().unwrap());
    let seed0: u64 = args.get(4).map_or(1000, |s| s.parse().unwrap());
    let mut t = Totals::default();
    for d in 0..deals {
        let seed = seed0 + d;
        let before = (t.wins, t.test_points, t.field_points, t.rounds);
        for ts in 0..4usize {
            let mut bots: Vec<Box<dyn Bot>> = (0..4)
                .map(|s| {
                    let cfg = if s == ts { &test } else { &field };
                    make_bot_with(cfg, mix_seed(seed, s as u64 + 1))
                })
                .collect();
            play(&mut bots, ts, seed, &mut t);
        }
        // Per-deal line on stderr for paired comparisons: seed, win share (of 4 games),
        // test points per round minus field points per round.
        let rounds = (t.rounds - before.3) as f64;
        let tp = (t.test_points - before.1) as f64 / rounds;
        let fp = (t.field_points - before.2) as f64 / (3.0 * rounds);
        eprintln!("{seed} {:.4} {:.4}", (t.wins - before.0) / 4.0, tp - fp);
    }
    let r = t.rounds as f64;
    println!(
        "games {} rounds {} win {:.1}% | pts/round test {:.2} field {:.2}",
        t.games,
        t.rounds,
        100.0 * t.wins / t.games as f64,
        t.test_points as f64 / r,
        t.field_points as f64 / (3.0 * r)
    );
    println!(
        "test moons {} ({:.1}/100 rounds; {} without a plan) | attempts {} ({:.1}/100), {} succeeded, failed attempts took {:.1} pts avg, awarded-rel {:.1}",
        t.moons_test,
        100.0 * t.moons_test as f64 / r,
        t.moons_test_unplanned,
        t.attempts,
        100.0 * t.attempts as f64 / r,
        t.attempt_moons,
        t.attempt_fail_points as f64 / (t.attempts - t.attempt_moons).max(1) as f64,
        t.attempt_fail_awarded_rel / (t.attempts - t.attempt_moons).max(1) as f64,
    );
    println!(
        "opp moons {} ({:.1}/100 rounds) | opp threats {} -> {} moons, blocked by test {}, by other {}; test took {:.1} pts avg in threat rounds; late blocks (test took last point(s)) {}",
        t.moons_opp,
        100.0 * t.moons_opp as f64 / r,
        t.opp_threats,
        t.opp_threat_moons,
        t.threat_blocked_by_test,
        t.threat_blocked_by_other,
        t.threat_test_points as f64 / t.opp_threats.max(1) as f64,
        t.late_blocks,
    );
}

fn play(bots: &mut [Box<dyn Bot>], ts: usize, seed: u64, t: &mut Totals) {
    let mut g = Game::new(Rules::default(), seed);
    let mut attempted = false;
    // Opponent holding every point (>= 10) after some trick this round.
    let mut threat: Option<usize> = None;
    let mut tricks_seen = 0usize;
    while !g.is_over() {
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        let action = if v.is_my_turn() {
            let d = bots[seat.index()].decide_play(&v);
            if seat.index() == ts && d.reason.as_deref() == Some("shooting the moon") {
                attempted = true;
            }
            Action::Play { seat, card: d.card }
        } else {
            Action::Pass {
                seat,
                cards: bots[seat.index()].choose_pass(&v),
            }
        };
        let events = g.apply(action).expect("legal");
        let done = g.round().completed_tricks();
        if done.len() != tricks_seen && !done.is_empty() {
            tricks_seen = done.len();
            let mut pts = [0i32; 4];
            for tr in done {
                if let Some(w) = tr.winner() {
                    pts[w.index()] += tr.penalty() as i32;
                }
            }
            let holders: Vec<usize> = (0..4).filter(|&s| pts[s] > 0).collect();
            if threat.is_none() && holders.len() == 1 && holders[0] != ts && pts[holders[0]] >= 10 {
                threat = Some(holders[0]);
            }
        }
        for e in events {
            if let Event::RoundScored(r) = e {
                let s = &r.score;
                t.rounds += 1;
                t.test_points += s.awarded[ts] as i64;
                t.field_points += (0..4)
                    .filter(|&x| x != ts)
                    .map(|x| s.awarded[x] as i64)
                    .sum::<i64>();
                let moon = s.moon.map(Seat::index);
                if moon == Some(ts) {
                    t.moons_test += 1;
                    if !attempted {
                        t.moons_test_unplanned += 1;
                    }
                } else if moon.is_some() {
                    t.moons_opp += 1;
                    t.test_awarded_on_opp_moon += s.awarded[ts] as i64;
                }
                if attempted {
                    t.attempts += 1;
                    if moon == Some(ts) {
                        t.attempt_moons += 1;
                    } else {
                        t.attempt_fail_points += s.taken[ts] as i64;
                        let others: f64 = (0..4)
                            .filter(|&x| x != ts)
                            .map(|x| s.awarded[x] as f64)
                            .sum::<f64>()
                            / 3.0;
                        t.attempt_fail_awarded_rel += s.awarded[ts] as f64 - others;
                    }
                }
                if let Some(o) = threat {
                    t.opp_threats += 1;
                    t.threat_test_points += s.taken[ts] as i64;
                    if moon == Some(o) {
                        t.opp_threat_moons += 1;
                    } else if s.taken[ts] > 0 {
                        t.threat_blocked_by_test += 1;
                        if s.taken[o] >= 20 {
                            t.late_blocks += 1;
                        }
                    } else {
                        t.threat_blocked_by_other += 1;
                    }
                }
                attempted = false;
                threat = None;
                tricks_seen = 0;
            }
        }
    }
    t.games += 1;
    if let Some(o) = g.outcome()
        && o.winners.iter().any(|w| w.index() == ts)
    {
        t.wins += 1.0 / o.winners.len() as f64;
    }
}
