//! Mini-batch training of a [`Network`] with hand-written backprop and AdamW.
//!
//! Losses (all averaged over the batch):
//! * play rows: cross-entropy of the legal-masked policy against the teacher's choice,
//!   optionally mixed with the teacher's soft policy; multiplied by the row weight (1 for
//!   imitation, the advantage for policy-gradient rows);
//! * pass rows: cross-entropy of the hand-masked pass head against the three passed cards;
//! * every row: squared error of the value head against round points / 26 per seat.
//!
//! Matrix products go through `ndarray` (pure Rust `matrixmultiply`, no BLAS). A batch is
//! split across `threads` workers whose gradients are summed in a fixed order, so results
//! are deterministic for a given seed and thread count.

use crate::data::{RECORD, RecordRef, records};
use hearts_core::Rng64;
use hearts_nn::{CARDS, Dense, NUM_FEATURES, Network, VALUES, masked_softmax};
use ndarray::{Array1, Array2, ArrayView1, ArrayView2, Axis};

/// Training hyper-parameters.
#[derive(Debug, Clone)]
pub struct TrainConfig {
    pub hidden: Vec<usize>,
    pub epochs: usize,
    pub batch: usize,
    pub lr: f32,
    pub weight_decay: f32,
    pub seed: u64,
    /// Fraction of records (taken from the end, i.e. later games) held out for validation.
    pub val_frac: f32,
    /// Weight of the teacher's soft policy in the play target (0 = hard labels only).
    pub soft_mix: f32,
    pub policy_weight: f32,
    pub pass_weight: f32,
    pub value_weight: f32,
    pub threads: usize,
    /// Keep the learning rate fixed (no warm-up or cosine decay), for incremental RL updates.
    pub constant_lr: bool,
    /// Print progress.
    pub verbose: bool,
}

impl Default for TrainConfig {
    fn default() -> Self {
        TrainConfig {
            hidden: vec![256, 256],
            epochs: 10,
            batch: 512,
            lr: 1e-3,
            weight_decay: 1e-4,
            seed: 1,
            val_frac: 0.05,
            soft_mix: 0.0,
            policy_weight: 1.0,
            pass_weight: 1.0,
            value_weight: 1.0,
            threads: 2,
            constant_lr: false,
            verbose: true,
        }
    }
}

fn layers(net: &Network) -> Vec<&Dense> {
    net.trunk
        .iter()
        .chain([&net.policy, &net.pass, &net.value])
        .collect()
}

fn layers_mut(net: &mut Network) -> Vec<&mut Dense> {
    net.trunk
        .iter_mut()
        .chain([&mut net.policy, &mut net.pass, &mut net.value])
        .collect()
}

fn wview(l: &Dense) -> ArrayView2<'_, f32> {
    ArrayView2::from_shape((l.inputs, l.outputs), &l.weights).expect("shape")
}

fn bview(l: &Dense) -> ArrayView1<'_, f32> {
    ArrayView1::from(&l.bias[..])
}

/// Gradients for every layer (same order as [`layers`]).
type Grads = Vec<(Array2<f32>, Array1<f32>)>;

/// Loss components summed over rows (divide by counts for means).
#[derive(Debug, Clone, Copy, Default)]
pub struct LossSums {
    pub policy: f64,
    pub plays: f64,
    pub pass: f64,
    pub passes: f64,
    pub value: f64,
    pub rows: f64,
}

impl std::ops::AddAssign for LossSums {
    fn add_assign(&mut self, o: LossSums) {
        self.policy += o.policy;
        self.plays += o.plays;
        self.pass += o.pass;
        self.passes += o.passes;
        self.value += o.value;
        self.rows += o.rows;
    }
}

fn row_target(r: &RecordRef, soft_mix: f32) -> [f32; CARDS] {
    let mut t = [0.0f32; CARDS];
    let label = r.label();
    let n = label.count_ones() as f32;
    for (i, ti) in t.iter_mut().enumerate() {
        if label >> i & 1 == 1 {
            *ti = 1.0 / n;
        }
    }
    if !r.is_pass() && soft_mix > 0.0 {
        let soft = r.soft();
        let total: f32 = soft.iter().map(|&s| s as f32).sum();
        if total > 0.0 {
            for (ti, &s) in t.iter_mut().zip(soft) {
                *ti = (1.0 - soft_mix) * *ti + soft_mix * s as f32 / total;
            }
        }
    }
    t
}

