//! Exact integer-millisecond histograms.
//!
//! `elapsed` is an integer number of milliseconds, so a count per distinct
//! value is lossless and reproduces `PERCENTILE_CONT` exactly while staying
//! tiny (a label rarely has more than a few thousand distinct latencies).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// Fast multiplicative hasher for small integer keys.
#[derive(Default, Clone, Copy)]
pub struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Clamps an elapsed value into the histogram key space.
#[inline]
pub fn key_of(v: i64) -> u32 {
    v.clamp(0, i64::from(u32::MAX)) as u32
}

/// Mutable histogram used while ingesting.
#[derive(Debug, Clone, Default)]
pub struct Hist {
    map: FxMap<u32, u64>,
}

impl Hist {
    #[inline]
    pub fn add(&mut self, v: i64) {
        *self.map.entry(key_of(v)).or_insert(0) += 1;
    }

    pub fn merge(&mut self, o: &Hist) {
        for (&k, &c) in &o.map {
            *self.map.entry(k).or_insert(0) += c;
        }
    }

    pub fn distinct(&self) -> usize {
        self.map.len()
    }

    pub fn into_sorted(self) -> SortedHist {
        let mut pairs: Vec<(u32, u64)> = self.map.into_iter().collect();
        pairs.sort_unstable_by_key(|p| p.0);
        SortedHist::from_pairs(pairs)
    }
}

/// Immutable, queryable histogram.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SortedHist {
    pairs: Vec<(u32, u64)>,
    #[serde(skip)]
    cum: Vec<u64>,
}

impl SortedHist {
    pub fn from_pairs(pairs: Vec<(u32, u64)>) -> Self {
        let mut h = SortedHist { pairs, cum: Vec::new() };
        h.prepare();
        h
    }

    /// Rebuilds the cumulative index (needed after deserialisation).
    pub fn prepare(&mut self) {
        let mut acc = 0u64;
        self.cum = self
            .pairs
            .iter()
            .map(|p| {
                acc += p.1;
                acc
            })
            .collect();
    }

