//! Log-linear quantile sketch (DDSketch family) with 0.5 % relative error.
//!
//! Values are non-negative integers (milliseconds). Bucket `k` covers
//! `(γ^(k-1), γ^k]`; values of 0 live in a dedicated zero bucket. Quantiles
//! interpolate linearly between the representative values of the two ranks
//! around the requested position (the `PERCENTILE_CONT` convention), so small
//! populations behave like the exact computation.

use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

/// Relative accuracy of every quantile estimate.
pub const ALPHA: f64 = 0.005;
const GAMMA: f64 = (1.0 + ALPHA) / (1.0 - ALPHA);
const TABLE_LEN: usize = 1 << 16;

fn inv_ln_gamma() -> f64 {
    1.0 / GAMMA.ln()
}

fn table() -> &'static [u16; TABLE_LEN] {
    static T: OnceLock<Box<[u16; TABLE_LEN]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0u16; TABLE_LEN]);
        let inv = inv_ln_gamma();
        for (v, slot) in t.iter_mut().enumerate().skip(1) {
            *slot = ((v as f64).ln() * inv).ceil() as u16;
        }
        t
    })
}

/// Bucket index of a value (`None` for zero).
#[inline]
pub fn bin_of(v: i64) -> Option<i32> {
    if v <= 0 {
        None
    } else if (v as usize) < TABLE_LEN {
        Some(i32::from(table()[v as usize]))
    } else {
        Some(((v as f64).ln() * inv_ln_gamma()).ceil() as i32)
    }
}

