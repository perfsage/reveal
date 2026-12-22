//! `reveal analyze`: ingest, gate, compare with a baseline, upload to a Reveal hub.

use crate::context::{self, Config, HEAD_BYTES};
use crate::gate::{self, Baseline, Gate};
use crate::hub::{self, Hub};
use crate::run_args::RunArgs;
use crate::Outcome;
use clap::Args;
use reveal_engine::analysis::{analyze, Analysis, SloConfig};
use reveal_engine::bundle;
use reveal_engine::compare::{compare, Comparison};
use reveal_engine::ingest::{auto_decode, ingest_path, ingest_reader, IngestOptions, Progress};
use reveal_engine::model::FormatKind;
use reveal_engine::run::RunMetadata;
use reveal_engine::slo;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

const DEFAULT_TOKEN_ENV: &str = "REVEAL_TOKEN";

#[derive(Args)]
pub struct AnalyzeArgs {
    /// Input file or `-`.
    input: String,
    /// Bundle output path.
    #[arg(long, short, default_value = "report.rvl")]
    out: PathBuf,
    /// Force an input format instead of auto-detecting.
    #[arg(long)]
    format: Option<String>,
    /// Worker threads (default: all cores).
    #[arg(long)]
    threads: Option<usize>,
    /// Print the full analysis as JSON on stdout.
    #[arg(long)]
    json: bool,
    /// p90 objective in ms (used when perfsage.yaml defines no SLOs).
    #[arg(long, default_value_t = 1000.0)]
    p90_ms: f64,
    /// p99 objective in ms (used when perfsage.yaml defines no SLOs).
    #[arg(long, default_value_t = 3000.0)]
    p99_ms: f64,
    /// Error-rate objective in percent (used when perfsage.yaml defines no SLOs).
    #[arg(long, default_value_t = 1.0)]
    error_rate_pct: f64,
    /// Apdex threshold T in seconds.
    #[arg(long, default_value_t = 0.5)]
    apdex_t: f64,
    /// Exit with status 2 when any objective is breached (for CI).
    #[arg(long)]
    fail_on_breach: bool,
    /// Write SLO results as JUnit XML.
    #[arg(long)]
    junit: Option<PathBuf>,
    /// Write a Markdown summary (verdict, SLOs, baseline comparison) for CI job pages and PR comments.
    #[arg(long)]
    markdown: Option<PathBuf>,
    /// Project file (default: ./perfsage.yaml when it exists).
    #[arg(long)]
    config: Option<PathBuf>,
    /// Ignore ./perfsage.yaml.
    #[arg(long)]
    no_config: bool,
    /// Upload the results to the Reveal server named by --reveal-url or integrations.reveal.url.
    #[arg(long)]
    upload: bool,
    /// Reveal server to upload to (implies --upload). The token is read from REVEAL_TOKEN,
    /// or the variable named by integrations.reveal.token_env.
    #[arg(long)]
    reveal_url: Option<String>,
    /// Report name on the server (default: project · scenario · release).
    #[arg(long)]
    name: Option<String>,
    /// Report bundle of an earlier run to compare with (default with --upload: the last passing
    /// run of the same project, scenario and environment on the server).
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Exit with status 3 when an overall metric regressed against the baseline.
    #[arg(long)]
    fail_on_regression: bool,
    #[command(flatten)]
    run: Box<RunArgs>,
}

/// `--json` output: the analysis plus the run metadata, the gate, the baseline and the upload.
#[derive(Serialize)]
struct JsonReport<'a> {
    #[serde(flatten)]
    analysis: &'a Analysis,
    run: &'a RunMetadata,
    gate: &'a Gate,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline: Option<&'a Baseline>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upload: Option<&'a Value>,
}

/// Reads the decoded start of stdin for an ingest header and puts the bytes back in front.
fn stdin_with_head() -> Result<(Box<dyn Read + Send>, Vec<u8>), String> {
    let mut raw = Vec::with_capacity(HEAD_BYTES);
    std::io::stdin()
        .lock()
        .take(HEAD_BYTES as u64)
        .read_to_end(&mut raw)
        .map_err(|e| format!("reading the start of stdin: {e}"))?;
    let mut decoded = Vec::with_capacity(HEAD_BYTES);
    if let Ok(mut reader) = auto_decode(Box::new(Cursor::new(raw.clone()))) {
        let mut buf = [0u8; 8192];
        // A compressed head ends mid-stream; keep what decoded before that.
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || decoded.len() >= HEAD_BYTES {
                break;
            }
            decoded.extend_from_slice(&buf[..n]);
        }
    }
    Ok((Box::new(Cursor::new(raw).chain(std::io::stdin())), decoded))
}

fn local_baseline(path: &Path, config: &SloConfig, analysis: &Analysis) -> Result<Baseline, String> {
    let report = bundle::load(path).map_err(|e| format!("baseline {}: {e}", path.display()))?;
    let base = analyze(&report, config);
    Ok(Baseline {
        source: "file",
        name: path.display().to_string(),
        release: None,
        report_url: None,
        compare_url: None,
        comparison: compare(&base, analysis),
    })
}

