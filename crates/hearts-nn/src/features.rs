//! Fixed feature encoding of a [`PlayerView`].
//!
//! Every feature is in `[0, 1]` and most are binary, so the vector is sparse (typically
//! 40–80 non-zeros out of [`NUM_FEATURES`]). Seats are encoded *relative* to the viewer:
//! `0` = me, `1` = left (plays after me), `2` = across, `3` = right. Card blocks use
//! [`Card::index`] order (`suit * 13 + rank`, suits clubs, diamonds, spades, hearts).
//!
//! The layout is versioned by [`FEATURE_VERSION`]; weight files record the version they
//! were trained with and the loader rejects mismatches.

use hearts_core::{Card, CardSet, MoonScoring, PassDirection, Phase, PlayerView, Seat, Suit};

/// Bump whenever the layout or meaning of any feature changes.
pub const FEATURE_VERSION: u32 = 1;

/// Offsets of each block (see [`encode`]).
pub mod layout {
    pub const HAND: usize = 0;
    pub const LEGAL: usize = HAND + 52;
    pub const UNSEEN: usize = LEGAL + 52;
    /// Cards in the current trick, one 52-block per other relative seat (1, 2, 3).
    pub const TRICK: usize = UNSEEN + 52;
    /// Cards I passed that the receiver still holds.
    pub const KNOWN: usize = TRICK + 3 * 52;
    /// One-hot relative seat (1..=3) of the receiver of my pass.
    pub const KNOWN_SEAT: usize = KNOWN + 52;
    /// Known voids of relative seats 1..=3, four suits each.
    pub const VOIDS: usize = KNOWN_SEAT + 3;
    /// Per relative seat: points taken / 26, has any points, has the queen of spades.
    pub const TAKEN: usize = VOIDS + 12;
    /// Phase, direction, trick position, lead suit, flags, trick count.
    pub const STATE: usize = TAKEN + 12;
    /// Game scores per relative seat / 128.
    pub const SCORES: usize = STATE + 16;
    /// Suit counts (mine, unseen), unseen penalty, trick penalty, current winner.
    pub const COUNTS: usize = SCORES + 4;
    /// Rule flags.
    pub const RULES: usize = COUNTS + 4 + 4 + 1 + 1 + 4;
    pub const END: usize = RULES + 4;
}

/// Length of the feature vector.
pub const NUM_FEATURES: usize = layout::END;

/// Relative index of `other` as seen from `me` (0 = me, 1 = left, 2 = across, 3 = right).
pub fn rel(me: Seat, other: Seat) -> usize {
    me.distance_to(other)
}

fn set_cards(out: &mut [f32], base: usize, cards: CardSet) {
    for c in cards {
        out[base + c.index() as usize] = 1.0;
    }
}

/// Encodes `view` into `out` (which must have length [`NUM_FEATURES`]).
pub fn encode_into(view: &PlayerView, out: &mut [f32]) {
    use layout::*;
    assert_eq!(
        out.len(),
        NUM_FEATURES,
        "feature buffer has the wrong length"
    );
    out.fill(0.0);
    let me = view.seat();
    let hand = view.hand();
    set_cards(out, HAND, hand);
    set_cards(out, LEGAL, view.legal_plays());
    let unseen = view.unseen();
    set_cards(out, UNSEEN, unseen);

    let trick = view.current_trick();
    for (s, c) in trick.plays() {
        let r = rel(me, s);
        if r > 0 {
            out[TRICK + (r - 1) * 52 + c.index() as usize] = 1.0;
        }
    }

    if let Some(to) = view.passed_to() {
        let known = view.known_cards_of(to);
        set_cards(out, KNOWN, known);
        let r = rel(me, to);
        if r > 0 && view.passed().is_some() {
            out[KNOWN_SEAT + r - 1] = 1.0;
        }
    }

    for r in 1..4 {
        let voids = view.known_voids(me.offset(r));
        for (i, v) in voids.iter().enumerate() {
            if *v {
                out[VOIDS + (r - 1) * 4 + i] = 1.0;
            }
        }
    }

    let pts = view.points_taken();
    for r in 0..4 {
        let s = me.offset(r);
        let p = pts[s.index()];
        out[TAKEN + r * 3] = (p.max(0) as f32 / 26.0).min(1.0);
        out[TAKEN + r * 3 + 1] = if view.taken(s).penalty() > 0 {
            1.0
        } else {
            0.0
        };
        out[TAKEN + r * 3 + 2] = if view.taken(s).contains(Card::QUEEN_OF_SPADES) {
            1.0
        } else {
            0.0
        };
    }

    // STATE: [passing, dir L/R/A/H (4), my position in trick (4), lead suit (4),
    //         hearts broken, first trick, tricks done / 13]
    out[STATE] = if view.phase() == Phase::Passing {
        1.0
    } else {
        0.0
    };
    let d = match view.direction() {
        PassDirection::Left => 0,
        PassDirection::Right => 1,
        PassDirection::Across => 2,
        PassDirection::Hold => 3,
    };
    out[STATE + 1 + d] = 1.0;
    if view.phase() == Phase::Playing {
        out[STATE + 5 + trick.len().min(3)] = 1.0;
    }
    if let Some(lead) = trick.lead_suit() {
        out[STATE + 9 + lead.index()] = 1.0;
    }
    out[STATE + 13] = if view.hearts_broken() { 1.0 } else { 0.0 };
    out[STATE + 14] = if view.is_first_trick() { 1.0 } else { 0.0 };
    out[STATE + 15] = view.completed_tricks().len() as f32 / 13.0;

    let scores = view.scores();
    for r in 0..4 {
        let s = me.offset(r);
        out[SCORES + r] = (scores[s.index()].max(0) as f32 / 128.0).min(1.0);
    }

    for s in Suit::ALL {
        out[COUNTS + s.index()] = hand.count_suit(s) as f32 / 13.0;
        out[COUNTS + 4 + s.index()] = unseen.count_suit(s) as f32 / 13.0;
    }
    out[COUNTS + 8] = unseen.penalty() as f32 / 26.0;
    out[COUNTS + 9] = trick.penalty() as f32 / 26.0;
    if let Some((w, _)) = trick.current_winner() {
        out[COUNTS + 10 + rel(me, w)] = 1.0;
    }

    let rules = view.rules();
    out[RULES] = if rules.jack_of_diamonds { 1.0 } else { 0.0 };
    out[RULES + 1] = if rules.moon == MoonScoring::SubtractFromShooter {
        1.0
    } else {
        0.0
    };
    out[RULES + 2] = if rules.queen_breaks_hearts { 1.0 } else { 0.0 };
    out[RULES + 3] = if rules.points_on_first_trick {
        1.0
    } else {
        0.0
    };
}

