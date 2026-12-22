from __future__ import annotations

import json

import pytest

from reveal_locust.ingest import IngestRecord
from reveal_locust.rollup import LabelSummary, Rollup
from reveal_locust.sketch import Sketch


def rec(t: int, e: int, label: str = "a", ok: bool = True, code: str | None = None) -> IngestRecord:
    return IngestRecord(t=t, e=e, l=label, s=ok, c=code, m=None if ok else "failed")


def test_cells_are_per_second_per_label() -> None:
    r = Rollup(top_k=2)
    r.add(rec(1_000, 10))
    r.add(rec(1_999, 30))
    r.add(rec(2_000, 20))
    r.add(rec(1_500, 5, label="b", ok=False, code="503"))
    cells = r.drain()
    keys = [(c.second, c.label) for c in cells]
    assert keys == [(1, "a"), (1, "b"), (2, "a")]
    a1 = cells[0]
    assert (a1.n, a1.err, a1.sum_el) == (2, 0, 40)
    expected = Sketch()
    expected.add(10)
    expected.add(30)
    assert a1.sketch == expected
    b1 = cells[1]
    assert (b1.n, b1.err, b1.codes) == (1, 1, {"503": 1})
    assert r.drain() == []


def test_failure_without_code_is_counted_under_its_message() -> None:
    r = Rollup()
    r.add(IngestRecord(t=0, e=1, l="x", s=False, m="ConnectionError: refused"))
    r.add(IngestRecord(t=0, e=1, l="x", s=False))
    (cell,) = r.drain()
    assert cell.codes == {"ConnectionError: refused": 1, "error": 1}


def test_top_k_keeps_the_slowest_requests() -> None:
    r = Rollup(top_k=3)
    for i, e in enumerate([5, 50, 1, 70, 60, 2]):
        r.add(rec(i, e, code=str(200 + i)))
    (cell,) = r.drain()
    assert [s.e for s in cell.slowest] == [70, 60, 50]
    assert cell.slowest[0].t == 3
    assert cell.slowest[0].c == "203"


def test_drain_before_keeps_current_second() -> None:
    r = Rollup()
    r.add(rec(1_000, 1))
    r.add(rec(2_500, 1))
    assert [c.second for c in r.drain(before_second=2)] == [1]
    assert [c.second for c in r.drain()] == [2]


def test_cell_json_uses_reveal_sketch_encoding() -> None:
    r = Rollup(top_k=1)
    r.add(rec(3_000, 0))
    r.add(rec(3_001, 2, ok=False, code="500"))
    (cell,) = r.drain()
    doc = cell.to_json()
    assert doc["t"] == 3_000
    assert doc["l"] == "a"
    assert (doc["n"], doc["err"], doc["sum_el"]) == (2, 1, 2)
    assert doc["sketch"] == {"off": 70, "zero": 1, "bins": [1]}
    assert doc["codes"] == {"500": 1}
    assert doc["slowest"] == [{"t": 3_001, "e": 2, "c": "500"}]


def test_summary_merges_seconds_per_label() -> None:
    r = Rollup(top_k=2)
    for second in range(3):
        for i in range(second + 1):
            r.add(rec(second * 1_000 + i, 10 * (i + 1)))
    r.add(rec(500, 999, label="b", ok=False, code="500"))
    summary = r.summary()
    assert [s.label for s in summary] == ["a", "b"]
    a = summary[0]
    assert (a.n, a.err, a.sum_el) == (6, 0, 100)
    assert a.sketch.total() == 6
    assert [x.e for x in a.slowest] == [30, 20]
    b = summary[1]
    assert (b.n, b.err, b.codes) == (1, 1, {"500": 1})
    p95 = a.sketch.quantile(0.95)
    assert p95 is not None and abs(p95 - 27.5) / 27.5 < 0.006  # PERCENTILE_CONT over 10,10,10,20,20,30


def test_summary_survives_drain() -> None:
    r = Rollup()
    r.add(rec(0, 1))
    r.drain()
    r.add(rec(1_000, 1))
    assert r.summary()[0].n == 2


def test_summaries_round_trip_and_merge_across_producers() -> None:
    w1, w2, both = Rollup(top_k=2), Rollup(top_k=2), Rollup(top_k=2)
    for i in range(40):
        r = rec(i * 100, i * 3, ok=i % 9 != 0, code=None if i % 9 else "500")
        (w1 if i % 2 else w2).add(r)
        both.add(r)
    merged = LabelSummary.from_json(json.loads(json.dumps(w1.summary()[0].to_json())))
    merged.merge(LabelSummary.from_json(w2.summary()[0].to_json()), top_k=2)
    expected = both.summary()[0]
    assert (merged.n, merged.err, merged.sum_el) == (expected.n, expected.err, expected.sum_el)
    assert merged.sketch == expected.sketch
    assert merged.codes == expected.codes
    assert [s.e for s in merged.slowest] == [s.e for s in expected.slowest]


def test_malformed_summary_is_rejected() -> None:
    with pytest.raises(ValueError, match="Malformed label summary"):
        LabelSummary.from_json({"l": "a"})
