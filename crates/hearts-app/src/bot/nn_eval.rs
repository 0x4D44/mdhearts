//! Compact pure-Rust quantized neural evaluation module for MDHearts.
//!
//! Provides zero-dependency, WASM-safe, zero-per-call-allocation inference and strictly
//! non-peeking feature extractors for three compact int8-quantized MLPs (v2):
//! - [`PassNet`] (`160 -> 128 -> 64 -> 4`, ~30 KB): scores any 3-card pass (`E[pen_self]`,
//!   `E[pen_target]`, `P(moon_self)`, `P(moon_target)`).
//! - [`PlayNet`] (`224 -> 160 -> 96 -> 60`, ~58 KB): non-peeking public+own-hand leaf value,
//!   moon probability, and 52-card policy prior compatible with both [`BotContext`] and `BitState`.
//! - [`BeliefNet`] (`224 -> 128 -> 96 -> 156`, ~58 KB): learned opponent card-location logits
//!   (`3 x 52`) ready to blend into `WorldSampler` while strictly honoring known voids and pass locks.

use super::endgame::{BitState, MatchEvalContext, tracker_known_voids};
use super::{BotContext, MoonState, UnseenTracker};
use hearts_core::model::card::Card;
use hearts_core::model::hand::Hand;
use hearts_core::model::passing::PassingDirection;
use hearts_core::model::player::PlayerPosition;
use hearts_core::model::rank::Rank;
use hearts_core::model::round::RoundState;
use hearts_core::model::score::ScoreBoard;
use hearts_core::model::suit::Suit;
use std::fmt;
use std::sync::OnceLock;

// ============================================================================
// Binary Format & Architecture Constants
// ============================================================================

pub const WEIGHT_MAGIC: [u8; 4] = *b"MDHN";
pub const WEIGHT_VERSION: u16 = 1;

pub const MODEL_KIND_PASS: u8 = 0;
pub const MODEL_KIND_PLAY: u8 = 1;
pub const MODEL_KIND_BELIEF: u8 = 2;

pub const PASS_IN: usize = 160;
pub const PASS_H1: usize = 128;
pub const PASS_H2: usize = 64;
pub const PASS_OUT: usize = 4;

pub const PLAY_IN: usize = 224;
pub const PLAY_H1: usize = 160;
pub const PLAY_H2: usize = 96;
pub const PLAY_OUT: usize = 60;

pub const BELIEF_IN: usize = 224;
pub const BELIEF_H1: usize = 128;
pub const BELIEF_H2: usize = 96;
pub const BELIEF_OUT: usize = 156;

pub const PASS_LAYER_DIMS: [(usize, usize); 3] =
    [(PASS_IN, PASS_H1), (PASS_H1, PASS_H2), (PASS_H2, PASS_OUT)];
pub const PLAY_LAYER_DIMS: [(usize, usize); 3] =
    [(PLAY_IN, PLAY_H1), (PLAY_H1, PLAY_H2), (PLAY_H2, PLAY_OUT)];
pub const BELIEF_LAYER_DIMS: [(usize, usize); 3] = [
    (BELIEF_IN, BELIEF_H1),
    (BELIEF_H1, BELIEF_H2),
    (BELIEF_H2, BELIEF_OUT),
];

pub const EMBEDDED_PASS_WEIGHTS: &[u8] = include_bytes!("weights/pass_net.bin");
pub const EMBEDDED_PLAY_WEIGHTS: &[u8] = include_bytes!("weights/play_net.bin");
pub const EMBEDDED_BELIEF_WEIGHTS: &[u8] = include_bytes!("weights/belief_net.bin");

// Bitmask constants (bit = suit_idx * 13 + (rank.value() - 2))
const FULL_DECK_MASK: u64 = (1u64 << 52) - 1;
const SUIT_MASKS: [u64; 4] = [
    0x1FFF,       // Clubs:    bits 0..13
    0x1FFF << 13, // Diamonds: bits 13..26
    0x1FFF << 26, // Spades:   bits 26..39
    0x1FFF << 39, // Hearts:   bits 39..52
];
const QS_BIT: u8 = 2 * 13 + 10; // 36
const KS_BIT: u8 = 2 * 13 + 11; // 37
const AS_BIT: u8 = 2 * 13 + 12; // 38
const QS_MASK: u64 = 1u64 << QS_BIT;
const KS_MASK: u64 = 1u64 << KS_BIT;
const AS_MASK: u64 = 1u64 << AS_BIT;
/// Spades 2..=J (bits 26..36).
const LOW_SPADES_MASK: u64 = ((1u64 << 10) - 1) << 26;
/// Hearts 2..=9 (bits 39..47).
const LOW_HEARTS_MASK: u64 = ((1u64 << 8) - 1) << 39;
/// Hearts 10..=A (bits 47..52).
const HIGH_HEARTS_MASK: u64 = ((1u64 << 5) - 1) << 47;
const HEARTS_MASK: u64 = SUIT_MASKS[3];
const ACES_MASK: u64 = (1u64 << 12) | (1u64 << 25) | (1u64 << 38) | (1u64 << 51);
const AH_MASK: u64 = 1u64 << 51;
const KH_MASK: u64 = 1u64 << 50;
const QH_MASK: u64 = 1u64 << 49;
/// Rank mask within a 13-bit suit for J, Q, K, A (bits 9..=12).
const HIGH_HONOR_SUIT_BITS: u64 = 0b1_1110_0000_0000;
/// Rank mask within a 13-bit suit for Q, K, A (bits 10..=12).
const HIGH_QKA_SUIT_BITS: u64 = 0b1_1100_0000_0000;

// ============================================================================
// Card Bit Helpers
// ============================================================================

#[inline]
pub const fn card_to_bit(card: Card) -> u8 {
    (card.suit as u8) * 13 + (card.rank.value() - 2)
}

#[inline]
pub fn bit_to_card(bit: u8) -> Card {
    let suit = Suit::from_index((bit / 13) as usize).unwrap_or(Suit::Clubs);
    let rank = Rank::from_value((bit % 13) + 2).unwrap_or(Rank::Two);
    Card::new(rank, suit)
}

#[inline]
pub fn hand_to_mask(hand: &Hand) -> u64 {
    let mut mask = 0u64;
    for &c in hand.iter() {
        mask |= 1u64 << card_to_bit(c);
    }
    mask
}

#[inline]
pub fn cards_to_mask(cards: &[Card]) -> u64 {
    let mut mask = 0u64;
    for &c in cards {
        mask |= 1u64 << card_to_bit(c);
    }
    mask
}

#[inline]
const fn card_penalty(bit: u8) -> u8 {
    if bit == QS_BIT {
        13
    } else if bit >= 39 {
        1
    } else {
        0
    }
}

#[inline]
pub fn sigmoid(x: f32) -> f32 {
    if x >= 0.0 {
        let e = (-x).exp();
        1.0 / (1.0 + e)
    } else {
        let e = x.exp();
        e / (1.0 + e)
    }
}

#[inline]
pub fn relative_scores(scores: ScoreBoard, seat: PlayerPosition) -> [u32; 4] {
    let base = seat.index();
    [
        scores.score(PlayerPosition::from_index(base).unwrap_or(PlayerPosition::North)),
        scores.score(PlayerPosition::from_index((base + 1) & 3).unwrap_or(PlayerPosition::North)),
        scores.score(PlayerPosition::from_index((base + 2) & 3).unwrap_or(PlayerPosition::North)),
        scores.score(PlayerPosition::from_index((base + 3) & 3).unwrap_or(PlayerPosition::North)),
    ]
}

// ============================================================================
// Compact Per-Channel int8 Quantization Format
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NnFormatError {
    BadMagic,
    UnsupportedVersion(u16),
    UnexpectedKind {
        expected: u8,
        got: u8,
    },
    LayerCountMismatch {
        expected: usize,
        got: usize,
    },
    DimMismatch {
        layer: usize,
        expected: (usize, usize),
        got: (usize, usize),
    },
    TruncatedData,
    TrailingData,
    NonFiniteFloat,
}

impl fmt::Display for NnFormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => write!(f, "invalid MDHN weight header magic"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported MDHN weight version {v}"),
            Self::UnexpectedKind { expected, got } => {
                write!(f, "unexpected model kind: expected {expected}, got {got}")
            }
            Self::LayerCountMismatch { expected, got } => {
                write!(f, "layer count mismatch: expected {expected}, got {got}")
            }
            Self::DimMismatch {
                layer,
                expected,
                got,
            } => write!(
                f,
                "layer {layer} dim mismatch: expected {expected:?}, got {got:?}"
            ),
            Self::TruncatedData => write!(f, "truncated MDHN weight buffer"),
            Self::TrailingData => write!(f, "unexpected trailing bytes in MDHN weight buffer"),
            Self::NonFiniteFloat => write!(f, "non-finite scale or bias in MDHN weight buffer"),
        }
    }
}

impl std::error::Error for NnFormatError {}

#[derive(Debug, Clone)]
pub struct QuantizedLayer {
    pub in_dim: usize,
    pub out_dim: usize,
    pub scales: Vec<f32>,
    pub biases: Vec<f32>,
    pub weights: Vec<i8>,
}

impl QuantizedLayer {
    /// Symmetric per-output-channel int8 quantization (`scale[o] = max_abs(row) / 127.0`).
    pub fn quantize_from_f32(
        in_dim: usize,
        out_dim: usize,
        weights_f32: &[f32],
        biases: &[f32],
    ) -> Self {
        assert_eq!(weights_f32.len(), out_dim * in_dim);
        assert_eq!(biases.len(), out_dim);

        let mut scales = Vec::with_capacity(out_dim);
        let mut weights = Vec::with_capacity(out_dim * in_dim);

        for o in 0..out_dim {
            let row = &weights_f32[o * in_dim..(o + 1) * in_dim];
            let max_abs = row.iter().fold(0.0f32, |acc, &w| acc.max(w.abs()));
            let scale = if max_abs > 1e-12 {
                max_abs / 127.0
            } else {
                0.0
            };
            let inv_scale = if scale > 0.0 { 1.0 / scale } else { 0.0 };
            scales.push(scale);
            for &w in row {
                let q = (w * inv_scale).round().clamp(-127.0, 127.0) as i8;
                weights.push(q);
            }
        }

        Self {
            in_dim,
            out_dim,
            scales,
            biases: biases.to_vec(),
            weights,
        }
    }

    pub fn zeros(in_dim: usize, out_dim: usize) -> Self {
        Self {
            in_dim,
            out_dim,
            scales: vec![0.0; out_dim],
            biases: vec![0.0; out_dim],
            weights: vec![0; out_dim * in_dim],
        }
    }