fn hub_baseline(hub: &Hub, report_id: &str, answer: &Value) -> Result<Option<Baseline>, String> {
    let b = &answer["baseline"];
    let Some(id) = b["id"].as_str() else { return Ok(None) };
    let comparison: Comparison = serde_json::from_value(answer["comparison"].clone())
        .map_err(|e| format!("reading the baseline comparison from {}: {e}", hub.base()))?;
    Ok(Some(Baseline {
        source: "hub",
        name: b["name"].as_str().unwrap_or(id).to_string(),
        release: b["release_version"].as_str().map(str::to_string),
        report_url: Some(hub.report_url(id)),
        compare_url: Some(hub.compare_url(id, report_id)),
        comparison,
    }))
}

fn upload_name(explicit: Option<&str>, m: &RunMetadata, path: &Path) -> String {
    if let Some(n) = explicit.map(str::trim).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    let parts: Vec<&str> =
        [&m.project, &m.scenario, &m.release_version].into_iter().flatten().map(String::as_str).collect();
    if parts.is_empty() {
        path.file_name().map_or_else(|| "results".into(), |n| n.to_string_lossy().into_owned())
    } else {
        parts.join(" · ")
    }
}

impl AnalyzeArgs {
    /// Where to upload: `--reveal-url`, else `integrations.reveal.url` when `--upload` is given.
    fn hub(&self, config: Option<&Config>) -> Result<Option<Hub>, String> {
        let integration = config.and_then(|c| c.file.reveal.as_ref());
        let url = match (&self.reveal_url, self.upload) {
            (Some(u), _) => u.clone(),
            (None, true) => integration.map(|r| r.url.clone()).ok_or(
                "--upload needs a server: pass --reveal-url URL or set integrations.reveal.url in perfsage.yaml",
            )?,
            (None, false) => return Ok(None),
        };
        let token_env = integration.and_then(|r| r.token_env.as_deref()).unwrap_or(DEFAULT_TOKEN_ENV);
        Hub::new(&url, token_env).map(Some)
    }

