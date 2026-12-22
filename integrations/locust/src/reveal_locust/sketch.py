"""Log-linear quantile sketch, bit-compatible with Reveal's ``reveal-engine`` ``rollup::sketch::Sketch``.

Values are non-negative integer milliseconds. Bucket ``k`` covers ``(GAMMA^(k-1), GAMMA^k]`` with
``GAMMA = (1 + ALPHA) / (1 - ALPHA)`` and ``ALPHA = 0.005``; zero has its own bucket. The JSON form
``{"off": k0, "zero": n0, "bins": [n_k0, n_k0+1, ...]}`` is Reveal's serde layout. Quantiles
interpolate between the representative values of the two ranks around the position
(``PERCENTILE_CONT``), as Reveal does.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field
from typing import Any

ALPHA = 0.005
GAMMA = (1.0 + ALPHA) / (1.0 - ALPHA)
_INV_LN_GAMMA = 1.0 / math.log(GAMMA)


def bin_of(v: int) -> int | None:
    """Bucket index of a value in milliseconds; ``None`` for zero (and negatives, as in Reveal)."""
    if v <= 0:
        return None
    return math.ceil(math.log(v) * _INV_LN_GAMMA)


def _bin_value(k: int) -> float:
    return 2.0 * GAMMA**k / (GAMMA + 1.0)


@dataclass
class Sketch:
    off: int = 0
    zero: int = 0
    bins: list[int] = field(default_factory=list)

    def add(self, v: int) -> None:
        self.add_bin(bin_of(v))

    def add_bin(self, k: int | None) -> None:
        if k is None:
            self.zero += 1
            return
        if not self.bins:
            self.off = k
            self.bins.append(1)
            return
        if k < self.off:
            self.bins[0:0] = [0] * (self.off - k)
            self.off = k
        idx = k - self.off
        if idx >= len(self.bins):
            self.bins.extend([0] * (idx + 1 - len(self.bins)))
        self.bins[idx] += 1

    def merge(self, other: Sketch) -> None:
        self.zero += other.zero
        if not other.bins:
            return
        if not self.bins:
            self.off = other.off
            self.bins = list(other.bins)
            return
        if other.off < self.off:
            self.bins[0:0] = [0] * (self.off - other.off)
            self.off = other.off
        base = other.off - self.off
        end = base + len(other.bins)
        if end > len(self.bins):
            self.bins.extend([0] * (end - len(self.bins)))
        for i, c in enumerate(other.bins):
            self.bins[base + i] += c

    def total(self) -> int:
        return self.zero + sum(self.bins)

    def is_empty(self) -> bool:
        return self.zero == 0 and not any(self.bins)

    def _value_at_rank(self, r: int) -> float:
        seen = self.zero
        if r < seen:
            return 0.0
        for i, c in enumerate(self.bins):
            seen += c
            if r < seen:
                return _bin_value(self.off + i)
        return _bin_value(self.off + len(self.bins) - 1) if self.bins else 0.0

    def quantile(self, q: float) -> float | None:
        """Continuous quantile for ``q`` in 0..1; ``None`` when empty."""
        n = self.total()
        if n == 0:
            return None
        h = (n - 1) * min(max(q, 0.0), 1.0)
        lo, hi = math.floor(h), math.ceil(h)
        a = self._value_at_rank(lo)
        if lo == hi:
            return a
        b = self._value_at_rank(hi)
        return a + (h - lo) * (b - a)

    def count_le(self, v: float) -> int:
        """Approximate count of values ``<= v`` (exact up to the bucket that contains ``v``)."""
        if v < 0.0:
            return 0
        k = bin_of(math.floor(v))
        if k is None:
            return self.zero
        upto = min(max(k - self.off + 1, 0), len(self.bins))
        return self.zero + sum(self.bins[:upto])

    def points(self) -> list[tuple[float, int]]:
        """``(representative value, count)`` per non-empty bucket, ascending."""
        out: list[tuple[float, int]] = [(0.0, self.zero)] if self.zero else []
        out.extend((_bin_value(self.off + i), c) for i, c in enumerate(self.bins) if c)
        return out

    def to_json(self) -> dict[str, Any]:
        return {"off": self.off, "zero": self.zero, "bins": list(self.bins)}

    @classmethod
    def from_json(cls, doc: dict[str, Any]) -> Sketch:
        off, zero, bins = doc.get("off"), doc.get("zero"), doc.get("bins")
        if not isinstance(off, int) or isinstance(off, bool):
            raise ValueError(f"Sketch 'off' must be an integer, got {off!r}")
        if not isinstance(zero, int) or isinstance(zero, bool) or zero < 0:
            raise ValueError(f"Sketch 'zero' must be a non-negative integer, got {zero!r}")
        if not isinstance(bins, list) or not all(
            isinstance(c, int) and not isinstance(c, bool) and c >= 0 for c in bins
        ):
            raise ValueError(f"Sketch 'bins' must be a list of non-negative integers, got {bins!r}")
        return cls(off=off, zero=zero, bins=list(bins))