    pub fn dequantize_weights(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.out_dim * self.in_dim);
        for o in 0..self.out_dim {
            let s = self.scales[o];
            let row = &self.weights[o * self.in_dim..(o + 1) * self.in_dim];
            for &q in row {
                out.push((q as f32) * s);
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct QuantizedMlp {
    pub kind: u8,
    pub layers: Vec<QuantizedLayer>,
}

impl QuantizedMlp {
    pub fn zeros(kind: u8, dims: &[(usize, usize)]) -> Self {
        Self {
            kind,
            layers: dims
                .iter()
                .map(|&(in_d, out_d)| QuantizedLayer::zeros(in_d, out_d))
                .collect(),
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut total = 8usize;
        for l in &self.layers {
            total += 4 + l.out_dim * 8 + l.out_dim * l.in_dim;
        }
        let mut buf = Vec::with_capacity(total);
        buf.extend_from_slice(&WEIGHT_MAGIC);
        buf.extend_from_slice(&WEIGHT_VERSION.to_le_bytes());
        buf.push(self.kind);
        buf.push(self.layers.len() as u8);
        for l in &self.layers {
            buf.extend_from_slice(&(l.in_dim as u16).to_le_bytes());
            buf.extend_from_slice(&(l.out_dim as u16).to_le_bytes());
            for &s in &l.scales {
                buf.extend_from_slice(&s.to_le_bytes());
            }
            for &b in &l.biases {
                buf.extend_from_slice(&b.to_le_bytes());
            }
            for &q in &l.weights {
                buf.push(q as u8);
            }
        }
        buf
    }

    pub fn from_bytes(
        bytes: &[u8],
        expected_kind: u8,
        expected_dims: &[(usize, usize)],
    ) -> Result<Self, NnFormatError> {
        if bytes.len() < 8 {
            return Err(NnFormatError::TruncatedData);
        }
        if bytes[0..4] != WEIGHT_MAGIC {
            return Err(NnFormatError::BadMagic);
        }
        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != WEIGHT_VERSION {
            return Err(NnFormatError::UnsupportedVersion(version));
        }
        let kind = bytes[6];
        if kind != expected_kind {
            return Err(NnFormatError::UnexpectedKind {
                expected: expected_kind,
                got: kind,
            });
        }
        let num_layers = bytes[7] as usize;
        if num_layers != expected_dims.len() {
            return Err(NnFormatError::LayerCountMismatch {
                expected: expected_dims.len(),
                got: num_layers,
            });
        }

        let mut pos = 8usize;
        let mut layers = Vec::with_capacity(num_layers);
        for (layer_idx, &(exp_in, exp_out)) in expected_dims.iter().enumerate() {
            if bytes.len().saturating_sub(pos) < 4 {
                return Err(NnFormatError::TruncatedData);
            }
            let in_dim = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
            let out_dim = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
            pos += 4;
            if (in_dim, out_dim) != (exp_in, exp_out) {
                return Err(NnFormatError::DimMismatch {
                    layer: layer_idx,
                    expected: (exp_in, exp_out),
                    got: (in_dim, out_dim),
                });
            }

            let scales_bytes = out_dim.checked_mul(4).ok_or(NnFormatError::TruncatedData)?;
            let biases_bytes = out_dim.checked_mul(4).ok_or(NnFormatError::TruncatedData)?;
            let weight_count = out_dim
                .checked_mul(in_dim)
                .ok_or(NnFormatError::TruncatedData)?;
            let need = scales_bytes
                .checked_add(biases_bytes)
                .and_then(|n| n.checked_add(weight_count))
                .ok_or(NnFormatError::TruncatedData)?;
            if bytes.len().saturating_sub(pos) < need {
                return Err(NnFormatError::TruncatedData);
            }

            let mut scales = Vec::with_capacity(out_dim);
            for _ in 0..out_dim {
                let val = f32::from_le_bytes([
                    bytes[pos],
                    bytes[pos + 1],
                    bytes[pos + 2],
                    bytes[pos + 3],
                ]);
                // Reject extreme finite scales whose int8 dequantization overflows to ±Inf
                // (e.g. 1e38 * 127 -> Inf -> 0.0 * Inf = NaN in the forward pass).
                if !val.is_finite() || !(val * 128.0).is_finite() {
                    return Err(NnFormatError::NonFiniteFloat);
                }
                scales.push(val);
                pos += 4;
            }

            let mut biases = Vec::with_capacity(out_dim);
            for _ in 0..out_dim {
                let val = f32::from_le_bytes([
                    bytes[pos],
                    bytes[pos + 1],
                    bytes[pos + 2],
                    bytes[pos + 3],
                ]);
                if !val.is_finite() {
                    return Err(NnFormatError::NonFiniteFloat);
                }
                biases.push(val);
                pos += 4;
            }

            let mut weights = Vec::with_capacity(weight_count);
            for &b in &bytes[pos..pos + weight_count] {
                weights.push(b as i8);
            }
            pos += weight_count;

            layers.push(QuantizedLayer {
                in_dim,
                out_dim,
                scales,
                biases,
                weights,
            });
        }

        if pos != bytes.len() {
            return Err(NnFormatError::TrailingData);
        }

        Ok(Self { kind, layers })
    }
}

fn validate_quantized_mlp(
    q: &QuantizedMlp,
    expected_kind: u8,
    expected_dims: &[(usize, usize)],
) -> Result<(), NnFormatError> {
    if q.kind != expected_kind {
        return Err(NnFormatError::UnexpectedKind {
            expected: expected_kind,
            got: q.kind,
        });
    }
    if q.layers.len() != expected_dims.len() {
        return Err(NnFormatError::LayerCountMismatch {
            expected: expected_dims.len(),
            got: q.layers.len(),
        });
    }
    for (idx, (layer, &exp)) in q.layers.iter().zip(expected_dims.iter()).enumerate() {
        if (layer.in_dim, layer.out_dim) != exp {
            return Err(NnFormatError::DimMismatch {
                layer: idx,
                expected: exp,
                got: (layer.in_dim, layer.out_dim),
            });
        }
        let expected_weights = layer
            .in_dim
            .checked_mul(layer.out_dim)
            .ok_or(NnFormatError::TruncatedData)?;
        if layer.scales.len() < layer.out_dim
            || layer.biases.len() < layer.out_dim
            || layer.weights.len() < expected_weights
        {
            return Err(NnFormatError::TruncatedData);
        }
        if layer.scales.len() > layer.out_dim
            || layer.biases.len() > layer.out_dim
            || layer.weights.len() > expected_weights
        {
            return Err(NnFormatError::TrailingData);
        }
        if layer
            .scales
            .iter()
            .any(|&s| !s.is_finite() || !(s * 128.0).is_finite())
            || layer.biases.iter().any(|&b| !b.is_finite())
        {
            return Err(NnFormatError::NonFiniteFloat);
        }
    }
    Ok(())
}

// ============================================================================
// Fast Compiled Zero-Allocation Dense Forward Engine
// ============================================================================

#[derive(Debug, Clone)]
struct CompiledLayer {
    in_dim: usize,
    out_dim: usize,
    /// Pre-dequantized `f32` weights (`(q as f32) * scale[o]`), expanded once at load time
    /// from the compact embedded int8 `.bin` payload for maximum SIMD FMA throughput.
    weights_f32: Vec<f32>,
    biases: Vec<f32>,
}

impl CompiledLayer {
    fn from_quantized(layer: &QuantizedLayer) -> Self {
        Self {
            in_dim: layer.in_dim,
            out_dim: layer.out_dim,
            weights_f32: layer.dequantize_weights(),
            biases: layer.biases.clone(),
        }
    }

    #[inline]
    fn forward(&self, input: &[f32], output: &mut [f32], relu: bool) {
        debug_assert_eq!(input.len(), self.in_dim);
        debug_assert_eq!(output.len(), self.out_dim);

        let in_dim = self.in_dim;
        for (o, out_slot) in output.iter_mut().enumerate() {
            let row = &self.weights_f32[o * in_dim..(o + 1) * in_dim];
            // 8-way unrolled accumulation breaks FMA latency chains and auto-vectorizes
            // cleanly on ARM64 NEON, x86 AVX2, and WASM SIMD128.
            let mut s0 = 0.0f32;
            let mut s1 = 0.0f32;
            let mut s2 = 0.0f32;
            let mut s3 = 0.0f32;
            let mut s4 = 0.0f32;
            let mut s5 = 0.0f32;
            let mut s6 = 0.0f32;
            let mut s7 = 0.0f32;

            let (in_chunks, in_rem) = input.as_chunks::<8>();
            let (w_chunks, w_rem) = row.as_chunks::<8>();

            for (x, w) in in_chunks.iter().zip(w_chunks.iter()) {
                s0 += x[0] * w[0];
                s1 += x[1] * w[1];
                s2 += x[2] * w[2];
                s3 += x[3] * w[3];
                s4 += x[4] * w[4];
                s5 += x[5] * w[5];
                s6 += x[6] * w[6];
                s7 += x[7] * w[7];
            }

            let mut acc = ((s0 + s1) + (s2 + s3)) + ((s4 + s5) + (s6 + s7)) + self.biases[o];
            for (&x, &w) in in_rem.iter().zip(w_rem.iter()) {
                acc += x * w;
            }
            *out_slot = if relu && acc < 0.0 { 0.0 } else { acc };
        }
    }
}

#[derive(Debug, Clone)]
struct CompiledMlp {
    layers: Vec<CompiledLayer>,
}

impl CompiledMlp {
    fn from_quantized(q: &QuantizedMlp) -> Self {
        Self {
            layers: q.layers.iter().map(CompiledLayer::from_quantized).collect(),
        }
    }

    #[allow(dead_code)]
    #[inline]
    fn forward_2<const IN: usize, const H1: usize, const OUT: usize>(
        &self,
        input: &[f32; IN],
    ) -> [f32; OUT] {
        let mut h1 = [0.0f32; H1];
        let mut out = [0.0f32; OUT];
        self.layers[0].forward(input, &mut h1, true);
        self.layers[1].forward(&h1, &mut out, false);
        out
    }

    #[inline]
    fn forward_3<const IN: usize, const H1: usize, const H2: usize, const OUT: usize>(
        &self,
        input: &[f32; IN],
    ) -> [f32; OUT] {
        let mut h1 = [0.0f32; H1];
        let mut h2 = [0.0f32; H2];
        let mut out = [0.0f32; OUT];
        self.layers[0].forward(input, &mut h1, true);
        self.layers[1].forward(&h1, &mut h2, true);
        self.layers[2].forward(&h2, &mut out, false);
        out
    }
}

// ============================================================================
// 1. PassNet (128 -> 64 -> 32 -> 4)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassEval {
    /// Expected effective round penalties for us (`0.0..=26.0`, lower is better).
    pub expected_pen_self: f32,
    /// Expected effective round penalties for our pass target (`0.0..=26.0`).
    pub expected_pen_target: f32,
    /// Probability we shoot the moon (`0.0..=1.0`).
    pub p_moon_self: f32,
    /// Probability our pass target shoots the moon (`0.0..=1.0`).
    pub p_moon_target: f32,
}

/// Strictly non-peeking feature extractor for `PassNet` (`PASS_IN = 128`).
pub fn extract_pass_features(
    remaining_10_mask: u64,
    passed_3_mask: u64,
    dir: PassingDirection,
    rel_scores: [u32; 4],
) -> [f32; PASS_IN] {
    let mut f = [0.0f32; PASS_IN];

    // [0..52]: kept cards
    let mut m = remaining_10_mask & FULL_DECK_MASK;
    while m != 0 {
        let bit = m.trailing_zeros() as usize;
        f[bit] = 1.0;
        m &= m - 1;
    }

    // [52..104]: passed cards
    let mut p = passed_3_mask & FULL_DECK_MASK;
    while p != 0 {
        let bit = p.trailing_zeros() as usize;
        f[52 + bit] = 1.0;
        p &= p - 1;
    }

    // [104..108]: passing direction one-hot (Left, Right, Across, Hold)
    let dir_idx = match dir {
        PassingDirection::Left => 0,
        PassingDirection::Right => 1,
        PassingDirection::Across => 2,
        PassingDirection::Hold => 3,
    };
    f[104 + dir_idx] = 1.0;

    // [108..112]: relative match scores [self, left, across, right] / 100.0
    for i in 0..4 {
        f[108 + i] = (rel_scores[i] as f32 / 100.0).clamp(0.0, 2.0);
    }

    // [112..116]: per-suit kept lengths / 13.0
    // [116..120]: per-suit void flags
    for s in 0..4 {
        let cnt = (remaining_10_mask & SUIT_MASKS[s]).count_ones();
        f[112 + s] = cnt as f32 / 13.0;
        f[116 + s] = if cnt == 0 { 1.0 } else { 0.0 };
    }

    // [120..124]: spade / Q♠ structure
    f[120] = if (remaining_10_mask & QS_MASK) != 0 {
        1.0
    } else {
        0.0
    };
    f[121] = if (passed_3_mask & QS_MASK) != 0 {
        1.0
    } else {
        0.0
    };
    f[122] = (remaining_10_mask & LOW_SPADES_MASK).count_ones() as f32 / 5.0;
    f[123] = (remaining_10_mask & (AS_MASK | KS_MASK)).count_ones() as f32 / 2.0;

    // [124..128]: heart / high-honor structure
    f[124] = (remaining_10_mask & HIGH_HEARTS_MASK).count_ones() as f32 / 5.0;
    f[125] = (passed_3_mask & HIGH_HEARTS_MASK).count_ones() as f32 / 3.0;
    f[126] = (remaining_10_mask & ACES_MASK).count_ones() as f32 / 4.0;
    f[127] = (passed_3_mask & ACES_MASK).count_ones() as f32 / 3.0;

    // v2 [128..160]: tactical suit shape, high-card structure, moon-gift combos & match pressure
    let orig_mask = (remaining_10_mask | passed_3_mask) & FULL_DECK_MASK;
    for s in 0..4 {
        let orig_cnt = (orig_mask & SUIT_MASKS[s]).count_ones();
        let kept_cnt = (remaining_10_mask & SUIT_MASKS[s]).count_ones();
        // [128..132]: original 13-card suit lengths / 13.0
        f[128 + s] = orig_cnt as f32 / 13.0;
        // [132..136]: void-created flags (orig_cnt > 0 && kept_cnt == 0)
        f[132 + s] = if orig_cnt > 0 && kept_cnt == 0 {
            1.0
        } else {
            0.0
        };
        // [136..140]: kept singleton flags
        f[136 + s] = if kept_cnt == 1 { 1.0 } else { 0.0 };
        // [140..144]: kept doubleton flags
        f[140 + s] = if kept_cnt == 2 { 1.0 } else { 0.0 };
        // [144..148]: kept high-card counts >= Q per suit / 3.0
        let kept_qka = ((remaining_10_mask >> (s * 13)) & HIGH_QKA_SUIT_BITS).count_ones();
        f[144 + s] = kept_qka as f32 / 3.0;
        // [148..152]: passed high-card counts >= Q per suit / 3.0
        let pass_qka = ((passed_3_mask >> (s * 13)) & HIGH_QKA_SUIT_BITS).count_ones();
        f[148 + s] = pass_qka as f32 / 3.0;
    }

    let passed_high_hearts = (passed_3_mask & HIGH_HEARTS_MASK).count_ones();
    let passed_aces = (passed_3_mask & ACES_MASK).count_ones();
    let passed_qs = (passed_3_mask & QS_MASK) != 0;
    let passed_ah_kh = (passed_3_mask & (AH_MASK | KH_MASK)) == (AH_MASK | KH_MASK);
    let kept_ah_kh = (remaining_10_mask & (AH_MASK | KH_MASK)) == (AH_MASK | KH_MASK);

    // [152]: passed_3_high_hearts (all 3 passed are hearts >= 10♥)
    f[152] = if passed_high_hearts == 3 { 1.0 } else { 0.0 };
    // [153]: passed_ah_and_kh
    f[153] = if passed_ah_kh { 1.0 } else { 0.0 };
    // [154]: passed_moon_gift_combo
    f[154] = if (passed_ah_kh && (passed_aces >= 2 || passed_qs))
        || (passed_aces >= 2 && passed_high_hearts >= 1)
    {
        1.0
    } else {
        0.0
    };
    // [155]: kept_ah_and_kh
    f[155] = if kept_ah_kh { 1.0 } else { 0.0 };

    // [156..160]: match-score target flags & gap to leader
    let target_rel = match dir {
        PassingDirection::Left => 1usize,
        PassingDirection::Across => 2usize,
        PassingDirection::Right => 3usize,
        PassingDirection::Hold => 0usize,
    };
    let my_score = rel_scores[0];
    let target_score = rel_scores[target_rel];
    let min_score = rel_scores.iter().copied().min().unwrap_or(0);
    let has_pass = dir.requires_selection();

    f[156] = if has_pass && target_score == min_score && my_score > min_score {
        1.0
    } else {
        0.0
    };
    f[157] = if has_pass && my_score == min_score && target_score >= 82 {
        1.0
    } else {
        0.0
    };
    f[158] = if has_pass
        && my_score > min_score
        && target_score >= 82
        && target_score > min_score + 10
    {
        1.0
    } else {
        0.0
    };
    f[159] = ((my_score.saturating_sub(min_score)) as f32 / 50.0).clamp(0.0, 1.5);

    f
}

#[derive(Debug, Clone)]
pub struct PassNet {
    mlp: CompiledMlp,
}

impl PassNet {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, NnFormatError> {
        let q = QuantizedMlp::from_bytes(bytes, MODEL_KIND_PASS, &PASS_LAYER_DIMS)?;
        Ok(Self {
            mlp: CompiledMlp::from_quantized(&q),
        })
    }

    pub fn from_quantized(q: &QuantizedMlp) -> Result<Self, NnFormatError> {
        validate_quantized_mlp(q, MODEL_KIND_PASS, &PASS_LAYER_DIMS)?;
        Ok(Self {
            mlp: CompiledMlp::from_quantized(q),
        })
    }

    pub fn default_zero() -> Self {
        let q = QuantizedMlp::zeros(MODEL_KIND_PASS, &PASS_LAYER_DIMS);
        Self {
            mlp: CompiledMlp::from_quantized(&q),
        }
    }

    #[inline]
    pub fn eval_raw(&self, features: &[f32; PASS_IN]) -> [f32; PASS_OUT] {
        self.mlp
            .forward_3::<PASS_IN, PASS_H1, PASS_H2, PASS_OUT>(features)
    }

    #[inline]
    pub fn eval_features(&self, features: &[f32; PASS_IN]) -> PassEval {
        let raw = self.eval_raw(features);
        PassEval {
            expected_pen_self: (raw[0] * 26.0).clamp(0.0, 26.0),
            expected_pen_target: (raw[1] * 26.0).clamp(0.0, 26.0),
            p_moon_self: sigmoid(raw[2]),
            p_moon_target: sigmoid(raw[3]),
        }
    }

    #[inline]
    pub fn eval(
        &self,
        remaining_10_mask: u64,
        passed_3_mask: u64,
        dir: PassingDirection,
        rel_scores: [u32; 4],
    ) -> PassEval {
        let feats = extract_pass_features(remaining_10_mask, passed_3_mask, dir, rel_scores);
        self.eval_features(&feats)
    }
}

pub fn pass_net() -> &'static PassNet {
    static INSTANCE: OnceLock<PassNet> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        PassNet::from_bytes(EMBEDDED_PASS_WEIGHTS).unwrap_or_else(|_| PassNet::default_zero())
    })
}