/// Forward + backward over `rows`; gradients are scaled by `1 / norm`.
fn batch_grad(
    net: &Network,
    rows: &[RecordRef],
    cfg: &TrainConfig,
    norm: f32,
) -> (Grads, LossSums) {
    let n = rows.len();
    let mut x = Array2::<f32>::zeros((n, NUM_FEATURES));
    for (i, r) in rows.iter().enumerate() {
        for (xv, &b) in x.row_mut(i).iter_mut().zip(r.features()) {
            *xv = b as f32 / 255.0;
        }
    }
    let mut acts = vec![x];
    for l in &net.trunk {
        let mut z = acts.last().expect("input").dot(&wview(l));
        z += &bview(l);
        z.mapv_inplace(|v| v.max(0.0));
        acts.push(z);
    }
    let h = acts.last().expect("hidden");
    let head = |l: &Dense| {
        let mut o = h.dot(&wview(l));
        o += &bview(l);
        o
    };
    let (p, s, v) = (head(&net.policy), head(&net.pass), head(&net.value));
    let mut dp = Array2::<f32>::zeros((n, CARDS));
    let mut ds = Array2::<f32>::zeros((n, CARDS));
    let mut dv = Array2::<f32>::zeros((n, VALUES));
    let mut loss = LossSums {
        rows: n as f64,
        ..LossSums::default()
    };
    for (i, r) in rows.iter().enumerate() {
        let target = row_target(r, cfg.soft_mix);
        let (logits, grad, w) = if r.is_pass() {
            (s.row(i), ds.row_mut(i), cfg.pass_weight)
        } else {
            (p.row(i), dp.row_mut(i), cfg.policy_weight * r.weight())
        };
        let mut l = [0.0f32; CARDS];
        l.copy_from_slice(logits.as_slice().expect("contiguous"));
        let prob = masked_softmax(&l, r.mask());
        let mut ce = 0.0f64;
        for (j, g) in grad.into_iter().enumerate() {
            if r.mask() >> j & 1 == 1 {
                *g = w * (prob[j] - target[j]) / norm;
                if target[j] > 0.0 {
                    ce -= target[j] as f64 * (prob[j].max(1e-12) as f64).ln();
                }
            }
        }
        if r.is_pass() {
            loss.pass += ce;
            loss.passes += 1.0;
        } else {
            loss.policy += ce;
            loss.plays += 1.0;
        }
        let y = r.values();
        for j in 0..VALUES {
            let err = v[[i, j]] - y[j] as f32 / 26.0;
            dv[[i, j]] = cfg.value_weight * err / norm;
            if j == 0 {
                loss.value += (err as f64 * 26.0).powi(2);
            }
        }
    }
    let mut grads: Grads = Vec::new();
    let mut dh = dp.dot(&wview(&net.policy).t())
        + ds.dot(&wview(&net.pass).t())
        + dv.dot(&wview(&net.value).t());
    let head_grads = [(&dp, &net.policy), (&ds, &net.pass), (&dv, &net.value)]
        .map(|(d, _)| (h.t().dot(d), d.sum_axis(Axis(0))));
    for (li, l) in net.trunk.iter().enumerate().rev() {
        let a = &acts[li + 1];
        ndarray::Zip::from(&mut dh).and(a).for_each(|g, &av| {
            if av <= 0.0 {
                *g = 0.0;
            }
        });
        let prev = &acts[li];
        grads.push((prev.t().dot(&dh), dh.sum_axis(Axis(0))));
        if li > 0 {
            dh = dh.dot(&wview(l).t());
        }
    }
    grads.reverse();
    grads.extend(head_grads);
    (grads, loss)
}

