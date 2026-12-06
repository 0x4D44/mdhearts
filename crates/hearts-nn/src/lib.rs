//! # hearts-nn
//!
//! Neural-network support for Hearts AIs, in plain Rust (no BLAS, no threads, no I/O), so
//! it compiles to `wasm32-unknown-unknown`.
//!
//! * [`features`]: a fixed encoding of a [`PlayerView`] into [`NUM_FEATURES`] floats.
//! * [`net`]: a small MLP (ReLU trunk + policy, pass and value heads).
//! * [`format`]: the compact `.hnn` weight file format.
//! * [`Model`]: the high-level API used by bots: legal-masked policy, value estimate and
//!   pass selection. [`Model::shipped`] returns the embedded, trained model.
//!
//! The model only ever sees a [`PlayerView`], so it is fair by construction.

pub mod features;
pub mod format;
pub mod net;

pub use features::{FEATURE_VERSION, NUM_FEATURES, encode, encode_into};
pub use format::{DType, LoadError};
pub use net::{CARDS, Dense, Network, Output, VALUES, masked_softmax};

use hearts_core::{Card, PlayerView, Seat};
use std::sync::OnceLock;

/// The trained model shipped with the game.
static SHIPPED_BYTES: &[u8] = include_bytes!("../weights/shipped.hnn");

/// A loaded network plus the view-level API.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    net: Network,
}

/// Policy and value from a single forward pass.
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluation {
    /// Probability of each card ([`Card::index`]); zero for illegal cards.
    pub policy: [f32; CARDS],
    /// Expected round points (after moon scoring) for each seat, by [`Seat::index`].
    pub values: [f32; 4],
}

impl Model {
    pub fn new(net: Network) -> Model {
        assert_eq!(
            net.inputs(),
            NUM_FEATURES,
            "network input width must match the feature encoding"
        );
        Model { net }
    }

    /// Loads a model from `.hnn` bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Model, LoadError> {
        let net = format::from_bytes(bytes)?;
        if net.inputs() != NUM_FEATURES {
            return Err(LoadError::Malformed(
                "input width does not match the feature encoding",
            ));
        }
        Ok(Model { net })
    }

    /// Serialises the model.
    pub fn to_bytes(&self, dtype: DType) -> Vec<u8> {
        format::to_bytes(&self.net, dtype)
    }

    /// The embedded model (parsed once).
    pub fn shipped() -> &'static Model {
        static MODEL: OnceLock<Model> = OnceLock::new();
        MODEL.get_or_init(|| Model::from_bytes(SHIPPED_BYTES).expect("embedded weights are valid"))
    }

    pub fn network(&self) -> &Network {
        &self.net
    }

    /// Size of the shipped weight file in bytes.
    pub fn shipped_size() -> usize {
        SHIPPED_BYTES.len()
    }

    /// Raw forward pass on a view.
    pub fn forward(&self, view: &PlayerView) -> Output {
        self.net.forward(&encode(view))
    }

    /// Legal-masked move probabilities, indexed by [`Card::index`]. All zeros when it is
    /// not this seat's turn.
    pub fn policy(&self, view: &PlayerView) -> [f32; CARDS] {
        let h = self.net.trunk_forward(&encode(view));
        let logits: [f32; CARDS] = Network::head(&self.net.policy, &h);
        masked_softmax(&logits, view.legal_plays().bits())
    }

    /// Expected round points (after moon scoring) for the viewing seat. Lower is better.
    pub fn value(&self, view: &PlayerView) -> f32 {
        self.values(view)[view.seat().index()]
    }

    /// Expected round points for every seat, indexed by [`Seat::index`].
    pub fn values(&self, view: &PlayerView) -> [f32; 4] {
        let h = self.net.trunk_forward(&encode(view));
        let rel: [f32; VALUES] = Network::head(&self.net.value, &h);
        absolute_values(view.seat(), &rel)
    }

    /// Policy and values from one trunk evaluation.
    pub fn evaluate(&self, view: &PlayerView) -> Evaluation {
        let out = self.net.forward(&encode(view));
        Evaluation {
            policy: masked_softmax(&out.policy_logits, view.legal_plays().bits()),
            values: absolute_values(view.seat(), &out.values),
        }
    }

    /// The most probable legal card. Panics if there are no legal plays.
    pub fn best_play(&self, view: &PlayerView) -> Card {
        let p = self.policy(view);
        argmax_card(&p, view.legal_plays().bits()).expect("no legal plays")
    }

    /// Pass scores: softmax of the pass head over the cards in hand (higher = pass it).
    pub fn pass_scores(&self, view: &PlayerView) -> [f32; CARDS] {
        let h = self.net.trunk_forward(&encode(view));
        let logits: [f32; CARDS] = Network::head(&self.net.pass, &h);
        masked_softmax(&logits, view.hand().bits())
    }

    /// The three cards with the highest pass scores. Panics with fewer than three cards.
    pub fn choose_pass(&self, view: &PlayerView) -> [Card; 3] {
        top3(&self.pass_scores(view), view.hand().bits())
    }
}