// ============================================================================
// 2. PlayNet v2 (224 -> 160 -> 96 -> 60)
// ============================================================================

/// Strictly non-peeking public + acting-seat hand state view for `PlayNet`.
///
/// Constructible from either [`BotContext`] (at root) or `BitState` (at SO-ISMCTS / PIMC leaves)
/// with bit-identical feature output and zero hidden-opponent-card leakage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayStateView {
    pub seat: u8,
    pub my_hand: u64,
    pub played_mask: u64,
    pub trick_mask: u64,
    pub known_voids: [u8; 4],
    pub penalties: [u8; 4],
    pub trick_len: u8,
    pub trick_lead_suit: u8,
    pub trick_winner: u8,
    pub trick_win_rank: u8,
    pub trick_pts: u8,
    pub hearts_broken: bool,
    pub is_first_trick: bool,
    pub hand_sizes: [u8; 4],
    /// Pre-round match scores `[N, E, S, W]`.
    pub base_scores: [u32; 4],
    /// Strictly private Q♠ holder from our own pass (only when Q♠ is still in `opp_unseen`).
    pub qs_known_holder: Option<u8>,
    /// Publicly detected opponent moon threat seat (0..4).
    pub opp_moon_threat: Option<u8>,
    /// Whether `seat` is a live self-moon candidate (`mctx.self_moon_seat == Some(seat)` or
    /// sole penalty taker with >= 8 pts).
    pub self_moon_candidate: bool,
}

