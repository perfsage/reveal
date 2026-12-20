//! Relationship charts: scatter samples, RT vs load, status split, correlation.

use super::*;
use crate::rollup::stats::{CORR_NAMES, CORR_VARS};
use serde_json::json;

fn sample_note(shown: usize, c: &Ctx) -> String {
    format!("Uniform sample of {} of {} requests.", thousands(shown as u64), thousands(c.r.totals.rows))
}

pub(super) fn rt_scatter(c: &Ctx) -> Built {
    let pts = c.scatter(5000);
    if pts.is_empty() {
        return Built::empty("No sampled requests in the selected range.");
    }
    let order = c.sel_by_count();
    let shown: Vec<usize> = order.iter().copied().take(MAX_LABEL_SERIES).collect();
    let mut groups: Vec<Vec<Value>> = vec![Vec::new(); shown.len() + 1];
    for p in &pts {
        let slot = shown.iter().position(|&s| s == p.label as usize).unwrap_or(shown.len());
        groups[slot].push(json!([p.ts_ms, p.elapsed]));
    }
    let mut series = Vec::new();
    let mut legend = Vec::new();
    for (i, data) in groups.into_iter().enumerate() {
        if data.is_empty() {
            continue;
        }
        let (name, color) = if i < shown.len() {
            (c.r.labels[shown[i]].clone(), c.label_color(i))
        } else {
            ("Other labels".to_string(), GREY)
        };
        series.push(json!({"name": name, "type": "scatter", "symbolSize": 5, "large": true,
                           "itemStyle": {"color": color, "opacity": 0.5}, "data": data}));
        legend.push(name);
    }
    Built::new(json!({
        "xAxis": {"type": "time"}, "yAxis": {"type": "value", "name": "Response time (ms)"},
        "legend": {"data": legend, "type": "scroll"}, "series": series,
    }))
    .note(sample_note(pts.len(), c))
}

pub(super) fn rt_status(c: &Ctx) -> Built {
    let pts = c.scatter(20_000);
    if pts.is_empty() {
        return Built::empty("No sampled requests in the selected range.");
    }
    let mut groups: [Vec<Value>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for p in &pts {
        groups[usize::from(p.class.min(2))].push(json!([p.ts_ms, p.elapsed]));
    }
    let defs = [("Success", PRIMARY), ("Client error", AMBER), ("Server error", RED)];
    let mut series = Vec::new();
    let mut legend = Vec::new();
    for (data, (name, color)) in groups.into_iter().zip(defs) {
        if data.is_empty() {
            continue;
        }
        series.push(json!({"name": name, "type": "scatter", "symbolSize": 4, "large": true,
                           "itemStyle": {"color": color, "opacity": 0.4}, "data": data}));
        legend.push(name);
    }
    Built::new(json!({
        "xAxis": {"type": "time"}, "yAxis": {"type": "value", "name": "Response time (ms)"},
        "legend": {"data": legend}, "series": series,
    }))
    .note(sample_note(pts.len(), c))
}

/// Least-squares line through `(x, y)`; `None` for fewer than two distinct x.
fn ols(pts: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = pts.len() as f64;
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    let (mx, my) = (sx / n, sy / n);
    let sxx: f64 = pts.iter().map(|p| (p.0 - mx).powi(2)).sum();
    if pts.len() < 2 || sxx == 0.0 {
        return None;
    }
    let slope = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>() / sxx;
    Some((slope, my - slope * mx))
}

fn progress_map(n: usize, name: &str, colors: [&str; 2]) -> Value {
    json!({"type": "continuous", "dimension": 2, "min": 0, "max": n.saturating_sub(1).max(1), "seriesIndex": 0,
           "text": ["Late", "Early"], "calculable": true, "orient": "vertical", "right": 4, "top": "middle",
           "inRange": {"color": colors}, "name": name})
}

pub(super) fn rt_throughput(c: &Ctx) -> Built {
    let (w, bks) = c.buckets(10);
    let pts: Vec<(f64, f64, usize)> = bks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| b.sketch.quantile(0.9).map(|p| (b.n as f64 / w as f64, p, i)))
        .collect();
    if pts.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let data: Vec<Value> = pts.iter().map(|&(x, y, i)| json!([rnd(x, 2), rnd(y, 1), i])).collect();
    let mut scatter = json!({"name": "Buckets", "type": "scatter", "symbolSize": 8, "data": data});
    let xy: Vec<(f64, f64)> = pts.iter().map(|p| (p.0, p.1)).collect();
    let mut series = Vec::new();
    if let Some((m, b)) = ols(&xy) {
        let (lo, hi) = xy.iter().fold((f64::MAX, f64::MIN), |a, p| (a.0.min(p.0), a.1.max(p.0)));
        series.push(json!({"name": "Trend", "type": "line", "showSymbol": false, "silent": true,
            "lineStyle": {"color": AMBER, "type": "dashed", "width": 1.5}, "itemStyle": {"color": AMBER},
            "data": [[rnd(lo, 2), rnd(m * lo + b, 1)], [rnd(hi, 2), rnd(m * hi + b, 1)]]}));
    }
    if let (Some(k), false, false) = (c.a.anomalies.knee, c.filtered, c.ranged) {
        scatter["markLine"] = json!({"silent": true, "symbol": "none", "lineStyle": {"type": "dotted", "color": RED}, "data": [
            {"xAxis": rnd(k.knee_rps, 2), "label": {"formatter": format!("Knee: {:.1} RPS", k.knee_rps)}},
            {"yAxis": rnd(k.knee_p90_ms, 1), "label": {"formatter": format!("Knee p90: {:.0} ms", k.knee_p90_ms)}},
        ]});
    }
    series.insert(0, scatter);
    Built::new(json!({
        "xAxis": {"type": "value", "name": "Requests / s", "scale": true},
        "yAxis": {"type": "value", "name": "p90 response time (ms)"},
        "visualMap": progress_map(pts.len(), "bucket", ["#bac8ff", "#1c3faa"]),
        "series": series,
    }))
}

