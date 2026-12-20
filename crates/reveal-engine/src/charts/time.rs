//! Time-series charts.

use super::*;
use serde_json::{json, Map};
use std::collections::BTreeMap;

fn time_x() -> Value {
    json!({"type": "time"})
}

fn y_axis(name: &str) -> Value {
    json!({"type": "value", "name": name})
}

fn line(name: &str, data: Vec<Value>, color: &str, width: f64) -> Value {
    json!({
        "name": name, "type": "line", "showSymbol": false, "data": data,
        "lineStyle": {"color": color, "width": width}, "itemStyle": {"color": color},
    })
}

fn area(name: &str, data: Vec<Value>, color: &str) -> Value {
    let mut s = line(name, data, color, 2.0);
    s["areaStyle"] = json!({"color": color, "opacity": 0.15});
    s
}

fn dashed(mut s: Value) -> Value {
    s["lineStyle"]["type"] = json!("dashed");
    s
}

fn q_points(bks: &[Bk], q: f64) -> Vec<Value> {
    bks.iter().filter_map(|b| b.sketch.quantile(q).map(|v| pt(b.t, v))).collect()
}

fn mark_line(items: Vec<Value>, color: &str) -> Value {
    json!({
        "silent": true, "symbol": "none",
        "lineStyle": {"color": color, "type": "dashed", "width": 1.5},
        "data": items,
    })
}