impl PlayStateView {
    #[inline]
    fn compute_context_flags(
        seat: u8,
        my_hand: u64,
        played_mask: u64,
        penalties: [u8; 4],
        mctx: &MatchEvalContext,
    ) -> (Option<u8>, Option<u8>, bool) {
        let opp_unseen = (FULL_DECK_MASK & !played_mask) & !my_hand;
        let qs_known_holder = mctx
            .qs_known_holder
            .filter(|&h| h != seat && (opp_unseen & QS_MASK) != 0);

        let mut takers = 0u8;
        let mut sole: Option<u8> = None;
        for (i, &p) in penalties.iter().enumerate() {
            if p > 0 {
                takers += 1;
                sole = Some(i as u8);
            }
        }

        let opp_moon_threat = if takers >= 2 {
            None
        } else if let Some(s) = sole {
            if s != seat && (penalties[s as usize] >= 5 || mctx.moon_threat_opponent == Some(s)) {
                Some(s)
            } else {
                None
            }
        } else {
            mctx.moon_threat_opponent.filter(|&o| o != seat)
        };

        let self_moon_candidate = if takers >= 2 {
            false
        } else if let Some(s) = sole {
            s == seat && (mctx.self_moon_seat == Some(seat) || penalties[seat as usize] >= 8)
        } else {
            mctx.self_moon_seat == Some(seat)
        };

        (qs_known_holder, opp_moon_threat, self_moon_candidate)
    }

    /// Construct from [`BotContext`] strictly reading ONLY `ctx.hand()` + public round/tracker state.
    pub fn from_ctx(ctx: &BotContext<'_>) -> Self {
        let round = ctx.round;
        let seat = ctx.seat.index() as u8;
        let my_hand = hand_to_mask(ctx.hand());
        let mctx = MatchEvalContext::from_ctx(ctx);

        let mut played_mask = 0u64;
        for trick in round.trick_history() {
            for play in trick.plays() {
                played_mask |= 1u64 << card_to_bit(play.card);
            }
        }

        let mut known_voids = tracker_known_voids(ctx.tracker);
        let trick = round.current_trick();
        let plays = trick.plays();
        let mut trick_mask = 0u64;
        let mut trick_len = 0u8;
        let mut trick_lead_suit = 0u8;
        let mut trick_winner = trick.leader().index() as u8;
        let mut trick_win_rank = 0u8;
        let mut trick_pts = 0u8;

        for (i, play) in plays.iter().enumerate().take(4) {
            let p_seat = play.position.index() as u8;
            let bit = card_to_bit(play.card);
            let suit = bit / 13;
            let rank = bit % 13;
            played_mask |= 1u64 << bit;
            trick_mask |= 1u64 << bit;
            if i == 0 {
                trick_lead_suit = suit;
                trick_winner = p_seat;
                trick_win_rank = rank;
            } else if suit != trick_lead_suit {
                known_voids[p_seat as usize] |= 1u8 << trick_lead_suit;
            } else if rank > trick_win_rank {
                trick_winner = p_seat;
                trick_win_rank = rank;
            }
            trick_pts = trick_pts.saturating_add(card_penalty(bit));
            trick_len += 1;
        }

        let mut hand_sizes = [0u8; 4];
        for s in PlayerPosition::LOOP {
            hand_sizes[s.index()] = round.hand(s).len() as u8;
        }
        let penalties = round.penalty_totals();
        let (qs_known_holder, opp_moon_threat, self_moon_candidate) =
            Self::compute_context_flags(seat, my_hand, played_mask, penalties, &mctx);

        Self {
            seat,
            my_hand,
            played_mask,
            trick_mask,
            known_voids,
            penalties,
            trick_len,
            trick_lead_suit,
            trick_winner,
            trick_win_rank,
            trick_pts,
            hearts_broken: round.hearts_broken(),
            is_first_trick: round.is_first_trick(),
            hand_sizes,
            base_scores: mctx.base_scores,
            qs_known_holder,
            opp_moon_threat,
            self_moon_candidate,
        }
    }

    /// Construct from a `BitState` strictly reading ONLY `state.hands[seat]`, the public union
    /// of remaining cards, public hand counts, public trick/void/penalty fields, and `mctx`.
    #[inline]
    pub(crate) fn from_bit_state(state: &BitState, seat: u8, mctx: &MatchEvalContext) -> Self {
        let all_remaining = state.all_hands_mask();
        let played_mask = FULL_DECK_MASK & !all_remaining;
        let hand_sizes = [
            state.hands[0].count_ones() as u8,
            state.hands[1].count_ones() as u8,
            state.hands[2].count_ones() as u8,
            state.hands[3].count_ones() as u8,
        ];
        let (trick_lead_suit, trick_win_rank) = if state.trick_len == 0 {
            (0, 0)
        } else {
            (state.trick_lead_suit, state.trick_win_rank)
        };
        let my_hand = state.hands[seat as usize];
        let (qs_known_holder, opp_moon_threat, self_moon_candidate) =
            Self::compute_context_flags(seat, my_hand, played_mask, state.penalties, mctx);
        Self {
            seat,
            my_hand,
            played_mask,
            trick_mask: state.trick_mask(),
            known_voids: state.known_voids,
            penalties: state.penalties,
            trick_len: state.trick_len,
            trick_lead_suit,
            trick_winner: state.trick_winner,
            trick_win_rank,
            trick_pts: state.trick_pts,
            hearts_broken: state.hearts_broken,
            is_first_trick: state.is_first_trick,
            hand_sizes,
            base_scores: mctx.base_scores,
            qs_known_holder,
            opp_moon_threat,
            self_moon_candidate,
        }
    }
}

