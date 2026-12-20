//! Mergeable streaming moments.

use serde::{Deserialize, Serialize};

/// Running mean / variance (Welford, merged with Chan's formula).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct Moments {
    pub n: u64,
    pub mean: f64,
    pub m2: f64,
}

impl Moments {
    #[inline]
    pub fn add(&mut self, x: f64) {
        self.n += 1;
        let d = x - self.mean;
        self.mean += d / self.n as f64;
        self.m2 += d * (x - self.mean);
    }

    pub fn merge(&mut self, o: &Moments) {
        if o.n == 0 {
            return;
        }
        if self.n == 0 {
            *self = *o;
            return;
        }
        let n = (self.n + o.n) as f64;
        let d = o.mean - self.mean;
        self.m2 += o.m2 + d * d * self.n as f64 * o.n as f64 / n;
        self.mean += d * o.n as f64 / n;
        self.n += o.n;
    }

    /// Sample standard deviation (`STDDEV_SAMP`); `None` below two samples.
    pub fn std(&self) -> Option<f64> {
        (self.n >= 2).then(|| (self.m2 / (self.n - 1) as f64).sqrt())
    }
}

/// Running co-moment of a pair of variables (for Pearson correlation).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct CoMoment {
    pub n: u64,
    pub mx: f64,
    pub my: f64,
    pub c: f64,
    pub m2x: f64,
    pub m2y: f64,
}

impl CoMoment {
    #[inline]
    pub fn add(&mut self, x: f64, y: f64) {
        self.n += 1;
        let n = self.n as f64;
        let dx = x - self.mx;
        let dy = y - self.my;
        self.mx += dx / n;
        self.my += dy / n;
        self.c += dx * (y - self.my);
        self.m2x += dx * (x - self.mx);
        self.m2y += dy * (y - self.my);
    }

    pub fn merge(&mut self, o: &CoMoment) {
        if o.n == 0 {
            return;
        }
        if self.n == 0 {
            *self = *o;
            return;
        }
        let (na, nb) = (self.n as f64, o.n as f64);
        let n = na + nb;
        let dx = o.mx - self.mx;
        let dy = o.my - self.my;
        self.c += o.c + dx * dy * na * nb / n;
        self.m2x += o.m2x + dx * dx * na * nb / n;
        self.m2y += o.m2y + dy * dy * na * nb / n;
        self.mx += dx * nb / n;
        self.my += dy * nb / n;
        self.n += o.n;
    }

    /// Pearson correlation; `None` when undefined (fewer than 2 pairs or zero variance).
    pub fn correlation(&self) -> Option<f64> {
        if self.n < 2 || self.m2x <= 0.0 || self.m2y <= 0.0 {
            return None;
        }
        Some((self.c / (self.m2x * self.m2y).sqrt()).clamp(-1.0, 1.0))
    }
}

/// Number of variables in the correlation matrix.
pub const CORR_VARS: usize = 6;
/// Names of the correlated columns, in matrix order.
pub const CORR_NAMES: [&str; CORR_VARS] =
    ["elapsed", "bytes", "latency", "connect", "grp_threads", "all_threads"];

/// Upper-triangular pairwise co-moments over [`CORR_NAMES`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CorrMatrix {
    pairs: Vec<CoMoment>,
}

impl CorrMatrix {
    fn index(i: usize, j: usize) -> usize {
        // i <= j, row-major upper triangle including the diagonal.
        i * CORR_VARS - i * (i + 1) / 2 + j
    }

    fn ensure(&mut self) {
        if self.pairs.is_empty() {
            self.pairs = vec![CoMoment::default(); CORR_VARS * (CORR_VARS + 1) / 2];
        }
    }

    #[inline]
    pub fn add(&mut self, v: &[Option<f64>; CORR_VARS]) {
        self.ensure();
        for i in 0..CORR_VARS {
            let Some(x) = v[i] else { continue };
            for (j, yv) in v.iter().enumerate().skip(i + 1) {
                if let Some(y) = *yv {
                    self.pairs[Self::index(i, j)].add(x, y);
                }
            }
        }
    }

    pub fn merge(&mut self, o: &CorrMatrix) {
        if o.pairs.is_empty() {
            return;
        }
        self.ensure();
        for (a, b) in self.pairs.iter_mut().zip(&o.pairs) {
            a.merge(b);
        }
    }

    /// Correlation between variables `i` and `j` (1.0 on the diagonal when defined).
    pub fn get(&self, i: usize, j: usize) -> Option<f64> {
        if self.pairs.is_empty() {
            return None;
        }
        let (a, b) = if i <= j { (i, j) } else { (j, i) };
        if a == b {
            return None;
        }
        self.pairs[Self::index(a, b)].correlation()
    }

    /// Whether variable `i` has enough variation to correlate with itself.
    pub fn diagonal_defined(&self, i: usize) -> bool {
        (0..CORR_VARS).filter(|&j| j != i).any(|j| {
            let (a, b) = if i <= j { (i, j) } else { (j, i) };
            !self.pairs.is_empty() && self.pairs[Self::index(a, b)].correlation().is_some()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moments_merge_matches_single_pass() {
        let xs: Vec<f64> = (0..1000).map(|i| ((i * 37) % 101) as f64).collect();
        let (mut a, mut b, mut all) = (Moments::default(), Moments::default(), Moments::default());
        for (i, &x) in xs.iter().enumerate() {
            if i < 400 {
                a.add(x);
            } else {
                b.add(x);
            }
            all.add(x);
        }
        a.merge(&b);
        assert_eq!(a.n, all.n);
        assert!((a.mean - all.mean).abs() < 1e-9);
        assert!((a.std().unwrap() - all.std().unwrap()).abs() < 1e-9);
        let mean = xs.iter().sum::<f64>() / xs.len() as f64;
        let var = xs.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (xs.len() - 1) as f64;
        assert!((all.std().unwrap() - var.sqrt()).abs() < 1e-9);
        assert!(Moments::default().std().is_none());
    }

    #[test]
    fn comoment_gives_pearson_and_merges() {
        let pts: Vec<(f64, f64)> =
            (0..500).map(|i| (i as f64, 3.0 * i as f64 + ((i * 7) % 11) as f64)).collect();
        let (mut a, mut b, mut all) = (CoMoment::default(), CoMoment::default(), CoMoment::default());
        for (i, &(x, y)) in pts.iter().enumerate() {
            if i % 2 == 0 {
                a.add(x, y)
            } else {
                b.add(x, y)
            }
            all.add(x, y);
        }
        a.merge(&b);
        assert!((a.correlation().unwrap() - all.correlation().unwrap()).abs() < 1e-9);
        assert!(all.correlation().unwrap() > 0.99);
        let mut flat = CoMoment::default();
        flat.add(1.0, 2.0);
        flat.add(1.0, 3.0);
        assert!(flat.correlation().is_none());
    }

    #[test]
    fn matrix_skips_missing_values() {
        let mut m = CorrMatrix::default();
        for i in 0..100 {
            let x = i as f64;
            m.add(&[Some(x), Some(-x), None, None, Some(1.0), Some(x * x)]);
        }
        assert!((m.get(0, 1).unwrap() + 1.0).abs() < 1e-9);
        assert!(m.get(0, 2).is_none());
        assert!(m.get(0, 4).is_none(), "constant column has no correlation");
        assert!(m.get(0, 5).unwrap() > 0.9);
        assert_eq!(m.get(5, 0), m.get(0, 5));
    }
}
