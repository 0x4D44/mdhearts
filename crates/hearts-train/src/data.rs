//! Training-data records and the `.hnd` dataset file format.
//!
//! ```text
//! header: "HNND" | u32 version=1 | u32 feature_version | u32 record_size
//! records (fixed size, little-endian):
//!   features  [u8; NUM_FEATURES]   quantized features (x * 255)
//!   kind      u8                   0 = play, 1 = pass
//!   label     u64                  chosen card(s) as a card bitmask (1 bit for play, 3 for pass)
//!   mask      u64                  legal plays (play) or hand (pass)
//!   values    [i8; 4]              round points awarded per relative seat (0 = me)
//!   soft      [u8; 52]             teacher's soft policy * 255 (all zero if none)
//!   weight    f32                  per-sample policy weight (1 for imitation; advantage for RL)
//! ```

use hearts_nn::{FEATURE_VERSION, NUM_FEATURES};
use std::io::{Read, Write};

pub const MAGIC: &[u8; 4] = b"HNND";
pub const VERSION: u32 = 1;
pub const RECORD: usize = NUM_FEATURES + 1 + 8 + 8 + 4 + 52 + 4;

/// One training example.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub features: Vec<u8>,
    pub pass: bool,
    pub label: u64,
    pub mask: u64,
    pub values: [i8; 4],
    pub soft: [u8; 52],
    pub weight: f32,
}

impl Sample {
    pub fn write_to(&self, out: &mut Vec<u8>) {
        debug_assert_eq!(self.features.len(), NUM_FEATURES);
        out.extend_from_slice(&self.features);
        out.push(self.pass as u8);
        out.extend_from_slice(&self.label.to_le_bytes());
        out.extend_from_slice(&self.mask.to_le_bytes());
        out.extend(self.values.iter().map(|&v| v as u8));
        out.extend_from_slice(&self.soft);
        out.extend_from_slice(&self.weight.to_le_bytes());
    }
}

/// A borrowed view of a record inside a loaded dataset.
#[derive(Debug, Clone, Copy)]
pub struct RecordRef<'a>(pub &'a [u8]);

impl<'a> RecordRef<'a> {
    pub fn features(&self) -> &'a [u8] {
        &self.0[..NUM_FEATURES]
    }
    pub fn is_pass(&self) -> bool {
        self.0[NUM_FEATURES] == 1
    }
    fn u64_at(&self, o: usize) -> u64 {
        u64::from_le_bytes(self.0[o..o + 8].try_into().expect("8 bytes"))
    }
    pub fn label(&self) -> u64 {
        self.u64_at(NUM_FEATURES + 1)
    }
    pub fn mask(&self) -> u64 {
        self.u64_at(NUM_FEATURES + 9)
    }
    pub fn values(&self) -> [i8; 4] {
        let o = NUM_FEATURES + 17;
        [0, 1, 2, 3].map(|i| self.0[o + i] as i8)
    }
    pub fn soft(&self) -> &'a [u8] {
        let o = NUM_FEATURES + 21;
        &self.0[o..o + 52]
    }
    pub fn weight(&self) -> f32 {
        let o = NUM_FEATURES + 73;
        f32::from_le_bytes(self.0[o..o + 4].try_into().expect("4 bytes"))
    }
}

pub fn header() -> Vec<u8> {
    let mut h = Vec::new();
    h.extend_from_slice(MAGIC);
    h.extend_from_slice(&VERSION.to_le_bytes());
    h.extend_from_slice(&FEATURE_VERSION.to_le_bytes());
    h.extend_from_slice(&(RECORD as u32).to_le_bytes());
    h
}

/// Appends records to a dataset file, writing the header if the file is new.
#[derive(Debug)]
pub struct Writer {
    file: std::io::BufWriter<std::fs::File>,
    pub count: u64,
}

impl Writer {
    pub fn create(path: &str) -> std::io::Result<Writer> {
        let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
        file.write_all(&header())?;
        Ok(Writer { file, count: 0 })
    }

    pub fn write(&mut self, samples: &[Sample]) -> std::io::Result<()> {
        let mut buf = Vec::with_capacity(samples.len() * RECORD);
        for s in samples {
            s.write_to(&mut buf);
        }
        self.count += samples.len() as u64;
        self.file.write_all(&buf)
    }

    pub fn finish(mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// Loads one or more dataset files into a single contiguous buffer of records.
pub fn load(paths: &[String]) -> Result<Vec<u8>, String> {
    let mut all = Vec::new();
    for p in paths {
        let mut f = std::fs::File::open(p).map_err(|e| format!("{p}: {e}"))?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h).map_err(|e| format!("{p}: {e}"))?;
        if &h[..4] != MAGIC || h[4..8] != VERSION.to_le_bytes() {
            return Err(format!("{p}: not a v{VERSION} dataset"));
        }
        if h[8..12] != FEATURE_VERSION.to_le_bytes() || h[12..16] != (RECORD as u32).to_le_bytes() {
            return Err(format!("{p}: feature version or record size mismatch"));
        }
        let before = all.len();
        f.read_to_end(&mut all).map_err(|e| format!("{p}: {e}"))?;
        let added = all.len() - before;
        if added % RECORD != 0 {
            all.truncate(before + added / RECORD * RECORD);
        }
    }
    Ok(all)
}

/// Iterates over the records in a loaded buffer.
pub fn records(buf: &[u8]) -> impl Iterator<Item = RecordRef<'_>> {
    buf.as_chunks::<RECORD>().0.iter().map(|c| RecordRef(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_round_trip() {
        let s = Sample {
            features: (0..NUM_FEATURES).map(|i| (i % 251) as u8).collect(),
            pass: true,
            label: 0b1011 << 7,
            mask: u64::MAX >> 12,
            values: [-26, 0, 13, 26],
            soft: [7; 52],
            weight: -0.75,
        };
        let mut buf = Vec::new();
        s.write_to(&mut buf);
        assert_eq!(buf.len(), RECORD);
        let r = RecordRef(&buf);
        assert_eq!(r.features(), &s.features[..]);
        assert!(r.is_pass());
        assert_eq!(r.label(), s.label);
        assert_eq!(r.mask(), s.mask);
        assert_eq!(r.values(), s.values);
        assert_eq!(r.soft(), &s.soft[..]);
        assert_eq!(r.weight(), s.weight);
    }
}
