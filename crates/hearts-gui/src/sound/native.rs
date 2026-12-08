//! Desktop audio output through cpal with a tiny software mixer.

use super::limiter::Limiter;
use super::synth::{Sfx, synth};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

struct Voice {
    samples: Arc<[f32]>,
    pos: usize,
    gain: f32,
}

type Voices = Arc<Mutex<Vec<Voice>>>;

pub struct NativeAudio {
    _stream: cpal::Stream,
    voices: Voices,
    bank: HashMap<Sfx, Arc<[f32]>>,
}

impl std::fmt::Debug for NativeAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeAudio")
            .field("effects", &self.bank.len())
            .finish()
    }
}

impl NativeAudio {
    pub fn new() -> Option<NativeAudio> {
        let device = cpal::default_host().default_output_device()?;
        let supported = device.default_output_config().ok()?;
        let format = supported.sample_format();
        let config = supported.config();
        let voices: Voices = Arc::new(Mutex::new(Vec::new()));
        let stream = match format {
            SampleFormat::F32 => build::<f32>(&device, config, voices.clone()),
            SampleFormat::I16 => build::<i16>(&device, config, voices.clone()),
            SampleFormat::U16 => build::<u16>(&device, config, voices.clone()),
            SampleFormat::I32 => build::<i32>(&device, config, voices.clone()),
            _ => None,
        }?;
        stream.play().ok()?;
        let rate = config.sample_rate;
        let bank = Sfx::ALL
            .into_iter()
            .map(|s| (s, Arc::from(synth(s, rate))))
            .collect();
        Some(NativeAudio {
            _stream: stream,
            voices,
            bank,
        })
    }

    pub fn play(&mut self, sfx: Sfx, gain: f32) {
        let Some(samples) = self.bank.get(&sfx) else {
            return;
        };
        if let Ok(mut v) = self.voices.lock() {
            if v.len() >= 16 {
                v.remove(0);
            }
            v.push(Voice {
                samples: samples.clone(),
                pos: 0,
                gain,
            });
        }
    }
}

fn build<T>(device: &cpal::Device, config: StreamConfig, voices: Voices) -> Option<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    let mut limiter = Limiter::default();
    device
        .build_output_stream::<T, _, _>(
            config,
            move |out: &mut [T], _| {
                let Ok(mut voices) = voices.lock() else {
                    return;
                };
                for frame in out.chunks_mut(channels) {
                    let mut v = 0.0f32;
                    for voice in voices.iter_mut() {
                        if let Some(s) = voice.samples.get(voice.pos) {
                            v += s * voice.gain;
                            voice.pos += 1;
                        }
                    }
                    let sample = T::from_sample(limiter.process(v).clamp(-1.0, 1.0));
                    for o in frame.iter_mut() {
                        *o = sample;
                    }
                }
                voices.retain(|voice| voice.pos < voice.samples.len());
            },
            |err| log::warn!("audio stream error: {err}"),
            None,
        )
        .ok()
}
