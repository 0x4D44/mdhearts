//! Sound effects: synthesized buffers played through cpal (desktop) or Web Audio (browser).

#[cfg(any(test, all(not(target_arch = "wasm32"), feature = "native-audio")))]
mod limiter;
pub mod synth;

#[cfg(all(not(target_arch = "wasm32"), feature = "native-audio"))]
mod native;
#[cfg(target_arch = "wasm32")]
mod web;

pub use synth::Sfx;

#[cfg(all(not(target_arch = "wasm32"), feature = "native-audio"))]
type Backend = native::NativeAudio;
#[cfg(target_arch = "wasm32")]
type Backend = web::WebAudio;
#[cfg(all(not(target_arch = "wasm32"), not(feature = "native-audio")))]
type Backend = Silent;

/// Plays nothing (desktop builds without the `native-audio` feature).
#[cfg(all(not(target_arch = "wasm32"), not(feature = "native-audio")))]
#[derive(Debug)]
pub struct Silent;

#[cfg(all(not(target_arch = "wasm32"), not(feature = "native-audio")))]
impl Silent {
    fn new() -> Option<Silent> {
        None
    }

    fn play(&mut self, _sfx: Sfx, _gain: f32) {}
}

/// The app's sound player. Audio output is opened lazily on the first sound, which on the
/// web happens after a user gesture (browsers block audio before one).
#[derive(Debug, Default)]
pub struct Sound {
    backend: Option<Backend>,
    failed: bool,
    pub enabled: bool,
    pub volume: f32,
    /// Browsers only allow audio after the user has interacted with the page.
    pub unlocked: bool,
    last: Vec<(Sfx, f64)>,
}

impl Sound {
    pub fn new(enabled: bool, volume: f32) -> Sound {
        Sound {
            enabled,
            volume,
            unlocked: !cfg!(target_arch = "wasm32"),
            ..Sound::default()
        }
    }

    /// Plays `sfx` unless sound is off. Repeats of the same effect closer than 40 ms are
    /// dropped so bursts (dealing) do not pile up.
    pub fn play(&mut self, sfx: Sfx, now: f64) {
        if !self.enabled || self.volume <= 0.0 || self.failed || !self.unlocked {
            return;
        }
        if let Some(entry) = self.last.iter_mut().find(|(s, _)| *s == sfx) {
            if now - entry.1 < 0.04 && now >= entry.1 {
                return;
            }
            entry.1 = now;
        } else {
            self.last.push((sfx, now));
        }
        if self.backend.is_none() {
            self.backend = Backend::new();
            if self.backend.is_none() {
                self.failed = true;
                log::warn!("audio output unavailable; sound disabled");
                return;
            }
        }
        if let Some(b) = &mut self.backend {
            b.play(sfx, self.volume);
        }
    }
}