/// Strictly non-peeking feature extractor for `PlayNet` (`PLAY_IN = 192`).
pub fn extract_play_features(view: &PlayStateView) -> [f32; PLAY_IN] {
    let mut f = [0.0f32; PLAY_IN];
    let seat = (view.seat & 3) as usize;
    let my_hand = view.my_hand & FULL_DECK_MASK;
    let all_remaining = FULL_DECK_MASK & !view.played_mask;
    let opp_unseen = all_remaining & !my_hand;

    // [0..52]: my_hand one-hot
    let mut m = my_hand;
    while m != 0 {
        let bit = m.trailing_zeros() as usize;
        f[bit] = 1.0;
        m &= m - 1;
    }

    // [52..104]: unseen opponent cards one-hot
    let mut u = opp_unseen;
    while u != 0 {
        let bit = u.trailing_zeros() as usize;
        f[52 + bit] = 1.0;
        u &= u - 1;
    }

    // [104..116]: known_voids for opps 1, 2, 3 x 4 suits
    for rel in 1..4 {
        let abs = (seat + rel) & 3;
        let vmask = view.known_voids[abs];
        let base = 104 + (rel - 1) * 4;
        for s in 0..4 {
            f[base + s] = if (vmask & (1u8 << s)) != 0 { 1.0 } else { 0.0 };
        }
    }

    // [116..120]: penalties_rel / 26.0
    // [120..124]: hand_sizes_rel / 13.0
    let mut total_pen = 0u32;
    let mut takers_count = 0u32;
    let mut sole_taker_rel: Option<usize> = None;
    let mut opp_max_pen = 0u8;
    for rel in 0..4 {
        let abs = (seat + rel) & 3;
        let pen = view.penalties[abs];
        f[116 + rel] = pen as f32 / 26.0;
        f[120 + rel] = view.hand_sizes[abs] as f32 / 13.0;
        total_pen += pen as u32;
        if pen > 0 {
            takers_count += 1;
            sole_taker_rel = Some(rel);
        }
        if rel > 0 && pen > opp_max_pen {
            opp_max_pen = pen;
        }
    }

    // [124..128]: trick_len/4, trick_pts/16, hearts_broken, is_first_trick
    f[124] = view.trick_len as f32 / 4.0;
    f[125] = view.trick_pts as f32 / 16.0;
    f[126] = if view.hearts_broken { 1.0 } else { 0.0 };
    f[127] = if view.is_first_trick { 1.0 } else { 0.0 };

    // [128..132]: trick_lead_suit one-hot
    // [132..136]: trick_winner_rel one-hot
    // [136]: trick_win_rank / 12.0
    if view.trick_len > 0 {
        let lead_s = (view.trick_lead_suit & 3) as usize;
        f[128 + lead_s] = 1.0;
        let winner_rel = ((view.trick_winner as usize) + 4 - seat) & 3;
        f[132 + winner_rel] = 1.0;
        f[136] = (view.trick_win_rank.min(12)) as f32 / 12.0;
    }

    // [137..140]: qs_unseen_in_opps, qs_in_my_hand, rem_penalties_total / 26.0
    f[137] = if (opp_unseen & QS_MASK) != 0 {
        1.0
    } else {
        0.0
    };
    f[138] = if (my_hand & QS_MASK) != 0 { 1.0 } else { 0.0 };
    let rem_pen_total = 26u32.saturating_sub(total_pen);
    f[139] = rem_pen_total as f32 / 26.0;

    // [140..144]: sole_taker_rel one-hot (only if takers_count == 1)
    if takers_count == 1
        && let Some(rel) = sole_taker_rel
    {
        f[140 + rel] = 1.0;
    }

    // [144..160] & [160..176]: per-suit tactical features (4 suits x 4 each)
    for (s, &smask) in SUIT_MASKS.iter().enumerate() {
        let my_suit = my_hand & smask;
        let opp_suit = opp_unseen & smask;
        let my_len = my_suit.count_ones();
        let opp_len = opp_suit.count_ones();

        let (boss_count, low_exits) = if opp_suit == 0 {
            (my_len, 0)
        } else {
            let opp_high = 63 - opp_suit.leading_zeros();
            let above_mask = if opp_high >= 63 {
                0
            } else {
                !((1u64 << (opp_high + 1)) - 1)
            };
            let below_mask = (1u64 << opp_high) - 1;
            (
                (my_suit & above_mask).count_ones(),
                (my_suit & below_mask).count_ones(),
            )
        };

        let base_a = 144 + s * 4;
        f[base_a] = my_len as f32 / 13.0;
        f[base_a + 1] = opp_len as f32 / 13.0;
        f[base_a + 2] = boss_count as f32 / 4.0;
        f[base_a + 3] = low_exits as f32 / 4.0;

        let live_suit = my_suit | opp_suit;
        let live_cnt = live_suit.count_ones();
        let (high_rel, low_rel) = if my_suit == 0 || live_cnt == 0 {
            (0.0, 0.0)
        } else if live_cnt == 1 {
            (1.0, 1.0)
        } else {
            let denom = (live_cnt - 1) as f32;
            let my_hi = 63 - my_suit.leading_zeros();
            let my_lo = my_suit.trailing_zeros();
            let hi_below = (live_suit & ((1u64 << my_hi) - 1)).count_ones();
            let lo_below = (live_suit & ((1u64 << my_lo) - 1)).count_ones();
            (hi_below as f32 / denom, lo_below as f32 / denom)
        };

        let can_follow_above = if view.trick_len > 0 && s == (view.trick_lead_suit as usize) {
            let win_bit = (s as u32) * 13 + (view.trick_win_rank.min(12) as u32);
            let above_win = !((1u64 << (win_bit + 1)) - 1);
            if (my_suit & above_win) != 0 { 1.0 } else { 0.0 }
        } else {
            0.0
        };

        let mut opp_void_cnt = 0u32;
        for rel in 1..4 {
            let abs = (seat + rel) & 3;
            if (view.known_voids[abs] & (1u8 << s)) != 0 {
                opp_void_cnt += 1;
            }
        }

        let base_b = 160 + s * 4;
        f[base_b] = high_rel;
        f[base_b + 1] = low_rel;
        f[base_b + 2] = can_follow_above;
        f[base_b + 3] = opp_void_cnt as f32 / 3.0;
    }

    // [176..192]: key card & trick-tactical flags
    f[176] = if (my_hand & AS_MASK) != 0 { 1.0 } else { 0.0 };
    f[177] = if (my_hand & KS_MASK) != 0 { 1.0 } else { 0.0 };
    f[178] = if (my_hand & QS_MASK) != 0 { 1.0 } else { 0.0 };
    f[179] = (my_hand & LOW_SPADES_MASK).count_ones() as f32 / 5.0;
    f[180] = if (my_hand & AH_MASK) != 0 { 1.0 } else { 0.0 };
    f[181] = if (my_hand & KH_MASK) != 0 { 1.0 } else { 0.0 };
    f[182] = if (my_hand & QH_MASK) != 0 { 1.0 } else { 0.0 };
    f[183] = (my_hand & LOW_HEARTS_MASK).count_ones() as f32 / 5.0;
    f[184] = if (view.trick_mask & QS_MASK) != 0 {
        1.0
    } else {
        0.0
    };

    let (can_duck, must_win) = if view.trick_len > 0 {
        let lead_s = (view.trick_lead_suit & 3) as usize;
        let my_lead = my_hand & SUIT_MASKS[lead_s];
        if my_lead == 0 {
            (1.0, 0.0)
        } else {
            let win_bit = (lead_s as u32) * 13 + (view.trick_win_rank.min(12) as u32);
            let below_win = (1u64 << win_bit) - 1;
            if (my_lead & below_win) != 0 {
                (1.0, 0.0)
            } else {
                (0.0, 1.0)
            }
        }
    } else {
        (0.0, 0.0)
    };
    f[185] = can_duck;
    f[186] = must_win;
    f[187] = (view.played_mask & FULL_DECK_MASK).count_ones() as f32 / 52.0;
    f[188] = (opp_unseen & HEARTS_MASK).count_ones() as f32 / 13.0;
    f[189] = takers_count as f32 / 4.0;
    f[190] = if takers_count == 1 && view.penalties[seat] > 0 {
        view.penalties[seat] as f32 / 26.0
    } else {
        0.0
    };
    f[191] = if takers_count == 1 && view.penalties[seat] == 0 {
        opp_max_pen as f32 / 26.0
    } else {
        0.0
    };

    // v2 [192..224]: match pressure, private Q♠ pass knowledge, moon threats & suit/progress shape
    let is_match_round =
        (view.base_scores[0] | view.base_scores[1] | view.base_scores[2] | view.base_scores[3])
            != 0;
    let mut proj_rel = [0u32; 4];
    let mut min_proj = u32::MAX;
    for rel in 0..4 {
        let abs = (seat + rel) & 3;
        let base = view.base_scores[abs];
        let proj = base.saturating_add(view.penalties[abs] as u32);
        proj_rel[rel] = proj;
        if proj < min_proj {
            min_proj = proj;
        }
        // [192..196]: base_scores_rel / 100.0 (clamped 0.0..=1.2)
        f[192 + rel] = (base as f32 / 100.0).clamp(0.0, 1.2);
        // [197..201]: bust_pressure_rel = ((base + pen) - 70.0).max(0.0) / 30.0 (clamped 0.0..=1.2)
        f[197 + rel] = (((proj as f32) - 70.0).max(0.0) / 30.0).clamp(0.0, 1.2);
    }
    // [196]: is_match_round
    f[196] = if is_match_round { 1.0 } else { 0.0 };

    let min_proj_cnt = proj_rel.iter().filter(|&&p| p == min_proj).count();
    for rel in 0..4 {
        // [201..205]: is_sole_leader_rel (strict lowest projected base + pen)
        f[201 + rel] = if min_proj_cnt == 1 && proj_rel[rel] == min_proj {
            1.0
        } else {
            0.0
        };
        // [205..209]: score_gap_to_min_rel = ((base + pen) - min_proj) / 50.0 (clamped 0.0..=1.5)
        f[205 + rel] = ((proj_rel[rel].saturating_sub(min_proj)) as f32 / 50.0).clamp(0.0, 1.5);
    }

    // [209..213]: qs_known_holder_rel one-hot (strictly private from our pass or own hand)
    if let Some(h) = view.qs_known_holder
        && (opp_unseen & QS_MASK) != 0
    {
        let rel = ((h as usize) + 4 - seat) & 3;
        f[209 + rel] = 1.0;
    } else if (my_hand & QS_MASK) != 0 {
        f[209] = 1.0;
    }

    // [213..217]: opp_moon_threat_rel one-hot
    if let Some(m_opp) = view.opp_moon_threat {
        let rel = ((m_opp as usize) + 4 - seat) & 3;
        f[213 + rel] = 1.0;
    }

    // [217]: self_moon_candidate
    f[217] = if view.self_moon_candidate { 1.0 } else { 0.0 };

    // [218..224]: played hearts/spades, trick_index, exact remaining penalty frac, hand shape
    let played_clean = view.played_mask & FULL_DECK_MASK;
    f[218] = (played_clean & HEARTS_MASK).count_ones() as f32 / 13.0;
    f[219] = (played_clean & SUIT_MASKS[2]).count_ones() as f32 / 13.0;
    f[220] = (played_clean.count_ones() / 4) as f32 / 13.0;
    let rem_pts_exact = (all_remaining & HEARTS_MASK).count_ones()
        + if (all_remaining & QS_MASK) != 0 {
            13
        } else {
            0
        }
        + (view.trick_pts as u32);
    f[221] = (rem_pts_exact as f32 / 26.0).clamp(0.0, 1.0);

    let mut min_nonzero_len = u32::MAX;
    let mut void_cnt = 0u32;
    for &smask in &SUIT_MASKS {
        let cnt = (my_hand & smask).count_ones();
        if cnt == 0 {
            void_cnt += 1;
        } else if cnt < min_nonzero_len {
            min_nonzero_len = cnt;
        }
    }
    f[222] = if min_nonzero_len == u32::MAX {
        0.0
    } else {
        min_nonzero_len as f32 / 13.0
    };
    f[223] = void_cnt as f32 / 4.0;

    f
}

#[derive(Debug, Clone, Copy)]
pub struct PlayEval {
    /// Predicted remaining raw penalties for `[self, left, across, right]` (`0.0..=26.0`).
    pub rem_pen_rel: [f32; 4],
    /// Predicted Shoot-the-Moon probabilities for `[self, left, across, right]` (`0.0..=1.0`).
    pub moon_prob_rel: [f32; 4],
    /// Unnormalized policy logits over all 52 card bits.
    pub policy_logits: [f32; 52],
}

impl PlayEval {
    /// Numerically stable masked softmax over legal card bits (`0.0` for illegal bits).
    pub fn policy_probs(&self, legal_mask: u64) -> [f32; 52] {
        let mut probs = [0.0f32; 52];
        let mask = legal_mask & FULL_DECK_MASK;
        if mask == 0 {
            return probs;
        }
        let mut max_logit = f32::NEG_INFINITY;
        let mut m = mask;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            if self.policy_logits[bit] > max_logit {
                max_logit = self.policy_logits[bit];
            }
            m &= m - 1;
        }
        let mut sum = 0.0f32;
        m = mask;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            let e = (self.policy_logits[bit] - max_logit).exp();
            probs[bit] = e;
            sum += e;
            m &= m - 1;
        }
        if sum > 0.0 {
            let inv = 1.0 / sum;
            m = mask;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                probs[bit] *= inv;
                m &= m - 1;
            }
        }
        probs
    }

    /// Return the highest-logit legal card bit, or `None` if `legal_mask == 0`.
    pub fn best_legal_bit(&self, legal_mask: u64) -> Option<u8> {
        let mut m = legal_mask & FULL_DECK_MASK;
        let mut best: Option<(u8, f32)> = None;
        while m != 0 {
            let bit = m.trailing_zeros() as u8;
            let val = self.policy_logits[bit as usize];
            if best.is_none_or(|(_, b)| val > b) {
                best = Some((bit, val));
            }
            m &= m - 1;
        }
        best.map(|(bit, _)| bit)
    }
}

#[derive(Debug, Clone)]
pub struct PlayNet {
    mlp: CompiledMlp,
}

impl PlayNet {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, NnFormatError> {
        let q = QuantizedMlp::from_bytes(bytes, MODEL_KIND_PLAY, &PLAY_LAYER_DIMS)?;
        Ok(Self {
            mlp: CompiledMlp::from_quantized(&q),
        })
    }

    pub fn from_quantized(q: &QuantizedMlp) -> Result<Self, NnFormatError> {
        validate_quantized_mlp(q, MODEL_KIND_PLAY, &PLAY_LAYER_DIMS)?;
        Ok(Self {
            mlp: CompiledMlp::from_quantized(q),
        })
    }

    pub fn default_zero() -> Self {
        let q = QuantizedMlp::zeros(MODEL_KIND_PLAY, &PLAY_LAYER_DIMS);
        Self {
            mlp: CompiledMlp::from_quantized(&q),
        }
    }

    #[inline]
    pub fn eval_raw(&self, features: &[f32; PLAY_IN]) -> [f32; PLAY_OUT] {
        self.mlp
            .forward_3::<PLAY_IN, PLAY_H1, PLAY_H2, PLAY_OUT>(features)
    }

    #[inline]
    pub fn eval_features(&self, features: &[f32; PLAY_IN]) -> PlayEval {
        let raw = self.eval_raw(features);
        let mut rem_pen_rel = [0.0f32; 4];
        let mut moon_prob_rel = [0.0f32; 4];
        for i in 0..4 {
            rem_pen_rel[i] = (raw[i] * 26.0).clamp(0.0, 26.0);
            moon_prob_rel[i] = sigmoid(raw[4 + i]);
        }
        let mut policy_logits = [0.0f32; 52];
        policy_logits.copy_from_slice(&raw[8..60]);
        PlayEval {
            rem_pen_rel,
            moon_prob_rel,
            policy_logits,
        }
    }

