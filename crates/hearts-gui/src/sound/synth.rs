//! Sound effects synthesized at runtime (no audio files, so no licensing questions).
//!
//! Every effect is a short mono `f32` buffer built from noise bursts and bell-like tones.
//! Generation is deterministic and fast (well under a millisecond per effect).
// Desktop builds without the `native-audio` feature never play these buffers.
#![cfg_attr(
    all(not(target_arch = "wasm32"), not(feature = "native-audio")),
    allow(dead_code)
)]

use std::f32::consts::TAU;

/// The game's sound effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sfx {
    Deal,
    Play,
    Collect,
    Pass,
    HeartsBroken,
    Queen,
    YourTurn,
    Moon,
    Win,
    Lose,
    Hint,
    Invalid,
}

impl Sfx {
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub const ALL: [Sfx; 12] = [
        Sfx::Deal,
        Sfx::Play,
        Sfx::Collect,
        Sfx::Pass,
        Sfx::HeartsBroken,
        Sfx::Queen,
        Sfx::YourTurn,
        Sfx::Moon,
        Sfx::Win,
        Sfx::Lose,
        Sfx::Hint,
        Sfx::Invalid,
    ];
}

/// Renders `sfx` at `rate` samples per second, peak-normalized.
pub fn synth(sfx: Sfx, rate: u32) -> Vec<f32> {
    let mut b = Buf::new(rate as f32);
    match sfx {
        Sfx::Deal => b.flick(0.0, 0.5, 11),
        Sfx::Play => {
            b.noise(0.0, 0.055, 0.009, 0.35, 0.9, 3);
            b.tone(0.0, 140.0, 0.06, 0.002, 0.016, 0.55, &[1.0]);
        }
        Sfx::Collect => b.swish(0.0, 0.24, 0.7),
        Sfx::Pass => {
            for (i, t) in [0.0, 0.07, 0.14].into_iter().enumerate() {
                b.flick(t, 0.6, 20 + i as u32);
            }
        }
        Sfx::HeartsBroken => {
            b.bell(0.0, 659.3, 0.6, 0.5);
            b.bell(0.12, 880.0, 0.7, 0.5);
        }
        Sfx::Queen => {
            b.tone(
                0.0,
                146.8,
                0.5,
                0.01,
                0.25,
                0.6,
                &[1.0, 0.0, 0.33, 0.0, 0.2],
            );
            b.tone(
                0.28,
                110.0,
                0.8,
                0.01,
                0.4,
                0.7,
                &[1.0, 0.0, 0.33, 0.0, 0.2],
            );
        }
        Sfx::YourTurn => b.bell(0.0, 987.8, 0.45, 0.35),
        Sfx::Moon => {
            for (i, f) in [523.3, 659.3, 784.0, 1046.5, 1318.5]
                .into_iter()
                .enumerate()
            {
                b.bell(i as f32 * 0.09, f, 0.9, 0.45);
            }
            for f in [523.3, 659.3, 784.0, 1046.5] {
                b.bell(0.5, f, 1.4, 0.3);
            }
        }
        Sfx::Win => {
            for (i, f) in [392.0, 523.3, 659.3, 784.0].into_iter().enumerate() {
                b.bell(i as f32 * 0.12, f, 0.7, 0.5);
            }
        }
        Sfx::Lose => {
            for (i, f) in [392.0, 311.1, 261.6].into_iter().enumerate() {
                b.tone(i as f32 * 0.22, f, 0.5, 0.01, 0.25, 0.45, &[1.0, 0.0, 0.2]);
            }
        }
        Sfx::Hint => {
            b.tone(0.0, 1318.5, 0.06, 0.003, 0.03, 0.3, &[1.0]);
            b.tone(0.07, 1760.0, 0.09, 0.003, 0.04, 0.3, &[1.0]);
        }
        Sfx::Invalid => b.tone(
            0.0,
            110.0,
            0.12,
            0.004,
            0.05,
            0.35,
            &[1.0, 0.0, 0.33, 0.0, 0.2, 0.0, 0.14],
        ),
    }
    b.finish(0.8)
}

struct Buf {
    rate: f32,
    data: Vec<f32>,
}

impl Buf {
    fn new(rate: f32) -> Buf {
        Buf {
            rate,
            data: Vec::new(),
        }
    }

    fn slot(&mut self, start: f32, dur: f32) -> (usize, usize) {
        let s = (start * self.rate) as usize;
        let n = (dur * self.rate) as usize;
        if self.data.len() < s + n {
            self.data.resize(s + n, 0.0);
        }
        (s, n)
    }