    pub fn run(self) -> Result<Outcome, String> {
        let config = context::load_config(self.config.as_deref(), self.no_config)?;
        let hub = self.hub(config.as_ref())?;
        if self.fail_on_regression && self.baseline.is_none() && hub.is_none() {
            return Err(
                "--fail-on-regression needs something to compare with: pass --baseline FILE, or upload with \
                        --reveal-url URL (or --upload) so the server picks the baseline"
                    .into(),
            );
        }
        let stdin = self.input == "-";
        if hub.is_some() && stdin {
            return Err("uploading needs a results file; stdin cannot be uploaded".into());
        }
        let (reader, head) = if stdin {
            let (r, h) = stdin_with_head()?;
            (Some(r), h)
        } else {
            (None, context::read_head(Path::new(&self.input))?)
        };
        let source = if stdin { "stdin".to_string() } else { self.input.clone() };
        let header = context::header_context(&head, &source)?;
        let mut run = context::resolve(&self.run, config.as_ref(), header.as_deref())?;
        if hub.is_some() {
            if run.project.is_none() {
                return Err(
                    "uploading needs a project: pass --project or set project in perfsage.yaml".into()
                );
            }
            if run.run_id.is_none() {
                run.set("run_id", &hub::ulid()?, "derived").map_err(|e| e.to_string())?;
            }
        }

        let forced = match &self.format {
            Some(f) => Some(FormatKind::parse(f).ok_or_else(|| format!("unknown format {f:?}"))?),
            None => None,
        };
        let mut opts = IngestOptions { forced, ..Default::default() };
        if let Some(t) = self.threads {
            opts.threads = t.max(1);
        }
        let started = std::time::Instant::now();
        let last = std::sync::atomic::AtomicU64::new(0);
        let progress = |p: Progress| {
            let now = p.elapsed_secs as u64;
            if last.swap(now, std::sync::atomic::Ordering::Relaxed) != now {
                let mbs = p.bytes as f64 / 1e6 / p.elapsed_secs.max(1e-3);
                eprintln!("  {:>8.1} MB read, {:>12} rows, {:>8.0} MB/s", p.bytes as f64 / 1e6, p.rows, mbs);
            }
        };
        let output = match reader {
            Some(r) => {
                opts.source_name = "stdin".into();
                ingest_reader(r, opts, &progress)
            }
            None => ingest_path(Path::new(&self.input), opts, &progress),
        }
        .map_err(|e| e.to_string())?;
        let ingest_secs = started.elapsed().as_secs_f64();
        for w in &output.warnings {
            eprintln!("warning: {}", gate::one_line(w));
        }
        let r = &output.report;
        let size = bundle::save(r, &self.out).map_err(|e| e.to_string())?;
        eprintln!(
            "{}: {} rows ({} rejected), {} labels in {:.2}s ({:.0} MB/s); bundle {:.2} MB -> {}",
            r.meta.format.display(),
            r.totals.rows,
            r.meta.rejected,
            r.labels.len(),
            ingest_secs,
            r.meta.size_bytes as f64 / 1e6 / ingest_secs.max(1e-3),
            size as f64 / 1e6,
            self.out.display()
        );
        let slo_config = SloConfig {
            p90_ms: self.p90_ms,
            p99_ms: self.p99_ms,
            error_rate_pct: self.error_rate_pct,
            apdex_t: self.apdex_t,
        };
        let analysis = analyze(r, &slo_config);
        let gate = match config.as_ref().filter(|c| !c.file.slos.is_empty()) {
            Some(c) => Gate::from_slos(
                slo::evaluate(r, &analysis.window, &c.file.slos, self.apdex_t),
                c.file.slo_ref.clone(),
            ),
            None => Gate::from_flags(&analysis),
        };

        let mut baseline = match &self.baseline {
            Some(path) => Some(local_baseline(path, &slo_config, &analysis)?),
            None => None,
        };
        let mut upload: Option<Value> = None;
        let mut report_url: Option<String> = None;
        if let Some(hub) = &hub {
            let path = Path::new(&self.input);
            let doc = context::run_context(&run, config.as_ref(), r)?;
            let gate_doc = serde_json::to_value(&gate).map_err(|e| format!("serialising the gate: {e}"))?;
            let name = upload_name(self.name.as_deref(), &run, path);
            eprintln!("uploading {} to {} as {name:?}", path.display(), hub.base());
            let up = hub.upload(path, &name, &doc, &gate_doc)?;
            hub.wait(&up.job_id)?;
            let url = hub.report_url(&up.report_id);
            eprintln!("report: {url}");
            let looked_up = hub
                .baseline(&up.report_id)
                .and_then(|answer| hub_baseline(hub, &up.report_id, &answer).map(|found| (answer, found)));
            let (answer, found) = match looked_up {
                Ok(pair) => pair,
                Err(e) => {
                    eprintln!("warning: continuing without a baseline: {}", gate::one_line(&e));
                    (json!({ "baseline": null, "reason": format!("the baseline lookup failed: {e}") }), None)
                }
            };
            match &found {
                Some(b) => {
                    eprintln!(
                        "baseline: {} ({})",
                        gate::one_line(&b.name),
                        b.report_url.as_deref().unwrap_or_default()
                    )
                }
                None => {
                    eprintln!(
                        "baseline: none; {}",
                        gate::one_line(answer["reason"].as_str().unwrap_or("no reason given"))
                    )
                }
            }
            upload = Some(json!({
                "report_id": up.report_id,
                "report_url": url,
                "baseline": answer["baseline"],
                "baseline_reason": answer["reason"],
            }));
            report_url = Some(url);
            if baseline.is_none() {
                baseline = found;
            }
        }

        if self.json {
            let text = serde_json::to_string_pretty(&JsonReport {
                analysis: &analysis,
                run: &run,
                gate: &gate,
                baseline: baseline.as_ref(),
                upload: upload.as_ref(),
            })
            .map_err(|e| format!("serialising analysis to JSON: {e}"))?;
            println!("{text}");
        }
        if let Some(path) = &self.junit {
            std::fs::write(path, gate::junit(&gate, &analysis, &r.meta.source_name))
                .map_err(|e| format!("writing JUnit report {}: {e}", path.display()))?;
        }
        if let Some(path) = &self.markdown {
            let md = gate::markdown(
                &gate,
                &analysis,
                &run,
                &r.meta.source_name,
                baseline.as_ref(),
                report_url.as_deref(),
            );
            std::fs::write(path, md)
                .map_err(|e| format!("writing Markdown summary {}: {e}", path.display()))?;
        }

        if !gate.passed {
            let what = match &config {
                Some(c) if gate.source == "perfsage.yaml" => format!(
                    "SLO breached ({} of {} in {})",
                    gate.slos.iter().filter(|s| !s.passed).count(),
                    gate.slos.len(),
                    c.path.display()
                ),
                _ => format!(
                    "SLO breached: {} of {} labels outside p90 <= {} ms, p99 <= {} ms, errors <= {}%",
                    analysis.slo.iter().filter(|s| !s.overall_compliant).count(),
                    analysis.slo.len(),
                    self.p90_ms,
                    self.p99_ms,
                    self.error_rate_pct
                ),
            };
            eprintln!("{what}");
            if gate.source == "perfsage.yaml" {
                for b in &gate.breaches {
                    eprintln!("  {}", gate::one_line(b));
                }
            }
        }
        if let Some(b) = baseline.as_ref().filter(|b| b.regressed()) {
            eprintln!(
                "regressed against baseline {}: {}",
                gate::one_line(&b.name),
                gate::one_line(&b.regressions())
            );
        }
        if self.fail_on_breach && !gate.passed {
            return Ok(Outcome::SloBreached);
        }
        if self.fail_on_regression && baseline.as_ref().is_some_and(Baseline::regressed) {
            return Ok(Outcome::Regressed);
        }
        Ok(Outcome::Done)
    }
}
