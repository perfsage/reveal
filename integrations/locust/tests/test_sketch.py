"""Ports of crates/reveal-engine/src/rollup/sketch.rs tests plus encoding checks."""

from __future__ import annotations

import json
import math

import pytest

from reveal_locust.sketch import ALPHA, GAMMA, Sketch, bin_of


def exact(sorted_values: list[int], q: float) -> float:
    h = (len(sorted_values) - 1) * q
    lo, hi = math.floor(h), math.ceil(h)
    return sorted_values[lo] + (h - lo) * (sorted_values[hi] - sorted_values[lo])


def lcg(n: int) -> list[int]:
    """Same generator as the Rust tests (wrapping u64 arithmetic)."""
    x = 12345
    out: list[int] = []
    for _ in range(n):
        x = (x * 6364136223846793005 + 1442695040888963407) & 0xFFFFFFFFFFFFFFFF
        u = (x >> 33) / float(1 << 31)
        out.append(round(5.0 * (1.0 + 20000.0 * u * u * u)))
    return out


def test_constants_match_reveal() -> None:
    assert ALPHA == 0.005
    assert GAMMA == (1.0 + 0.005) / (1.0 - 0.005)


def test_bin_of_follows_reveal_formula() -> None:
    assert bin_of(0) is None
    assert bin_of(-3) is None
    assert bin_of(1) == 0
    assert bin_of(2) == 70
    assert bin_of(100) == math.ceil(math.log(100) / math.log(GAMMA))
    for v in (3, 17, 999, 65_535, 65_536, 5_000_000):
        k = bin_of(v)
        assert k is not None
        assert GAMMA ** (k - 1) < v <= GAMMA**k * (1 + 1e-12)


def test_relative_error_is_within_half_a_percent() -> None:
    data = lcg(100_000)
    s = Sketch()
    for v in data:
        s.add(v)
    data.sort()
    for q in (0.0, 0.01, 0.25, 0.5, 0.9, 0.95, 0.99, 0.999, 1.0):
        want = exact(data, q)
        got = s.quantile(q)
        assert got is not None
        assert abs(got - want) / max(want, 1.0) <= 0.0051, f"q={q}: got {got}, want {want}"


def test_small_populations_interpolate_like_percentile_cont() -> None:
    s = Sketch()
    for v in (10, 100, 1000):
        s.add(v)
    got = s.quantile(0.95)
    want = 100.0 + 0.9 * 900.0
    assert got is not None
    assert abs(got - want) / want < 0.006


def test_merge_equals_single_pass_and_zero_bucket_works() -> None:
    data = lcg(10_000)
    a, b = data[:3_333], data[3_333:]
    sa, sb, whole = Sketch(), Sketch(), Sketch()
    for v in a:
        sa.add(v)
    for v in b:
        sb.add(v)
    for v in data:
        whole.add(v)
    sb.add(0)
    whole.add(0)
    sa.merge(sb)
    assert sa == whole
    assert sa.quantile(0.0) == 0.0
    assert Sketch().quantile(0.5) is None


def test_handles_values_beyond_lookup_table() -> None:
    s = Sketch()
    s.add(5_000_000)
    v = s.quantile(0.5)
    assert v is not None
    assert abs(v - 5e6) / 5e6 < 0.0051


def test_encoding_matches_reveal_serde_layout() -> None:
    s = Sketch()
    for v in (0, 0, 2, 2, 3, 1):
        s.add(v)
    doc = s.to_json()
    assert list(doc) == ["off", "zero", "bins"]
    assert doc["off"] == 0
    assert doc["zero"] == 2
    bins = doc["bins"]
    assert isinstance(bins, list)
    assert len(bins) == (bin_of(3) or 0) + 1
    assert bins[0] == 1 and bins[70] == 2 and bins[-1] == 1
    assert sum(bins) == 4
    assert Sketch.from_json(json.loads(json.dumps(doc))) == s


def test_empty_sketch_encodes_like_rust_default() -> None:
    assert Sketch().to_json() == {"off": 0, "zero": 0, "bins": []}
    assert Sketch().total() == 0
    assert Sketch().is_empty()


def test_from_json_rejects_malformed_documents() -> None:
    with pytest.raises(ValueError, match="bins"):
        Sketch.from_json({"off": 0, "zero": 0, "bins": [1, -1]})
    with pytest.raises(ValueError, match="zero"):
        Sketch.from_json({"off": 0, "zero": "x", "bins": []})


def test_count_le_and_points() -> None:
    s = Sketch()
    for v in (0, 5, 10, 10, 200):
        s.add(v)
    assert s.count_le(-1) == 0
    assert s.count_le(0) == 1
    assert s.count_le(10) == 4
    assert s.count_le(10_000) == 5
    points = s.points()
    assert points[0] == (0.0, 1)
    assert sum(c for _, c in points) == 5