    #[inline]
    pub fn eval_view(&self, view: &PlayStateView) -> PlayEval {
        let feats = extract_play_features(view);
        self.eval_features(&feats)
    }

    #[inline]
    pub fn eval_ctx(&self, ctx: &BotContext<'_>) -> PlayEval {
        let view = PlayStateView::from_ctx(ctx);
        self.eval_view(&view)
    }

    #[inline]
    pub(crate) fn eval_bit_state(
        &self,
        state: &BitState,
        seat: u8,
        mctx: &MatchEvalContext,
    ) -> PlayEval {
        let view = PlayStateView::from_bit_state(state, seat, mctx);
        self.eval_view(&view)
    }
}

pub fn play_net() -> &'static PlayNet {
    static INSTANCE: OnceLock<PlayNet> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        PlayNet::from_bytes(EMBEDDED_PLAY_WEIGHTS).unwrap_or_else(|_| PlayNet::default_zero())
    })
}

// ============================================================================
// 3. BeliefNet v2 (224 -> 128 -> 96 -> 156 = 3 x 52)
// ============================================================================

/// Strictly non-peeking feature extractor for `BeliefNet` (`BELIEF_IN = 224`).
///
/// Only reads `observer`'s own hand, public trick/void/penalty/hand-size state,
/// `observer`'s private pass-send/receive records, and `tracker.card_weight(observer, opp, c)`.
pub fn extract_belief_features_from_parts(
    observer: PlayerPosition,
    round: &RoundState,
    passing_direction: PassingDirection,
    tracker: &UnseenTracker,
) -> [f32; BELIEF_IN] {
    let mut f = [0.0f32; BELIEF_IN];
    let obs_idx = observer.index();
    let my_hand = hand_to_mask(round.hand(observer));

    // Public per-seat played card bitmasks, tricks won, and tactical play-event counters.
    let mut played_per_seat = [0u64; 4];
    let mut played_all = 0u64;
    let mut tricks_won = [0u8; 4];
    let mut round_nonpen_slough_cnt = [0u8; 4];
    let mut round_low_spade_lead_cnt = [0u8; 4];
    let mut round_clean_duck_cnt = [0u8; 4];

    for trick in round.trick_history() {
        let plays = trick.plays();
        let mut lead_suit = Suit::Clubs;
        let mut run_win_rank = 0u8;
        let mut run_pts = 0u8;
        for (i, play) in plays.iter().enumerate() {
            let p_idx = play.position.index();
            let bit = card_to_bit(play.card);
            let rank = bit % 13;
            let pen = card_penalty(bit);
            played_per_seat[p_idx] |= 1u64 << bit;
            played_all |= 1u64 << bit;
            if i == 0 {
                lead_suit = play.card.suit;
                run_win_rank = rank;
                if play.card.suit == Suit::Spades && play.card.rank.value() < Rank::Queen.value() {
                    round_low_spade_lead_cnt[p_idx] =
                        round_low_spade_lead_cnt[p_idx].saturating_add(1);
                }
            } else if play.card.suit != lead_suit {
                if pen == 0 {
                    round_nonpen_slough_cnt[p_idx] =
                        round_nonpen_slough_cnt[p_idx].saturating_add(1);
                }
            } else if rank > run_win_rank {
                run_win_rank = rank;
            } else if run_pts == 0 && pen == 0 {
                round_clean_duck_cnt[p_idx] = round_clean_duck_cnt[p_idx].saturating_add(1);
            }
            run_pts = run_pts.saturating_add(pen);
        }
        if let Some(w) = trick.winner() {
            tricks_won[w.index()] = tricks_won[w.index()].saturating_add(1);
        }
    }

    let mut known_voids = tracker_known_voids(tracker);
    let cur_plays = round.current_trick().plays();
    let cur_lead_suit = cur_plays.first().map(|p| p.card.suit);
    let mut cur_win_rank = 0u8;
    let mut cur_winner_pos = round.current_trick().leader();
    let mut cur_trick_pts = 0u8;
    let mut cur_played = [false; 4];
    let mut cur_card_bit = [0u8; 4];
    let mut cur_sloughed_offsuit = [false; 4];
    let mut cur_ducked_under_winner = [false; 4];

    for (i, play) in cur_plays.iter().enumerate().take(4) {
        let p_idx = play.position.index();
        let bit = card_to_bit(play.card);
        let rank = bit % 13;
        let pen = card_penalty(bit);
        played_per_seat[p_idx] |= 1u64 << bit;
        played_all |= 1u64 << bit;
        cur_played[p_idx] = true;
        cur_card_bit[p_idx] = bit;

        if i == 0 {
            cur_win_rank = rank;
            cur_winner_pos = play.position;
            if play.card.suit == Suit::Spades && play.card.rank.value() < Rank::Queen.value() {
                round_low_spade_lead_cnt[p_idx] = round_low_spade_lead_cnt[p_idx].saturating_add(1);
            }
        } else if let Some(ls) = cur_lead_suit {
            if play.card.suit != ls {
                known_voids[p_idx] |= 1u8 << (ls as u8);
                cur_sloughed_offsuit[p_idx] = true;
                if pen == 0 {
                    round_nonpen_slough_cnt[p_idx] =
                        round_nonpen_slough_cnt[p_idx].saturating_add(1);
                }
            } else if rank > cur_win_rank {
                cur_win_rank = rank;
                cur_winner_pos = play.position;
            } else {
                cur_ducked_under_winner[p_idx] = true;
                if cur_trick_pts == 0 && pen == 0 {
                    round_clean_duck_cnt[p_idx] = round_clean_duck_cnt[p_idx].saturating_add(1);
                }
            }
        }
        cur_trick_pts = cur_trick_pts.saturating_add(pen);
    }

    // [0..52]: opp_unseen_mask (public unplayed cards minus observer's own hand)
    let opp_unseen = (FULL_DECK_MASK & !played_all) & !my_hand;
    let mut u = opp_unseen;
    while u != 0 {
        let bit = u.trailing_zeros() as usize;
        f[bit] = 1.0;
        u &= u - 1;
    }

    let opp_seats = [
        PlayerPosition::from_index((obs_idx + 1) & 3).unwrap_or(PlayerPosition::North),
        PlayerPosition::from_index((obs_idx + 2) & 3).unwrap_or(PlayerPosition::North),
        PlayerPosition::from_index((obs_idx + 3) & 3).unwrap_or(PlayerPosition::North),
    ];

    // [52..64]: known_voids (3 opps x 4 suits)
    // [64..76]: played_suit_counts (3 opps x 4 suits, / 6.0)
    for (opp_i, &opp) in opp_seats.iter().enumerate() {
        let vmask = known_voids[opp.index()];
        let pmask = played_per_seat[opp.index()];
        for s in 0..4 {
            f[52 + opp_i * 4 + s] = if (vmask & (1u8 << s)) != 0 { 1.0 } else { 0.0 };
            f[64 + opp_i * 4 + s] = (pmask & SUIT_MASKS[s]).count_ones() as f32 / 6.0;
        }
    }

    // [76..88]: tracker.card_weight summary per opp (3 x 4)
    // [w(Q♠), mean_w(J♥..A♥), mean_w(A♠/K♠), mean_w(minors)] normalized / 4.0
    const QS_CARD: Card = Card::new(Rank::Queen, Suit::Spades);
    const AS_CARD: Card = Card::new(Rank::Ace, Suit::Spades);
    const KS_CARD: Card = Card::new(Rank::King, Suit::Spades);
    const HIGH_HEARTS: [Card; 4] = [
        Card::new(Rank::Jack, Suit::Hearts),
        Card::new(Rank::Queen, Suit::Hearts),
        Card::new(Rank::King, Suit::Hearts),
        Card::new(Rank::Ace, Suit::Hearts),
    ];
    for (opp_i, &opp) in opp_seats.iter().enumerate() {
        let base = 76 + opp_i * 4;
        f[base] = tracker.card_weight(observer, opp, QS_CARD) / 4.0;

        let mut hh_sum = 0.0f32;
        for &c in &HIGH_HEARTS {
            hh_sum += tracker.card_weight(observer, opp, c);
        }
        f[base + 1] = (hh_sum * 0.25) / 4.0;

        let sp_hi = 0.5
            * (tracker.card_weight(observer, opp, AS_CARD)
                + tracker.card_weight(observer, opp, KS_CARD));
        f[base + 2] = sp_hi / 4.0;

        let mut minor_sum = 0.0f32;
        let mut minor_cnt = 0u32;
        let mut minor_mask = opp_unseen & (SUIT_MASKS[0] | SUIT_MASKS[1]);
        while minor_mask != 0 {
            let bit = minor_mask.trailing_zeros() as u8;
            minor_sum += tracker.card_weight(observer, opp, bit_to_card(bit));
            minor_cnt += 1;
            minor_mask &= minor_mask - 1;
        }
        f[base + 3] = if minor_cnt > 0 {
            (minor_sum / minor_cnt as f32) / 4.0
        } else {
            0.0
        };
    }

    // [88..100]: penalties_rel/26, tricks_won_rel/13, hand_sizes_rel/13
    let penalties = round.penalty_totals();
    for rel in 0..4 {
        let abs = (obs_idx + rel) & 3;
        let pos = PlayerPosition::from_index(abs).unwrap_or(PlayerPosition::North);
        f[88 + rel] = penalties[abs] as f32 / 26.0;
        f[92 + rel] = tricks_won[abs] as f32 / 13.0;
        f[96 + rel] = round.hand(pos).len() as f32 / 13.0;
    }

    // [100..112]: per-opp (3 x 4): is_pass_source, is_pass_target, moon_considering, moon_committed
    let has_pass = passing_direction.requires_selection();
    let pass_target = passing_direction.target(observer);
    let pass_source = PlayerPosition::LOOP
        .iter()
        .copied()
        .find(|&s| has_pass && passing_direction.target(s) == observer);

    for (opp_i, &opp) in opp_seats.iter().enumerate() {
        let base = 100 + opp_i * 4;
        f[base] = if has_pass && pass_source == Some(opp) {
            1.0
        } else {
            0.0
        };
        f[base + 1] = if has_pass && pass_target == opp {
            1.0
        } else {
            0.0
        };
        let ms = tracker.moon_state(opp);
        f[base + 2] = if ms == MoonState::Considering {
            1.0
        } else {
            0.0
        };
        f[base + 3] = if ms == MoonState::Committed { 1.0 } else { 0.0 };
    }

    // [112..124]: strictly private observer pass-receipt & pass-out summaries + round metadata
    if has_pass {
        // Strictly read ONLY observer's own passed-out cards and received-from-source cards.
        let mut rec_suit_cnt = [0u8; 4];
        let mut rec_has_qs = false;
        let mut rec_has_as_ks = false;
        let mut out_has_qs = false;

        if let Some(resolved) = round.resolved_passes() {
            if let Some(src) = pass_source {
                for &c in &resolved[src.index()] {
                    rec_suit_cnt[c.suit as usize] += 1;
                    if c.is_queen_of_spades() {
                        rec_has_qs = true;
                    } else if c.suit == Suit::Spades && matches!(c.rank, Rank::Ace | Rank::King) {
                        rec_has_as_ks = true;
                    }
                }
            }
            for &c in &resolved[obs_idx] {
                if c.is_queen_of_spades() {
                    out_has_qs = true;
                }
            }
        } else {
            if let Some(src) = pass_source {
                let rec_mask = tracker.received_pass_mask(observer, src);
                for (s, &sm) in SUIT_MASKS.iter().enumerate() {
                    rec_suit_cnt[s] = (rec_mask & sm).count_ones() as u8;
                }
                rec_has_qs = (rec_mask & QS_MASK) != 0;
                rec_has_as_ks = (rec_mask & (AS_MASK | KS_MASK)) != 0;
            }
            out_has_qs = tracker.passed_qs_out(observer);
        }

        for s in 0..4 {
            f[112 + s] = rec_suit_cnt[s] as f32 / 3.0;
        }
        f[116] = if rec_has_as_ks && !rec_has_qs {
            1.0
        } else {
            0.0
        };
        f[117] = if out_has_qs { 1.0 } else { 0.0 };
    }
    f[118] = if has_pass { 1.0 } else { 0.0 };
    f[119] = if round.hearts_broken() { 1.0 } else { 0.0 };
    f[120] = played_all.count_ones() as f32 / 52.0;
    f[121] = opp_unseen.count_ones() as f32 / 39.0;
    f[122] = if passing_direction == PassingDirection::Across {
        1.0
    } else {
        0.0
    };
    f[123] = if passing_direction == PassingDirection::Left {
        1.0
    } else {
        0.0
    };

    // [124..160]: per-opp (3 x 12): per suit [min_played_rank_norm, max_played_rank_norm, count_high_played (>=J)/4]
    for (opp_i, &opp) in opp_seats.iter().enumerate() {
        let pmask = played_per_seat[opp.index()];
        for s in 0..4 {
            let sm = (pmask >> (s * 13)) & 0x1FFF;
            let base = 124 + opp_i * 12 + s * 3;
            if sm != 0 {
                let min_r = sm.trailing_zeros();
                let max_r = 63 - sm.leading_zeros();
                let hi_cnt = (sm & HIGH_HONOR_SUIT_BITS).count_ones();
                f[base] = (min_r + 1) as f32 / 13.0;
                f[base + 1] = (max_r + 1) as f32 / 13.0;
                f[base + 2] = hi_cnt as f32 / 4.0;
            }
        }
    }

    // v2 [160..172]: 12 current-trick features
    let cur_len = cur_plays.len().min(4);
    f[160] = cur_len as f32 / 4.0;
    if cur_len > 0
        && let Some(ls) = cur_lead_suit
    {
        f[161 + (ls as usize)] = 1.0;
        f[165] = (cur_win_rank.min(12)) as f32 / 12.0;
        f[166] = cur_trick_pts as f32 / 16.0;
        let winner_rel = (cur_winner_pos.index() + 4 - obs_idx) & 3;
        f[167 + winner_rel] = 1.0;
        f[171] = if cur_trick_pts > 0 { 1.0 } else { 0.0 };
    }

    // v2 [172..220]: per-opp (3 x 16 = 48) current-trick & tactical play-event features
    for (opp_i, &opp) in opp_seats.iter().enumerate() {
        let oi = opp.index();
        let base = 172 + opp_i * 16;
        if cur_played[oi] {
            let bit = cur_card_bit[oi];
            let suit = (bit / 13) as usize;
            let rank = bit % 13;
            f[base] = 1.0;
            f[base + 1] = (rank + 1) as f32 / 13.0;
            if suit < 4 {
                f[base + 2 + suit] = 1.0;
            }
            f[base + 6] = if cur_sloughed_offsuit[oi] { 1.0 } else { 0.0 };
            f[base + 7] = if cur_ducked_under_winner[oi] {
                1.0
            } else {
                0.0
            };
        }
        f[base + 8] = (round_nonpen_slough_cnt[oi] as f32 / 4.0).min(1.5);
        f[base + 9] = (round_low_spade_lead_cnt[oi] as f32 / 3.0).min(1.5);
        f[base + 10] = (round_clean_duck_cnt[oi] as f32 / 4.0).min(1.5);
        let pmask = played_per_seat[oi];
        f[base + 11] = if (pmask & QS_MASK) != 0 { 1.0 } else { 0.0 };
        f[base + 12] = if (pmask & KS_MASK) != 0 { 1.0 } else { 0.0 };
        f[base + 13] = if (pmask & AS_MASK) != 0 { 1.0 } else { 0.0 };
        f[base + 14] = if (pmask & AH_MASK) != 0 { 1.0 } else { 0.0 };
        f[base + 15] = if (pmask & KH_MASK) != 0 { 1.0 } else { 0.0 };
    }

    // v2 [220..224]: pass_dir one-hot (Left, Right, Across, Hold)
    let dir_idx = match passing_direction {
        PassingDirection::Left => 0,
        PassingDirection::Right => 1,
        PassingDirection::Across => 2,
        PassingDirection::Hold => 3,
    };
    f[220 + dir_idx] = 1.0;

    f
}

