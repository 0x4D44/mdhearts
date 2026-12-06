//! Passing by simulation: the passing heuristic proposes a short list of triples and each
//! is scored by playing sampled deals to the end.
//!
//! In every sampled world the 39 unseen cards are dealt at random to the other seats,
//! those seats choose their own passes with the Normal heuristic (from their own hand
//! only), and then each candidate triple is played out with the rollout policy. All
//! candidates share the same worlds and rollouts (common random numbers).

use crate::config::SearchConfig;
use crate::endgame::utilities;
use crate::pass::{choose_pass, hand_moon_strength, ranked_passes, ranked_with};
use crate::policy::{Ctx, Mode, choose, moon_strength};
use crate::sim::Sim;
use hearts_core::{Card, CardSet, PlayerView, Rng64, Round, Seat};

/// Scores candidate passes; returns them best first with their mean utilities.
pub fn search_pass(
    view: &PlayerView,
    cfg: &SearchConfig,
    rng: &mut Rng64,
) -> Vec<([Card; 3], f32)> {
    let me = view.seat();
    let n_cands = cfg.pass_candidates as usize;
    let mut cands = ranked_passes(view, &cfg.pass, &cfg.policy, cfg.consider_moon, n_cands);
    if cands.len() <= 1 || cfg.pass_worlds == 0 {
        return cands;
    }
    // A strong hand also considers moon passes, and is played out both ways.
    let moon = cfg.consider_moon && hand_moon_strength(view) >= cfg.moon_consider_strength;
    if moon {
        for c in ranked_with(view, &cfg.pass, true, n_cands.div_ceil(2)) {
            if !cands.iter().any(|x| x.0 == c.0) {
                cands.push(c);
            }
        }
    }
    let plans: &[Mode] = if moon {
        &[Mode::Normal, Mode::Shoot]
    } else {
        &[Mode::Normal]
    };
    let unseen: Vec<Card> = view.unseen().to_vec();
    let rules = *view.rules();
    let scores = view.scores();
    let mut sums = vec![[0f64; 2]; cands.len()];
    for _ in 0..cfg.pass_worlds {
        let mut deck = unseen.clone();
        rng.shuffle(&mut deck);
        let mut hands = [CardSet::EMPTY; 4];
        hands[me.index()] = view.hand();
        let others = [me.offset(1), me.offset(2), me.offset(3)];
        for (i, c) in deck.into_iter().enumerate() {
            hands[others[i % 3].index()].insert(c);
        }
        let Ok(round) = Round::from_hands(rules, view.direction(), hands) else {
            continue;
        };
        let passes: Vec<(Seat, [Card; 3])> = others
            .iter()
            .map(|&o| {
                let v = PlayerView::of_round(o, &round);
                (o, choose_pass(&v, &cfg.pass, &cfg.policy, true))
            })
            .collect();
        for (ci, (mine, _)) in cands.iter().enumerate() {
            let mut r = round.clone();
            for &(o, p) in &passes {
                r.submit_pass(o, p).expect("heuristic passes are legal");
            }
            r.submit_pass(me, *mine)
                .expect("candidate passes are legal");
            let start = Sim::from_round(&r);
            let mut modes = [Mode::Normal; 4];
            for (s, m) in modes.iter_mut().enumerate() {
                let hand = start.hands[s];
                let ctx = Ctx {
                    seat: s,
                    hand,
                    legal: hand,
                    outstanding: start.remaining() & !hand,
                    trick: start.trick,
                    trick_len: 0,
                    leader: start.leader,
                    tricks_done: 0,
                    hearts_broken: false,
                    penalty: [0; 4],
                    voids: [0; 4],
                };
                if moon_strength(&ctx) >= cfg.policy.moon_attempt_strength {
                    *m = Mode::Shoot;
                }
            }
            for (pi, &plan) in plans.iter().enumerate() {
                modes[me.index()] = plan;
                let mut sim = start;
                while !sim.is_over() {
                    let ctx = Ctx::from_sim(&sim);
                    sim.play(choose(&ctx, modes[ctx.seat], &cfg.policy));
                }
                let u = utilities(sim.awards(), scores, rules.target_score, &cfg.eval);
                sums[ci][pi] += u[me.index()] as f64;
            }
        }
    }
    let n = cfg.pass_worlds as f64;
    let mut out: Vec<([Card; 3], f32)> = cands
        .iter()
        .zip(sums)
        .map(|((t, _), s)| {
            let best = s[..plans.len()].iter().cloned().fold(f64::MIN, f64::max);
            (*t, (best / n) as f32)
        })
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out
}
