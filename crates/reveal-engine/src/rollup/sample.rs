//! Bounded, mergeable samples: uniform reservoir and top-N.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry<T> {
    key: u64,
    item: T,
}

impl<T> PartialEq for Entry<T> {
    fn eq(&self, o: &Self) -> bool {
        self.key == o.key
    }
}
impl<T> Eq for Entry<T> {}
impl<T> PartialOrd for Entry<T> {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl<T> Ord for Entry<T> {
    fn cmp(&self, o: &Self) -> Ordering {
        self.key.cmp(&o.key)
    }
}

/// Uniform sample of up to `k` items without knowing the stream length.
///
/// Every item draws a random 64-bit key and the `k` smallest keys survive.
/// Because the key is attached to the item, reservoirs from different
/// workers merge exactly (union, keep the `k` smallest) and a smaller sample
/// is always a prefix of a larger one when both use the same keys.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reservoir<T> {
    k: usize,
    heap: BinaryHeap<Entry<T>>,
}

impl<T> Reservoir<T> {
    pub fn new(k: usize) -> Self {
        Reservoir { k, heap: BinaryHeap::with_capacity(k.min(4096)) }
    }

    /// Current acceptance threshold: keys at or above it are rejected.
    #[inline]
    pub fn threshold(&self) -> u64 {
        if self.heap.len() < self.k {
            u64::MAX
        } else {
            self.heap.peek().map_or(u64::MAX, |e| e.key)
        }
    }

    /// Offers an item with an already drawn key; `make` runs only on acceptance.
    #[inline]
    pub fn offer(&mut self, key: u64, make: impl FnOnce() -> T) {
        if key >= self.threshold() {
            return;
        }
        if self.heap.len() >= self.k {
            self.heap.pop();
        }
        self.heap.push(Entry { key, item: make() });
    }

    pub fn merge(&mut self, other: Reservoir<T>) {
        for e in other.heap {
            if e.key < self.threshold() {
                if self.heap.len() >= self.k {
                    self.heap.pop();
                }
                self.heap.push(e);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.heap.len()
    }

    pub fn is_empty(&self) -> bool {
        self.heap.is_empty()
    }

    /// Items ordered by ascending key (a uniform random order).
    pub fn into_sorted(self) -> Vec<(u64, T)> {
        let mut v: Vec<Entry<T>> = self.heap.into_vec();
        v.sort_unstable_by_key(|e| e.key);
        v.into_iter().map(|e| (e.key, e.item)).collect()
    }
}

/// Keeps the `n` largest items by `score`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopN<T> {
    n: usize,
    floor: i64,
    items: Vec<(i64, T)>,
}

impl<T> TopN<T> {
    pub fn new(n: usize) -> Self {
        TopN { n, floor: i64::MIN, items: Vec::with_capacity(n + 1) }
    }

    /// Whether an item with this score would currently be kept.
    #[inline]
    pub fn would_accept(&self, score: i64) -> bool {
        self.items.len() < self.n || score > self.floor
    }

    fn refresh_floor(&mut self) {
        self.floor = if self.items.len() < self.n {
            i64::MIN
        } else {
            self.items.iter().map(|i| i.0).min().unwrap_or(i64::MIN)
        };
    }

    pub fn push(&mut self, score: i64, item: T) {
        if self.items.len() >= self.n {
            let Some((idx, min)) = self.items.iter().enumerate().map(|(i, e)| (i, e.0)).min_by_key(|p| p.1)
            else {
                return;
            };
            if min >= score {
                return;
            }
            self.items.swap_remove(idx);
        }
        self.items.push((score, item));
        self.refresh_floor();
    }

    pub fn merge(&mut self, other: TopN<T>) {
        for (s, i) in other.items {
            self.push(s, i);
        }
    }

    pub fn into_sorted_desc(mut self) -> Vec<(i64, T)> {
        self.items.sort_by_key(|i| std::cmp::Reverse(i.0));
        self.items
    }

    pub fn iter(&self) -> impl Iterator<Item = &(i64, T)> {
        self.items.iter()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xorshift(mut s: u64) -> impl FnMut() -> u64 {
        move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        }
    }

    #[test]
    fn reservoir_is_bounded_and_roughly_uniform() {
        let mut next = xorshift(88172645463325252);
        let mut r = Reservoir::new(1000);
        for i in 0..200_000u32 {
            r.offer(next(), || i);
        }
        assert_eq!(r.len(), 1000);
        let items: Vec<u32> = r.into_sorted().into_iter().map(|(_, i)| i).collect();
        let mean = items.iter().map(|&i| f64::from(i)).sum::<f64>() / 1000.0;
        assert!((mean - 100_000.0).abs() < 8_000.0, "mean {mean}");
    }

    #[test]
    fn reservoir_merge_equals_single_stream() {
        let mut next = xorshift(1234567);
        let keys: Vec<u64> = (0..50_000).map(|_| next()).collect();
        let (mut a, mut b, mut all) = (Reservoir::new(500), Reservoir::new(500), Reservoir::new(500));
        for (i, &k) in keys.iter().enumerate() {
            if i % 3 == 0 {
                a.offer(k, || i);
            } else {
                b.offer(k, || i);
            }
            all.offer(k, || i);
        }
        a.merge(b);
        let m: Vec<usize> = a.into_sorted().into_iter().map(|e| e.1).collect();
        let s: Vec<usize> = all.into_sorted().into_iter().map(|e| e.1).collect();
        assert_eq!(m, s);
    }

    #[test]
    fn topn_keeps_largest_and_merges() {
        let mut a = TopN::new(3);
        for (s, n) in [(5, "e"), (1, "a"), (9, "i"), (7, "g"), (3, "c")] {
            a.push(s, n);
        }
        let mut b = TopN::new(3);
        b.push(8, "h");
        b.push(2, "b");
        a.merge(b);
        let v: Vec<&str> = a.into_sorted_desc().into_iter().map(|i| i.1).collect();
        assert_eq!(v, ["i", "h", "g"]);
    }

    #[test]
    fn topn_floor_gates_acceptance() {
        let mut t = TopN::new(2);
        assert!(t.would_accept(i64::MIN + 1));
        t.push(10, ());
        t.push(20, ());
        assert!(!t.would_accept(10));
        assert!(t.would_accept(11));
    }
}
