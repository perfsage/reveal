"""Parity check: 1.x Python analysis (DuckDB) versus the Rust engine on the same data.

Usage: uv run python scripts/parity.py [--rows N] [--seed S] [--reveal PATH]

Exact figures (overall and per-label percentiles, moments, warmup) must match to
1e-9 relative. Steady-state and bucket-based figures come from 0.5 %-accurate
sketches and must match within 2 %.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

import duckdb

from perfsage.core.analysis.anomalies import detect_error_spikes, detect_knee_point, detect_rt_spikes
from perfsage.core.analysis.metrics import compute_correlation_matrix, compute_label_summary
from perfsage.core.analysis.percentiles import compute_overall_percentiles, compute_percentiles
from perfsage.core.analysis.recommendations import run_all_recommendations
from perfsage.core.analysis.segmentation import detect_warmup_window
from perfsage.core.analysis.slo import SLOConfig, compute_apdex, compute_slo_compliance
from perfsage.core.parsing.csv_loader import load_csv_to_parquet

EXACT = 1e-9
SKETCH = 0.02


def close(a: float, b: float, rel: float, abs_tol: float = 1e-9) -> bool:
    return abs(a - b) <= max(abs_tol, rel * max(abs(a), abs(b)))


class Checker:
    def __init__(self) -> None:
        self.failures: list[str] = []
        self.checked = 0

    def num(self, name: str, py: float, rs: float, rel: float, abs_tol: float = 1e-9) -> None:
        self.checked += 1
        if not close(float(py), float(rs), rel, abs_tol):
            self.failures.append(f"{name}: python={py!r} rust={rs!r} (rel tol {rel})")

    def eq(self, name: str, py: object, rs: object) -> None:
        self.checked += 1
        if py != rs:
            self.failures.append(f"{name}: python={py!r} rust={rs!r}")


def python_side(samples: Path) -> dict[str, object]:
    cfg = SLOConfig()
    overall = compute_overall_percentiles(samples)
    pct = {r["label"]: r for r in compute_percentiles(samples, groupby_label=True).to_dicts()}
    summ = {r["label"]: r for r in compute_label_summary(samples).to_dicts()}
    warm_end, test_end = detect_warmup_window(samples)
    slo = {r.label: r for r in compute_slo_compliance(samples, cfg)}
    rt = detect_rt_spikes(samples)
    err = detect_error_spikes(samples)
    knee = detect_knee_point(samples)
    recs = run_all_recommendations(samples, cfg)
    return {
        "overall": overall,
        "pct": pct,
        "summ": summ,
        "warm_end": warm_end,
        "test_end": test_end,
        "slo": slo,
        "rt_flagged": int(rt["is_anomaly"].sum()) if rt.height else 0,
        "err_spikes": err.height,
        "knee": knee,
        "recs": sorted({(r.kind, str(r.data.get("label", ""))) for r in recs}),
    }


def compare(py: dict[str, object], rs: dict[str, object]) -> Checker:
    c = Checker()
    ov = rs["overall"]
    for k, v in py["overall"].items():  # type: ignore[union-attr]
        c.num(f"overall.{k}", v, ov[k], EXACT)
    rs_labels = {row["label"]: row for row in rs["labels"]}  # type: ignore[union-attr]
    c.eq("label set", sorted(py["pct"]), sorted(rs_labels))  # type: ignore[arg-type]
    for label, p in py["pct"].items():  # type: ignore[union-attr]
        r = rs_labels[label]
        s = py["summ"][label]  # type: ignore[index]
        c.eq(f"{label}.count", p["count"], r["count"])
        c.eq(f"{label}.error_count", s["error_count"], r["error_count"])
        c.eq(f"{label}.min", p["min"], r["min"])
        c.eq(f"{label}.max", p["max"], r["max"])
        for k in ("p50", "p90", "p99"):
            c.num(f"{label}.{k}", p[k], r[k], EXACT)
        c.num(f"{label}.p95", s["p95"], r["p95"], EXACT)
        c.num(f"{label}.mean", p["mean"], r["mean"], EXACT)
        c.num(f"{label}.std", p["std"], r["std"], 1e-7)
        c.num(f"{label}.error_rate", s["error_rate"], r["error_rate"], EXACT)
        for k_py, k_rs in (("mean_bytes", "mean_bytes"), ("mean_latency", "mean_latency")):
            if s[k_py] is not None and r[k_rs] is not None:
                c.num(f"{label}.{k_rs}", s[k_py], r[k_rs], 1e-9)
    # Python's bucket boundaries are identical (epoch-aligned 5 s), so warmup is exact.
    win = rs["window"]
    c.eq("warmup_end_ms", py["warm_end"], win["warmup_end_ms"])
    c.eq("test_end_ms", py["test_end"], win["test_end_ms"])
    rs_slo = {row["label"]: row for row in rs["slo"]}  # type: ignore[union-attr]
    py_slo = py["slo"]  # type: ignore[assignment]
    c.eq("slo labels", sorted(py_slo), sorted(rs_slo))  # type: ignore[arg-type]
    for label, p in py_slo.items():  # type: ignore[union-attr]
        r = rs_slo.get(label)
        if r is None:
            continue
        c.num(f"slo.{label}.p90", p.p90_ms, r["p90_ms"], SKETCH)
        c.num(f"slo.{label}.p99", p.p99_ms, r["p99_ms"], SKETCH)
        c.num(f"slo.{label}.error_pct", p.error_rate_pct, r["error_rate_pct"], SKETCH)
        c.num(f"slo.{label}.apdex", p.apdex_score, r["apdex_score"], SKETCH)
        c.eq(f"slo.{label}.compliant", p.overall_compliant, r["overall_compliant"])
    an = rs["anomalies"]
    c.eq("rt spikes flagged", py["rt_flagged"], sum(1 for s in an["rt_spikes"] if s["is_anomaly"]))
    c.eq("error spikes", py["err_spikes"], len(an["error_spikes"]))
    knee = py["knee"]
    if knee is None:
        c.eq("knee", None, an["knee"])
    elif an["knee"] is None:
        c.eq("knee", knee, None)
    else:
        # Buckets with equal RPS tie in DuckDB's ORDER BY (unspecified order), so the
        # p90 reported at the knee is not comparable; the load level is.
        c.num("knee.rps", knee["knee_rps"], an["knee"]["knee_rps"], SKETCH)
    rs_recs = sorted({(r["kind"], str(r["data"].get("label", ""))) for r in rs["recommendations"]})
    c.eq("recommendations", py["recs"], rs_recs)
    return c


def compare_charts(samples: Path, charts: dict[str, dict[str, object]]) -> Checker:
    """Figure-data parity: chart payloads against the same figures computed in DuckDB."""
    c = Checker()
    con = duckdb.connect()
    con.execute(f"CREATE VIEW s AS SELECT * FROM read_parquet('{samples}')")
    for cid, chart in charts.items():
        c.eq(f"{cid}.status", "ok", chart["status"])

    def series(cid: str, name: str) -> list[list[float]]:
        for sr in charts[cid]["option"]["series"]:  # type: ignore[index]
            if sr.get("name") == name:
                return sr["data"]
        raise KeyError(f"{cid}: no series {name!r}")

    # Throughput: identical 5 s buckets, exact.
    py_rps = con.execute(
        "SELECT (timestamp_ms // 1000 // 5) * 5 * 1000 AS t, COUNT(*) / 5.0 FROM s GROUP BY 1 ORDER BY 1"
    ).fetchall()
    rs_rps = series("fig-throughput", "RPS")
    c.eq("throughput.buckets", [int(r[0]) for r in py_rps], [int(p[0]) for p in rs_rps])
    for (t, v), p in zip(py_rps, rs_rps, strict=False):
        c.num(f"throughput@{t}", v, p[1], 1e-6)
    # Error-rate line.
    py_err = con.execute(
        "SELECT (timestamp_ms // 1000 // 5) * 5 * 1000, SUM(CASE WHEN NOT success THEN 1 ELSE 0 END) * 100.0 / COUNT(*)"
        " FROM s GROUP BY 1 ORDER BY 1"
    ).fetchall()
    rs_err = series("fig-errors", "Error rate %")
    for (t, v), p in zip(py_err, rs_err, strict=False):
        c.eq(f"error-rate.t@{t}", int(t), int(p[0]))
        c.num(f"error-rate@{t}", v, p[1], 1e-3, 0.006)  # payload rounds to 2 decimals
    # Percentile bands from the sketch: within 2 %.
    py_q = con.execute(
        "SELECT (timestamp_ms // 1000 // 5) * 5 * 1000,"
        " PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY elapsed),"
        " PERCENTILE_CONT(0.99) WITHIN GROUP (ORDER BY elapsed) FROM s GROUP BY 1 ORDER BY 1"
    ).fetchall()
    p50, p99 = series("fig-rt-time", "p50"), series("fig-rt-time", "p99")
    for (t, a, b), x, y in zip(py_q, p50, p99, strict=False):
        c.num(f"p50@{t}", a, x[1], 0.02)
        c.num(f"p99@{t}", b, y[1], 0.02)
    # Histogram: 50 equal-width bins over [min, max], exact.
    lo, hi = con.execute("SELECT MIN(elapsed), MAX(elapsed) FROM s").fetchone()  # type: ignore[misc]
    width = (hi - lo) / 50
    py_bins = [0] * 50
    for el, n in con.execute("SELECT elapsed, COUNT(*) FROM s GROUP BY 1").fetchall():
        py_bins[min(int((el - lo) / width), 49)] += n
    rs_bins = [p[1] for p in series("fig-histogram", "Requests")][:50]
    c.eq("histogram.bins", py_bins, rs_bins)
    # Correlation matrix.
    names = ["elapsed", "bytes", "latency", "connect", "grp_threads", "all_threads"]
    py_corr = {(r["col_a"], r["col_b"]): r["correlation"] for r in compute_correlation_matrix(samples).to_dicts()}
    for x, y, v in charts["fig-correlation"]["option"]["series"][0]["data"]:  # type: ignore[index]
        if v != "-":
            c.checked += 1
            if abs(py_corr[(names[y], names[x])] - v) > 0.006:
                c.failures.append(f"corr[{names[y]},{names[x]}]: python={py_corr[(names[y], names[x])]!r} rust={v!r}")
    # Apdex per label at T = 0.5 s (the 1.x chart hard-coded this value).
    py_apdex = {r["label"]: r["apdex_score"] for r in compute_apdex(samples, 0.5).to_dicts()}
    ap = charts["fig-apdex"]["option"]
    for name, d in zip(ap["yAxis"]["data"], ap["series"][0]["data"], strict=True):  # type: ignore[index]
        c.num(f"apdex.{name}", py_apdex[name], d["value"], 1e-3)
    # Slowest transactions.
    py_slow = [r[0] for r in con.execute("SELECT elapsed FROM s ORDER BY elapsed DESC LIMIT 20").fetchall()]
    c.eq("slowest.elapsed", py_slow, [row[2] for row in charts["fig-slowest"]["table"]["rows"]])  # type: ignore[index]
    # Error sunburst totals per response code.
    py_codes = dict(
        con.execute("SELECT response_code, COUNT(*) FROM s WHERE NOT success GROUP BY 1").fetchall()
    )
    rs_codes = {
        n["name"]: sum(ch["value"] for ch in n["children"])
        for n in charts["fig-sunburst"]["option"]["series"][0]["data"]  # type: ignore[index]
    }
    c.eq("sunburst.codes", py_codes, rs_codes)
    # Variability: CV per label.
    py_cv = {
        r[0]: (r[2] / r[1] if r[1] > 0 else 0.0)
        for r in con.execute("SELECT label, AVG(elapsed), STDDEV_SAMP(elapsed) FROM s GROUP BY 1").fetchall()
    }
    var = charts["fig-variability"]["option"]
    for name, d in zip(var["yAxis"]["data"], var["series"][0]["data"], strict=True):  # type: ignore[index]
        c.num(f"cv.{name}", py_cv[name], d["value"], 1e-3)
    # Heatmap: total requests per latency class.
    py_cls = [0] * 7
    for el, n in con.execute("SELECT elapsed, COUNT(*) FROM s GROUP BY 1").fetchall():
        py_cls[sum(el >= e for e in (100, 250, 500, 1000, 2000, 5000))] += n
    rs_cls = [0] * 7
    for _x, y, n in charts["fig-heatmap"]["option"]["series"][0]["data"]:  # type: ignore[index]
        rs_cls[y] += n
    c.eq("heatmap.classes", py_cls, rs_cls)
    return c


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--rows", type=int, default=300_000)
    ap.add_argument("--seed", type=int, default=3)
    ap.add_argument("--rps", type=float, default=800.0)
    ap.add_argument("--reveal", default="target/release/reveal")
    args = ap.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        tmpd = Path(tmp)
        csv = tmpd / "run.csv"
        subprocess.run(
            [args.reveal, "gen", "--rows", str(args.rows), "--seed", str(args.seed), "--rps", str(args.rps), "--out", str(csv)],
            check=True,
            capture_output=True,
        )
        samples = tmpd / "samples.parquet"
        parsed, rejected = load_csv_to_parquet(csv, samples, tmpd / "quarantine.parquet")
        print(f"python parsed {parsed} rows ({rejected} rejected)", file=sys.stderr)
        proc = subprocess.run(
            [args.reveal, "analyze", str(csv), "--out", str(tmpd / "r.rvl"), "--json"],
            check=True,
            capture_output=True,
            text=True,
        )
        rust = json.loads(proc.stdout)
        charts_proc = subprocess.run(
            [args.reveal, "chart", str(tmpd / "r.rvl")], check=True, capture_output=True, text=True
        )
        charts = {ch["id"]: ch for ch in json.loads(charts_proc.stdout)}
        result = compare(python_side(samples), rust)
        chart_result = compare_charts(samples, charts)
        result.failures.extend(chart_result.failures)
        result.checked += chart_result.checked
    for f in result.failures:
        print("MISMATCH", f)
    print(f"{result.checked} checks, {len(result.failures)} mismatches")
    return 1 if result.failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
