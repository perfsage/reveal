//! Adaptive time series: fixed-width buckets that coarsen under a cell budget.

use serde::{Deserialize, Serialize};

/// Bucket widths in seconds. Each entry divides the next, so coarser views
/// are exact unions of finer ones.
pub const LADDER_S: [i64; 12] = [1, 5, 10, 30, 60, 300, 600, 1800, 3600, 7200, 21_600, 86_400];

/// A mergeable per-bucket aggregate.
pub trait Cell: Default + Clone {
    fn merge(&mut self, other: &Self);
    fn is_empty(&self) -> bool;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Series<C> {
    width_idx: u8,
    first: i64,
    cells: Vec<C>,
}

impl<C: Cell> Series<C> {
    pub fn new(width_idx: u8) -> Self {
        Series { width_idx, first: 0, cells: Vec::new() }
    }

    pub fn width_idx(&self) -> u8 {
        self.width_idx
    }

    pub fn width_ms(&self) -> i64 {
        LADDER_S[self.width_idx as usize] * 1000
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Buckets the series would span at its width once it also covers `lo_ms..=hi_ms`.
    pub fn span_with(&self, lo_ms: i64, hi_ms: i64) -> u64 {
        let w = self.width_ms();
        let (mut first, mut last) = (lo_ms.div_euclid(w), hi_ms.div_euclid(w));
        if !self.cells.is_empty() {
            first = first.min(self.first);
            last = last.max(self.first + self.cells.len() as i64 - 1);
        }
        u64::try_from(i128::from(last) - i128::from(first) + 1).unwrap_or(0)
    }

    /// Coarsens until covering `lo_ms..=hi_ms` takes at most `max_cells` buckets; `false`
    /// when even the coarsest width needs more.
    pub fn fit(&mut self, lo_ms: i64, hi_ms: i64, max_cells: usize) -> bool {
        while self.span_with(lo_ms, hi_ms) > max_cells as u64 {
            if self.width_idx as usize + 1 >= LADDER_S.len() {
                return false;
            }
            self.coarsen();
        }
        true
    }

    /// Mutable access to the bucket containing `ts_ms`, growing as needed.
    #[inline]
    pub fn cell_mut(&mut self, ts_ms: i64) -> &mut C {
        let idx = ts_ms.div_euclid(self.width_ms());
        if self.cells.is_empty() {
            self.first = idx;
            self.cells.push(C::default());
        } else if idx < self.first {
            let grow = (self.first - idx) as usize;
            self.cells.splice(0..0, std::iter::repeat_with(C::default).take(grow));
            self.first = idx;
        } else if idx >= self.first + self.cells.len() as i64 {
            let need = (idx - self.first) as usize + 1;
            self.cells.resize_with(need, C::default);
        }
        &mut self.cells[(idx - self.first) as usize]
    }

    /// Re-buckets into the ladder step `to_idx` (no-op if already that coarse).
    pub fn coarsen_to(&mut self, to_idx: u8) {
        if to_idx <= self.width_idx {
            return;
        }
        let old_w = self.width_ms();
        let mut out = Series::<C>::new(to_idx);
        let cells = std::mem::take(&mut self.cells);
        for (i, cell) in cells.into_iter().enumerate() {
            if cell.is_empty() {
                continue;
            }
            let start = (self.first + i as i64) * old_w;
            out.cell_mut(start).merge(&cell);
        }
        *self = out;
    }

    pub fn coarsen(&mut self) {
        if (self.width_idx as usize) + 1 < LADDER_S.len() {
            self.coarsen_to(self.width_idx + 1);
        }
    }

    /// Merges another series, coarsening whichever side is finer.
    pub fn merge(&mut self, other: &Series<C>) {
        if other.cells.is_empty() {
            return;
        }
        let target = self.width_idx.max(other.width_idx);
        self.coarsen_to(target);
        let mut o;
        let other = if other.width_idx < target {
            o = other.clone();
            o.coarsen_to(target);
            &o
        } else {
            other
        };
        let w = other.width_ms();
        for (i, cell) in other.cells.iter().enumerate() {
            if !cell.is_empty() {
                self.cell_mut((other.first + i as i64) * w).merge(cell);
            }
        }
    }

    /// Non-empty buckets as `(bucket_start_ms, cell)`.
    pub fn iter(&self) -> impl Iterator<Item = (i64, &C)> {
        let w = self.width_ms();
        let first = self.first;
        self.cells
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_empty())
            .map(move |(i, c)| ((first + i as i64) * w, c))
    }