#[inline]
pub fn extract_belief_features(ctx: &BotContext<'_>) -> [f32; BELIEF_IN] {
    extract_belief_features_from_parts(ctx.seat, ctx.round, ctx.passing_direction, ctx.tracker)
}

#[derive(Debug, Clone, Copy)]
pub struct BeliefEval {
    /// Raw opponent card logits indexed `[opp_rel_minus_1][card_bit]` (`0=left, 1=across, 2=right`).
    pub logits: [[f32; 52]; 3],
}

impl BeliefEval {
    /// Masked 3-way softmax probabilities for `card_bit` across `[left, across, right]`.
    #[inline]
    pub fn card_probs(&self, card_bit: u8, opp_void: [bool; 3]) -> [f32; 3] {
        let c = (card_bit as usize).min(51);
        let mut max_l = f32::NEG_INFINITY;
        let mut valid_cnt = 0usize;
        for (o, &is_void) in opp_void.iter().enumerate() {
            if !is_void {
                valid_cnt += 1;
                if self.logits[o][c] > max_l {
                    max_l = self.logits[o][c];
                }
            }
        }
        if valid_cnt == 0 {
            return [1.0 / 3.0; 3];
        }
        let mut probs = [0.0f32; 3];
        let mut sum = 0.0f32;
        for (o, &is_void) in opp_void.iter().enumerate() {
            if !is_void {
                let e = (self.logits[o][c] - max_l).exp();
                probs[o] = e;
                sum += e;
            }
        }
        if sum > 0.0 {
            let inv = 1.0 / sum;
            for p in &mut probs {
                *p *= inv;
            }
        }
        probs
    }

    /// Masked probability table `[3][52]` over `opp_unseen_mask`, respecting `opp_known_voids`
    /// (4-bit suit void masks for `[left, across, right]`).
    pub fn masked_probs(&self, opp_unseen_mask: u64, opp_known_voids: [u8; 3]) -> [[f32; 52]; 3] {
        let mut out = [[0.0f32; 52]; 3];
        let mut m = opp_unseen_mask & FULL_DECK_MASK;
        while m != 0 {
            let bit = m.trailing_zeros() as u8;
            let suit_bit = 1u8 << (bit / 13);
            let voids = [
                (opp_known_voids[0] & suit_bit) != 0,
                (opp_known_voids[1] & suit_bit) != 0,
                (opp_known_voids[2] & suit_bit) != 0,
            ];
            let p = self.card_probs(bit, voids);
            out[0][bit as usize] = p[0];
            out[1][bit as usize] = p[1];
            out[2][bit as usize] = p[2];
            m &= m - 1;
        }
        out
    }

