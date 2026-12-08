//! Hard and Expert: determinized Monte Carlo search (perfect-information Monte Carlo).
//!
//! For each decision the bot samples hidden hands consistent with what it knows
//! ([`crate::sampler`]), builds the world with [`PlayerView::world_with_hands`], and for
//! every candidate move plays the world out with the fast scoring policy. All candidates
//! in one world share the same rollout random stream (common random numbers), which
//! sharply reduces the variance of their differences. Near the end of the round the
//! rollout is replaced by an exact max-n solve. Results are averaged over worlds and the
//! move with the best mean utility (own points relative to the field, moon-aware, with a
//! game-end bonus) is played.
//!
//! When the hand is strong the bot also evaluates a *moon plan* (the same first card
//! followed by moon-shooting play) and adopts it when it scores better, so moon attempts
//! are deliberate and measured, not hard-coded.

use crate::config::SearchConfig;
use crate::endgame::{Solver, utilities};
use crate::evaluator::Evaluator;
use crate::inference::log_likelihood;
use crate::knowledge::Knowledge;
use crate::pass::choose_pass;
use crate::policy::{Ctx, Mode, choose, moon_strength};
use crate::sampler::Sampler;
use crate::sim::{Bits, Sim};
use crate::{Bot, Decision};
use hearts_core::{Card, PlayerView, Rng64};

/// The determinized-search bot.
#[derive(Debug)]
pub struct SearchBot {
    cfg: SearchConfig,
    rng: Rng64,
    name: String,
    evaluator: Option<Box<dyn Evaluator>>,
}

impl SearchBot {
    pub fn new(cfg: SearchConfig, seed: u64, name: &str) -> SearchBot {
        SearchBot {
            cfg,
            rng: Rng64::new(seed),
            name: name.to_string(),
            evaluator: None,
        }
    }

    /// Attaches a learned policy/value model (see [`Evaluator`]).
    pub fn with_evaluator(mut self, evaluator: Box<dyn Evaluator>) -> SearchBot {
        self.evaluator = Some(evaluator);
        self
    }

    pub fn config(&self) -> &SearchConfig {
        &self.cfg
    }
}

/// The policy context for an arbitrary seat of a world (its own hand plus public info).
fn ctx_for_seat(sim: &Sim, seat: usize) -> Ctx {
    let hand = sim.hands[seat];
    Ctx {
        seat,
        hand,
        legal: hand,
        outstanding: sim.remaining() & !hand,
        trick: sim.trick,
        trick_len: sim.trick_len,
        leader: sim.leader,
        tricks_done: sim.tricks_done,
        hearts_broken: sim.hearts_broken,
        penalty: sim.penalty,
        voids: sim.voids,
    }
}

/// Plays a world to the end with the policy.
fn rollout(sim: &mut Sim, modes: &[Mode; 4], cfg: &SearchConfig, rng: &mut Rng64) {
    while !sim.is_over() {
        let ctx = Ctx::from_sim(sim);
        let c = if cfg.rollout_noise > 0.0 && rng.unit_f64() < cfg.rollout_noise {
            let legal = ctx.legal;
            let n = legal.count_ones() as usize;
            Bits(legal).nth(rng.index(n)).expect("non-empty legal set")
        } else {
            choose(&ctx, modes[ctx.seat], &cfg.policy)
        };
        sim.play(c);
    }
}

/// One candidate at the root: a card and the plan this seat follows afterwards.
#[derive(Debug, Clone, Copy)]
struct Candidate {
    card: u8,
    plan: Mode,
    sum: f64,
}