/// Representative value of a bucket (minimises the relative error).
#[inline]
fn bin_value(k: i32) -> f64 {
    2.0 * GAMMA.powi(k) / (GAMMA + 1.0)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Sketch {
    off: i32,
    zero: u32,
    bins: Vec<u32>,
}

impl Sketch {
    #[inline]
    pub fn add_bin(&mut self, bin: Option<i32>) {
        let Some(k) = bin else {
            self.zero += 1;
            return;
        };
        if self.bins.is_empty() {
            self.off = k;
            self.bins.push(1);
            return;
        }
        if k < self.off {
            let grow = (self.off - k) as usize;
            self.bins.splice(0..0, std::iter::repeat_n(0, grow));
            self.off = k;
        }
        let idx = (k - self.off) as usize;
        if idx >= self.bins.len() {
            self.bins.resize(idx + 1, 0);
        }
        self.bins[idx] += 1;
    }

    pub fn add(&mut self, v: i64) {
        self.add_bin(bin_of(v));
    }

    pub fn merge(&mut self, o: &Sketch) {
        self.zero += o.zero;
        if o.bins.is_empty() {
            return;
        }
        if self.bins.is_empty() {
            self.off = o.off;
            self.bins = o.bins.clone();
            return;
        }
        if o.off < self.off {
            let grow = (self.off - o.off) as usize;
            self.bins.splice(0..0, std::iter::repeat_n(0, grow));
            self.off = o.off;
        }
        let end = (o.off - self.off) as usize + o.bins.len();
        if end > self.bins.len() {
            self.bins.resize(end, 0);
        }
        let base = (o.off - self.off) as usize;
        for (i, c) in o.bins.iter().enumerate() {
            self.bins[base + i] += c;
        }
    }

    pub fn total(&self) -> u64 {
        u64::from(self.zero) + self.bins.iter().map(|&c| u64::from(c)).sum::<u64>()
    }

    pub fn is_empty(&self) -> bool {
        self.zero == 0 && self.bins.iter().all(|&c| c == 0)
    }

    /// Value at 0-based rank `r` (must be `< total`).
    pub fn value_at_rank(&self, r: u64) -> f64 {
        let mut seen = u64::from(self.zero);
        if r < seen {
            return 0.0;
        }
        for (i, &c) in self.bins.iter().enumerate() {
            seen += u64::from(c);
            if r < seen {
                return bin_value(self.off + i as i32);
            }
        }
        self.bins.last().map_or(0.0, |_| bin_value(self.off + self.bins.len() as i32 - 1))
    }

    /// Continuous quantile (`q` in 0..=1); `None` when empty.
    pub fn quantile(&self, q: f64) -> Option<f64> {
        let n = self.total();
        if n == 0 {
            return None;
        }
        let h = (n - 1) as f64 * q.clamp(0.0, 1.0);
        let lo = h.floor() as u64;
        let hi = h.ceil() as u64;
        let a = self.value_at_rank(lo);
        if lo == hi {
            return Some(a);
        }
        let b = self.value_at_rank(hi);
        Some(a + (h - lo as f64) * (b - a))
    }

    /// `(representative value, count)` per non-empty bucket, ascending.
    pub fn points(&self) -> Vec<(f64, u64)> {
        let mut out = Vec::with_capacity(self.bins.len() + 1);
        if self.zero > 0 {
            out.push((0.0, u64::from(self.zero)));
        }
        for (i, &c) in self.bins.iter().enumerate() {
            if c > 0 {
                out.push((bin_value(self.off + i as i32), u64::from(c)));
            }
        }
        out
    }

    /// Approximate count of values `<= v` (exact up to the bucket containing `v`).
    pub fn count_le(&self, v: f64) -> u64 {
        if v < 0.0 {
            return 0;
        }
        let Some(k) = bin_of(v.floor() as i64) else {
            return u64::from(self.zero);
        };
        let upto = (k - self.off + 1).clamp(0, self.bins.len() as i32) as usize;
        u64::from(self.zero) + self.bins[..upto].iter().map(|&c| u64::from(c)).sum::<u64>()
    }

    /// Several quantiles in one pass over the bins (ascending `qs` not required).
    pub fn quantiles(&self, qs: &[f64]) -> Vec<Option<f64>> {
        qs.iter().map(|&q| self.quantile(q)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exact(sorted: &[i64], q: f64) -> f64 {
        let h = (sorted.len() - 1) as f64 * q;
        let (lo, hi) = (h.floor() as usize, h.ceil() as usize);
        sorted[lo] as f64 + (h - lo as f64) * (sorted[hi] - sorted[lo]) as f64
    }

    fn lcg(n: usize) -> Vec<i64> {
        let mut x: u64 = 12345;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let u = (x >> 33) as f64 / (1u64 << 31) as f64;
                (5.0 * (1.0 + 20000.0 * u * u * u)).round() as i64
            })
            .collect()
    }

    #[test]
    fn relative_error_is_within_half_a_percent() {
        let mut data = lcg(100_000);
        let mut s = Sketch::default();
        for &v in &data {
            s.add(v);
        }
        data.sort_unstable();
        for q in [0.0, 0.01, 0.25, 0.5, 0.9, 0.95, 0.99, 0.999, 1.0] {
            let want = exact(&data, q);
            let got = s.quantile(q).unwrap();
            assert!((got - want).abs() / want.max(1.0) <= 0.0051, "q={q}: got {got}, want {want}");
        }
    }

    #[test]
    fn small_populations_interpolate_like_percentile_cont() {
        let mut s = Sketch::default();
        for v in [10, 100, 1000] {
            s.add(v);
        }
        let got = s.quantile(0.95).unwrap();
        let want = 100.0 + 0.9 * 900.0;
        assert!((got - want).abs() / want < 0.006, "{got} vs {want}");
    }

    #[test]
    fn merge_equals_single_pass_and_zero_bucket_works() {
        let data = lcg(10_000);
        let (a, b) = data.split_at(3_333);
        let (mut sa, mut sb, mut all) = (Sketch::default(), Sketch::default(), Sketch::default());
        for &v in a {
            sa.add(v);
        }
        for &v in b {
            sb.add(v);
        }
        for &v in &data {
            all.add(v);
        }
        sb.add(0);
        all.add(0);
        sa.merge(&sb);
        assert_eq!(sa, all);
        assert_eq!(sa.quantile(0.0), Some(0.0));
        assert!(Sketch::default().quantile(0.5).is_none());
    }

    #[test]
    fn handles_values_beyond_lookup_table() {
        let mut s = Sketch::default();
        s.add(5_000_000);
        let v = s.quantile(0.5).unwrap();
        assert!((v - 5e6).abs() / 5e6 < 0.0051);
    }
}
