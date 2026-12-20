//! Distribution charts: histogram, CDF, boxplots, heatmap, outliers, variability.

use super::*;
use crate::rollup::RT_CLASS_EDGES;
use serde_json::json;

const MAX_BOXES: usize = 40;
const RT_CLASSES: [&str; 7] = ["0-100", "100-250", "250-500", "500-1k", "1k-2k", "2k-5k", "5k+"];

fn x_value(name: &str) -> Value {
    json!({"type": "value", "name": name, "scale": true})
}

fn v_marks(items: &[(f64, &str, &str)]) -> Value {
    let data: Vec<Value> = items
        .iter()
        .map(|&(x, label, color)| {
            json!({"xAxis": rnd(x, 1), "label": {"formatter": format!("{label}: {x:.0} ms")},
                   "lineStyle": {"color": color}})
        })
        .collect();
    json!({"silent": true, "symbol": "none", "lineStyle": {"type": "dashed", "width": 1.5}, "data": data})
}

pub(super) fn histogram(c: &Ctx) -> Built {
    let d = c.dist(&c.sel);
    if d.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let bins = d.equal_width_bins(50);
    let mut data: Vec<Value> = bins.iter().map(|&(lo, _, n)| json!([rnd(lo, 2), n])).collect();
    if let Some(&(_, hi, n)) = bins.last() {
        data.push(json!([rnd(hi, 2), n]));
    }
    let q = |p: f64| d.quantile(p).unwrap_or(0.0);
    let mut series = json!({"name": "Requests", "type": "line", "step": "start", "showSymbol": false,
        "lineStyle": {"color": PRIMARY, "width": 1.5}, "itemStyle": {"color": PRIMARY},
        "areaStyle": {"color": PRIMARY, "opacity": 0.35}, "data": data});
    series["markLine"] = v_marks(&[(q(0.5), "p50", PRIMARY), (q(0.9), "p90", AMBER), (q(0.99), "p99", RED)]);
    let mut b = Built::new(json!({
        "xAxis": x_value("Response time (ms)"), "yAxis": {"type": "value", "name": "Requests"},
        "series": [series],
    }));
    if d.approx {
        b = b.note("Distribution for a zoomed range is approximate (0.5 % relative error).");
    }
    b
}

pub(super) fn cdf(c: &Ctx) -> Built {
    let d = c.dist(&c.sel);
    if d.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let pts: Vec<(f64, f64)> = d.cdf();
    let pts = lttb(&pts, c.max_points().min(1500));
    let data: Vec<Value> = pts.iter().map(|&(x, y)| json!([rnd(x, 2), rnd(y, 3)])).collect();
    let marks: Vec<Value> = [(90.0, "p90", AMBER, 0.9), (95.0, "p95", YELLOW, 0.95), (99.0, "p99", RED, 0.99)]
        .iter()
        .map(|&(pct, name, color, q)| {
            let v = d.quantile(q).unwrap_or(0.0);
            json!({"yAxis": pct, "label": {"formatter": format!("{name}: {v:.0} ms"), "position": "insideEndBottom"},
                   "lineStyle": {"color": color}})
        })
        .collect();
    let mut s = json!({"name": "CDF", "type": "line", "showSymbol": false, "step": "end",
        "lineStyle": {"color": PRIMARY, "width": 2}, "itemStyle": {"color": PRIMARY}, "data": data});
    s["markLine"] = json!({"silent": true, "symbol": "none",
        "lineStyle": {"type": "dashed", "width": 1.5}, "data": marks});
    Built::new(json!({
        "xAxis": x_value("Response time (ms)"),
        "yAxis": {"type": "value", "name": "% of requests ≤ x", "min": 0, "max": 100},
        "series": [s],
    }))
}

