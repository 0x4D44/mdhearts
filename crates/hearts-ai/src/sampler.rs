//! Uniform sampling of hidden hands consistent with everything a seat knows.
//!
//! Each unseen card may go to a subset of the three opponents (it is excluded from seats
//! known to be void in its suit, and cards this seat passed are pinned to their
//! receiver). Cards are grouped by that subset (at most seven groups) and a small
//! dynamic programme over the opponents' remaining capacities counts the completions.
//! Sampling then walks the table, so every consistent deal is equally likely and
//! sampling never fails or retries.

use crate::knowledge::Knowledge;
use hearts_core::{CardSet, Rng64, Seat};

/// Precomputed sampler for one decision.
#[derive(Debug, Clone)]
pub struct Sampler {
    me: Seat,
    opps: [Seat; 3],
    fixed: [CardSet; 4],
    /// Groups of free cards with the opponents (bit i = opps[i]) that may hold them.
    groups: Vec<(u8, Vec<hearts_core::Card>)>,
    /// Free slots per opponent.
    need: [usize; 3],
    /// `ways[k][c0][c1]`: completions of groups `k..` with capacities c0, c1 (c2 implied).
    ways: Vec<[[f64; 14]; 14]>,
    /// Cards remaining in groups `k..`.
    suffix: Vec<usize>,
    /// True when the constraints had to be relaxed to find any consistent deal.
    pub relaxed: bool,
}

fn factorials() -> [f64; 53] {
    let mut f = [1.0f64; 53];
    for i in 1..53 {
        f[i] = f[i - 1] * i as f64;
    }
    f
}

impl Sampler {
    pub fn new(k: &Knowledge) -> Sampler {
        let s = Sampler::build(k, true);
        if s.total() > 0.0 {
            return s;
        }
        // Should not happen with consistent knowledge; fall back to sizes and pins only.
        let mut s = Sampler::build(k, false);
        s.relaxed = true;
        s
    }

    fn build(k: &Knowledge, use_allowed: bool) -> Sampler {
        let opps = k.opponents();
        let all_fixed = k.fixed.iter().fold(CardSet::EMPTY, |a, &b| a | b);
        let free = k.unseen - all_fixed;
        let mut by_mask: [Vec<hearts_core::Card>; 8] = Default::default();
        for c in free {
            let mut m = 0u8;
            for (i, o) in opps.iter().enumerate() {
                if !use_allowed || k.allowed[o.index()].contains(c) {
                    m |= 1 << i;
                }
            }
            by_mask[m as usize].push(c);
        }
        let mut groups: Vec<(u8, Vec<hearts_core::Card>)> = Vec::new();
        for (m, cards) in by_mask.into_iter().enumerate() {
            if !cards.is_empty() {
                groups.push((m as u8, cards));
            }
        }
        let need = opps.map(|o| k.sizes[o.index()].saturating_sub(k.fixed[o.index()].len()));
        let mut s = Sampler {
            me: k.me,
            opps,
            fixed: k.fixed,
            groups,
            need,
            ways: Vec::new(),
            suffix: Vec::new(),
            relaxed: false,
        };
        s.fill_table();
        s
    }

    fn fill_table(&mut self) {
        let f = factorials();
        let n = self.groups.len();
        self.suffix = vec![0; n + 1];
        for k in (0..n).rev() {
            self.suffix[k] = self.suffix[k + 1] + self.groups[k].1.len();
        }
        self.ways = vec![[[0.0; 14]; 14]; n + 1];
        self.ways[n][0][0] = 1.0;
        for k in (0..n).rev() {
            let (mask, ref cards) = self.groups[k];
            let g = cards.len();
            for c0 in 0..14 {
                for c1 in 0..14 {
                    let Some(c2) = self.suffix[k].checked_sub(c0 + c1) else {
                        continue;
                    };
                    if c2 > 13 {
                        continue;
                    }
                    let mut total = 0.0;
                    for_splits(mask, g, [c0, c1, c2], |x| {
                        let w = f[g] / (f[x[0]] * f[x[1]] * f[x[2]]);
                        total += w * self.ways[k + 1][c0 - x[0]][c1 - x[1]];
                    });
                    self.ways[k][c0][c1] = total;
                }
            }
        }
    }

    /// Number of consistent deals (as a float; may be huge).
    pub fn total(&self) -> f64 {
        let [a, b, c] = self.need;
        if a > 13 || b > 13 || a + b + c != self.suffix[0] {
            return 0.0;
        }
        self.ways[0][a][b]
    }

