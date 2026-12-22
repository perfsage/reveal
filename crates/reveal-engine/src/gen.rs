//! Deterministic synthetic load-test output in every supported format.
//!
//! Rows are a pure function of `(seed, row index)`, so blocks are generated
//! in parallel and written in order. The scenario ramps threads up, holds a
//! steady state, saturates (latency knee) when load approaches capacity,
//! injects an error burst and a cold-start penalty, so every chart has
//! something to show.

use crate::model::FormatKind;
use crate::timeutil::push_iso_ms;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const BLOCK_ROWS: u64 = 20_000;

#[derive(Debug, Clone)]
pub struct GenSpec {
    pub format: FormatKind,
    pub rows: u64,
    pub seed: u64,
    pub labels: usize,
    pub rps: f64,
    pub max_threads: u32,
    pub base_ts_ms: i64,
}

impl GenSpec {
    pub fn new(format: FormatKind, rows: u64) -> Self {
        GenSpec {
            format,
            rows,
            seed: 42,
            labels: 12,
            rps: 500.0,
            max_threads: 200,
            base_ts_ms: 1_700_000_000_000,
        }
    }
}

/// Stop condition for [`write_to`].
#[derive(Debug, Clone, Copy)]
pub enum Limit {
    Rows(u64),
    Bytes(u64),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GenStats {
    pub rows: u64,
    pub bytes: u64,
}

struct Rng(u64);

impl Rng {
    fn for_row(seed: u64, i: u64) -> Rng {
        Rng(seed ^ i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        let u1 = self.unit().max(1e-12);
        let u2 = self.unit();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

const RESOURCES: [&str; 12] = [
    "GET /api/users",
    "GET /api/products",
    "POST /api/orders",
    "GET /api/cart",
    "POST /api/login",
    "GET /api/search",
    "PUT /api/profile",
    "GET /api/recommendations",
    "POST /api/checkout",
    "GET /api/inventory",
    "DELETE /api/cart/item",
    "GET /health",
];

struct Row {
    ts_ms: i64,
    elapsed: i64,
    label: String,
    method: &'static str,
    path: String,
    code: &'static str,
    ok: bool,
    bytes: i64,
    sent: i64,
    threads: i64,
    latency: i64,
    connect: i64,
    thread_no: u32,
}

fn label_name(spec: &GenSpec, l: usize) -> String {
    let base = RESOURCES[l % RESOURCES.len()];
    let round = l / RESOURCES.len();
    let mut name = if round == 0 { base.to_string() } else { format!("{base}/v{round}") };
    if l == 5 {
        name.push_str("?q=a,b");
    }
    let _ = spec;
    name
}

fn make_row(spec: &GenSpec, i: u64) -> Row {
    let mut r = Rng::for_row(spec.seed, i);
    let total_s = spec.rows as f64 / spec.rps;
    let t_s = i as f64 / spec.rps;
    let phase = if total_s > 0.0 { t_s / total_s } else { 0.0 };
    let ts_ms = spec.base_ts_ms + (t_s * 1000.0) as i64 + (r.next() % 2) as i64;

    let max_t = f64::from(spec.max_threads);
    let threads = if phase < 0.10 {
        (max_t * phase / 0.10).max(1.0)
    } else if phase > 0.97 {
        (max_t * (1.0 - phase) / 0.03).max(1.0)
    } else {
        max_t
    };
    // Capacity saturates around 85% of the thread ceiling, producing a knee
    // only during the final steady-state stretch (phase 0.70..0.90).
    let pressure = if (0.70..0.90).contains(&phase) { (phase - 0.70) / 0.20 } else { 0.0 };
    let mult = 1.0 + 8.0 * pressure * pressure;

    let u = r.unit();
    let l = ((u * u) * spec.labels as f64) as usize % spec.labels.max(1);
    let label = label_name(spec, l);
    let (method, path) = label.split_once(' ').unwrap_or(("GET", label.as_str()));
    let method: &'static str = match method {
        "POST" => "POST",
        "PUT" => "PUT",
        "DELETE" => "DELETE",
        _ => "GET",
    };
    let path = path.to_string();

    let median = 15.0 + 25.0 * ((l * 37) % 23) as f64;
    let mut elapsed = median * mult * (0.35 * r.normal()).exp();
    if r.unit() < 0.01 {
        elapsed *= 5.0 + 10.0 * r.unit();
    }
    if t_s < 30.0 {
        elapsed *= 2.0;
    }

    let mut p_err = 0.003 + 0.03 * pressure;
    if (0.60..0.62).contains(&phase) {
        p_err = 0.25;
    }
    if t_s < 30.0 {
        p_err += 0.02;
    }
    let failed = r.unit() < p_err;
    let (code, ok): (&'static str, bool) = if failed {
        let pick = r.unit();
        elapsed = if pick > 0.85 { elapsed.max(5000.0) } else { elapsed };
        if pick < 0.50 {
            ("500", false)
        } else if pick < 0.75 {
            ("503", false)
        } else if pick < 0.85 {
            ("404", false)
        } else {
            ("Non HTTP response code: java.net.SocketTimeoutException", false)
        }
    } else if method == "POST" {
        ("201", true)
    } else {
        ("200", true)
    };
    let elapsed = elapsed.round().max(1.0) as i64;
    let connect = if r.unit() < 0.02 { 5 + (r.next() % 36) as i64 } else { 0 };
    let latency = ((elapsed as f64) * (0.55 + 0.3 * r.unit())).round() as i64;
    let bytes = 200 + (r.next() % 20_000) as i64;
    let sent = if method == "GET" { 120 } else { 600 };

    Row {
        ts_ms,
        elapsed,
        label,
        method,
        path,
        code,
        ok,
        bytes,
        sent,
        threads: threads as i64,
        latency: latency.min(elapsed),
        connect,
        thread_no: (r.next() % spec.max_threads.max(1) as u64) as u32,
    }
}

fn push_i(out: &mut Vec<u8>, v: i64) {
    out.extend_from_slice(itoa::Buffer::new().format(v).as_bytes());
}

fn push_csv_text(out: &mut Vec<u8>, s: &str) {
    if s.bytes().any(|b| matches!(b, b',' | b'"' | b'\n')) {
        out.push(b'"');
        for b in s.bytes() {
            if b == b'"' {
                out.push(b'"');
            }
            out.push(b);
        }
        out.push(b'"');
    } else {
        out.extend_from_slice(s.as_bytes());
    }
}

fn push_xml_attr(out: &mut Vec<u8>, s: &str) {
    for b in s.bytes() {
        match b {
            b'&' => out.extend_from_slice(b"&amp;"),
            b'<' => out.extend_from_slice(b"&lt;"),
            b'"' => out.extend_from_slice(b"&quot;"),
            _ => out.push(b),
        }
    }
}

fn push_f3(out: &mut Vec<u8>, v: f64) {
    let scaled = (v * 1000.0).round() as i64;
    push_i(out, scaled / 1000);
    out.push(b'.');
    let frac = (scaled % 1000).abs();
    if frac < 100 {
        out.push(b'0');
    }
    if frac < 10 {
        out.push(b'0');
    }
    push_i(out, frac);
}

pub fn header(spec: &GenSpec) -> Vec<u8> {
    match spec.format {
        FormatKind::JmeterCsv => b"timeStamp,elapsed,label,responseCode,responseMessage,threadName,dataType,success,failureMessage,bytes,sentBytes,grpThreads,allThreads,URL,Latency,IdleTime,Connect\n".to_vec(),
        FormatKind::JmeterXml => b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testResults version=\"1.2\">\n".to_vec(),
        FormatKind::K6Json => b"{\"type\":\"Metric\",\"data\":{\"name\":\"http_req_duration\",\"type\":\"trend\",\"contains\":\"time\",\"thresholds\":[],\"submetrics\":null},\"metric\":\"http_req_duration\"}\n".to_vec(),
        FormatKind::K6Csv => b"metric_name,timestamp,metric_value,check,error,error_code,expected_response,group,method,name,proto,scenario,service,status,subproto,tls_version,url,extra_tags,metadata\n".to_vec(),
        FormatKind::LocustRequests => b"timestamp,method,name,response_time,response_length,success,exception,user_count\n".to_vec(),
        FormatKind::LocustStatsHistory => b"Timestamp,User Count,Type,Name,Requests/s,Failures/s,50%,66%,75%,80%,90%,95%,98%,99%,99.9%,99.99%,100%,Total Request Count,Total Failure Count,Total Median Response Time,Total Average Response Time,Total Min Response Time,Total Max Response Time,Total Average Content Size\n".to_vec(),
        FormatKind::GatlingLog => format!("RUN\tloadtest\tloadtest\t{}\t \t3.9.5\n", spec.base_ts_ms).into_bytes(),
        FormatKind::GenericCsv => b"time,endpoint,duration_ms,ok,status,size\n".to_vec(),
        FormatKind::PerfsageIngest => b"{\"schema\":\"perfsage.ingest/0\"}\n".to_vec(),
    }
}

pub fn footer(spec: &GenSpec) -> Vec<u8> {
    match spec.format {
        FormatKind::JmeterXml => b"</testResults>\n".to_vec(),
        _ => Vec::new(),
    }
}

fn write_row(spec: &GenSpec, i: u64, out: &mut Vec<u8>) {
    let r = make_row(spec, i);
    match spec.format {
        FormatKind::JmeterCsv => {
            push_i(out, r.ts_ms);
            out.push(b',');
            push_i(out, r.elapsed);
            out.push(b',');
            push_csv_text(out, &r.label);
            out.push(b',');
            push_csv_text(out, r.code);
            out.extend_from_slice(if r.ok { b",OK,Thread Group 1-" } else { b",Error,Thread Group 1-" });
            push_i(out, i64::from(r.thread_no));
            out.extend_from_slice(b",text,");
            out.extend_from_slice(if r.ok { b"true," } else { b"false," });
            if !r.ok {
                out.extend_from_slice(b"Test failed: code expected 200");
            }
            out.push(b',');
            push_i(out, r.bytes);
            out.push(b',');
            push_i(out, r.sent);
            out.push(b',');
            push_i(out, r.threads);
            out.push(b',');
            push_i(out, r.threads);
            out.push(b',');
            push_csv_text(out, &format!("https://shop.example.com{}", r.path));
            out.push(b',');
            push_i(out, r.latency);
            out.extend_from_slice(b",0,");
            push_i(out, r.connect);
            out.push(b'\n');
        }
        FormatKind::JmeterXml => {
            out.extend_from_slice(b"<httpSample t=\"");
            push_i(out, r.elapsed);
            out.extend_from_slice(b"\" lt=\"");
            push_i(out, r.latency);
            out.extend_from_slice(b"\" ts=\"");
            push_i(out, r.ts_ms);
            out.extend_from_slice(if r.ok { b"\" s=\"true\" lb=\"" } else { b"\" s=\"false\" lb=\"" });
            push_xml_attr(out, &r.label);
            out.extend_from_slice(b"\" rc=\"");
            push_xml_attr(out, r.code);
            out.extend_from_slice(b"\" rm=\"x\" tn=\"Thread Group 1-");
            push_i(out, i64::from(r.thread_no));
            out.extend_from_slice(b"\" dt=\"text\" by=\"");
            push_i(out, r.bytes);
            out.extend_from_slice(b"\" sby=\"");
            push_i(out, r.sent);
            out.extend_from_slice(b"\" ng=\"");
            push_i(out, r.threads);
            out.extend_from_slice(b"\" na=\"");
            push_i(out, r.threads);
            out.extend_from_slice(b"\" ct=\"");
            push_i(out, r.connect);
            out.extend_from_slice(b"\" it=\"0\"><java.net.URL>https://shop.example.com");
            push_xml_attr(out, &r.path);
            out.extend_from_slice(b"</java.net.URL></httpSample>\n");
        }
        FormatKind::K6Json => {
            let end = r.ts_ms + r.elapsed;
            if i.is_multiple_of(1000) {
                out.extend_from_slice(b"{\"type\":\"Point\",\"metric\":\"vus\",\"data\":{\"time\":\"");
                push_iso_ms(out, end);
                out.extend_from_slice(b"\",\"value\":");
                push_i(out, r.threads);
                out.extend_from_slice(b",\"tags\":null}}\n");
            }
            let lines: [(&str, f64); 6] = [
                ("http_reqs", 1.0),
                ("http_req_duration", r.elapsed as f64),
                ("http_req_waiting", r.latency as f64),
                ("http_req_connecting", r.connect as f64),
                ("data_sent", r.sent as f64),
                ("data_received", r.bytes as f64),
            ];
            let tags = |out: &mut Vec<u8>| {
                out.extend_from_slice(b",\"tags\":{\"expected_response\":\"");
                out.extend_from_slice(if r.ok { b"true" } else { b"false" });
                out.extend_from_slice(b"\",\"method\":\"");
                out.extend_from_slice(r.method.as_bytes());
                out.extend_from_slice(b"\",\"name\":\"");
                push_xml_attr_json(out, &r.label);
                out.extend_from_slice(b"\",\"scenario\":\"default\",\"status\":\"");
                out.extend_from_slice(if r.code.starts_with("Non") { b"0" } else { r.code.as_bytes() });
                out.extend_from_slice(b"\",\"url\":\"https://shop.example.com");
                push_xml_attr_json(out, &r.path);
                out.extend_from_slice(b"\"}}}\n");
            };
            for (metric, value) in lines {
                out.extend_from_slice(b"{\"type\":\"Point\",\"metric\":\"");
                out.extend_from_slice(metric.as_bytes());
                out.extend_from_slice(b"\",\"data\":{\"time\":\"");
                push_iso_ms(out, end);
                out.extend_from_slice(b"\",\"value\":");
                push_f3(out, value);
                tags(out);
            }
            out.extend_from_slice(
                b"{\"type\":\"Point\",\"metric\":\"http_req_failed\",\"data\":{\"time\":\"",
            );
            push_iso_ms(out, end);
            out.extend_from_slice(if r.ok { b"\",\"value\":0" } else { b"\",\"value\":1" });
            tags(out);
        }
        FormatKind::K6Csv => {
            let end_s = (r.ts_ms + r.elapsed) / 1000;
            let metrics: [(&str, f64); 7] = [
                ("http_reqs", 1.0),
                ("http_req_duration", r.elapsed as f64),
                ("http_req_waiting", r.latency as f64),
                ("http_req_connecting", r.connect as f64),
                ("data_sent", r.sent as f64),
                ("data_received", r.bytes as f64),
                ("http_req_failed", if r.ok { 0.0 } else { 1.0 }),
            ];
            for (metric, value) in metrics {
                out.extend_from_slice(metric.as_bytes());
                out.push(b',');
                push_i(out, end_s);
                out.push(b',');
                push_f3(out, value);
                out.extend_from_slice(b",,,,");
                out.extend_from_slice(if r.ok { b"true" } else { b"false" });
                out.extend_from_slice(b",,");
                out.extend_from_slice(r.method.as_bytes());
                out.push(b',');
                push_csv_text(out, &r.label);
                out.extend_from_slice(b",HTTP/1.1,default,,");
                out.extend_from_slice(if r.code.starts_with("Non") { b"0" } else { r.code.as_bytes() });
                out.extend_from_slice(b",,,");
                push_csv_text(out, &format!("https://shop.example.com{}", r.path));
                out.extend_from_slice(b",,\n");
            }
        }
        FormatKind::LocustRequests => {
            push_f3(out, r.ts_ms as f64 / 1000.0);
            out.push(b',');
            out.extend_from_slice(r.method.as_bytes());
            out.push(b',');
            push_csv_text(out, &r.path);
            out.push(b',');
            push_f3(out, r.elapsed as f64);
            out.push(b',');
            push_i(out, r.bytes);
            out.extend_from_slice(if r.ok { b",True,," } else { b",False,HTTPError('500')," });
            push_i(out, r.threads);
            out.push(b'\n');
        }
        FormatKind::GatlingLog => {
            out.extend_from_slice(b"REQUEST\tloadtest\t");
            push_i(out, i64::from(r.thread_no));
            out.extend_from_slice(b"\t\t");
            out.extend_from_slice(r.label.as_bytes());
            out.push(b'\t');
            push_i(out, r.ts_ms);
            out.push(b'\t');
            push_i(out, r.ts_ms + r.elapsed);
            out.extend_from_slice(if r.ok {
                b"\tOK\t \n"
            } else {
                b"\tKO\tstatus.find.in(200,304), found 500\n"
            });
        }
        FormatKind::GenericCsv => {
            push_iso_ms(out, r.ts_ms);
            out.pop();
            out.push(b'Z');
            out.push(b',');
            push_csv_text(out, &r.label);
            out.push(b',');
            push_i(out, r.elapsed);
            out.extend_from_slice(if r.ok { b",true," } else { b",false," });
            push_csv_text(out, r.code);
            out.push(b',');
            push_i(out, r.bytes);
            out.push(b'\n');
        }
        FormatKind::PerfsageIngest => {
            out.extend_from_slice(b"{\"t\":");
            push_i(out, r.ts_ms);
            out.extend_from_slice(b",\"e\":");
            push_i(out, r.elapsed);
            out.extend_from_slice(b",\"l\":\"");
            push_xml_attr_json(out, &r.label);
            out.extend_from_slice(if r.ok { b"\",\"s\":true,\"c\":\"" } else { b"\",\"s\":false,\"c\":\"" });
            push_xml_attr_json(out, r.code);
            out.extend_from_slice(b"\",\"b\":");
            push_i(out, r.bytes);
            out.extend_from_slice(b",\"sb\":");
            push_i(out, r.sent);
            out.extend_from_slice(b",\"u\":");
            push_i(out, r.threads);
            out.extend_from_slice(b",\"tid\":\"vu-");
            push_i(out, i64::from(r.thread_no));
            out.extend_from_slice(b"\",\"lat\":");
            push_i(out, r.latency);
            out.extend_from_slice(b",\"con\":");
            push_i(out, r.connect);
            out.extend_from_slice(b"}\n");
        }
        FormatKind::LocustStatsHistory => {}
    }
}

fn push_xml_attr_json(out: &mut Vec<u8>, s: &str) {
    for b in s.bytes() {
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            _ => out.push(b),
        }
    }
}

/// Generates rows `[start, start + n)` into a fresh buffer.
pub fn block(spec: &GenSpec, start: u64, n: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity((n as usize) * 200);
    for i in start..start + n {
        write_row(spec, i, &mut out);
    }
    out
}

/// Locust history is cumulative per endpoint, so it is generated sequentially.
fn locust_history(spec: &GenSpec) -> Vec<u8> {
    let secs = (spec.rows as f64 / spec.rps).ceil() as u64;
    let n_labels = spec.labels.max(1);
    let mut out = Vec::new();
    let mut counts = vec![0u64; n_labels];
    let mut fails = vec![0u64; n_labels];
    for s in 0..secs {
        let first_row = (s as f64 * spec.rps) as u64;
        let last_row = (((s + 1) as f64 * spec.rps) as u64).min(spec.rows);
        let mut per = vec![Vec::<i64>::new(); n_labels];
        let mut users = 0;
        for i in first_row..last_row {
            let r = make_row(spec, i);
            let l = RESOURCES.iter().position(|b| r.label.starts_with(b)).unwrap_or(0).min(n_labels - 1);
            per[l].push(r.elapsed);
            if !r.ok {
                fails[l] += 1;
            }
            users = r.threads;
        }
        for (l, v) in per.iter_mut().enumerate() {
            if v.is_empty() {
                continue;
            }
            v.sort_unstable();
            counts[l] += v.len() as u64;
            let q = |p: f64| v[(((v.len() - 1) as f64) * p).round() as usize];
            let name = label_name(spec, l);
            let (method, path) = name.split_once(' ').unwrap_or(("GET", &name));
            push_i(&mut out, (spec.base_ts_ms / 1000) + s as i64);
            out.push(b',');
            push_i(&mut out, users);
            out.push(b',');
            out.extend_from_slice(method.as_bytes());
            out.push(b',');
            push_csv_text(&mut out, path);
            out.extend_from_slice(b",0,0");
            for p in [0.5, 0.66, 0.75, 0.8, 0.9, 0.95, 0.98, 0.99, 0.999, 0.9999, 1.0] {
                out.push(b',');
                push_i(&mut out, q(p));
            }
            out.push(b',');
            push_i(&mut out, counts[l] as i64);
            out.push(b',');
            push_i(&mut out, fails[l] as i64);
            out.extend_from_slice(b",100,110,1,9000,2048\n");
        }
    }
    out
}

/// Streams generated data to `w` using all cores and returns what was written.
pub fn write_to<W: Write>(spec: &GenSpec, w: &mut W, limit: Limit) -> io::Result<GenStats> {
    let mut spec = spec.clone();
    let head = header(&spec);
    w.write_all(&head)?;
    let mut stats = GenStats { rows: 0, bytes: head.len() as u64 };

    if let Limit::Bytes(target) = limit {
        let probe_rows = 5_000u64.min(BLOCK_ROWS);
        spec.rows = 1_000_000;
        let probe = block(&spec, 0, probe_rows);
        let per_row = (probe.len() as f64 / probe_rows as f64).max(1.0);
        spec.rows = ((target.saturating_sub(head.len() as u64)) as f64 / per_row).max(1.0) as u64;
    } else if let Limit::Rows(r) = limit {
        spec.rows = r;
    }

    if spec.format == FormatKind::LocustStatsHistory {
        let body = locust_history(&spec);
        w.write_all(&body)?;
        stats.rows = spec.rows;
        stats.bytes += body.len() as u64;
        return Ok(stats);
    }

    let total_blocks = spec.rows.div_ceil(BLOCK_ROWS);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    let window = (workers * 3) as u64;
    let next = AtomicU64::new(0);
    let written = AtomicU64::new(0);
    let pending: Mutex<BTreeMap<u64, Vec<u8>>> = Mutex::new(BTreeMap::new());
    let (tx, rx) = crossbeam_channel::unbounded::<u64>();
    let mut io_err: Option<io::Error> = None;

    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (spec, next, written, pending, tx) = (&spec, &next, &written, &pending, tx.clone());
            scope.spawn(move || loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= total_blocks {
                    break;
                }
                while idx >= written.load(Ordering::Relaxed) + window {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let start = idx * BLOCK_ROWS;
                let n = BLOCK_ROWS.min(spec.rows - start);
                let data = block(spec, start, n);
                pending.lock().expect("generator queue poisoned").insert(idx, data);
                if tx.send(idx).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        let mut want = 0u64;
        for _ in rx.iter() {
            loop {
                let item = pending.lock().expect("generator queue poisoned").remove(&want);
                let Some(data) = item else { break };
                if io_err.is_none() {
                    if let Err(e) = w.write_all(&data) {
                        io_err = Some(e);
                        // Unblock workers so the scope can finish.
                        next.store(total_blocks, Ordering::Relaxed);
                        written.store(u64::MAX / 2, Ordering::Relaxed);
                    }
                }
                stats.bytes += data.len() as u64;
                want += 1;
                if io_err.is_none() {
                    written.store(want, Ordering::Relaxed);
                }
            }
        }
    });
    if let Some(e) = io_err {
        return Err(e);
    }
    stats.rows = spec.rows;
    let tail = footer(&spec);
    w.write_all(&tail)?;
    stats.bytes += tail.len() as u64;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{detect, SplitKind};

    fn gen(format: FormatKind, rows: u64) -> Vec<u8> {
        let spec = GenSpec::new(format, rows);
        let mut out = Vec::new();
        write_to(&spec, &mut out, Limit::Rows(rows)).unwrap();
        out
    }

    #[test]
    fn deterministic_and_parallel_output_is_stable() {
        let a = gen(FormatKind::JmeterCsv, 45_000);
        let b = gen(FormatKind::JmeterCsv, 45_000);
        assert_eq!(a, b);
        assert_eq!(a.iter().filter(|&&c| c == b'\n').count(), 45_001);
    }

    #[test]
    fn every_format_is_detected_as_itself() {
        for kind in [
            FormatKind::JmeterCsv,
            FormatKind::JmeterXml,
            FormatKind::K6Json,
            FormatKind::K6Csv,
            FormatKind::LocustRequests,
            FormatKind::LocustStatsHistory,
            FormatKind::GatlingLog,
            FormatKind::GenericCsv,
            FormatKind::PerfsageIngest,
        ] {
            let data = gen(kind, 3_000);
            let d = detect(&data[..data.len().min(65_536)], None, None).unwrap();
            assert_eq!(d.kind, kind, "{kind:?}");
            let _ = SplitKind::Whole;
        }
    }

    #[test]
    fn byte_limit_is_respected_within_tolerance() {
        let spec = GenSpec::new(FormatKind::JmeterCsv, 0);
        let mut out = Vec::new();
        write_to(&spec, &mut out, Limit::Bytes(5_000_000)).unwrap();
        let len = out.len() as f64;
        assert!((len - 5e6).abs() / 5e6 < 0.1, "got {len}");
    }
}
