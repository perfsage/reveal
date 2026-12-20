//! SLO and error summary charts.

use super::*;
use serde_json::json;

const URL_MAX: usize = 60;
const MAX_BARS: usize = 40;

fn apdex_color(score: f64) -> &'static str {
    if score >= 0.85 {
        GREEN
    } else if score >= 0.70 {
        YELLOW
    } else {
        RED
    }
}

fn apdex_of(d: &dist::Dist, t_ms: f64) -> (u64, f64) {
    let n = d.n();
    if n == 0 {
        return (0, 0.0);
    }
    let sat = d.count_le(t_ms);
    let tol = d.count_le(4.0 * t_ms) - sat;
    (n, (sat as f64 + tol as f64 * 0.5) / n as f64)
}

fn gauge(name: &str, value: f64, max: f64, center: &str, segments: Value, fmt: &str) -> Value {
    json!({
        "type": "gauge", "min": 0, "max": rnd(max, 3), "center": [center, "62%"], "radius": "70%",
        "startAngle": 200, "endAngle": -20, "splitNumber": 5,
        "axisLine": {"lineStyle": {"width": 14, "color": segments}},
        "pointer": {"width": 5}, "title": {"offsetCenter": [0, "78%"], "fontSize": 13},
        "detail": {"valueAnimation": false, "offsetCenter": [0, "52%"], "fontSize": 20, "formatter": fmt},
        "data": [{"value": rnd(value, 3), "name": name}],
    })
}

pub(super) fn gauges(c: &Ctx) -> Built {
    let cfg = &c.a.config;
    let d = c.dist(&c.sel);
    if d.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let (n, apdex) = apdex_of(&d, cfg.apdex_t * 1000.0);
    let errors: u64 = if c.ranged {
        c.buckets(5).1.iter().map(|b| b.err).sum()
    } else {
        c.sel.iter().map(|&i| c.r.per_label[i].errors).sum()
    };
    let err_pct = errors as f64 * 100.0 / n.max(1) as f64;
    let p99 = d.quantile(0.99).unwrap_or(0.0);
    let err_max = (err_pct * 3.0 + 5.0).min(100.0).max(cfg.error_rate_pct * 1.5);
    let p99_max = (p99 * 1.5).max(cfg.p99_ms * 1.5);
    Built::new(json!({"series": [
        gauge("APDEX", apdex, 1.0, "17%", json!([[0.70, RED], [0.85, YELLOW], [1.0, GREEN]]), "{value}"),
        gauge("Error rate (%)", err_pct, err_max,
              "50%", json!([[(cfg.error_rate_pct / err_max).min(1.0), GREEN], [1.0, RED]]), "{value}%"),
        gauge("p99 (ms)", p99, p99_max,
              "83%", json!([[(cfg.p99_ms / p99_max).min(1.0), GREEN], [1.0, RED]]), "{value} ms"),
    ]}))
    .height(300)
}

pub(super) fn apdex(c: &Ctx) -> Built {
    let t_ms = c.a.config.apdex_t * 1000.0;
    let mut rows: Vec<(String, f64, u64)> = Vec::new();
    for &id in &c.sel {
        let d = c.dist(&[id]);
        if d.is_empty() {
            continue;
        }
        let (n, score) = apdex_of(&d, t_ms);
        rows.push((c.r.labels[id].clone(), score, n));
    }
    if rows.is_empty() {
        return Built::empty("No samples in the selected range.");
    }
    let total = rows.len();
    rows.sort_by(|a, b| a.1.total_cmp(&b.1).then(b.2.cmp(&a.2)));
    rows.truncate(MAX_BARS);
    let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    let data: Vec<Value> = rows
        .iter()
        .map(|r| json!({"value": rnd(r.1, 3), "itemStyle": {"color": apdex_color(r.1)}}))
        .collect();
    let marks = json!({"silent": true, "symbol": "none", "lineStyle": {"type": "dashed"}, "data": [
        {"xAxis": 0.85, "label": {"formatter": "Excellent (0.85)"}, "lineStyle": {"color": GREEN}},
        {"xAxis": 0.70, "label": {"formatter": "Fair (0.70)"}, "lineStyle": {"color": YELLOW}},
    ]});
    let height = (90 + rows.len() * 28).max(240) as u32;
    let mut b = Built::new(json!({
        "yAxis": {"type": "category", "data": names, "inverse": true},
        "xAxis": {"type": "value", "name": "APDEX", "min": 0, "max": 1.1},
        "series": [{"name": "APDEX", "type": "bar", "data": data,
                    "label": {"show": true, "position": "right"}, "markLine": marks}],
    }))
    .height(height);
    let mut note =
        format!("T = {:.3} s (tolerating up to {:.3} s).", c.a.config.apdex_t, 4.0 * c.a.config.apdex_t);
    if total > MAX_BARS {
        note.push_str(&format!(" Showing the {MAX_BARS} lowest of {total} labels."));
    }
    b = b.note(note);
    b
}

pub(super) fn slowest(c: &Ctx) -> Built {
    let rows: Vec<Value> =
        c.r.slowest
            .iter()
            .filter(|s| {
                s.ts_ms >= c.from && s.ts_ms < c.to && (!c.filtered || c.sel.contains(&(s.label as usize)))
            })
            .map(|s| {
                let url = if s.url.chars().count() > URL_MAX {
                    format!("{}…", s.url.chars().take(URL_MAX).collect::<String>())
                } else {
                    s.url.clone()
                };
                json!([fmt_ts(s.ts_ms), c.r.labels[s.label as usize], s.elapsed, c.r.code(s.code), url])
            })
            .collect();
    if rows.is_empty() {
        return Built::empty("No slow requests recorded for this selection.");
    }
    Built::table(json!({
        "columns": ["Timestamp", "Label", "Elapsed (ms)", "Response code", "URL"],
        "numeric": [2],
        "rows": rows,
    }))
}

pub(super) fn sunburst(c: &Ctx) -> Built {
    use std::collections::BTreeMap;
    let mut by_code: BTreeMap<u32, Vec<(usize, u64)>> = BTreeMap::new();
    for &(code, label, n) in &c.r.err_pairs {
        if c.sel.contains(&(label as usize)) {
            by_code.entry(code).or_default().push((label as usize, n));
        }
    }
    if by_code.is_empty() {
        return Built::empty("No errors in the dataset.").no_range();
    }
    let data: Vec<Value> = by_code
        .into_iter()
        .map(|(code, labels)| {
            let children: Vec<Value> =
                labels.into_iter().map(|(l, n)| json!({"name": c.r.labels[l], "value": n})).collect();
            json!({"name": c.r.code(code), "children": children})
        })
        .collect();
    Built::new(json!({
        "series": [{"type": "sunburst", "radius": ["12%", "88%"], "data": data, "sort": "desc",
                    "label": {"rotate": "radial", "minAngle": 8},
                    "emphasis": {"focus": "ancestor"}}],
    }))
    .no_range()
    .height(460)
}
