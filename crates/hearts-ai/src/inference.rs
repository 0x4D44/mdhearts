//! Opponent modelling: how plausible is a sampled world given how opponents played?
//!
//! Uniform sampling treats every deal consistent with voids and passes as equally
//! likely, but opponents' choices carry more information (someone who ducked under the
//! ace of spades probably does not hold the king). For a sampled world we rebuild every
//! opponent's hand at each of its past decisions this round and ask the scoring policy
//! how likely the card actually played was (a softmax over the policy scores, mixed
//! with a uniform floor so that unusual play never rules a world out). The product is
//! used as an importance weight for the world.

use crate::config::PolicyConfig;
use crate::policy::{Ctx, score_card};
use crate::sim::{Bits, Sim, SimRules, TWO_CLUBS};
use hearts_core::{CardSet, PlayerView};

/// Natural-log likelihood of the opponents' plays this round in the world `hands`
/// (current hidden hands; `hands[me]` is ignored).
pub fn log_likelihood(
    view: &PlayerView,
    hands: &[CardSet; 4],
    policy: &PolicyConfig,
    temperature: f32,
    floor: f32,
) -> f32 {
    let me = view.seat().index();
    let tricks = view
        .completed_tricks()
        .iter()
        .chain(std::iter::once(view.current_trick()));
    let plays: Vec<(usize, u8)> = tricks
        .flat_map(|t| {
            t.plays()
                .map(|(s, c)| (s.index(), c.index()))
                .collect::<Vec<_>>()
        })
        .collect();
    if plays.is_empty() {
        return 0.0;
    }
    let mut start = [0u64; 4];
    for s in 0..4 {
        start[s] = if s == me {
            view.hand().bits()
        } else {
            hands[s].bits()
        };
    }
    for &(s, c) in &plays {
        start[s] |= 1 << c;
    }
    let leader = (0..4).find(|&s| start[s] & TWO_CLUBS != 0).unwrap_or(0);
    let mut sim = Sim {
        hands: start,
        trick: [0; 4],
        trick_len: 0,
        leader: leader as u8,
        tricks_done: 0,
        penalty: [0; 4],
        jd_taker: 4,
        hearts_broken: false,
        voids: [0; 4],
        rules: SimRules::from(view.rules()),
    };
    let mut ll = 0.0f32;
    let mut scores = [0f32; 13];
    for &(s, c) in &plays {
        if sim.to_play() != s || sim.legal() & (1 << c) == 0 {
            // Cannot happen for a consistent world; treat as impossible but finite.
            return -1e6;
        }
        if s != me {
            let ctx = Ctx::from_sim(&sim);
            let n = ctx.legal.count_ones() as usize;
            if n > 1 {
                let mut max = f32::MIN;
                let mut actual = 0usize;
                for (i, x) in Bits(ctx.legal).enumerate() {
                    let v = score_card(&ctx, policy, x) / temperature;
                    scores[i] = v;
                    max = max.max(v);
                    if x == c {
                        actual = i;
                    }
                }
                let z: f32 = scores[..n].iter().map(|v| libm::expf(v - max)).sum();
                let p = libm::expf(scores[actual] - max) / z;
                ll += libm::logf((1.0 - floor) * p + floor / n as f32);
            }
        }
        sim.play(c);
    }
    ll
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::Knowledge;
    use crate::sampler::Sampler;
    use hearts_core::{Action, Game, Rng64, Rules, Seat};

    /// Likelihoods are finite for sampled worlds, and the real deal is usually at least
    /// as plausible as a random consistent one when everybody plays the policy.
    #[test]
    fn real_world_is_plausible() {
        let policy = PolicyConfig::default();
        let (mut real_better, mut total) = (0, 0);
        for seed in 0..20u64 {
            let mut g = Game::new(
                Rules {
                    passing: false,
                    ..Rules::default()
                },
                seed,
            );
            let mut rng = Rng64::new(seed);
            for _ in 0..30 {
                let seat = g.awaiting()[0];
                let v = g.view(seat);
                let k = Knowledge::from_view(&v);
                let ctx = Ctx::from_view(&v, &k);
                let c = crate::policy::choose_normal(&ctx, &policy);
                g.apply(Action::Play {
                    seat,
                    card: hearts_core::Card::from_index(c),
                })
                .unwrap();
            }
            let v = g.view(Seat::South);
            let truth = Seat::ALL.map(|s| g.round().hand(s));
            let lt = log_likelihood(&v, &truth, &policy, 1.0, 0.05);
            let sampler = Sampler::new(&Knowledge::from_view(&v));
            for _ in 0..10 {
                let h = sampler.sample(&mut rng);
                let l = log_likelihood(&v, &h, &policy, 1.0, 0.05);
                assert!(l.is_finite() && l > -1e5);
                total += 1;
                if lt >= l {
                    real_better += 1;
                }
            }
        }
        assert!(real_better * 10 >= total * 7, "{real_better}/{total}");
    }
}
