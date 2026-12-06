//! Perfect-information Monte Carlo (PIMC) teacher.
//!
//! For each decision it samples hidden hands consistent with what the seat knows (hand
//! sizes, known voids, cards it passed), plays each legal card in every sampled world and
//! rolls the round out with the rule-based policy. The card with the best average outcome
//! (own points minus the mean of the opponents', after moon scoring) is chosen. This is
//! the classic determinization approach (Ginsberg's GIB for bridge; Long et al. 2010 on
//! why it works despite strategy fusion), with a cheap fixed rollout policy.

use crate::heuristic::{self, Ctx};
use hearts_ai::{Bot, Decision};
use hearts_core::{Card, CardSet, PlayerView, Rng64, Round, Seat};

/// Samples hidden hands for the other three seats, consistent with `view`.
///
/// Respects hand sizes, cards this seat passed (they stay with the receiver until
/// played) and known voids. Falls back to ignoring voids if repeated attempts fail.
pub fn sample_world(view: &PlayerView, rng: &mut Rng64) -> [CardSet; 4] {
    let me = view.seat();
    let sizes = view.hand_sizes();
    let mut known = [CardSet::EMPTY; 4];
    let mut pool = view.unseen();
    for s in Seat::ALL {
        if s != me {
            known[s.index()] = view.known_cards_of(s);
            pool = pool - known[s.index()];
        }
    }
    let voids = Seat::ALL.map(|s| view.known_voids(s));
    let mut cards = pool.to_vec();
    for attempt in 0..32 {
        let respect_voids = attempt < 31;
        rng.shuffle(&mut cards);
        // Most constrained cards first.
        let eligible = |c: Card| -> Vec<Seat> {
            Seat::ALL
                .into_iter()
                .filter(|&s| s != me && (!respect_voids || !voids[s.index()][c.suit.index()]))
                .collect()
        };
        cards.sort_by_cached_key(|&c| eligible(c).len());
        let mut hands = known;
        let mut ok = true;
        for &c in &cards {
            let opts: Vec<Seat> = eligible(c)
                .into_iter()
                .filter(|s| hands[s.index()].len() < sizes[s.index()])
                .collect();
            if opts.is_empty() {
                ok = false;
                break;
            }
            // Weight by remaining capacity so the deal is close to uniform.
            let caps: Vec<usize> = opts
                .iter()
                .map(|s| sizes[s.index()] - hands[s.index()].len())
                .collect();
            let mut pick = rng.index(caps.iter().sum());
            let mut chosen = opts[0];
            for (s, cap) in opts.iter().zip(&caps) {
                if pick < *cap {
                    chosen = *s;
                    break;
                }
                pick -= cap;
            }
            hands[chosen.index()].insert(c);
        }
        if ok {
            return hands;
        }
    }
    unreachable!("ignoring voids always yields a deal")
}

/// Plays a determinized round to the end with the rule-based policy.
pub fn rollout(round: &mut Round) {
    while let Some(seat) = round.to_play() {
        let c = heuristic::choose_play(&Ctx::from_round(round, seat));
        round.play(seat, c).expect("heuristic plays are legal");
    }
}

/// The objective PIMC minimises for `me`: own round points minus the opponents' mean.
pub fn relative_points(round: &Round, me: Seat) -> f32 {
    let a = round.score().awarded;
    let others: i32 = Seat::ALL
        .iter()
        .filter(|&&s| s != me)
        .map(|s| a[s.index()])
        .sum();
    a[me.index()] as f32 - others as f32 / 3.0
}

/// Evaluates every legal card in `worlds` sampled worlds. Returns `(card, mean cost)`,
/// lower is better, in card order.
pub fn evaluate(view: &PlayerView, worlds: usize, rng: &mut Rng64) -> Vec<(Card, f32)> {
    let legal = view.legal_plays().to_vec();
    let mut totals = vec![0.0f32; legal.len()];
    if legal.len() > 1 {
        for _ in 0..worlds {
            let hands = sample_world(view, rng);
            let base = view
                .world_with_hands(hands)
                .expect("sampled worlds are consistent");
            for (i, &c) in legal.iter().enumerate() {
                let mut r = base.clone();
                r.play(view.seat(), c).expect("legal");
                rollout(&mut r);
                totals[i] += relative_points(&r, view.seat());
            }
        }
    }
    let n = worlds.max(1) as f32;
    legal
        .into_iter()
        .zip(totals)
        .map(|(c, t)| (c, t / n))
        .collect()
}

/// The PIMC teacher as a [`Bot`]. Passing uses the rule-based pass.
#[derive(Debug, Clone)]
pub struct PimcBot {
    rng: Rng64,
    pub worlds: usize,
}

impl PimcBot {
    pub fn new(seed: u64, worlds: usize) -> PimcBot {
        PimcBot {
            rng: Rng64::new(seed),
            worlds,
        }
    }
}

impl Bot for PimcBot {
    fn name(&self) -> &str {
        "PIMC"
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        heuristic::choose_pass(view.hand())
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        let mut ranked = evaluate(view, self.worlds, &mut self.rng);
        ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
        Decision {
            card: ranked[0].0,
            ranked: ranked.into_iter().map(|(c, v)| (c, -v)).collect(),
            reason: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Game, Rules};

    #[test]
    fn sampled_worlds_are_always_consistent() {
        let mut g = Game::new(Rules::default(), 21);
        let mut rng = Rng64::new(1);
        let mut checked = 0;
        while !g.is_over() && checked < 300 {
            let seat = g.awaiting()[0];
            let v = g.view(seat);
            if v.is_my_turn() {
                for _ in 0..3 {
                    let h = sample_world(&v, &mut rng);
                    assert!(v.world_with_hands(h).is_ok());
                    // Voids are respected when possible.
                    for s in Seat::ALL {
                        if s != seat {
                            for (i, void) in v.known_voids(s).iter().enumerate() {
                                if *void {
                                    assert_eq!(
                                        h[s.index()].count_suit(hearts_core::Suit::from_index(i)),
                                        0
                                    );
                                }
                            }
                        }
                    }
                }
                checked += 1;
                let c = heuristic::choose_play(&Ctx::from_view(&v));
                g.apply(Action::Play { seat, card: c }).unwrap();
            } else {
                g.apply(Action::Pass {
                    seat,
                    cards: heuristic::choose_pass(v.hand()),
                })
                .unwrap();
            }
        }
        assert!(checked > 100);
    }

    #[test]
    fn pimc_returns_legal_ranked_cards() {
        let mut g = Game::new(
            Rules {
                passing: false,
                ..Rules::default()
            },
            3,
        );
        let mut bot = PimcBot::new(5, 4);
        for _ in 0..8 {
            let seat = g.awaiting()[0];
            let v = g.view(seat);
            let d = bot.decide_play(&v);
            assert!(v.legal_plays().contains(d.card));
            assert_eq!(d.ranked.len(), v.legal_plays().len());
            g.apply(Action::Play { seat, card: d.card }).unwrap();
        }
    }
}