    /// A tone with harmonics, linear attack and exponential decay (time constant `tau`).
    #[allow(clippy::too_many_arguments)]
    fn tone(
        &mut self,
        start: f32,
        freq: f32,
        dur: f32,
        attack: f32,
        tau: f32,
        amp: f32,
        harmonics: &[f32],
    ) {
        let (s, n) = self.slot(start, dur);
        let rate = self.rate;
        for i in 0..n {
            let t = i as f32 / rate;
            let env = (t / attack).min(1.0) * (-t / tau).exp() * fade_out(i, n);
            let mut v = 0.0;
            for (k, h) in harmonics.iter().enumerate() {
                if *h != 0.0 {
                    v += h * (TAU * freq * (k + 1) as f32 * t).sin();
                }
            }
            self.data[s + i] += amp * env * v;
        }
    }

    /// A bell: slightly inharmonic partials with a long decay.
    fn bell(&mut self, start: f32, freq: f32, dur: f32, amp: f32) {
        let (s, n) = self.slot(start, dur);
        let rate = self.rate;
        let partials = [
            (1.0, 1.0, 1.0),
            (2.01, 0.35, 0.6),
            (3.02, 0.12, 0.4),
            (4.17, 0.06, 0.25),
        ];
        for i in 0..n {
            let t = i as f32 / rate;
            let attack = (t / 0.004).min(1.0);
            let mut v = 0.0;
            for (ratio, gain, decay_scale) in partials {
                v +=
                    gain * (TAU * freq * ratio * t).sin() * (-t / (dur * 0.35 * decay_scale)).exp();
            }
            self.data[s + i] += amp * attack * v * fade_out(i, n);
        }
    }

    /// Filtered noise with exponential decay. `lowpass` in 0..1 (1 = unfiltered).
    fn noise(&mut self, start: f32, dur: f32, tau: f32, lowpass: f32, amp: f32, seed: u32) {
        let (s, n) = self.slot(start, dur);
        let mut rng = Noise::new(seed);
        let mut lp = 0.0;
        for i in 0..n {
            let t = i as f32 / self.rate;
            lp += lowpass * (rng.next() - lp);
            self.data[s + i] += amp * lp * (-t / tau).exp() * fade_out(i, n);
        }
    }

    /// A short, bright card flick (high-passed noise).
    fn flick(&mut self, start: f32, amp: f32, seed: u32) {
        let (s, n) = self.slot(start, 0.035);
        let mut rng = Noise::new(seed);
        let mut lp = 0.0;
        for i in 0..n {
            let t = i as f32 / self.rate;
            let x = rng.next();
            lp += 0.2 * (x - lp);
            let attack = (t / 0.002).min(1.0);
            self.data[s + i] += amp * (x - lp) * attack * (-t / 0.006).exp();
        }
    }

    /// A swish: noise through a sweeping low-pass with a smooth swell.
    fn swish(&mut self, start: f32, dur: f32, amp: f32) {
        let (s, n) = self.slot(start, dur);
        let mut rng = Noise::new(7);
        let mut lp = 0.0;
        for i in 0..n {
            let p = i as f32 / n as f32;
            let cutoff = 0.03 + 0.35 * p;
            lp += cutoff * (rng.next() - lp);
            self.data[s + i] += amp * lp * (std::f32::consts::PI * p).sin().powf(1.5);
        }
    }

    fn finish(mut self, peak: f32) -> Vec<f32> {
        let max = self.data.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        if max > 0.0 {
            let k = peak / max;
            for v in &mut self.data {
                *v *= k;
            }
        }
        self.data
    }
}

/// Short linear fade over the last 3 ms to avoid clicks.
fn fade_out(i: usize, n: usize) -> f32 {
    let tail = 132.min(n);
    let left = n - i;
    if left < tail {
        left as f32 / tail as f32
    } else {
        1.0
    }
}

/// Deterministic white noise in -1..1.
struct Noise(u32);

impl Noise {
    fn new(seed: u32) -> Noise {
        Noise(seed.wrapping_mul(2_654_435_761).max(1))
    }

    fn next(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_effect_is_short_bounded_and_audible() {
        for rate in [44_100, 48_000] {
            for sfx in Sfx::ALL {
                let s = synth(sfx, rate);
                assert!(!s.is_empty(), "{sfx:?}");
                assert!(s.len() < rate as usize * 3, "{sfx:?} too long");
                let peak = s.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                assert!(peak > 0.5 && peak <= 0.81, "{sfx:?} peak {peak}");
                assert!(s.iter().all(|v| v.is_finite()));
                // Ends quietly (no click at the end).
                assert!(s.last().unwrap().abs() < 0.05, "{sfx:?}");
            }
        }
    }

    #[test]
    fn synthesis_is_deterministic() {
        assert_eq!(synth(Sfx::Collect, 44_100), synth(Sfx::Collect, 44_100));
    }
}