/// Runs the search for `view` and returns ranked candidates (best first) with their
/// mean utilities.
pub fn search(view: &PlayerView, cfg: &SearchConfig, rng: &mut Rng64) -> Vec<(Card, Mode, f32)> {
    let legal = view.legal_plays().bits();
    assert!(legal != 0, "bot asked to play with no legal cards");
    let me = view.seat().index();
    let k = Knowledge::from_view(view);
    let sampler = Sampler::new(&k);
    let root_ctx = Ctx::from_view(view, &k);
    let mut cands: Vec<Candidate> = Bits(legal)
        .map(|card| Candidate {
            card,
            plan: Mode::Normal,
            sum: 0.0,
        })
        .collect();
    let my_cards = view.hand().len() as u8;
    let use_endgame = cfg.endgame_cards > 0 && my_cards <= cfg.endgame_cards;
    if cfg.consider_moon && !use_endgame && moon_strength(&root_ctx) >= cfg.moon_consider_strength {
        let extra: Vec<Candidate> = Bits(legal)
            .map(|card| Candidate {
                card,
                plan: Mode::Shoot,
                sum: 0.0,
            })
            .collect();
        cands.extend(extra);
    }
    let scores = view.scores();
    let target = view.rules().target_score;
    let worlds = cfg.worlds.max(1);
    let rollouts = cfg.rollouts_per_world.max(1);
    // Sample all worlds first so their inference weights can be normalized.
    let mut sampled: Vec<([hearts_core::CardSet; 4], f64)> = (0..worlds)
        .map(|_| {
            let hands = sampler.sample(rng);
            let ll = if cfg.inference_temperature > 0.0 {
                log_likelihood(
                    view,
                    &hands,
                    &cfg.policy,
                    cfg.inference_temperature,
                    cfg.inference_floor,
                ) as f64
            } else {
                0.0
            };
            (hands, ll)
        })
        .collect();
    let max_ll = sampled.iter().map(|w| w.1).fold(f64::MIN, f64::max);
    for w in sampled.iter_mut() {
        w.1 = (w.1 - max_ll).exp();
    }
    let mut total_weight = 0.0f64;
    let mut net = crate::net_rollout::NetRollout::for_search(view, cfg);
    for (hands, weight) in sampled {
        let world = view
            .world_with_hands(hands)
            .expect("sampled worlds are consistent");
        let base = Sim::from_round(&world);
        let mut modes = [Mode::Normal; 4];
        for (s, m) in modes.iter_mut().enumerate() {
            if s != me && moon_strength(&ctx_for_seat(&base, s)) >= cfg.policy.moon_attempt_strength
            {
                *m = Mode::Shoot;
            }
        }
        if use_endgame {
            let mut values = Vec::with_capacity(cands.len());
            let mut solver = Solver::new(cfg.endgame_node_limit, scores, target, &cfg.eval);
            for cand in &cands {
                let mut sim = base;
                sim.play(cand.card);
                match solver.solve(&sim) {
                    Some(u) => values.push(u[me] as f64),
                    None => break,
                }
            }
            if values.len() == cands.len() {
                for (cand, v) in cands.iter_mut().zip(values) {
                    cand.sum += weight * v;
                }
                total_weight += weight;
                continue;
            }
        }
        for _ in 0..rollouts {
            let seed = rng.next_u64();
            let w = weight / rollouts as f64;
            for cand in cands.iter_mut() {
                let mut sim = base;
                sim.play(cand.card);
                let mut m = modes;
                m[me] = cand.plan;
                let mut r = Rng64::new(seed);
                match net.as_mut() {
                    Some(n) => n.rollout(&mut sim, &m, cfg, &mut r),
                    None => rollout(&mut sim, &m, cfg, &mut r),
                }
                cand.sum += w * utilities(sim.awards(), scores, target, &cfg.eval)[me] as f64;
            }
        }
        total_weight += weight;
    }
    let n = total_weight.max(1e-12);
    let mut out: Vec<(Card, Mode, f32)> = cands
        .iter()
        .map(|c| (Card::from_index(c.card), c.plan, (c.sum / n) as f32))
        .collect();
    out.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
    out
}

impl Bot for SearchBot {
    fn name(&self) -> &str {
        &self.name
    }

    fn choose_pass(&mut self, view: &PlayerView) -> [Card; 3] {
        if self.cfg.pass_worlds > 0 {
            return crate::search_pass::search_pass(view, &self.cfg, &mut self.rng)[0].0;
        }
        choose_pass(
            view,
            &self.cfg.pass,
            &self.cfg.policy,
            self.cfg.consider_moon,
        )
    }

    fn decide_play(&mut self, view: &PlayerView) -> Decision {
        let legal = view.legal_plays();
        if legal.len() == 1 {
            let card = legal.first().expect("one legal card");
            return Decision {
                card,
                ranked: vec![(card, 0.0)],
                reason: Some("only legal card".into()),
            };
        }
        let mut ranked = search(view, &self.cfg, &mut self.rng);
        if let Some(ev) = &self.evaluator
            && self.cfg.prior_weight > 0.0
            && let Some(prior) = ev.policy(view)
        {
            for r in ranked.iter_mut() {
                let p = prior.iter().find(|(c, _)| *c == r.0).map_or(0.0, |x| x.1);
                r.2 += self.cfg.prior_weight * p;
            }
            ranked.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        }
        let (card, plan, _) = ranked[0];
        let reason = match plan {
            Mode::Shoot => Some("shooting the moon".to_string()),
            Mode::Normal => None,
        };
        // Report each card once (its best plan).
        let mut seen = 0u64;
        let ranked: Vec<(Card, f32)> = ranked
            .into_iter()
            .filter(|(c, _, _)| {
                let b = 1u64 << c.index();
                let fresh = seen & b == 0;
                seen |= b;
                fresh
            })
            .map(|(c, _, v)| (c, v))
            .collect();
        Decision {
            card,
            ranked,
            reason,
        }
    }
}