pub(super) fn rt_concurrency(c: &Ctx) -> Built {
    let (_, cells) = c.global_cells(10);
    let use_all = c.r.totals.n_all > 0;
    let pts: Vec<(f64, f64, usize)> = cells
        .iter()
        .enumerate()
        .filter_map(|(i, (_, g))| {
            g.sketch.quantile(0.9).map(|p| (f64::from(if use_all { g.max_all } else { g.max_grp }), p, i))
        })
        .collect();
    if pts.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let data: Vec<Value> = pts.iter().map(|&(x, y, i)| json!([x, rnd(y, 1), i])).collect();
    Built::new(json!({
        "xAxis": {"type": "value", "name": "Active threads", "scale": true},
        "yAxis": {"type": "value", "name": "p90 response time (ms)"},
        "visualMap": progress_map(pts.len(), "bucket", ["#ffe8cc", "#d9480f"]),
        "series": [{"name": "Buckets", "type": "scatter", "symbolSize": 8, "data": data}],
    }))
    .no_labels()
}

pub(super) fn threads_error_heatmap(c: &Ctx) -> Built {
    let (_, cells) = c.global_cells(10);
    let rows: Vec<(f64, f64)> = cells
        .iter()
        .filter(|(_, g)| g.n > 0 && g.thr_n > 0)
        .map(|(_, g)| (g.thr_sum as f64 / g.thr_n as f64, g.err as f64 * 100.0 / g.n as f64))
        .collect();
    if rows.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let mut distinct: Vec<f64> = rows.iter().map(|r| r.0).collect();
    distinct.sort_by(f64::total_cmp);
    distinct.dedup();
    let bins = distinct.len().clamp(3, 8);
    let (lo, mut hi) = (distinct[0], distinct[distinct.len() - 1]);
    if hi <= lo {
        hi = lo + 1.0;
    }
    let step = (hi - lo) / bins as f64;
    let er_edges = [-0.01, 0.01, 1.0, 5.0, 25.0, 100.0];
    let mut grid = vec![[0u32; 5]; bins];
    for &(t, e) in &rows {
        let ti = (((t - lo) / step) as usize).min(bins - 1);
        let ei = er_edges[1..5].iter().position(|&edge| e < edge).unwrap_or(4);
        grid[ti][ei] += 1;
    }
    let ys: Vec<String> =
        (0..bins).map(|i| format!("{:.0}-{:.0}", lo + step * i as f64, lo + step * (i + 1) as f64)).collect();
    let mut data: Vec<Value> = Vec::new();
    let mut max = 1u32;
    for (yi, row) in grid.iter().enumerate() {
        for (xi, &n) in row.iter().enumerate() {
            if n > 0 {
                max = max.max(n);
                data.push(json!([xi, yi, n]));
            }
        }
    }
    Built::new(json!({
        "xAxis": {"type": "category", "data": ["≈0%", "0–1%", "1–5%", "5–25%", ">25%"], "name": "Error rate (per bucket)"},
        "yAxis": {"type": "category", "data": ys, "name": "Mean active threads"},
        "visualMap": {"min": 0, "max": max, "calculable": true, "orient": "horizontal", "left": "center", "bottom": 0,
                      "inRange": {"color": ["#e7f5ff", "#1971c2"]}},
        "series": [{"name": "Buckets", "type": "heatmap", "data": data, "label": {"show": true}}],
    }))
    .no_labels()
}

pub(super) fn correlation(c: &Ctx) -> Built {
    let mut data: Vec<Value> = Vec::new();
    for i in 0..CORR_VARS {
        for j in 0..CORR_VARS {
            let v = c.r.corr.get(i, j);
            data.push(match v {
                Some(x) => json!([j, i, rnd(x, 2)]),
                None => json!([j, i, "-"]),
            });
        }
    }
    Built::new(json!({
        "xAxis": {"type": "category", "data": CORR_NAMES, "splitArea": {"show": true}},
        "yAxis": {"type": "category", "data": CORR_NAMES, "inverse": true},
        "visualMap": {"min": -1, "max": 1, "calculable": true, "orient": "horizontal", "left": "center", "bottom": 0,
                      "text": ["+1", "-1"],
                      "inRange": {"color": ["#2166ac", "#f7f7f7", "#b2182b"]}},
        "series": [{"name": "Pearson r", "type": "heatmap", "data": data, "label": {"show": true}}],
    }))
    .no_labels()
    .no_range()
    .height(420)
}
