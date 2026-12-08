//! Browser audio through the Web Audio API.

use super::synth::{Sfx, synth};
use std::collections::HashMap;
use web_sys::{AudioBuffer, AudioContext, AudioContextState, DynamicsCompressorNode};

#[derive(Debug)]
pub struct WebAudio {
    ctx: AudioContext,
    /// Every effect plays into this limiter, so overlapping effects do not clip.
    limiter: DynamicsCompressorNode,
    buffers: HashMap<Sfx, AudioBuffer>,
}

impl WebAudio {
    pub fn new() -> Option<WebAudio> {
        let ctx = AudioContext::new().ok()?;
        let limiter = ctx.create_dynamics_compressor().ok()?;
        // A hard-knee, high-ratio compressor just above the loudest single effect (0.81).
        limiter.threshold().set_value(-1.0);
        limiter.knee().set_value(0.0);
        limiter.ratio().set_value(20.0);
        limiter.attack().set_value(0.001);
        limiter.release().set_value(0.05);
        limiter.connect_with_audio_node(&ctx.destination()).ok()?;
        Some(WebAudio {
            ctx,
            limiter,
            buffers: HashMap::new(),
        })
    }

    pub fn play(&mut self, sfx: Sfx, gain: f32) {
        if self.ctx.state() == AudioContextState::Suspended {
            let _ = self.ctx.resume();
        }
        if !self.buffers.contains_key(&sfx) {
            let rate = self.ctx.sample_rate();
            let samples = synth(sfx, rate as u32);
            let Ok(buffer) = self.ctx.create_buffer(1, samples.len() as u32, rate) else {
                return;
            };
            if buffer.copy_to_channel(&samples, 0).is_err() {
                return;
            }
            self.buffers.insert(sfx, buffer);
        }
        let Some(buffer) = self.buffers.get(&sfx) else {
            return;
        };
        let (Ok(source), Ok(volume)) = (self.ctx.create_buffer_source(), self.ctx.create_gain())
        else {
            return;
        };
        source.set_buffer(Some(buffer));
        volume.gain().set_value(gain);
        if source.connect_with_audio_node(&volume).is_err()
            || volume.connect_with_audio_node(&self.limiter).is_err()
        {
            return;
        }
        let _ = source.start();
    }
}
