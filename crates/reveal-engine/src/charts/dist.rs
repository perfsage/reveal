//! Value distributions for the distribution charts: exact (histogram) or
//! approximate (merged sketches when a time range is selected).

use crate::rollup::hist::SortedHist;
use crate::rollup::sketch::Sketch;

#[derive(Debug, Clone, Default)]
pub struct Dist {
    pts: Vec<(f64, u64)>,
    cum: Vec<u64>,
    pub approx: bool,
}

impl Dist {
    pub fn from_points(pts: Vec<(f64, u64)>, approx: bool) -> Self {
        let mut acc = 0u64;
        let cum = pts
            .iter()
            .map(|p| {
                acc += p.1;
                acc
            })
            .collect();
        Dist { pts, cum, approx }
    }

    pub fn from_hist(h: &SortedHist) -> Self {
        Dist::from_points(h.pairs().iter().map(|&(v, c)| (f64::from(v), c)).collect(), false)
    }

    pub fn from_sketch(s: &Sketch) -> Self {
        Dist::from_points(s.points(), true)
    }

    pub fn n(&self) -> u64 {
        self.cum.last().copied().unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.n() == 0
    }

    pub fn points(&self) -> &[(f64, u64)] {
        &self.pts
    }

    fn value_at_rank(&self, r: u64) -> f64 {
        let idx = self.cum.partition_point(|&c| c <= r).min(self.pts.len().saturating_sub(1));
        self.pts.get(idx).map_or(0.0, |p| p.0)
    }

    /// `PERCENTILE_CONT(q)`.
    pub fn quantile(&self, q: f64) -> Option<f64> {
        let n = self.n();
        if n == 0 {
            return None;
        }
        let h = (n - 1) as f64 * q.clamp(0.0, 1.0);
        let (lo, hi) = (h.floor() as u64, h.ceil() as u64);
        let a = self.value_at_rank(lo);
        if lo == hi {
            return Some(a);
        }
        Some(a + (h - lo as f64) * (self.value_at_rank(hi) - a))
    }

    pub fn min(&self) -> Option<f64> {
        self.pts.first().map(|p| p.0)
    }

    pub fn max(&self) -> Option<f64> {
        self.pts.last().map(|p| p.0)
    }

    pub fn mean(&self) -> Option<f64> {
        let n = self.n();
        (n > 0).then(|| self.pts.iter().map(|p| p.0 * p.1 as f64).sum::<f64>() / n as f64)
    }

    /// Sample standard deviation.
    pub fn std(&self) -> Option<f64> {
        let (n, mean) = (self.n(), self.mean()?);
        (n >= 2).then(|| {
            (self.pts.iter().map(|p| (p.0 - mean).powi(2) * p.1 as f64).sum::<f64>() / (n - 1) as f64).sqrt()
        })
    }

    /// Count of values `<= v`.
    pub fn count_le(&self, v: f64) -> u64 {
        let idx = self.pts.partition_point(|p| p.0 <= v);
        if idx == 0 {
            0
        } else {
            self.cum[idx - 1]
        }
    }

    /// Equal-width bins over `[min, max]` as `(lo, hi, count)`; the last bin is closed.
    pub fn equal_width_bins(&self, bins: usize) -> Vec<(f64, f64, u64)> {
        let (Some(lo), Some(hi)) = (self.min(), self.max()) else { return vec![] };
        if hi <= lo {
            return vec![(lo, lo + 1.0, self.n())];
        }
        let width = (hi - lo) / bins as f64;
        let mut out: Vec<(f64, f64, u64)> =
            (0..bins).map(|i| (lo + width * i as f64, lo + width * (i + 1) as f64, 0)).collect();
        for &(v, c) in &self.pts {
            let idx = (((v - lo) / width) as usize).min(bins - 1);
            out[idx].2 += c;
        }
        out
    }

    /// Cumulative distribution as `(value, percent <= value)` per distinct value.
    pub fn cdf(&self) -> Vec<(f64, f64)> {
        let n = self.n() as f64;
        self.pts.iter().zip(&self.cum).map(|(p, &c)| (p.0, c as f64 * 100.0 / n)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(vals: &[u32]) -> Dist {
        let mut m = std::collections::BTreeMap::new();
        for &v in vals {
            *m.entry(v).or_insert(0u64) += 1;
        }
        Dist::from_points(m.into_iter().map(|(v, c)| (f64::from(v), c)).collect(), false)
    }

    #[test]
    fn quantiles_interpolate_like_percentile_cont() {
        let x = d(&[10, 20, 30, 40]);
        assert_eq!(x.quantile(0.5), Some(25.0));
        assert_eq!(x.quantile(0.0), Some(10.0));
        assert_eq!(x.quantile(1.0), Some(40.0));
        assert!((x.quantile(0.9).unwrap() - 37.0).abs() < 1e-9);
    }

    #[test]
    fn moments_match_sample_statistics() {
        let x = d(&[2, 4, 4, 4, 5, 5, 7, 9]);
        assert_eq!(x.mean(), Some(5.0));
        assert!((x.std().unwrap() - (32.0f64 / 7.0).sqrt()).abs() < 1e-12);
    }

    #[test]
    fn bins_cover_all_values_and_close_the_last_edge() {
        let x = d(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        let b = x.equal_width_bins(5);
        assert_eq!(b.iter().map(|t| t.2).sum::<u64>(), 11);
        assert_eq!(b[4].2, 3, "10 lands in the final, closed bin");
        assert_eq!(d(&[7, 7]).equal_width_bins(50), vec![(7.0, 8.0, 2)]);
    }

    #[test]
    fn count_le_and_cdf_agree() {
        let x = d(&[1, 1, 2, 3]);
        assert_eq!(x.count_le(1.0), 2);
        assert_eq!(x.count_le(0.5), 0);
        assert_eq!(x.cdf().last().copied(), Some((3.0, 100.0)));
    }
}
