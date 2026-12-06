//! Self-play data generation.
//!
//! An *actor* bot plays all four seats of full games; at every decision an optional
//! *teacher* bot labels the same view (DAgger-style when actor and teacher differ). Each
//! record stores the encoded view, the teacher's choice, its soft policy (from ranked
//! scores, if it gives any) and, once the round ends, every seat's awarded points.

use crate::arena::Factory;
use crate::data::{Sample, Writer};
use hearts_ai::Bot;
use hearts_core::{Action, Event, Game, Rules, Seat, rng::mix_seed};
use hearts_nn::NUM_FEATURES;
use hearts_nn::features::{encode, quantize};

/// Data generation settings.
#[derive(Debug, Clone)]
pub struct GenConfig {
    pub games: usize,
    pub seed: u64,
    pub threads: usize,
    pub rules: Rules,
    /// Softmax temperature (in points) applied to the teacher's ranked scores.
    pub soft_temp: f32,
    pub out: String,
}

/// Converts ranked scores (higher = better) into a soft target.
pub fn soft_target(ranked: &[(hearts_core::Card, f32)], temp: f32) -> [u8; 52] {
    let mut out = [0u8; 52];
    if ranked.len() < 2 || temp <= 0.0 {
        return out;
    }
    let max = ranked.iter().map(|r| r.1).fold(f32::NEG_INFINITY, f32::max);
    let exps: Vec<f32> = ranked.iter().map(|r| ((r.1 - max) / temp).exp()).collect();
    let sum: f32 = exps.iter().sum();
    for ((c, _), e) in ranked.iter().zip(exps) {
        out[c.index() as usize] = (e / sum * 255.0).round() as u8;
    }
    out
}

fn sample_of(view: &hearts_core::PlayerView, pass: bool, label: u64, soft: [u8; 52]) -> Sample {
    let mut q = vec![0u8; NUM_FEATURES];
    quantize(&encode(view), &mut q);
    Sample {
        features: q,
        pass,
        label,
        mask: if pass {
            view.hand().bits()
        } else {
            view.legal_plays().bits()
        },
        values: [0; 4],
        soft,
        weight: 1.0,
    }
}

/// Plays one game and returns its samples.
pub fn generate_game(
    actor: &Factory,
    teacher: Option<&Factory>,
    cfg: &GenConfig,
    game_seed: u64,
) -> Vec<Sample> {
    let mut actors: Vec<Box<dyn Bot>> = (0..4)
        .map(|s| actor(mix_seed(game_seed, 100 + s)))
        .collect();
    let mut teachers: Option<Vec<Box<dyn Bot>>> =
        teacher.map(|t| (0..4).map(|s| t(mix_seed(game_seed, 200 + s))).collect());
    let mut g = Game::new(cfg.rules, game_seed);
    let mut out = Vec::new();
    let mut round: Vec<(Seat, Sample)> = Vec::new();
    while !g.is_over() {
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        let i = seat.index();
        let action = if v.is_my_turn() {
            let (label_dec, card) = match teachers.as_mut() {
                Some(ts) => {
                    let d = ts[i].decide_play(&v);
                    let card = actors[i].choose_play(&v);
                    (d, card)
                }
                None => {
                    let d = actors[i].decide_play(&v);
                    let card = d.card;
                    (d, card)
                }
            };
            let soft = soft_target(&label_dec.ranked, cfg.soft_temp);
            round.push((
                seat,
                sample_of(&v, false, 1u64 << label_dec.card.index(), soft),
            ));
            Action::Play { seat, card }
        } else {
            let cards = actors[i].choose_pass(&v);
            let label = match teachers.as_mut() {
                Some(ts) => ts[i].choose_pass(&v),
                None => cards,
            };
            let bits = label.iter().fold(0u64, |m, c| m | 1u64 << c.index());
            round.push((seat, sample_of(&v, true, bits, [0; 52])));
            Action::Pass { seat, cards }
        };
        for e in g.apply(action).expect("legal action") {
            if let Event::RoundScored(r) = e {
                for (s, mut sample) in round.drain(..) {
                    for (rel, v) in sample.values.iter_mut().enumerate() {
                        *v = r.score.awarded[s.offset(rel).index()].clamp(-127, 127) as i8;
                    }
                    out.push(sample);
                }
            }
        }
    }
    out
}

/// Generates `cfg.games` games on `cfg.threads` threads. Thread `t` writes
/// `{out}.{t}.hnd`. Returns the number of samples written.
pub fn generate(
    actor: &Factory,
    teacher: Option<&Factory>,
    cfg: &GenConfig,
) -> Result<u64, String> {
    let threads = cfg.threads.max(1);
    let per = cfg.games.div_ceil(threads);
    let results: Vec<Result<u64, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                scope.spawn(move || -> Result<u64, String> {
                    let path = format!("{}.{t}.hnd", cfg.out);
                    let mut w = Writer::create(&path).map_err(|e| format!("{path}: {e}"))?;
                    let lo = t * per;
                    let hi = ((t + 1) * per).min(cfg.games);
                    for gi in lo..hi {
                        let samples = generate_game(actor, teacher, cfg, cfg.seed + gi as u64);
                        w.write(&samples).map_err(|e| e.to_string())?;
                        if t == 0 && (gi - lo + 1).is_multiple_of(50) {
                            eprintln!(
                                "  thread 0: {} / {} games, {} samples",
                                gi - lo + 1,
                                hi - lo,
                                w.count
                            );
                        }
                    }
                    let n = w.count;
                    w.finish().map_err(|e| e.to_string())?;
                    Ok(n)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("worker panicked"))
            .collect()
    });
    results.into_iter().sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heuristic::HeuristicBot;
    use hearts_ai::RandomBot;

    #[test]
    fn game_samples_have_consistent_labels_and_values() {
        let cfg = GenConfig {
            games: 1,
            seed: 1,
            threads: 1,
            rules: Rules::default(),
            soft_temp: 1.0,
            out: String::new(),
        };
        let actor: &Factory = &|s| Box::new(RandomBot::new(s));
        let teacher: &Factory = &|_| Box::new(HeuristicBot);
        let samples = generate_game(actor, Some(teacher), &cfg, 9);
        assert!(samples.len() > 52);
        for s in &samples {
            assert_eq!(s.label & s.mask, s.label, "label must be within the mask");
            assert_eq!(s.label.count_ones(), if s.pass { 3 } else { 1 });
            let total: i32 = s.values.iter().map(|&v| v as i32).sum();
            assert!(
                total == 26 || total == 78,
                "round points sum to 26 (or 78 on a moon)"
            );
        }
    }

    #[test]
    fn soft_targets_prefer_higher_scores() {
        let a: hearts_core::Card = "2C".parse().unwrap();
        let b: hearts_core::Card = "3C".parse().unwrap();
        let s = soft_target(&[(a, 0.0), (b, -2.0)], 1.0);
        assert!(s[a.index() as usize] > s[b.index() as usize]);
        assert_eq!(soft_target(&[(a, 0.0)], 1.0), [0; 52]);
    }
}