/// Encodes `view` into a new vector.
pub fn encode(view: &PlayerView) -> Vec<f32> {
    let mut v = vec![0.0; NUM_FEATURES];
    encode_into(view, &mut v);
    v
}

/// Quantizes features to bytes for compact datasets (`round(x * 255)`).
pub fn quantize(features: &[f32], out: &mut [u8]) {
    for (o, &x) in out.iter_mut().zip(features) {
        *o = (x.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
}

/// Inverse of [`quantize`].
pub fn dequantize(bytes: &[u8], out: &mut [f32]) {
    for (o, &b) in out.iter_mut().zip(bytes) {
        *o = b as f32 / 255.0;
    }
}

/// Bitmask over [`Card::index`] for a card set (same as [`CardSet::bits`]).
pub fn mask_of(cards: CardSet) -> u64 {
    cards.bits()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearts_core::{Action, Game, Rules};

    #[test]
    fn layout_is_consistent() {
        assert_eq!(NUM_FEATURES, 429);
        assert_eq!(layout::RULES + 4, layout::END);
    }

    #[test]
    fn encodes_a_fresh_deal_and_a_mid_trick_view() {
        let mut g = Game::new(Rules::default(), 5);
        let v = g.view(Seat::South);
        let f = encode(&v);
        assert_eq!(f.len(), NUM_FEATURES);
        assert!(f.iter().all(|x| (0.0..=1.0).contains(x)));
        // 13 cards in hand, 39 unseen, passing phase, pass left.
        assert_eq!(f[layout::HAND..layout::LEGAL].iter().sum::<f32>(), 13.0);
        assert_eq!(f[layout::UNSEEN..layout::TRICK].iter().sum::<f32>(), 39.0);
        assert_eq!(f[layout::STATE], 1.0);
        assert_eq!(f[layout::STATE + 1], 1.0);

        // Pass three highest everywhere, then play until it is South's turn mid-trick.
        for s in Seat::ALL {
            let h = g.round().hand(s).to_vec();
            g.apply(Action::Pass {
                seat: s,
                cards: [h[10], h[11], h[12]],
            })
            .unwrap();
        }
        let v = g.view(Seat::South);
        let f = encode(&v);
        assert_eq!(
            f[layout::KNOWN..layout::KNOWN_SEAT].iter().sum::<f32>(),
            3.0
        );
        assert_eq!(f[layout::KNOWN_SEAT], 1.0, "passing left = relative seat 1");
        while g.round().to_play() != Some(Seat::South) || g.round().current_trick().is_empty() {
            let seat = g.round().to_play().unwrap();
            let c = g.round().legal_plays(seat).first().unwrap();
            g.apply(Action::Play { seat, card: c }).unwrap();
        }
        let v = g.view(Seat::South);
        let f = encode(&v);
        let n_trick: f32 = f[layout::TRICK..layout::KNOWN].iter().sum();
        assert_eq!(n_trick as usize, v.current_trick().len());
        let legal: f32 = f[layout::LEGAL..layout::UNSEEN].iter().sum();
        assert_eq!(legal as usize, v.legal_plays().len());
        assert_eq!(f[layout::STATE + 5 + v.current_trick().len()], 1.0);
    }

    #[test]
    fn quantization_round_trips_binary_features() {
        let g = Game::new(Rules::default(), 9);
        let f = encode(&g.view(Seat::East));
        let mut q = vec![0u8; NUM_FEATURES];
        quantize(&f, &mut q);
        let mut back = vec![0.0; NUM_FEATURES];
        dequantize(&q, &mut back);
        for (a, b) in f.iter().zip(&back) {
            assert!((a - b).abs() <= 0.5 / 255.0 + 1e-6);
        }
    }
}