/// Gradients over a batch, split across threads, summed in a fixed order.
fn parallel_grad(net: &Network, rows: &[RecordRef], cfg: &TrainConfig) -> (Grads, LossSums) {
    let norm = rows.len() as f32;
    let parts = cfg.threads.clamp(1, rows.len().max(1));
    let chunk = rows.len().div_ceil(parts);
    let results: Vec<(Grads, LossSums)> = std::thread::scope(|scope| {
        let hs: Vec<_> = rows
            .chunks(chunk)
            .map(|c| scope.spawn(move || batch_grad(net, c, cfg, norm)))
            .collect();
        hs.into_iter()
            .map(|h| h.join().expect("grad worker"))
            .collect()
    });
    let mut it = results.into_iter();
    let (mut g, mut l) = it.next().expect("at least one part");
    for (g2, l2) in it {
        for ((w, b), (w2, b2)) in g.iter_mut().zip(g2) {
            *w += &w2;
            *b += &b2;
        }
        l += l2;
    }
    (g, l)
}

/// AdamW optimiser state.
#[derive(Debug, Clone)]
pub struct Adam {
    m: Vec<(Vec<f32>, Vec<f32>)>,
    v: Vec<(Vec<f32>, Vec<f32>)>,
    t: i32,
}

impl Adam {
    pub fn new(net: &Network) -> Adam {
        let z: Vec<(Vec<f32>, Vec<f32>)> = layers(net)
            .iter()
            .map(|l| (vec![0.0; l.weights.len()], vec![0.0; l.bias.len()]))
            .collect();
        Adam {
            m: z.clone(),
            v: z,
            t: 0,
        }
    }

    fn step(&mut self, net: &mut Network, grads: &Grads, lr: f32, wd: f32) {
        const B1: f32 = 0.9;
        const B2: f32 = 0.999;
        self.t += 1;
        let c1 = 1.0 - B1.powi(self.t);
        let c2 = 1.0 - B2.powi(self.t);
        for (li, l) in layers_mut(net).into_iter().enumerate() {
            let (gw, gb) = &grads[li];
            let upd = |p: &mut [f32], g: &[f32], m: &mut [f32], v: &mut [f32], decay: f32| {
                for (((p, &g), m), v) in p.iter_mut().zip(g).zip(m.iter_mut()).zip(v.iter_mut()) {
                    *m = B1 * *m + (1.0 - B1) * g;
                    *v = B2 * *v + (1.0 - B2) * g * g;
                    *p -= lr * ((*m / c1) / ((*v / c2).sqrt() + 1e-8) + decay * *p);
                }
            };
            let (mw, mb) = &mut self.m[li];
            let (vw, vb) = &mut self.v[li];
            upd(
                &mut l.weights,
                gw.as_slice().expect("contiguous"),
                mw,
                vw,
                wd,
            );
            upd(&mut l.bias, gb.as_slice().expect("contiguous"), mb, vb, 0.0);
        }
    }
}

/// Validation metrics computed with the inference code path.
#[derive(Debug, Clone, Copy, Default)]
pub struct Metrics {
    pub plays: usize,
    pub top1: f64,
    pub policy_ce: f64,
    pub passes: usize,
    pub pass_overlap: f64,
    /// Mean squared error of the viewer's round points (points²).
    pub value_mse: f64,
    /// Variance of the viewer's round points (MSE of predicting the mean).
    pub value_var: f64,
}

impl std::fmt::Display for Metrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "play top1 {:.2}% ce {:.3} (n={}) | pass overlap {:.2}% (n={}) | value rmse {:.2} pts (std {:.2}, R² {:.3})",
            self.top1 * 100.0,
            self.policy_ce,
            self.plays,
            self.pass_overlap * 100.0,
            self.passes,
            self.value_mse.sqrt(),
            self.value_var.sqrt(),
            1.0 - self.value_mse / self.value_var.max(1e-9)
        )
    }
}