    pub fn total(&self) -> u64 {
        self.cum.last().copied().unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    pub fn min(&self) -> Option<u32> {
        self.pairs.first().map(|p| p.0)
    }

    pub fn max(&self) -> Option<u32> {
        self.pairs.last().map(|p| p.0)
    }

    pub fn pairs(&self) -> &[(u32, u64)] {
        &self.pairs
    }

    /// Union of two histograms.
    pub fn merged(&self, o: &SortedHist) -> SortedHist {
        let mut out: Vec<(u32, u64)> = Vec::with_capacity(self.pairs.len() + o.pairs.len());
        let (mut i, mut j) = (0, 0);
        while i < self.pairs.len() || j < o.pairs.len() {
            let take_a = j >= o.pairs.len() || (i < self.pairs.len() && self.pairs[i].0 <= o.pairs[j].0);
            if take_a {
                let p = self.pairs[i];
                i += 1;
                match out.last_mut() {
                    Some(last) if last.0 == p.0 => last.1 += p.1,
                    _ => out.push(p),
                }
            } else {
                let p = o.pairs[j];
                j += 1;
                match out.last_mut() {
                    Some(last) if last.0 == p.0 => last.1 += p.1,
                    _ => out.push(p),
                }
            }
        }
        SortedHist::from_pairs(out)
    }

    /// Value at 0-based rank `r` (clamped into range).
    pub fn value_at_rank(&self, r: u64) -> u32 {
        let idx = self.cum.partition_point(|&c| c <= r).min(self.pairs.len().saturating_sub(1));
        self.pairs.get(idx).map_or(0, |p| p.0)
    }

    /// `PERCENTILE_CONT(q)`: linear interpolation between adjacent ranks.
    pub fn quantile(&self, q: f64) -> Option<f64> {
        let n = self.total();
        if n == 0 {
            return None;
        }
        let h = (n - 1) as f64 * q.clamp(0.0, 1.0);
        let (lo, hi) = (h.floor() as u64, h.ceil() as u64);
        let a = f64::from(self.value_at_rank(lo));
        if lo == hi {
            return Some(a);
        }
        let b = f64::from(self.value_at_rank(hi));
        Some(a + (h - lo as f64) * (b - a))
    }

    /// Count of values `<= v`.
    pub fn count_le(&self, v: f64) -> u64 {
        let idx = self.pairs.partition_point(|p| f64::from(p.0) <= v);
        if idx == 0 {
            0
        } else {
            self.cum[idx - 1]
        }
    }

    /// Population-independent mean.
    pub fn mean(&self) -> Option<f64> {
        let n = self.total();
        if n == 0 {
            return None;
        }
        Some(self.pairs.iter().map(|p| f64::from(p.0) * p.1 as f64).sum::<f64>() / n as f64)
    }

    /// Counts per equal-width bin over `[min, max]` (last bin closed).
    pub fn equal_width_bins(&self, bins: usize) -> Vec<(f64, f64, u64)> {
        let (Some(lo), Some(hi)) = (self.min(), self.max()) else { return vec![] };
        let (lo, hi) = (f64::from(lo), f64::from(hi));
        let width = if hi > lo { (hi - lo) / bins as f64 } else { 1.0 };
        let mut out: Vec<(f64, f64, u64)> =
            (0..bins).map(|i| (lo + width * i as f64, lo + width * (i + 1) as f64, 0)).collect();
        for &(v, c) in &self.pairs {
            let idx = (((f64::from(v) - lo) / width) as usize).min(bins - 1);
            out[idx].2 += c;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(values: &[i64]) -> SortedHist {
        let mut h = Hist::default();
        for &v in values {
            h.add(v);
        }
        h.into_sorted()
    }

    fn exact(sorted: &[i64], q: f64) -> f64 {
        let h = (sorted.len() - 1) as f64 * q;
        let (lo, hi) = (h.floor() as usize, h.ceil() as usize);
        sorted[lo] as f64 + (h - lo as f64) * (sorted[hi] - sorted[lo]) as f64
    }

    #[test]
    fn quantiles_match_percentile_cont_exactly() {
        let mut data: Vec<i64> = (0..10_007).map(|i| (i * 7919 % 4001) + (i % 3) * 10).collect();
        let h = build(&data);
        data.sort_unstable();
        for q in [0.0, 0.1, 0.5, 0.75, 0.9, 0.95, 0.99, 0.999, 1.0] {
            assert_eq!(h.quantile(q).unwrap(), exact(&data, q), "q={q}");
        }
        assert_eq!(h.total(), 10_007);
    }

    #[test]
    fn merge_is_union_of_counts() {
        let a = build(&[1, 2, 2, 9]);
        let b = build(&[2, 3, 9, 9]);
        let m = a.merged(&b);
        assert_eq!(m.pairs(), &[(1, 1), (2, 3), (3, 1), (9, 3)]);
        assert_eq!(m.count_le(2.0), 4);
        assert_eq!(m.mean().unwrap(), (1.0 + 6.0 + 3.0 + 27.0) / 8.0);
    }

    #[test]
    fn equal_width_bins_cover_all_samples() {
        let h = build(&[0, 10, 20, 30, 40, 50, 100]);
        let bins = h.equal_width_bins(50);
        assert_eq!(bins.len(), 50);
        assert_eq!(bins.iter().map(|b| b.2).sum::<u64>(), 7);
        assert_eq!(bins[49].2, 1, "maximum lands in the closed last bin");
    }

    #[test]
    fn empty_histogram_has_no_quantiles() {
        assert!(SortedHist::default().quantile(0.5).is_none());
        assert_eq!(SortedHist::default().equal_width_bins(10), vec![]);
    }

    #[test]
    fn prepare_restores_queries_after_round_trip() {
        let h = build(&[5, 6, 7]);
        let mut back: SortedHist = bincode::deserialize(&bincode::serialize(&h).unwrap()).unwrap();
        back.prepare();
        assert_eq!(back.quantile(0.5), Some(6.0));
    }
}