/// Converts relative-seat values (fractions of 26) into points by absolute seat.
pub fn absolute_values(me: Seat, rel: &[f32; VALUES]) -> [f32; 4] {
    let mut out = [0.0; 4];
    for (r, v) in rel.iter().enumerate() {
        out[me.offset(r).index()] = v * 26.0;
    }
    out
}

/// The highest-scoring card within `mask`, ties broken by lowest index.
pub fn argmax_card(scores: &[f32; CARDS], mask: u64) -> Option<Card> {
    let mut best: Option<(usize, f32)> = None;
    for (i, &s) in scores.iter().enumerate() {
        if mask >> i & 1 == 1 && best.is_none_or(|(_, b)| s > b) {
            best = Some((i, s));
        }
    }
    best.map(|(i, _)| Card::from_index(i as u8))
}

/// The three highest-scoring cards within `mask`. Panics if the mask has fewer than three.
pub fn top3(scores: &[f32; CARDS], mut mask: u64) -> [Card; 3] {
    let mut pick = [Card::TWO_OF_CLUBS; 3];
    for p in &mut pick {
        let c = argmax_card(scores, mask).expect("need at least three cards to pass");
        mask &= !(1u64 << c.index());
        *p = c;
    }
    pick
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Game, Rules};

    #[test]
    fn shipped_model_loads_and_plays_a_full_game_legally() {
        let m = Model::shipped();
        assert!(Model::shipped_size() < 2 * 1024 * 1024);
        let mut g = Game::new(Rules::default(), 11);
        while !g.is_over() {
            let seat = g.awaiting()[0];
            let v = g.view(seat);
            let a = if v.is_my_turn() {
                let p = m.policy(&v);
                let total: f32 = p.iter().sum();
                assert!((total - 1.0).abs() < 1e-4);
                let c = m.best_play(&v);
                assert!(v.legal_plays().contains(c));
                assert!(m.value(&v).is_finite());
                Action::Play { seat, card: c }
            } else {
                let cards = m.choose_pass(&v);
                assert!(cards.iter().all(|c| v.hand().contains(*c)));
                Action::Pass { seat, cards }
            };
            g.apply(a).unwrap();
        }
    }

    #[test]
    fn evaluate_matches_separate_calls() {
        let m = Model::new(Network::random(NUM_FEATURES, &[32], 5));
        let g = Game::new(
            Rules {
                passing: false,
                ..Rules::default()
            },
            4,
        );
        let seat = g.awaiting()[0];
        let v = g.view(seat);
        let e = m.evaluate(&v);
        assert_eq!(e.policy, m.policy(&v));
        assert_eq!(e.values, m.values(&v));
        assert_eq!(e.values[seat.index()], m.value(&v));
        assert_eq!(m.best_play(&v), Card::TWO_OF_CLUBS);
    }

    #[test]
    fn top3_picks_distinct_highest() {
        let mut s = [0.0; CARDS];
        s[1] = 0.5;
        s[2] = 0.9;
        s[3] = 0.1;
        s[4] = 0.7;
        s[5] = 5.0; // not in mask
        let mask = 0b11110;
        let p = top3(&s, mask);
        assert_eq!(p.map(|c| c.index()), [2, 4, 1]);
    }

    #[test]
    fn absolute_values_rotate() {
        let v = absolute_values(Seat::South, &[0.0, 0.5, 1.0, 0.25]);
        assert_eq!(v[Seat::South.index()], 0.0);
        assert_eq!(v[Seat::West.index()], 13.0);
        assert_eq!(v[Seat::North.index()], 26.0);
        assert_eq!(v[Seat::East.index()], 6.5);
    }
}