    /// Masked log-probabilities `[3][52]` ready to blend into `WorldSampler` `log_weights`.
    pub fn masked_log_probs(
        &self,
        opp_unseen_mask: u64,
        opp_known_voids: [u8; 3],
    ) -> [[f32; 52]; 3] {
        let probs = self.masked_probs(opp_unseen_mask, opp_known_voids);
        let mut out = [[f32::NEG_INFINITY; 52]; 3];
        let mut m = opp_unseen_mask & FULL_DECK_MASK;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            for o in 0..3 {
                if probs[o][bit] > 0.0 {
                    out[o][bit] = probs[o][bit].max(1e-7).ln();
                }
            }
            m &= m - 1;
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct BeliefNet {
    mlp: CompiledMlp,
}

impl BeliefNet {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, NnFormatError> {
        let q = QuantizedMlp::from_bytes(bytes, MODEL_KIND_BELIEF, &BELIEF_LAYER_DIMS)?;
        Ok(Self {
            mlp: CompiledMlp::from_quantized(&q),
        })
    }

    pub fn from_quantized(q: &QuantizedMlp) -> Result<Self, NnFormatError> {
        validate_quantized_mlp(q, MODEL_KIND_BELIEF, &BELIEF_LAYER_DIMS)?;
        Ok(Self {
            mlp: CompiledMlp::from_quantized(q),
        })
    }

    pub fn default_zero() -> Self {
        let q = QuantizedMlp::zeros(MODEL_KIND_BELIEF, &BELIEF_LAYER_DIMS);
        Self {
            mlp: CompiledMlp::from_quantized(&q),
        }
    }

    #[inline]
    pub fn eval_raw(&self, features: &[f32; BELIEF_IN]) -> [f32; BELIEF_OUT] {
        self.mlp
            .forward_3::<BELIEF_IN, BELIEF_H1, BELIEF_H2, BELIEF_OUT>(features)
    }

    #[inline]
    pub fn eval_features(&self, features: &[f32; BELIEF_IN]) -> BeliefEval {
        let raw = self.eval_raw(features);
        let mut logits = [[0.0f32; 52]; 3];
        logits[0].copy_from_slice(&raw[0..52]);
        logits[1].copy_from_slice(&raw[52..104]);
        logits[2].copy_from_slice(&raw[104..156]);
        BeliefEval { logits }
    }

    #[inline]
    pub fn eval_ctx(&self, ctx: &BotContext<'_>) -> BeliefEval {
        let feats = extract_belief_features(ctx);
        self.eval_features(&feats)
    }
}

pub fn belief_net() -> &'static BeliefNet {
    static INSTANCE: OnceLock<BeliefNet> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        BeliefNet::from_bytes(EMBEDDED_BELIEF_WEIGHTS).unwrap_or_else(|_| BeliefNet::default_zero())
    })
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bot::BotDifficulty;
    use crate::bot::endgame;
    use hearts_core::model::deck::Deck;
    use hearts_core::model::round::RoundPhase;

    #[test]
    fn card_bit_mapping_matches_endgame_exact() {
        for suit in Suit::ALL {
            for rank in Rank::ORDERED {
                let c = Card::new(rank, suit);
                let b = card_to_bit(c);
                assert_eq!(b, endgame::card_to_bit(c));
                assert_eq!(bit_to_card(b), c);
            }
        }
    }

    #[test]
    fn embedded_weights_parse_cleanly() {
        assert!(PassNet::from_bytes(EMBEDDED_PASS_WEIGHTS).is_ok());
        assert!(PlayNet::from_bytes(EMBEDDED_PLAY_WEIGHTS).is_ok());
        assert!(BeliefNet::from_bytes(EMBEDDED_BELIEF_WEIGHTS).is_ok());
    }

    #[test]
    fn play_features_bit_identical_between_ctx_and_bit_state() {
        let deck = Deck::shuffled_with_seed(12345);
        let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        // Play 1 complete trick + 2 cards of trick 2.
        for _ in 0..6 {
            let trick = round.current_trick();
            let seat =
                PlayerPosition::from_index((trick.leader().index() + trick.plays().len()) & 3)
                    .unwrap();
            let legal = round.legal_cards(seat);
            let card = legal[0];
            let was_broken = round.hearts_broken();
            let pre_plays: Vec<(PlayerPosition, Card)> = round
                .current_trick()
                .plays()
                .iter()
                .map(|p| (p.position, p.card))
                .collect();
            let out = round.play_card(seat, card).unwrap();
            tracker.note_card_played(seat, card);
            if let Some(lead_suit) = pre_plays.first().map(|p| p.1.suit)
                && card.suit != lead_suit
            {
                tracker.note_void(seat, lead_suit);
            }
            if let hearts_core::model::round::PlayOutcome::TrickCompleted { winner, penalties } =
                out
            {
                let mut plays = pre_plays;
                plays.push((seat, card));
                tracker.note_trick_completion_with_pre_broken(
                    &plays,
                    winner,
                    penalties,
                    round.hearts_broken(),
                    was_broken,
                );
            }
        }

        let trick = round.current_trick();
        let seat =
            PlayerPosition::from_index((trick.leader().index() + trick.plays().len()) & 3).unwrap();
        let ctx = BotContext::new(
            seat,
            &round,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        let view_ctx = PlayStateView::from_ctx(&ctx);

        let mut hands = [0u64; 4];
        for s in PlayerPosition::LOOP {
            hands[s.index()] = hand_to_mask(round.hand(s));
        }
        let bit_state =
            BitState::from_masks_round_and_voids(hands, &round, tracker_known_voids(&tracker));
        let mctx = MatchEvalContext::from_ctx(&ctx);
        let view_bs = PlayStateView::from_bit_state(&bit_state, seat.index() as u8, &mctx);

        assert_eq!(view_ctx, view_bs);
        let f_ctx = extract_play_features(&view_ctx);
        let f_bs = extract_play_features(&view_bs);
        assert_eq!(f_ctx, f_bs);
    }

    #[test]
    fn play_state_view_from_bit_state_zeros_stale_trick_fields_when_trick_len_zero() {
        let deck = Deck::shuffled_with_seed(98765);
        let mut round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);

        let mut hands = [0u64; 4];
        for s in PlayerPosition::LOOP {
            hands[s.index()] = hand_to_mask(round.hand(s));
        }
        let mut bit_state =
            BitState::from_masks_round_and_voids(hands, &round, tracker_known_voids(&tracker));

        // Play 4 cards to complete Trick 1 so `trick_len` wraps back to 0 while
        // `BitState` retains the previous trick's `trick_lead_suit`/`trick_win_rank`.
        for _ in 0..4 {
            let trick = round.current_trick();
            let seat =
                PlayerPosition::from_index((trick.leader().index() + trick.plays().len()) & 3)
                    .unwrap();
            let legal = round.legal_cards(seat);
            let card = legal[0];
            let was_broken = round.hearts_broken();
            let pre_plays: Vec<(PlayerPosition, Card)> = round
                .current_trick()
                .plays()
                .iter()
                .map(|p| (p.position, p.card))
                .collect();
            let out = round.play_card(seat, card).unwrap();
            let (next_bs, _) = bit_state.play_card(seat.index() as u8, card_to_bit(card));
            bit_state = next_bs;
            tracker.note_card_played(seat, card);
            if let Some(lead_suit) = pre_plays.first().map(|p| p.1.suit)
                && card.suit != lead_suit
            {
                tracker.note_void(seat, lead_suit);
            }
            if let hearts_core::model::round::PlayOutcome::TrickCompleted { winner, penalties } =
                out
            {
                let mut plays = pre_plays;
                plays.push((seat, card));
                tracker.note_trick_completion_with_pre_broken(
                    &plays,
                    winner,
                    penalties,
                    round.hearts_broken(),
                    was_broken,
                );
            }
        }

        // Also inject explicit non-zero stale values to guarantee non-Clubs lead is exercised.
        bit_state.trick_lead_suit = 2;
        bit_state.trick_win_rank = 11;
        assert_eq!(bit_state.trick_len, 0);

        let leader = round.current_trick().leader();
        let ctx = BotContext::new(
            leader,
            &round,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        let view_ctx = PlayStateView::from_ctx(&ctx);
        let mctx = MatchEvalContext::from_ctx(&ctx);
        let view_bs = PlayStateView::from_bit_state(&bit_state, leader.index() as u8, &mctx);

        assert_eq!(view_bs.trick_len, 0);
        assert_eq!(view_bs.trick_lead_suit, 0);
        assert_eq!(view_bs.trick_win_rank, 0);
        assert_eq!(view_ctx, view_bs);
    }

    #[test]
    fn play_features_and_eval_strictly_non_peeking() {
        // Permute hidden opponent hands in BitState while keeping public union & hand sizes identical.
        let deck = Deck::shuffled_with_seed(55555);
        let round = RoundState::deal(&deck, PlayerPosition::North, PassingDirection::Hold);
        let mut tracker = UnseenTracker::new();
        tracker.reset_for_round(&round);
        let seat = round.starting_player();

        let mut hands_a = [0u64; 4];
        for s in PlayerPosition::LOOP {
            hands_a[s.index()] = hand_to_mask(round.hand(s));
        }
        // Swap two opponents' entire hands (hidden information permutation).
        let mut hands_b = hands_a;
        let opp1 = seat.next().index();
        let opp2 = seat.opposite().index();
        hands_b.swap(opp1, opp2);

        let bs_a = BitState::from_masks_round_and_voids(hands_a, &round, [0; 4]);
        let bs_b = BitState::from_masks_round_and_voids(hands_b, &round, [0; 4]);
        let ctx_dummy = BotContext::new(
            seat,
            &round,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        let mctx = MatchEvalContext::from_ctx(&ctx_dummy);

        let fa = extract_play_features(&PlayStateView::from_bit_state(
            &bs_a,
            seat.index() as u8,
            &mctx,
        ));
        let fb = extract_play_features(&PlayStateView::from_bit_state(
            &bs_b,
            seat.index() as u8,
            &mctx,
        ));
        assert_eq!(
            fa, fb,
            "PlayNet features must be invariant to hidden opponent hands"
        );

        // Also check RoundState variant directly via BotContext.
        let mut hands_r = [
            round.hand(PlayerPosition::North).clone(),
            round.hand(PlayerPosition::East).clone(),
            round.hand(PlayerPosition::South).clone(),
            round.hand(PlayerPosition::West).clone(),
        ];
        hands_r.swap(opp1, opp2);
        let round_b =
            RoundState::from_hands(hands_r, seat, PassingDirection::Hold, RoundPhase::Playing);
        let ctx_a = BotContext::new(
            seat,
            &round,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        let ctx_b = BotContext::new(
            seat,
            &round_b,
            ScoreBoard::new(),
            PassingDirection::Hold,
            &tracker,
            BotDifficulty::FutureHard,
        );
        assert_eq!(
            extract_play_features(&PlayStateView::from_ctx(&ctx_a)),
            extract_play_features(&PlayStateView::from_ctx(&ctx_b))
        );
        assert_eq!(
            extract_belief_features(&ctx_a),
            extract_belief_features(&ctx_b),
            "BeliefNet features must be invariant to hidden opponent hands"
        );
    }

    #[test]
    fn quantization_roundtrip_and_error_bound() {
        // Deterministic pseudo-random f32 layer.
        let in_d = 64usize;
        let out_d = 32usize;
        let mut w = Vec::with_capacity(in_d * out_d);
        let mut b = Vec::with_capacity(out_d);
        let mut state: u64 = 0x1234_5678_9ABC_DEF0;
        let mut next_f = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (((state >> 33) as f32) / (u32::MAX as f32) - 0.5) * 0.4
        };
        for _ in 0..in_d * out_d {
            w.push(next_f());
        }
        for _ in 0..out_d {
            b.push(next_f());
        }

        let q = QuantizedLayer::quantize_from_f32(in_d, out_d, &w, &b);
        let mlp = QuantizedMlp {
            kind: MODEL_KIND_PASS,
            layers: vec![q.clone()],
        };
        let bytes = mlp.to_bytes();
        let parsed = QuantizedMlp::from_bytes(&bytes, MODEL_KIND_PASS, &[(in_d, out_d)]).unwrap();
        assert_eq!(parsed.layers[0].weights, q.weights);
        assert_eq!(parsed.layers[0].scales, q.scales);
        assert_eq!(parsed.layers[0].biases, q.biases);

        // Max per-weight quantization error <= max_abs / 254.
        let deq = parsed.layers[0].dequantize_weights();
        for o in 0..out_d {
            let max_abs = w[o * in_d..(o + 1) * in_d]
                .iter()
                .fold(0.0f32, |m, &x| m.max(x.abs()));
            let tol = max_abs / 253.0 + 1e-6;
            for i in 0..in_d {
                let err = (w[o * in_d + i] - deq[o * in_d + i]).abs();
                assert!(err <= tol, "err={err} > tol={tol}");
            }
        }
    }
}