pub(super) fn rt_time(c: &Ctx) -> Built {
    let (_, bks) = c.buckets(5);
    if bks.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let (p50, p90, p95, p99) =
        (q_points(&bks, 0.5), q_points(&bks, 0.9), q_points(&bks, 0.95), q_points(&bks, 0.99));
    let p95v: Vec<f64> = bks.iter().filter_map(|b| b.sketch.quantile(0.95)).collect();
    let n = p95v.len() as f64;
    let mean = p95v.iter().sum::<f64>() / n.max(1.0);
    let std = if p95v.len() >= 2 {
        (p95v.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt()
    } else {
        0.0
    };
    let anomalies: Vec<Value> = if std > 0.0 {
        bks.iter()
            .filter_map(|b| b.sketch.quantile(0.95).map(|v| (b.t, v)))
            .filter(|(_, v)| ((v - mean) / std).abs() > 3.0)
            .map(|(t, v)| pt(t, v))
            .collect()
    } else {
        vec![]
    };
    let band_base: Vec<Value> =
        bks.iter().filter_map(|b| b.sketch.quantile(0.5).map(|v| pt(b.t, v))).collect();
    let band: Vec<Value> = bks
        .iter()
        .filter_map(|b| Some(pt(b.t, b.sketch.quantile(0.99)? - b.sketch.quantile(0.5)?)))
        .collect();
    let mut series = vec![
        json!({"name": "band-base", "type": "line", "stack": "band", "showSymbol": false, "silent": true,
               "lineStyle": {"opacity": 0}, "data": band_base, "tooltip": {"show": false}}),
        json!({"name": "p50–p99", "type": "line", "stack": "band", "showSymbol": false, "silent": true,
               "lineStyle": {"opacity": 0}, "areaStyle": {"color": PRIMARY, "opacity": 0.10}, "data": band,
               "tooltip": {"show": false}}),
        line("p50", p50, PRIMARY, 2.0),
        line("p90", p90, AMBER, 2.0),
        line("p95", p95, YELLOW, 1.5),
        dashed(line("p99", p99, AMBER, 1.5)),
    ];
    let mut legend = vec!["p50", "p90", "p95", "p99"];
    if !anomalies.is_empty() {
        series.push(json!({"name": "Anomaly", "type": "scatter", "symbol": "diamond", "symbolSize": 11,
                           "itemStyle": {"color": RED}, "data": anomalies}));
        legend.push("Anomaly");
    }
    Built::new(json!({
        "xAxis": time_x(), "yAxis": y_axis("Response time (ms)"),
        "legend": {"data": legend}, "series": series,
    }))
}

pub(super) fn percentile_fan(c: &Ctx) -> Built {
    let (_, bks) = c.buckets(5);
    if bks.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let qs = [0.5, 0.6, 0.7, 0.8, 0.9, 0.95, 0.99];
    let cols: Vec<Vec<(i64, f64)>> = qs
        .iter()
        .map(|&q| bks.iter().filter_map(|b| b.sketch.quantile(q).map(|v| (b.t, v))).collect())
        .collect();
    let colors = ["#4c6ef5", "#5c7cfa", "#748ffc", "#91a7ff", "#d4a857", "#e69f00"];
    let mut series = vec![json!({
        "name": "base", "type": "line", "stack": "fan", "showSymbol": false, "silent": true,
        "lineStyle": {"opacity": 0}, "data": cols[0].iter().map(|&(t, v)| pt(t, v)).collect::<Vec<_>>(),
        "tooltip": {"show": false},
    })];
    for i in 1..qs.len() {
        let data: Vec<Value> =
            cols[i].iter().zip(&cols[i - 1]).map(|(&(t, hi), &(_, lo))| pt(t, hi - lo)).collect();
        series.push(json!({
            "name": format!("p{:.0}–p{:.0}", qs[i - 1] * 100.0, qs[i] * 100.0), "type": "line", "stack": "fan",
            "showSymbol": false, "silent": true, "lineStyle": {"opacity": 0},
            "areaStyle": {"color": colors[i - 1], "opacity": 0.35}, "data": data, "tooltip": {"show": false},
        }));
    }
    let pts = |i: usize| -> Vec<Value> { cols[i].iter().map(|&(t, v)| pt(t, v)).collect() };
    series.push(line("p50 (median)", pts(0), GREEN, 2.8));
    series.push(line("p99", pts(6), PRIMARY, 1.2));
    Built::new(json!({
        "xAxis": time_x(), "yAxis": y_axis("Latency (ms)"),
        "legend": {"data": ["p50 (median)", "p99"]}, "series": series,
    }))
}

pub(super) fn throughput(c: &Ctx) -> Built {
    let (w, bks) = c.buckets(5);
    if bks.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let data = bks.iter().map(|b| pt(b.t, b.n as f64 / w as f64)).collect();
    Built::new(json!({
        "xAxis": time_x(), "yAxis": y_axis("Requests / s"),
        "series": [area("RPS", data, PRIMARY)],
    }))
}

pub(super) fn errors(c: &Ctx) -> Built {
    let (w, bks) = c.buckets(5);
    if bks.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let rate: Vec<Value> = bks.iter().map(|b| pt(b.t, b.err as f64 * 100.0 / b.n.max(1) as f64)).collect();
    let mut series: Vec<Value> = Vec::new();
    let mut legend: Vec<String> = Vec::new();
    let palette = [RED, AMBER, YELLOW, PRIMARY, GREY, GREEN];
    if c.filtered {
        let data: Vec<Value> = bks.iter().map(|b| pt(b.t, b.err as f64)).collect();
        series.push(json!({"name": "Errors", "type": "bar", "stack": "e", "barMaxWidth": 24,
                           "itemStyle": {"color": RED}, "data": data}));
        legend.push("Errors".into());
    } else {
        let (_, cells) = c.global_cells(5);
        let mut totals: BTreeMap<u32, u64> = BTreeMap::new();
        for (_, cell) in &cells {
            for &(code, n) in &cell.codes {
                *totals.entry(code).or_insert(0) += u64::from(n);
            }
        }
        let mut order: Vec<(u32, u64)> = totals.into_iter().collect();
        order.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let top: Vec<u32> = order.iter().take(5).map(|p| p.0).collect();
        let mut groups: Vec<(String, Vec<Value>)> =
            top.iter().map(|&id| (format!("HTTP {}", c.r.code(id)), Vec::new())).collect();
        let mut other: Vec<Value> = Vec::new();
        let has_other = order.len() > top.len();
        let _ = w;
        for (t, cell) in &cells {
            for (gi, &id) in top.iter().enumerate() {
                let n = cell.codes.iter().find(|e| e.0 == id).map_or(0, |e| e.1);
                groups[gi].1.push(pt(*t, f64::from(n)));
            }
            if has_other {
                let n: u32 = cell.codes.iter().filter(|e| !top.contains(&e.0)).map(|e| e.1).sum();
                other.push(pt(*t, f64::from(n)));
            }
        }
        if has_other {
            groups.push(("Other".into(), other));
        }
        for (i, (name, data)) in groups.into_iter().enumerate() {
            series.push(json!({"name": name, "type": "bar", "stack": "e", "barMaxWidth": 24,
                               "itemStyle": {"color": palette[i % palette.len()]}, "data": data}));
            legend.push(name);
        }
    }
    legend.push("Error rate %".into());
    series.push(json!({"name": "Error rate %", "type": "line", "yAxisIndex": 1, "showSymbol": false,
                       "lineStyle": {"color": RED, "width": 2, "type": "dashed"}, "itemStyle": {"color": RED},
                       "data": rate}));
    Built::new(json!({
        "xAxis": time_x(), "yAxis": [y_axis("Errors"), y_axis("Error rate (%)")],
        "legend": {"data": legend}, "series": series,
    }))
}

pub(super) fn threads(c: &Ctx) -> Built {
    let (_, cells) = c.global_cells(5);
    if cells.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let use_all = c.r.totals.n_all > 0;
    let thr: Vec<Value> =
        cells.iter().map(|(t, g)| pt(*t, f64::from(if use_all { g.max_all } else { g.max_grp }))).collect();
    let p90: Vec<Value> =
        cells.iter().filter_map(|(t, g)| g.sketch.quantile(0.9).map(|v| pt(*t, v))).collect();
    let mut p90s = line("p90 RT (ms)", p90, AMBER, 2.0);
    p90s["yAxisIndex"] = json!(1);
    Built::new(json!({
        "xAxis": time_x(), "yAxis": [y_axis("Active threads"), y_axis("p90 response time (ms)")],
        "legend": {"data": ["Active threads", "p90 RT (ms)"]},
        "series": [area("Active threads", thr, PRIMARY), p90s],
    }))
    .no_labels()
}

pub(super) fn bytes(c: &Ctx) -> Built {
    let (w, cells) = c.global_cells(5);
    if cells.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let per_s = |v: u64| v as f64 / w as f64;
    let sent = cells.iter().map(|(t, g)| pt(*t, per_s(g.sum_sent))).collect();
    let recv = cells.iter().map(|(t, g)| pt(*t, per_s(g.sum_bytes))).collect();
    Built::new(json!({
        "xAxis": time_x(), "yAxis": y_axis("Bytes / s"),
        "legend": {"data": ["Received", "Sent"]},
        "series": [area("Received", recv, PRIMARY), area("Sent", sent, AMBER)],
    }))
    .no_labels()
}

pub(super) fn sli_burn(c: &Ctx) -> Built {
    let (_, bks) = c.buckets(10);
    if bks.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let cfg = &c.a.config;
    let err: Vec<Value> = bks.iter().map(|b| pt(b.t, b.err as f64 * 100.0 / b.n.max(1) as f64)).collect();
    let mut err_s = line("Error rate %", err, RED, 2.0);
    err_s["markLine"] = mark_line(vec![json!({"yAxis": cfg.error_rate_pct})], YELLOW);
    let mut p99_s = line("p99 latency (ms)", q_points(&bks, 0.99), PRIMARY, 2.0);
    p99_s["yAxisIndex"] = json!(1);
    p99_s["markLine"] = mark_line(vec![json!({"yAxis": cfg.p99_ms})], AMBER);
    Built::new(json!({
        "xAxis": time_x(), "yAxis": [y_axis("Error rate (%)"), y_axis("p99 latency (ms)")],
        "legend": {"data": ["Error rate %", "p99 latency (ms)"]}, "series": [err_s, p99_s],
    }))
}

pub(super) fn transaction_mix(c: &Ctx) -> Built {
    let order = c.sel_by_count();
    let stored: Vec<i64> = order.iter().map(|&i| c.r.per_label[i].series.width_ms() / 1000).collect();
    let w = c.width_s(10, &stored);
    let mut per: Vec<BTreeMap<i64, u64>> = Vec::with_capacity(order.len());
    let mut totals: BTreeMap<i64, u64> = BTreeMap::new();
    for &id in &order {
        let (_, cells) = c.r.per_label[id].series.resample(w);
        let mut m = BTreeMap::new();
        for (t, cell) in cells {
            if t + w * 1000 > c.from && t < c.to {
                m.insert(t, cell.n);
                *totals.entry(t).or_insert(0) += cell.n;
            }
        }
        per.push(m);
    }
    if totals.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let shown = order.len().min(MAX_LABEL_SERIES);
    let mut series: Vec<Value> = Vec::new();
    let mut legend: Vec<String> = Vec::new();
    let mut other: BTreeMap<i64, u64> = BTreeMap::new();
    for m in per.iter().skip(shown) {
        for (&t, &n) in m {
            *other.entry(t).or_insert(0) += n;
        }
    }
    let mut push = |name: String, color: &str, m: &BTreeMap<i64, u64>| {
        let data: Vec<Value> = totals
            .iter()
            .map(|(&t, &tot)| pt(t, m.get(&t).copied().unwrap_or(0) as f64 * 100.0 / tot.max(1) as f64))
            .collect();
        series.push(json!({"name": name, "type": "line", "stack": "mix", "showSymbol": false,
                           "lineStyle": {"width": 0.5, "color": color}, "itemStyle": {"color": color},
                           "areaStyle": {"color": color, "opacity": 0.6}, "data": data}));
        legend.push(name);
    };
    for (i, &id) in order.iter().take(shown).enumerate() {
        push(c.r.labels[id].clone(), c.label_color(i), &per[i]);
    }
    if order.len() > shown {
        push("Other".into(), GREY, &other);
    }
    Built::new(json!({
        "xAxis": time_x(), "yAxis": {"type": "value", "name": "Share of requests (%)", "max": 100},
        "legend": {"data": legend, "type": "scroll"}, "series": series,
    }))
}

fn mean(sum: u64, n: u64) -> f64 {
    if n == 0 {
        0.0
    } else {
        sum as f64 / n as f64
    }
}

fn stacked(name: &str, data: Vec<Value>, color: &str, group: &str) -> Value {
    json!({"name": name, "type": "line", "stack": group, "showSymbol": false,
           "lineStyle": {"width": 0.8, "color": color}, "itemStyle": {"color": color},
           "areaStyle": {"color": color, "opacity": 0.4}, "data": data})
}

pub(super) fn connect_breakdown(c: &Ctx) -> Built {
    let (_, cells) = c.global_cells(10);
    if cells.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let col =
        |f: &dyn Fn(&GlobalCell) -> f64| -> Vec<Value> { cells.iter().map(|(t, g)| pt(*t, f(g))).collect() };
    Built::new(json!({
        "xAxis": time_x(), "yAxis": y_axis("Mean ms (stacked)"),
        "legend": {"data": ["Connect (ms)", "Latency (ms)", "Idle (ms)"]},
        "series": [
            stacked("Connect (ms)", col(&|g| mean(g.conn_sum, g.conn_n)), PRIMARY, "b"),
            stacked("Latency (ms)", col(&|g| mean(g.lat_sum, g.lat_n)), AMBER, "b"),
            stacked("Idle (ms)", col(&|g| mean(g.idle_sum, g.idle_n)), YELLOW, "b"),
        ],
    }))
    .no_labels()
}

pub(super) fn components(c: &Ctx) -> Built {
    let (_, cells) = c.global_cells(10);
    if cells.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let col =
        |f: &dyn Fn(&GlobalCell) -> f64| -> Vec<Value> { cells.iter().map(|(t, g)| pt(*t, f(g))).collect() };
    Built::new(json!({
        "xAxis": time_x(), "yAxis": y_axis("Response time (ms)"),
        "legend": {"data": ["Connect time", "Time to first byte", "Transfer time"]},
        "series": [
            stacked("Connect time", col(&|g| mean(g.conn_sum, g.conn_n)), AMBER, "c"),
            stacked("Time to first byte", col(&|g| mean(g.lat_sum, g.lat_n)), GREEN, "c"),
            stacked("Transfer time", col(&|g| mean(g.transfer_sum, g.n)), PRIMARY, "c"),
        ],
    }))
    .no_labels()
}

pub(super) fn efficiency(c: &Ctx) -> Built {
    let (_, cells) = c.global_cells(10);
    if cells.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let data = cells
        .iter()
        .map(|(t, g)| {
            pt(*t, if g.sum_el == 0 { 0.0 } else { (g.sum_bytes + g.sum_sent) as f64 / g.sum_el as f64 })
        })
        .collect();
    Built::new(json!({
        "xAxis": time_x(), "yAxis": y_axis("Bytes / ms"),
        "series": [area("(bytes in + bytes out) / Σ elapsed", data, GREEN)],
    }))
    .no_labels()
}

pub(super) fn steady_compare(c: &Ctx) -> Built {
    let whole = c.whole_run();
    let (w, bks) = whole.buckets(5);
    let win = c.a.window;
    let (mut warm, mut steady) = (Sketch::default(), Sketch::default());
    for b in &bks {
        if b.t + w * 500 < win.warmup_end_ms {
            warm.merge(&b.sketch);
        } else if b.t <= win.test_end_ms {
            steady.merge(&b.sketch);
        }
    }
    let q = |s: &Sketch, p: f64| rnd(s.quantile(p).unwrap_or(0.0), 1);
    Built::new(json!({
        "xAxis": {"type": "category", "data": ["Warmup", "Steady"]}, "yAxis": y_axis("Latency (ms)"),
        "legend": {"data": ["p90", "p99"]},
        "series": [
            {"name": "p90", "type": "bar", "itemStyle": {"color": PRIMARY}, "data": [q(&warm, 0.9), q(&steady, 0.9)]},
            {"name": "p99", "type": "bar", "itemStyle": {"color": AMBER}, "data": [q(&warm, 0.99), q(&steady, 0.99)]},
        ],
    }))
    .no_range()
}

pub(super) fn multiples(c: &Ctx) -> Built {
    let order: Vec<usize> = c.sel_by_count().into_iter().take(MAX_LABEL_SERIES).collect();
    if order.is_empty() {
        return Built::empty("No labels selected.");
    }
    let cols = order.len().min(3);
    let rows = order.len().div_ceil(cols);
    let (row_h, top0, grid_h) = (260u32, 44u32, 180u32);
    let mut grids = Vec::new();
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut titles = Vec::new();
    let mut series = Vec::new();
    for (i, &id) in order.iter().enumerate() {
        let (row, col) = (i / cols, i % cols);
        let left = 4.0 + col as f64 * (96.0 / cols as f64);
        let width = 96.0 / cols as f64 - 6.0;
        let top = top0 + row as u32 * row_h;
        grids.push(json!({"left": format!("{left:.1}%"), "width": format!("{width:.1}%"), "top": top, "height": grid_h}));
        titles.push(json!({"text": c.r.labels[id], "left": format!("{left:.1}%"), "top": top - 26,
                           "textStyle": {"fontSize": 12}}));
        xs.push(json!({"type": "time", "gridIndex": i, "axisLabel": {"hideOverlap": true}}));
        ys.push(json!({"type": "value", "gridIndex": i, "splitNumber": 3}));
        let l = &c.r.per_label[id];
        let w = c.width_s(10, &[l.series.width_ms() / 1000]);
        let (_, cells) = l.series.resample(w);
        let data: Vec<Value> = cells
            .iter()
            .filter(|(t, _)| t + w * 1000 > c.from && *t < c.to)
            .filter_map(|(t, cell)| cell.sketch.quantile(0.9).map(|v| pt(*t, v)))
            .collect();
        let mut s = line(&c.r.labels[id], data, c.label_color(i), 1.5);
        s["xAxisIndex"] = json!(i);
        s["yAxisIndex"] = json!(i);
        series.push(s);
    }
    let height = top0 + rows as u32 * row_h;
    let mut opt = Map::new();
    opt.insert("title".into(), Value::Array(titles));
    opt.insert("grid".into(), Value::Array(grids));
    opt.insert("xAxis".into(), Value::Array(xs));
    opt.insert("yAxis".into(), Value::Array(ys));
    opt.insert("series".into(), Value::Array(series));
    opt.insert("multi".into(), json!(true));
    Built::new(Value::Object(opt)).height(height)
}