/// Evaluates a network on records using the exact inference path.
pub fn evaluate(net: &Network, buf: &[u8]) -> Metrics {
    let mut m = Metrics::default();
    let mut x = vec![0.0f32; NUM_FEATURES];
    let mut ys = Vec::new();
    let mut se = 0.0;
    for r in records(buf) {
        hearts_nn::features::dequantize(r.features(), &mut x);
        let out = net.forward(&x);
        let label = r.label();
        if r.is_pass() {
            let picks = hearts_nn::top3(&masked_softmax(&out.pass_logits, r.mask()), r.mask());
            let hit = picks.iter().filter(|c| label >> c.index() & 1 == 1).count();
            m.pass_overlap += hit as f64 / 3.0;
            m.passes += 1;
        } else {
            let p = masked_softmax(&out.policy_logits, r.mask());
            let best = hearts_nn::argmax_card(&p, r.mask()).expect("legal");
            m.top1 += (label >> best.index() & 1) as f64;
            m.policy_ce -= (p[label.trailing_zeros() as usize].max(1e-12) as f64).ln();
            m.plays += 1;
        }
        let y = r.values()[0] as f64;
        se += (out.values[0] as f64 * 26.0 - y).powi(2);
        ys.push(y);
    }
    let n = ys.len().max(1) as f64;
    let mean = ys.iter().sum::<f64>() / n;
    m.value_var = ys.iter().map(|y| (y - mean).powi(2)).sum::<f64>() / n;
    m.value_mse = se / n;
    m.top1 /= m.plays.max(1) as f64;
    m.policy_ce /= m.plays.max(1) as f64;
    m.pass_overlap /= m.passes.max(1) as f64;
    m
}

/// Splits a record buffer into (train, validation) by position.
pub fn split(buf: &[u8], val_frac: f32) -> (&[u8], &[u8]) {
    let n = buf.len() / RECORD;
    let nv = ((n as f32 * val_frac) as usize).min(n);
    buf.split_at((n - nv) * RECORD)
}

/// Runs `steps` optimiser steps of size `cfg.batch` over shuffled training records.
pub fn fit(
    net: &mut Network,
    adam: &mut Adam,
    train: &[u8],
    cfg: &TrainConfig,
    epochs: usize,
    rng: &mut Rng64,
    mut on_epoch: impl FnMut(usize, &Network, LossSums),
) {
    let recs: Vec<RecordRef> = records(train).collect();
    if recs.is_empty() {
        return;
    }
    let steps_per_epoch = recs.len().div_ceil(cfg.batch);
    let total = (steps_per_epoch * epochs) as f32;
    let warm = (total * 0.02).max(1.0);
    let mut order: Vec<usize> = (0..recs.len()).collect();
    let mut step = 0f32;
    for e in 0..epochs {
        rng.shuffle(&mut order);
        let mut sums = LossSums::default();
        for chunk in order.chunks(cfg.batch) {
            let rows: Vec<RecordRef> = chunk.iter().map(|&i| recs[i]).collect();
            let (g, l) = parallel_grad(net, &rows, cfg);
            sums += l;
            let lr = if cfg.constant_lr {
                cfg.lr
            } else if step < warm {
                cfg.lr * (step + 1.0) / warm
            } else {
                let t = (step - warm) / (total - warm).max(1.0);
                cfg.lr * (0.05 + 0.95 * 0.5 * (1.0 + (std::f32::consts::PI * t).cos()))
            };
            adam.step(net, &g, lr, cfg.weight_decay);
            step += 1.0;
        }
        on_epoch(e, net, sums);
    }
}

