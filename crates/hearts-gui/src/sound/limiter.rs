//! Keeps the desktop mix below full scale when effects overlap (a deal burst plus a cue).

/// Peak the mix is held under. Every single effect peaks at 0.81 or less (see
/// `synth`), so one effect on its own passes through unchanged.
pub const CEILING: f32 = 0.9;

/// Fraction of the remaining gap closed per sample when the gain recovers: about 50 ms
/// at 44.1 kHz.
const RELEASE: f32 = 0.0005;

/// A peak limiter: the gain drops at once when a sample would exceed [`CEILING`] and
/// recovers smoothly, so overlapping effects never clip (a hard clip is an audible crack).
#[derive(Debug, Clone, Copy)]
pub struct Limiter {
    gain: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Limiter { gain: 1.0 }
    }
}

impl Limiter {
    pub fn process(&mut self, v: f32) -> f32 {
        let target = if v.abs() * self.gain > CEILING {
            CEILING / v.abs()
        } else {
            1.0
        };
        if target < self.gain {
            self.gain = target;
        } else {
            self.gain += (target - self.gain) * RELEASE;
        }
        v * self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sound::synth::{Sfx, synth};

    #[test]
    fn a_single_effect_passes_unchanged() {
        for sfx in Sfx::ALL {
            let mut l = Limiter::default();
            for s in synth(sfx, 44_100) {
                assert_eq!(l.process(s), s, "{sfx:?}");
            }
        }
    }

    #[test]
    fn overlapping_effects_never_exceed_the_ceiling() {
        // The start of a round: deal flicks on top of each other plus the turn cue.
        let rate = 44_100;
        let parts = [
            synth(Sfx::Deal, rate),
            synth(Sfx::Deal, rate),
            synth(Sfx::YourTurn, rate),
            synth(Sfx::Pass, rate),
        ];
        let len = parts.iter().map(Vec::len).max().unwrap();
        let mix: Vec<f32> = (0..len)
            .map(|i| parts.iter().filter_map(|p| p.get(i)).sum())
            .collect();
        assert!(mix.iter().any(|v| v.abs() > 1.0), "the raw mix should clip");
        let mut l = Limiter::default();
        for v in mix {
            assert!(l.process(v).abs() <= CEILING + 1e-6);
        }
    }

    #[test]
    fn gain_recovers_after_a_loud_burst() {
        let mut l = Limiter::default();
        l.process(3.0);
        for _ in 0..44_100 {
            l.process(0.0);
        }
        assert!((l.process(0.5) - 0.5).abs() < 1e-3);
    }
}
