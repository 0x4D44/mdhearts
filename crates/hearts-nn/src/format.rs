//! The `.hnn` weight file format.
//!
//! All integers are little-endian.
//!
//! ```text
//! magic           4 bytes  "HNNW"
//! format          u32      = 1
//! feature_version u32      = features::FEATURE_VERSION at training time
//! desc_len        u32      followed by desc_len bytes of UTF-8 (provenance text)
//! n_layers        u32      trunk layers + 3 heads
//! per layer:
//!   role          u8       0 = trunk (ReLU), 1 = policy, 2 = pass, 3 = value
//!   dtype         u8       0 = f32, 1 = f16
//!   reserved      u16      = 0
//!   inputs        u32
//!   outputs       u32
//!   weights       inputs*outputs values (input-major), then outputs bias values
//! checksum        u32      FNV-1a over every preceding byte
//! ```
//!
//! Heads must appear exactly once each, after the trunk, in the order policy, pass, value.

use crate::features::FEATURE_VERSION;
use crate::net::{CARDS, Dense, Network, VALUES};
use std::fmt;

pub const MAGIC: &[u8; 4] = b"HNNW";
pub const FORMAT: u32 = 1;

/// Storage precision for weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DType {
    F32,
    F16,
}

/// Why a weight file could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    BadMagic,
    UnsupportedFormat(u32),
    FeatureVersion { file: u32, expected: u32 },
    Truncated,
    BadChecksum,
    Malformed(&'static str),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::BadMagic => write!(f, "not a hearts-nn weight file"),
            LoadError::UnsupportedFormat(v) => write!(f, "unsupported weight format {v}"),
            LoadError::FeatureVersion { file, expected } => {
                write!(
                    f,
                    "weights use feature version {file}, this build encodes version {expected}"
                )
            }
            LoadError::Truncated => write!(f, "weight file is truncated"),
            LoadError::BadChecksum => write!(f, "weight file checksum mismatch"),
            LoadError::Malformed(m) => write!(f, "malformed weight file: {m}"),
        }
    }
}

impl std::error::Error for LoadError {}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in bytes {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// IEEE 754 binary16 → f32.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x3ff) as u32;
    let bits = match (exp, mant) {
        (0, 0) => sign,
        (0, m) => {
            let v = m as f32 * (1.0 / 16_777_216.0); // m * 2^-24
            return if sign != 0 { -v } else { v };
        }
        (31, 0) => sign | 0x7f80_0000,
        (31, m) => sign | 0x7f80_0000 | (m << 13),
        (e, m) => sign | ((e + 112) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

/// f32 → IEEE 754 binary16, rounding to nearest even.
pub fn f32_to_f16(x: f32) -> u16 {
    let b = x.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xff) as i32;
    let mut mant = b & 0x7f_ffff;
    if exp == 255 {
        return sign | 0x7c00 | if mant != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 31 {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        mant |= 0x80_0000;
        let shift = (14 - e) as u32;
        let mut half = mant >> shift;
        let rem = mant & ((1 << shift) - 1);
        let halfway = 1 << (shift - 1);
        if rem > halfway || (rem == halfway && half & 1 == 1) {
            half += 1;
        }
        return sign | half as u16;
    }
    let mut half = ((e as u32) << 10) | (mant >> 13);
    let rem = mant & 0x1fff;
    if rem > 0x1000 || (rem == 0x1000 && half & 1 == 1) {
        half += 1;
    }
    sign | half as u16
}

/// Serialises a network.
pub fn to_bytes(net: &Network, dtype: DType) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT.to_le_bytes());
    out.extend_from_slice(&FEATURE_VERSION.to_le_bytes());
    out.extend_from_slice(&(net.description.len() as u32).to_le_bytes());
    out.extend_from_slice(net.description.as_bytes());
    out.extend_from_slice(&((net.trunk.len() + 3) as u32).to_le_bytes());
    let layers = net.trunk.iter().map(|l| (0u8, l)).chain([
        (1u8, &net.policy),
        (2, &net.pass),
        (3, &net.value),
    ]);
    for (role, l) in layers {
        out.push(role);
        out.push(match dtype {
            DType::F32 => 0,
            DType::F16 => 1,
        });
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(l.inputs as u32).to_le_bytes());
        out.extend_from_slice(&(l.outputs as u32).to_le_bytes());
        for &v in l.weights.iter().chain(&l.bias) {
            match dtype {
                DType::F32 => out.extend_from_slice(&v.to_le_bytes()),
                DType::F16 => out.extend_from_slice(&f32_to_f16(v).to_le_bytes()),
            }
        }
    }
    let sum = fnv1a(&out);
    out.extend_from_slice(&sum.to_le_bytes());
    out
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], LoadError> {
        let end = self.pos.checked_add(n).ok_or(LoadError::Truncated)?;
        let s = self.bytes.get(self.pos..end).ok_or(LoadError::Truncated)?;
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, LoadError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, LoadError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn values(&mut self, n: usize, dtype: u8) -> Result<Vec<f32>, LoadError> {
        match dtype {
            0 => Ok(self
                .take(n.checked_mul(4).ok_or(LoadError::Truncated)?)?
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c))
                .collect()),
            1 => Ok(self
                .take(n.checked_mul(2).ok_or(LoadError::Truncated)?)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| f16_to_f32(u16::from_le_bytes(*c)))
                .collect()),
            _ => Err(LoadError::Malformed("unknown dtype")),
        }
    }
}