/// Trains a fresh (or given) network on a record buffer, printing validation metrics.
pub fn train(buf: &[u8], cfg: &TrainConfig, init: Option<Network>) -> (Network, Metrics) {
    let (tr, va) = split(buf, cfg.val_frac);
    let mut net = init.unwrap_or_else(|| Network::random(NUM_FEATURES, &cfg.hidden, cfg.seed));
    let mut adam = Adam::new(&net);
    let mut rng = Rng64::new(cfg.seed ^ 0x5eed);
    if cfg.verbose {
        eprintln!(
            "training {} params on {} records ({} validation), hidden {:?}",
            net.num_params(),
            tr.len() / RECORD,
            va.len() / RECORD,
            net.hidden()
        );
    }
    let start = std::time::Instant::now();
    fit(
        &mut net,
        &mut adam,
        tr,
        cfg,
        cfg.epochs,
        &mut rng,
        |e, net, s| {
            if cfg.verbose {
                let m = evaluate(net, va);
                eprintln!(
                    "epoch {:>3} {:>7.1}s | train ce {:.3} pass {:.3} value mse {:.1} | val {}",
                    e + 1,
                    start.elapsed().as_secs_f32(),
                    s.policy / s.plays.max(1.0),
                    s.pass / s.passes.max(1.0),
                    s.value / s.rows.max(1.0),
                    m
                );
            }
        },
    );
    let m = evaluate(&net, va);
    (net, m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::Sample;

    fn toy_buffer(n: usize, seed: u64) -> Vec<u8> {
        // Label = the legal card with the lowest index; value = number of legal cards.
        let mut rng = Rng64::new(seed);
        let mut buf = Vec::new();
        for _ in 0..n {
            let mut features = vec![0u8; NUM_FEATURES];
            let mut mask = 0u64;
            while mask.count_ones() < 3 {
                mask |= 1 << rng.index(52);
            }
            for i in 0..52 {
                if mask >> i & 1 == 1 {
                    features[52 + i] = 255;
                }
            }
            let label = 1u64 << mask.trailing_zeros();
            let k = mask.count_ones() as i8;
            Sample {
                features,
                pass: false,
                label,
                mask,
                values: [k, 0, 0, 0],
                soft: [0; 52],
                weight: 1.0,
            }
            .write_to(&mut buf);
        }
        buf
    }

    /// Finite-difference check of the analytic gradient on a tiny network.
    #[test]
    fn gradients_match_finite_differences() {
        let buf = toy_buffer(6, 1);
        let rows: Vec<RecordRef> = records(&buf).collect();
        let cfg = TrainConfig {
            threads: 1,
            soft_mix: 0.0,
            ..TrainConfig::default()
        };
        let mut net = Network::random(NUM_FEATURES, &[5, 4], 3);
        let (g, _) = batch_grad(&net, &rows, &cfg, rows.len() as f32);
        let loss = |net: &Network| -> f64 {
            let (_, l) = batch_grad(net, &rows, &cfg, 1.0);
            // policy CE + 0.5 * sum of squared value errors (in /26 units), averaged.
            let mut vsq = 0.0;
            let mut x = vec![0.0; NUM_FEATURES];
            for r in &rows {
                hearts_nn::features::dequantize(r.features(), &mut x);
                let o = net.forward(&x);
                for (v, y) in o.values.iter().zip(r.values()) {
                    vsq += 0.5 * (*v as f64 - y as f64 / 26.0).powi(2);
                }
            }
            (l.policy + vsq) / rows.len() as f64
        };
        let eps = 1e-2f32;
        // Probe a few weights in each layer that see a non-zero input.
        for (li, idx) in [(0usize, 52 * 5 + 1), (1, 3), (2, 7), (4, 2)] {
            let orig = layers(&net)[li].weights[idx];
            layers_mut(&mut net)[li].weights[idx] = orig + eps;
            let lp = loss(&net);
            layers_mut(&mut net)[li].weights[idx] = orig - eps;
            let lm = loss(&net);
            layers_mut(&mut net)[li].weights[idx] = orig;
            let numeric = (lp - lm) / (2.0 * eps as f64);
            let analytic = g[li].0.as_slice().unwrap()[idx] as f64;
            assert!(
                (numeric - analytic).abs() < 2e-3 + 0.05 * analytic.abs(),
                "layer {li} idx {idx}: numeric {numeric} analytic {analytic}"
            );
        }
    }

    #[test]
    fn learns_a_toy_rule_and_threads_agree() {
        let buf = toy_buffer(3000, 2);
        let cfg = TrainConfig {
            hidden: vec![32],
            epochs: 15,
            batch: 64,
            lr: 3e-3,
            val_frac: 0.2,
            verbose: false,
            ..TrainConfig::default()
        };
        let (net, m) = train(&buf, &cfg, None);
        assert!(m.top1 > 0.9, "top1 {}", m.top1);
        let one = TrainConfig {
            threads: 1,
            epochs: 1,
            ..cfg.clone()
        };
        let two = TrainConfig {
            threads: 2,
            epochs: 1,
            ..cfg
        };
        let (a, _) = train(&buf, &one, None);
        let (b, _) = train(&buf, &two, None);
        let diff: f32 = a.trunk[0]
            .weights
            .iter()
            .zip(&b.trunk[0].weights)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0, f32::max);
        assert!(
            diff < 1e-4,
            "thread count should not change results materially ({diff})"
        );
        let _ = net;
    }
}
