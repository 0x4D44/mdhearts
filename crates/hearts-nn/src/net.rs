//! A small multi-layer perceptron: a ReLU trunk shared by three linear heads.
//!
//! * `policy`: 52 logits, one per card ([`hearts_core::Card::index`]); masked to legal plays.
//! * `pass`: 52 logits; the three highest cards in hand are passed.
//! * `value`: 4 outputs, the expected round points / 26 for each *relative* seat
//!   (0 = viewer, 1 = left, 2 = across, 3 = right).
//!
//! Weights are stored input-major (`w[i * outputs + j]`), so `y = x · W + b`. Inference
//! skips zero inputs, which makes the first layer cost proportional to the number of
//! non-zero features rather than the input width.

use hearts_core::Rng64;

/// Number of policy and pass outputs (one per card).
pub const CARDS: usize = 52;
/// Number of value outputs (one per relative seat).
pub const VALUES: usize = 4;

/// A fully connected layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Dense {
    pub inputs: usize,
    pub outputs: usize,
    /// `inputs × outputs`, input-major.
    pub weights: Vec<f32>,
    pub bias: Vec<f32>,
}

impl Dense {
    pub fn zeros(inputs: usize, outputs: usize) -> Dense {
        Dense {
            inputs,
            outputs,
            weights: vec![0.0; inputs * outputs],
            bias: vec![0.0; outputs],
        }
    }

    /// Uniform initialisation in `±scale * sqrt(6 / inputs)` (He-uniform when `scale = 1`).
    pub fn random(inputs: usize, outputs: usize, scale: f32, rng: &mut Rng64) -> Dense {
        let a = scale * (6.0 / inputs as f32).sqrt();
        let weights = (0..inputs * outputs)
            .map(|_| (rng.unit_f64() as f32 * 2.0 - 1.0) * a)
            .collect();
        Dense {
            inputs,
            outputs,
            weights,
            bias: vec![0.0; outputs],
        }
    }

    pub fn num_params(&self) -> usize {
        self.weights.len() + self.bias.len()
    }

    /// `y = x · W + b`, skipping zero inputs.
    pub fn forward(&self, x: &[f32], y: &mut [f32]) {
        debug_assert_eq!(x.len(), self.inputs);
        debug_assert_eq!(y.len(), self.outputs);
        y.copy_from_slice(&self.bias);
        for (i, &xi) in x.iter().enumerate() {
            if xi == 0.0 {
                continue;
            }
            let row = &self.weights[i * self.outputs..(i + 1) * self.outputs];
            for (yj, &w) in y.iter_mut().zip(row) {
                *yj += xi * w;
            }
        }
    }
}

/// Raw outputs of one forward pass.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub policy_logits: [f32; CARDS],
    pub pass_logits: [f32; CARDS],
    /// Expected round points / 26 per relative seat.
    pub values: [f32; VALUES],
}

/// The network: trunk layers (ReLU) followed by three linear heads.
#[derive(Debug, Clone, PartialEq)]
pub struct Network {
    pub trunk: Vec<Dense>,
    pub policy: Dense,
    pub pass: Dense,
    pub value: Dense,
    /// Free-form description stored in the weight file (training provenance).
    pub description: String,
}

impl Network {
    /// A freshly initialised network with the given hidden widths.
    pub fn random(inputs: usize, hidden: &[usize], seed: u64) -> Network {
        let mut rng = Rng64::new(seed);
        let mut trunk = Vec::new();
        let mut width = inputs;
        for &h in hidden {
            trunk.push(Dense::random(width, h, 1.0, &mut rng));
            width = h;
        }
        Network {
            trunk,
            policy: Dense::random(width, CARDS, 0.1, &mut rng),
            pass: Dense::random(width, CARDS, 0.1, &mut rng),
            value: Dense::random(width, VALUES, 0.1, &mut rng),
            description: String::new(),
        }
    }

    pub fn inputs(&self) -> usize {
        self.trunk.first().map_or(self.policy.inputs, |l| l.inputs)
    }