/// Parses a weight file and checks it against this build's feature encoding.
pub fn from_bytes(bytes: &[u8]) -> Result<Network, LoadError> {
    if bytes.len() < 4 || &bytes[..4] != MAGIC {
        return Err(LoadError::BadMagic);
    }
    if bytes.len() < 8 {
        return Err(LoadError::Truncated);
    }
    let (body, sum) = bytes.split_at(bytes.len() - 4);
    let mut r = Reader {
        bytes: body,
        pos: 4,
    };
    let format = r.u32()?;
    if format != FORMAT {
        return Err(LoadError::UnsupportedFormat(format));
    }
    if fnv1a(body) != u32::from_le_bytes([sum[0], sum[1], sum[2], sum[3]]) {
        return Err(LoadError::BadChecksum);
    }
    let fv = r.u32()?;
    if fv != FEATURE_VERSION {
        return Err(LoadError::FeatureVersion {
            file: fv,
            expected: FEATURE_VERSION,
        });
    }
    let dlen = r.u32()? as usize;
    let description = String::from_utf8(r.take(dlen)?.to_vec())
        .map_err(|_| LoadError::Malformed("description is not UTF-8"))?;
    let n = r.u32()? as usize;
    if !(3..=64).contains(&n) {
        return Err(LoadError::Malformed("bad layer count"));
    }
    let mut trunk = Vec::new();
    let mut heads: Vec<Dense> = Vec::new();
    for _ in 0..n {
        let role = r.u8()?;
        let dtype = r.u8()?;
        r.take(2)?;
        let inputs = r.u32()? as usize;
        let outputs = r.u32()? as usize;
        if inputs == 0 || outputs == 0 || inputs > 1 << 16 || outputs > 1 << 16 {
            return Err(LoadError::Malformed("bad layer size"));
        }
        let weights = r.values(inputs * outputs, dtype)?;
        let bias = r.values(outputs, dtype)?;
        let layer = Dense {
            inputs,
            outputs,
            weights,
            bias,
        };
        match role {
            0 if heads.is_empty() => trunk.push(layer),
            r @ 1..=3 if heads.len() + 1 == r as usize => heads.push(layer),
            _ => return Err(LoadError::Malformed("layers out of order")),
        }
    }
    if r.pos != body.len() {
        return Err(LoadError::Malformed("trailing bytes"));
    }
    let value = heads
        .pop()
        .ok_or(LoadError::Malformed("missing value head"))?;
    let pass = heads
        .pop()
        .ok_or(LoadError::Malformed("missing pass head"))?;
    let policy = heads
        .pop()
        .ok_or(LoadError::Malformed("missing policy head"))?;
    let width = trunk.last().map_or(policy.inputs, |l| l.outputs);
    for w in trunk.windows(2) {
        if w[0].outputs != w[1].inputs {
            return Err(LoadError::Malformed("trunk widths do not chain"));
        }
    }
    if policy.inputs != width || pass.inputs != width || value.inputs != width {
        return Err(LoadError::Malformed("head input width mismatch"));
    }
    if policy.outputs != CARDS || pass.outputs != CARDS || value.outputs != VALUES {
        return Err(LoadError::Malformed("head output width mismatch"));
    }
    Ok(Network {
        trunk,
        policy,
        pass,
        value,
        description,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f16_round_trip() {
        for &x in &[
            0.0f32, -0.0, 1.0, -1.5, 0.333_333, 65504.0, 1e-5, -3e-7, 1e9,
        ] {
            let y = f16_to_f32(f32_to_f16(x));
            if x.abs() > 65504.0 {
                assert!(y.is_infinite());
            } else if x.abs() < 6e-8 {
                assert_eq!(y, 0.0);
            } else {
                assert!((x - y).abs() <= x.abs() * 1e-3 + 6e-8, "{x} -> {y}");
            }
        }
        // Exhaustive: every finite half survives a round trip through f32.
        for h in 0u16..=0xffff {
            let x = f16_to_f32(h);
            if x.is_finite() {
                assert_eq!(f32_to_f16(x), h, "{h:#06x}");
            }
        }
    }

    #[test]
    fn round_trip_and_rejections() {
        let mut net = Network::random(crate::NUM_FEATURES, &[16, 8], 7);
        net.description = "test".into();
        let bytes = to_bytes(&net, DType::F32);
        assert_eq!(from_bytes(&bytes).unwrap(), net);
        let half = from_bytes(&to_bytes(&net, DType::F16)).unwrap();
        assert_eq!(half.hidden(), net.hidden());
        for (a, b) in half.trunk[0].weights.iter().zip(&net.trunk[0].weights) {
            assert!((a - b).abs() < 1e-3);
        }
        assert_eq!(from_bytes(b"nope"), Err(LoadError::BadMagic));
        assert_eq!(
            from_bytes(&bytes[..bytes.len() - 9]),
            Err(LoadError::BadChecksum)
        );
        let mut bad = bytes.clone();
        bad[40] ^= 1;
        assert_eq!(from_bytes(&bad), Err(LoadError::BadChecksum));
        let mut wrong_version = bytes[..bytes.len() - 4].to_vec();
        wrong_version[8] = 99;
        let s = fnv1a(&wrong_version);
        wrong_version.extend_from_slice(&s.to_le_bytes());
        assert!(matches!(
            from_bytes(&wrong_version),
            Err(LoadError::FeatureVersion { file: 99, .. })
        ));
    }
}
