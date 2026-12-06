//! Exact solver for the last few tricks of a determinized world.
//!
//! Hearts has four self-interested players, so the solver uses max-n: at every node the
//! player to move picks the move that maximizes *its own* utility, and the node's value
//! is that child's whole utility vector. (Two-player alpha-beta is unsound here.) Cards
//! that are adjacent in rank within a suit, once cards held by others and cards in the
//! current trick are taken into account, are interchangeable, so only one of each run is
//! searched.

use crate::config::EvalConfig;
use crate::sim::{Bits, JD, QS, Sim, suit_mask};

/// Per-seat utility of a finished round: own points relative to the field, plus a
/// bonus or malus when the round ends the game.
pub fn utilities(awards: [i32; 4], scores: [i32; 4], target: i32, cfg: &EvalConfig) -> [f32; 4] {
    let sum: i32 = awards.iter().sum();
    let mut totals = scores;
    for s in 0..4 {
        totals[s] += awards[s];
    }
    let over = totals.iter().any(|&t| t >= target);
    let min = *totals.iter().min().expect("four totals");
    let n_min = totals.iter().filter(|&&t| t == min).count() as f32;
    let mut u = [0f32; 4];
    for s in 0..4 {
        let me = awards[s] as f32;
        let others = (sum - awards[s]) as f32 / 3.0;
        u[s] = -(me - cfg.relative_weight * others);
        if over {
            let share = if totals[s] == min { 1.0 / n_min } else { 0.0 };
            u[s] += cfg.game_win_value * (share - 0.25);
        }
    }
    u
}

/// Max-n search with a node budget.
#[derive(Debug)]
pub struct Solver<'a> {
    pub nodes: u32,
    limit: u32,
    scores: [i32; 4],
    target: i32,
    eval: &'a EvalConfig,
}

impl<'a> Solver<'a> {
    pub fn new(limit: u32, scores: [i32; 4], target: i32, eval: &'a EvalConfig) -> Solver<'a> {
        Solver {
            nodes: 0,
            limit,
            scores,
            target,
            eval,
        }
    }

    /// Utility vector with best play by everyone, or `None` if the budget ran out.
    pub fn solve(&mut self, sim: &Sim) -> Option<[f32; 4]> {
        if sim.is_over() {
            return Some(utilities(sim.awards(), self.scores, self.target, self.eval));
        }
        self.nodes += 1;
        if self.nodes > self.limit {
            return None;
        }
        let seat = sim.to_play();
        let moves = distinct_moves(sim);
        let mut best: Option<[f32; 4]> = None;
        for c in Bits(moves) {
            let mut child = *sim;
            child.play(c);
            let v = self.solve(&child)?;
            if best.is_none_or(|b| v[seat] > b[seat]) {
                best = Some(v);
            }
        }
        best
    }
}

/// Legal moves with interchangeable cards removed (keeps the lowest of each run).
pub fn distinct_moves(sim: &Sim) -> u64 {
    let seat = sim.to_play();
    let hand = sim.hands[seat];
    let legal = sim.legal();
    let mut trick_bits = 0u64;
    for &t in &sim.trick[..sim.trick_len as usize] {
        trick_bits |= 1 << t;
    }
    // Cards that separate runs: everyone else's cards, the trick, and cards with their
    // own point value (the queen; the jack of diamonds when it scores).
    let mut special = QS;
    if sim.rules.jack_of_diamonds {
        special |= JD;
    }
    let sep = (sim.remaining() & !hand) | trick_bits;
    let mut out = 0u64;
    for suit in 0..4 {
        let mine = legal & suit_mask(suit);
        let mut prev: Option<u8> = None;
        for c in Bits(mine) {
            let keep = match prev {
                None => true,
                Some(p) => {
                    let between = sep & (((1u64 << c) - 1) & !((1u64 << (p + 1)) - 1));
                    between != 0 || (1u64 << c) & special != 0 || (1u64 << p) & special != 0
                }
            };
            if keep {
                out |= 1 << c;
            }
            prev = Some(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{PassDirection, Rng64, Round, Rules};

    /// Brute force max-n without move merging, for comparison.
    fn brute(sim: &Sim, eval: &EvalConfig) -> [f32; 4] {
        if sim.is_over() {
            return utilities(sim.awards(), [0; 4], 100, eval);
        }
        let seat = sim.to_play();
        let mut best: Option<[f32; 4]> = None;
        for c in Bits(sim.legal()) {
            let mut child = *sim;
            child.play(c);
            let v = brute(&child, eval);
            if best.is_none_or(|b| v[seat] > b[seat]) {
                best = Some(v);
            }
        }
        best.unwrap()
    }

    #[test]
    fn merged_moves_give_the_same_value_for_the_mover() {
        let eval = EvalConfig::default();
        for seed in 0..40u64 {
            let mut rng = Rng64::new(seed);
            let round = Round::deal(Rules::default(), PassDirection::Hold, &mut rng);
            let mut sim = Sim::from_round(&round);
            // Play randomly down to three tricks left.
            while sim.tricks_done < 10 || sim.trick_len != (seed % 4) as u8 {
                let legal: Vec<u8> = Bits(sim.legal()).collect();
                sim.play(legal[rng.index(legal.len())]);
            }
            let mut solver = Solver::new(u32::MAX, [0; 4], 100, &eval);
            let a = solver.solve(&sim).unwrap();
            let b = brute(&sim, &eval);
            let seat = sim.to_play();
            assert!(
                (a[seat] - b[seat]).abs() < 1e-4,
                "seed {seed}: {a:?} vs {b:?}"
            );
        }
    }

    #[test]
    fn utilities_reward_moons_and_game_wins() {
        let eval = EvalConfig::default();
        let u = utilities([0, 26, 26, 26], [0; 4], 100, &eval);
        assert!(u[0] > 20.0 && u[1] < 0.0);
        let u = utilities([0, 13, 13, 0], [90, 80, 95, 85], 100, &eval);
        // Seat 3 ends lowest (85) and wins the game.
        assert!(u[3] > u[0]);
    }
}