    /// Re-aggregates to a coarser display width (never finer than stored).
    /// Returns the effective width in seconds and the merged buckets.
    pub fn resample(&self, want_s: i64) -> (i64, Vec<(i64, C)>) {
        let stored_s = LADDER_S[self.width_idx as usize];
        let eff = want_s.max(stored_s);
        // Use the exact requested width only when it is a multiple of the stored one.
        let eff = if eff % stored_s == 0 { eff } else { (eff / stored_s + 1) * stored_s };
        let w = eff * 1000;
        let mut out: Vec<(i64, C)> = Vec::new();
        for (start, cell) in self.iter() {
            let b = start.div_euclid(w) * w;
            match out.last_mut() {
                Some((t, c)) if *t == b => c.merge(cell),
                _ => {
                    let mut c = C::default();
                    c.merge(cell);
                    out.push((b, c));
                }
            }
        }
        (eff, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
    struct Count(u64);
    impl Cell for Count {
        fn merge(&mut self, o: &Self) {
            self.0 += o.0;
        }
        fn is_empty(&self) -> bool {
            self.0 == 0
        }
    }

    fn fill(s: &mut Series<Count>, times: &[i64]) {
        for &t in times {
            s.cell_mut(t).0 += 1;
        }
    }

    fn total(s: &Series<Count>) -> u64 {
        s.iter().map(|(_, c)| c.0).sum()
    }

    #[test]
    fn buckets_are_epoch_aligned_and_grow_both_ways() {
        let mut s = Series::<Count>::new(1); // 5 s
        fill(&mut s, &[10_000, 12_000, 4_000, 31_000]);
        let b: Vec<(i64, u64)> = s.iter().map(|(t, c)| (t, c.0)).collect();
        assert_eq!(b, vec![(0, 1), (10_000, 2), (30_000, 1)]);
    }

    #[test]
    fn coarsening_preserves_counts_and_alignment() {
        let mut s = Series::<Count>::new(1);
        let times: Vec<i64> = (0..10_000).map(|i| 1_700_000_000_000 + i * 733).collect();
        fill(&mut s, &times);
        let before = total(&s);
        s.coarsen();
        assert_eq!(s.width_ms(), 10_000);
        assert_eq!(total(&s), before);
        assert!(s.iter().all(|(t, _)| t % 10_000 == 0));
    }

    #[test]
    fn merge_across_different_widths_equals_single_series() {
        let times: Vec<i64> = (0..5_000).map(|i| 1_700_000_000_000 + i * 1_913).collect();
        let (a_t, b_t) = times.split_at(2_000);
        let (mut a, mut b, mut all) =
            (Series::<Count>::new(1), Series::<Count>::new(1), Series::<Count>::new(2));
        fill(&mut a, a_t);
        fill(&mut b, b_t);
        b.coarsen(); // now 10 s
        fill(&mut all, &times);
        a.merge(&b);
        assert_eq!(a.width_ms(), 10_000);
        assert_eq!(a, all);
    }

    #[test]
    fn fit_coarsens_until_a_range_fits_or_reports_that_it_cannot() {
        let mut s = Series::<Count>::new(0);
        fill(&mut s, &[1_700_000_000_000]);
        assert_eq!(s.span_with(1_700_000_000_000, 1_700_000_009_999), 10);
        assert!(s.fit(946_684_800_000, 946_684_800_000, 10_000));
        assert!(s.span_with(946_684_800_000, 946_684_800_000) <= 10_000);
        assert_eq!(s.width_ms(), 86_400_000);
        assert!(!s.fit(i64::MIN, i64::MIN, 10_000), "no width holds the whole i64 range");
        assert_eq!(total(&s), 1);
    }

    #[test]
    fn resample_merges_to_requested_width() {
        let mut s = Series::<Count>::new(1);
        fill(&mut s, &[0, 5_000, 10_000, 29_999, 30_000]);
        let (eff, out) = s.resample(30);
        assert_eq!(eff, 30);
        assert_eq!(out.iter().map(|(t, c)| (*t, c.0)).collect::<Vec<_>>(), vec![(0, 4), (30_000, 1)]);
        let (eff, _) = s.resample(2);
        assert_eq!(eff, 5, "never finer than stored");
    }
}
