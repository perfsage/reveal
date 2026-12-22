"""Per-second, per-label rollups with Reveal's sketch encoding.

A cell holds, for one label and one epoch second (by request start): request count ``n``, failures
``err``, summed elapsed ``sum_el`` (ms), a :class:`~reveal_locust.sketch.Sketch` of elapsed times,
failure counts by response code (or message when there is no code) and the ``top_k`` slowest
requests. perfsage-spec 0.1 sends raw ingest records in live frames, so rollups are not posted;
the plugin uses them for the end-of-run summary, which shows the percentiles Reveal will compute.
"""

from __future__ import annotations

import heapq
import threading
from collections import Counter
from dataclasses import dataclass, field
from typing import Any

from .ingest import IngestRecord
from .sketch import Sketch

DEFAULT_TOP_K = 5


@dataclass(frozen=True, order=True)
class Slow:
    e: int
    t: int
    c: str | None = field(default=None, compare=False)

    def to_json(self) -> dict[str, Any]:
        doc: dict[str, Any] = {"t": self.t, "e": self.e}
        if self.c is not None:
            doc["c"] = self.c
        return doc


def _push_slow(heap: list[Slow], item: Slow, k: int) -> None:
    if k <= 0:
        return
    if len(heap) < k:
        heapq.heappush(heap, item)
    elif item > heap[0]:
        heapq.heapreplace(heap, item)


@dataclass
class Cell:
    second: int
    label: str
    n: int = 0
    err: int = 0
    sum_el: int = 0
    sketch: Sketch = field(default_factory=Sketch)
    codes: dict[str, int] = field(default_factory=dict)
    _slow: list[Slow] = field(default_factory=list, repr=False)

    @property
    def slowest(self) -> list[Slow]:
        return sorted(self._slow, reverse=True)

    def to_json(self) -> dict[str, Any]:
        return {
            "t": self.second * 1000,
            "l": self.label,
            "n": self.n,
            "err": self.err,
            "sum_el": self.sum_el,
            "sketch": self.sketch.to_json(),
            "codes": dict(self.codes),
            "slowest": [s.to_json() for s in self.slowest],
        }


@dataclass
class LabelSummary:
    label: str
    n: int = 0
    err: int = 0
    sum_el: int = 0
    sketch: Sketch = field(default_factory=Sketch)
    codes: Counter[str] = field(default_factory=Counter)
    slowest: list[Slow] = field(default_factory=list)

    def merge(self, other: LabelSummary, top_k: int = DEFAULT_TOP_K) -> None:
        """Adds another producer's totals for the same label (sketches and counts are mergeable)."""
        self.n += other.n
        self.err += other.err
        self.sum_el += other.sum_el
        self.sketch.merge(other.sketch)
        self.codes.update(other.codes)
        self.slowest = sorted([*self.slowest, *other.slowest], reverse=True)[:top_k]

    def to_json(self) -> dict[str, Any]:
        return {
            "l": self.label,
            "n": self.n,
            "err": self.err,
            "sum_el": self.sum_el,
            "sketch": self.sketch.to_json(),
            "codes": dict(self.codes),
            "slowest": [s.to_json() for s in self.slowest],
        }

    @classmethod
    def from_json(cls, doc: dict[str, Any]) -> LabelSummary:
        try:
            slowest = [Slow(e=int(s["e"]), t=int(s["t"]), c=s.get("c")) for s in doc.get("slowest", [])]
            return cls(
                label=str(doc["l"]),
                n=int(doc["n"]),
                err=int(doc["err"]),
                sum_el=int(doc["sum_el"]),
                sketch=Sketch.from_json(doc["sketch"]),
                codes=Counter({str(k): int(v) for k, v in dict(doc.get("codes", {})).items()}),
                slowest=slowest,
            )
        except (KeyError, TypeError, ValueError) as e:
            raise ValueError(f"Malformed label summary {str(doc)[:200]}: {e}") from e


class Rollup:
    """Thread-safe accumulator. :meth:`drain` hands out finished cells; :meth:`summary` covers the whole run."""

    def __init__(self, top_k: int = DEFAULT_TOP_K) -> None:
        if top_k < 0:
            raise ValueError(f"top_k must be >= 0, got {top_k}")
        self.top_k = top_k
        self._lock = threading.Lock()
        self._open: dict[tuple[int, str], Cell] = {}
        self._totals: dict[str, LabelSummary] = {}
        self._slow_heaps: dict[str, list[Slow]] = {}

    def add(self, r: IngestRecord) -> None:
        second = r.t // 1000
        key = (second, r.l)
        elapsed = max(0, r.e)
        with self._lock:
            cell = self._open.get(key)
            if cell is None:
                cell = self._open[key] = Cell(second=second, label=r.l)
            cell.n += 1
            cell.sum_el += elapsed
            cell.sketch.add(elapsed)
            if not r.s:
                cell.err += 1
                reason = r.c or r.m or "error"
                cell.codes[reason] = cell.codes.get(reason, 0) + 1
            _push_slow(cell._slow, Slow(e=elapsed, t=r.t, c=r.c), self.top_k)

    def drain(self, before_second: int | None = None) -> list[Cell]:
        """Removes and returns cells (all, or those before ``before_second``) sorted by second and label."""
        with self._lock:
            keys = [k for k in self._open if before_second is None or k[0] < before_second]
            cells = [self._open.pop(k) for k in sorted(keys)]
            for cell in cells:
                self._fold(cell)
        return cells

    def _fold(self, cell: Cell) -> None:
        total = self._totals.get(cell.label)
        if total is None:
            total = self._totals[cell.label] = LabelSummary(label=cell.label)
            self._slow_heaps[cell.label] = []
        total.n += cell.n
        total.err += cell.err
        total.sum_el += cell.sum_el
        total.sketch.merge(cell.sketch)
        total.codes.update(cell.codes)
        heap = self._slow_heaps[cell.label]
        for s in cell._slow:
            _push_slow(heap, s, self.top_k)

    def summary(self) -> list[LabelSummary]:
        """Whole-run totals per label (folds in cells that were not drained yet), sorted by label."""
        self.drain()
        with self._lock:
            out = []
            for label in sorted(self._totals):
                t = self._totals[label]
                t.slowest = sorted(self._slow_heaps[label], reverse=True)
                out.append(t)
            return out