    /// Widths of the hidden layers.
    pub fn hidden(&self) -> Vec<usize> {
        self.trunk.iter().map(|l| l.outputs).collect()
    }

    pub fn num_params(&self) -> usize {
        self.trunk.iter().map(Dense::num_params).sum::<usize>()
            + self.policy.num_params()
            + self.pass.num_params()
            + self.value.num_params()
    }

    /// Runs the trunk and returns the last hidden activation.
    pub fn trunk_forward(&self, features: &[f32]) -> Vec<f32> {
        assert_eq!(
            features.len(),
            self.inputs(),
            "feature vector has the wrong length"
        );
        let mut x = features.to_vec();
        for layer in &self.trunk {
            let mut y = vec![0.0; layer.outputs];
            layer.forward(&x, &mut y);
            for v in &mut y {
                *v = v.max(0.0);
            }
            x = y;
        }
        x
    }

    /// Applies one head to a trunk activation.
    pub fn head<const N: usize>(head: &Dense, hidden: &[f32]) -> [f32; N] {
        let mut out = [0.0; N];
        head.forward(hidden, &mut out);
        out
    }

    /// Full forward pass (all heads).
    pub fn forward(&self, features: &[f32]) -> Output {
        let h = self.trunk_forward(features);
        Output {
            policy_logits: Network::head(&self.policy, &h),
            pass_logits: Network::head(&self.pass, &h),
            values: Network::head(&self.value, &h),
        }
    }
}

/// Softmax of `logits` restricted to the cards in `mask` (bit `i` = card index `i`).
/// Entries outside the mask are zero. Returns all zeros if the mask is empty.
pub fn masked_softmax(logits: &[f32; CARDS], mask: u64) -> [f32; CARDS] {
    let mut out = [0.0; CARDS];
    let mut max = f32::NEG_INFINITY;
    for (i, &l) in logits.iter().enumerate() {
        if mask >> i & 1 == 1 {
            max = max.max(l);
        }
    }
    if max == f32::NEG_INFINITY {
        return out;
    }
    let mut sum = 0.0;
    for (i, &l) in logits.iter().enumerate() {
        if mask >> i & 1 == 1 {
            let e = libm::expf(l - max);
            out[i] = e;
            sum += e;
        }
    }
    for v in &mut out {
        *v /= sum;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dense_matches_naive_product() {
        let mut rng = Rng64::new(3);
        let l = Dense::random(5, 3, 1.0, &mut rng);
        let x = [0.5, 0.0, 1.0, -2.0, 0.25];
        let mut y = [0.0; 3];
        l.forward(&x, &mut y);
        for j in 0..3 {
            let mut s = l.bias[j];
            for i in 0..5 {
                s += x[i] * l.weights[i * 3 + j];
            }
            assert!((s - y[j]).abs() < 1e-6);
        }
    }

    #[test]
    fn masked_softmax_respects_mask() {
        let mut logits = [0.0; CARDS];
        logits[3] = 2.0;
        logits[7] = 1.0;
        logits[9] = 100.0; // masked out
        let p = masked_softmax(&logits, (1 << 3) | (1 << 7));
        assert!((p[3] + p[7] - 1.0).abs() < 1e-6);
        assert!(p[3] > p[7]);
        assert_eq!(p[9], 0.0);
        assert_eq!(masked_softmax(&logits, 0), [0.0; CARDS]);
    }

    #[test]
    fn network_shapes() {
        let n = Network::random(10, &[8, 6], 1);
        assert_eq!(n.inputs(), 10);
        assert_eq!(n.hidden(), vec![8, 6]);
        let out = n.forward(&[1.0; 10]);
        assert!(out.values.iter().all(|v| v.is_finite()));
        assert_eq!(
            n.num_params(),
            10 * 8 + 8 + 8 * 6 + 6 + 2 * (6 * 52 + 52) + 6 * 4 + 4
        );
    }
}