pub(super) fn boxplots(c: &Ctx) -> Built {
    struct Row {
        name: String,
        n: u64,
        median: f64,
        stats: [f64; 5],
        mean: f64,
    }
    let mut rows: Vec<Row> = Vec::new();
    for &id in &c.sel {
        let d = c.dist(&[id]);
        let (Some(min), Some(max), Some(q1), Some(med), Some(q3), Some(mean)) =
            (d.min(), d.max(), d.quantile(0.25), d.quantile(0.5), d.quantile(0.75), d.mean())
        else {
            continue;
        };
        let iqr = q3 - q1;
        rows.push(Row {
            name: c.r.labels[id].clone(),
            n: d.n(),
            median: med,
            stats: [min.max(q1 - 1.5 * iqr), q1, med, q3, max.min(q3 + 1.5 * iqr)],
            mean,
        });
    }
    if rows.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let total = rows.len();
    rows.sort_by(|a, b| b.median.total_cmp(&a.median).then(b.n.cmp(&a.n)));
    rows.truncate(MAX_BOXES);
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    let boxes: Vec<Value> = rows.iter().map(|r| json!(r.stats.map(|v| rnd(v, 1)))).collect();
    let means: Vec<Value> = rows.iter().enumerate().map(|(i, r)| json!([rnd(r.mean, 1), i])).collect();
    let height = (90 + rows.len() * 30).max(260) as u32;
    let mut b = Built::new(json!({
        "yAxis": {"type": "category", "data": names, "inverse": true},
        "xAxis": {"type": "value", "name": "Response time (ms)", "scale": true},
        "legend": {"data": ["Quartiles", "Mean"]},
        "series": [
            {"name": "Quartiles", "type": "boxplot", "itemStyle": {"color": "rgba(76,110,245,0.25)", "borderColor": PRIMARY},
             "data": boxes},
            {"name": "Mean", "type": "scatter", "symbol": "diamond", "symbolSize": 9,
             "itemStyle": {"color": AMBER}, "data": means},
        ],
    }))
    .height(height);
    if total > MAX_BOXES {
        b = b.note(format!("Showing the {MAX_BOXES} slowest of {total} labels (by median)."));
    }
    b
}

fn time_label(ms: i64, with_date: bool) -> String {
    let s = fmt_ts(ms);
    if with_date {
        s[5..16].to_string()
    } else {
        s[11..].to_string()
    }
}

pub(super) fn heatmap(c: &Ctx) -> Built {
    let (w, rows): (i64, Vec<(i64, [u64; 7])>) = if c.filtered {
        let (w, bks) = c.buckets(30);
        let edges: Vec<f64> = RT_CLASS_EDGES.iter().map(|&e| (e - 1) as f64).collect();
        let rows = bks
            .into_iter()
            .map(|b| {
                let mut counts = [0u64; 7];
                let mut prev = 0u64;
                for (i, &e) in edges.iter().enumerate() {
                    let le = b.sketch.count_le(e);
                    counts[i] = le - prev;
                    prev = le;
                }
                counts[6] = b.n - prev;
                (b.t, counts)
            })
            .collect();
        (w, rows)
    } else {
        let (w, cells) = c.global_cells(30);
        let rows = cells
            .into_iter()
            .map(|(t, g)| {
                let mut counts = [0u64; 7];
                for (i, v) in g.rt_class.iter().enumerate() {
                    counts[i] = u64::from(*v);
                }
                (t, counts)
            })
            .collect();
        (w, rows)
    };
    if rows.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let with_date = rows.last().map_or(0, |r| r.0) - rows[0].0 > 86_400_000;
    let _ = w;
    let xs: Vec<String> = rows.iter().map(|r| time_label(r.0, with_date)).collect();
    let mut data: Vec<Value> = Vec::new();
    let mut max = 1u64;
    for (xi, (_, counts)) in rows.iter().enumerate() {
        for (yi, &n) in counts.iter().enumerate() {
            if n > 0 {
                max = max.max(n);
                data.push(json!([xi, yi, n]));
            }
        }
    }
    Built::new(json!({
        "xAxis": {"type": "category", "data": xs, "splitArea": {"show": true}},
        "yAxis": {"type": "category", "data": RT_CLASSES, "name": "ms"},
        "visualMap": {"min": 0, "max": max, "calculable": true, "orient": "horizontal", "left": "center",
                      "bottom": 0, "inRange": {"color": ["#fff7bc", "#fec44f", "#fe9929", "#d95f0e", "#993404"]}},
        "series": [{"name": "Requests", "type": "heatmap", "data": data, "progressive": 4000}],
    }))
    .height(400)
}