    /// Draws hidden hands. `hands[me]` is left empty (the caller's hand is used).
    pub fn sample(&self, rng: &mut Rng64) -> [CardSet; 4] {
        let f = factorials();
        let mut hands = self.fixed;
        hands[self.me.index()] = CardSet::EMPTY;
        let mut cap = self.need;
        for (k, (mask, cards)) in self.groups.iter().enumerate() {
            let g = cards.len();
            let mut options: Vec<([usize; 3], f64)> = Vec::new();
            let mut total = 0.0;
            for_splits(*mask, g, cap, |x| {
                let w = f[g] / (f[x[0]] * f[x[1]] * f[x[2]])
                    * self.ways[k + 1][cap[0] - x[0]][cap[1] - x[1]];
                if w > 0.0 {
                    total += w;
                    options.push((x, w));
                }
            });
            let split = if options.is_empty() {
                // Only reachable for relaxed or inconsistent input: spread by capacity.
                greedy_split(*mask, g, cap)
            } else {
                let mut r = rng.unit_f64() * total;
                let mut pick = options[options.len() - 1].0;
                for (x, w) in &options {
                    if r < *w {
                        pick = *x;
                        break;
                    }
                    r -= w;
                }
                pick
            };
            let mut shuffled = cards.clone();
            rng.shuffle(&mut shuffled);
            let mut it = shuffled.into_iter();
            for i in 0..3 {
                for _ in 0..split[i] {
                    if let Some(c) = it.next() {
                        hands[self.opps[i].index()].insert(c);
                    }
                }
                cap[i] = cap[i].saturating_sub(split[i]);
            }
        }
        hands
    }
}

/// Calls `f` with every split of `g` cards among the opponents allowed by `mask`
/// that fits the capacities.
fn for_splits(mask: u8, g: usize, cap: [usize; 3], mut f: impl FnMut([usize; 3])) {
    let lim = |i: usize| {
        if mask & (1 << i) != 0 {
            cap[i].min(g)
        } else {
            0
        }
    };
    for x0 in 0..=lim(0) {
        for x1 in 0..=lim(1).min(g - x0) {
            let x2 = g - x0 - x1;
            if x2 <= lim(2) && (x2 == 0 || mask & 4 != 0) {
                f([x0, x1, x2]);
            }
        }
    }
}

fn greedy_split(mask: u8, g: usize, cap: [usize; 3]) -> [usize; 3] {
    let mut x = [0usize; 3];
    let mut left = g;
    for pass in 0..2 {
        for i in 0..3 {
            if pass == 0 && mask & (1 << i) == 0 {
                continue;
            }
            let take = (cap[i] - x[i]).min(left);
            x[i] += take;
            left -= take;
        }
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Game, Rules};

    /// Sampled worlds always satisfy voids, passes and hand sizes, and are accepted by
    /// `PlayerView::world_with_hands`.
    #[test]
    fn samples_are_consistent() {
        let mut checked = 0;
        for seed in 0..40u64 {
            let mut g = Game::new(Rules::default(), seed);
            let mut rng = Rng64::new(seed + 1000);
            let mut steps = 0;
            while !g.is_over() && steps < 300 {
                steps += 1;
                let seat = g.awaiting()[0];
                let v = g.view(seat);
                if v.is_my_turn() {
                    let k = Knowledge::from_view(&v);
                    let s = Sampler::new(&k);
                    assert!(!s.relaxed, "seed {seed}");
                    assert!(s.total() >= 1.0);
                    for _ in 0..5 {
                        let hands = s.sample(&mut rng);
                        for o in k.opponents() {
                            let h = hands[o.index()];
                            assert!(h.is_subset(k.allowed[o.index()]));
                            assert!(k.fixed[o.index()].is_subset(h));
                            assert_eq!(h.len(), k.sizes[o.index()]);
                        }
                        v.world_with_hands(hands).expect("consistent world");
                        checked += 1;
                    }
                    let legal = v.legal_plays().to_vec();
                    let c = *rng.choose(&legal).unwrap();
                    g.apply(Action::Play { seat, card: c }).unwrap();
                } else {
                    let mut h = v.hand().to_vec();
                    rng.shuffle(&mut h);
                    g.apply(Action::Pass {
                        seat,
                        cards: [h[0], h[1], h[2]],
                    })
                    .unwrap();
                }
            }
        }
        assert!(checked > 1000);
    }

    /// With heavy constraints, every consistent deal is reachable with equal frequency.
    #[test]
    fn sampling_is_uniform_on_a_small_case() {
        use crate::sim::suit_mask;
        use hearts_core::Card;
        // 6 unseen cards: 3 opponents hold 2 each; opp0 is void in clubs.
        let cards: Vec<Card> = ["2C", "3C", "4C", "2D", "3D", "4D"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let unseen: CardSet = cards.iter().collect();
        let me = Seat::North;
        let mut allowed = [unseen; 4];
        allowed[1] = CardSet::from_bits(unseen.bits() & !suit_mask(0));
        let k = Knowledge {
            me,
            unseen,
            allowed,
            fixed: [CardSet::EMPTY; 4],
            sizes: [2, 2, 2, 2],
            voids: [0, 1, 0, 0],
        };
        let s = Sampler::new(&k);
        // East must take two diamonds: C(3,2)=3 ways; the other four cards split 2/2: 6 ways.
        assert_eq!(s.total(), 18.0);
        let mut rng = Rng64::new(5);
        let mut counts = std::collections::HashMap::new();
        for _ in 0..18_000 {
            let h = s.sample(&mut rng);
            *counts.entry((h[1].bits(), h[2].bits())).or_insert(0u32) += 1;
        }
        assert_eq!(counts.len(), 18);
        assert!(
            counts.values().all(|&c| (800..1200).contains(&c)),
            "{counts:?}"
        );
    }
}