pub(super) fn outlier_scatter(c: &Ctx) -> Built {
    let pts = c.scatter(5000);
    if pts.is_empty() {
        return Built::empty("No sampled requests in the selected range.");
    }
    let fences: Vec<(f64, f64)> = (0..c.r.labels.len())
        .map(|i| {
            let h = &c.r.per_label[i].hist;
            match (h.quantile(0.25), h.quantile(0.75)) {
                (Some(q1), Some(q3)) => (q1 - 1.5 * (q3 - q1), q3 + 1.5 * (q3 - q1)),
                _ => (f64::NEG_INFINITY, f64::INFINITY),
            }
        })
        .collect();
    let order = c.sel_by_count();
    let shown: Vec<usize> = order.iter().copied().take(MAX_LABEL_SERIES).collect();
    let mut inliers: Vec<Vec<Value>> = vec![Vec::new(); shown.len() + 1];
    let mut outliers: Vec<Value> = Vec::new();
    for p in &pts {
        let l = p.label as usize;
        let e = p.elapsed as f64;
        if e < fences[l].0 || e > fences[l].1 {
            outliers.push(json!([p.ts_ms, p.elapsed]));
        } else {
            let slot = shown.iter().position(|&s| s == l).unwrap_or(shown.len());
            inliers[slot].push(json!([p.ts_ms, p.elapsed]));
        }
    }
    let mut series: Vec<Value> = Vec::new();
    let mut legend: Vec<String> = Vec::new();
    for (i, data) in inliers.into_iter().enumerate() {
        if data.is_empty() {
            continue;
        }
        let (name, color) = if i < shown.len() {
            (format!("{} (inlier)", c.r.labels[shown[i]]), c.label_color(i))
        } else {
            ("Other labels".to_string(), GREY)
        };
        series.push(json!({"name": name, "type": "scatter", "symbolSize": 5, "large": true,
                           "itemStyle": {"color": color, "opacity": 0.45}, "data": data}));
        legend.push(name);
    }
    if !outliers.is_empty() {
        series.push(json!({"name": "Outlier", "type": "scatter", "symbol": "circle", "symbolSize": 9,
                           "itemStyle": {"color": "rgba(0,0,0,0)", "borderColor": RED, "borderWidth": 1.5},
                           "data": outliers}));
        legend.push("Outlier".into());
    }
    Built::new(json!({
        "xAxis": {"type": "time"}, "yAxis": {"type": "value", "name": "Response time (ms)"},
        "legend": {"data": legend, "type": "scroll"}, "series": series,
    }))
    .note(format!(
        "Sample of {} of {} requests; fences are per-label 1.5×IQR over the whole run.",
        thousands(pts.len() as u64),
        thousands(c.r.totals.rows)
    ))
}

pub(super) fn variability(c: &Ctx) -> Built {
    let mut rows: Vec<(String, f64)> = Vec::new();
    for &id in &c.sel {
        let d = c.dist(&[id]);
        if let (Some(mean), Some(std)) = (d.mean(), d.std()) {
            rows.push((c.r.labels[id].clone(), if mean > 0.0 { std / mean } else { 0.0 }));
        } else if !d.is_empty() {
            rows.push((c.r.labels[id].clone(), 0.0));
        }
    }
    if rows.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let total = rows.len();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1));
    rows.truncate(MAX_BOXES);
    let data: Vec<Value> = rows
        .iter()
        .map(|(_, cv)| {
            let color = if *cv > 2.0 {
                RED
            } else if *cv > 1.0 {
                AMBER
            } else {
                PRIMARY
            };
            json!({"value": rnd(*cv, 3), "itemStyle": {"color": color}})
        })
        .collect();
    let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    let marks = json!({"silent": true, "symbol": "none", "lineStyle": {"type": "dashed"}, "data": [
        {"xAxis": 1.0, "label": {"formatter": "CV 1.0 (high)"}, "lineStyle": {"color": AMBER}},
        {"xAxis": 2.0, "label": {"formatter": "CV 2.0 (very high)"}, "lineStyle": {"color": RED}},
    ]});
    let height = (90 + rows.len() * 28).max(240) as u32;
    let mut b = Built::new(json!({
        "yAxis": {"type": "category", "data": names, "inverse": true},
        "xAxis": {"type": "value", "name": "CV (std / mean)"},
        "series": [{"name": "CV", "type": "bar", "data": data, "label": {"show": true, "position": "right"},
                    "markLine": marks}],
    }))
    .height(height);
    if total > MAX_BOXES {
        b = b.note(format!("Showing the {MAX_BOXES} most variable of {total} labels."));
    }
    b
}
