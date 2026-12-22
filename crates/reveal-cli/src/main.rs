mod gate;
mod run_args;
mod token;

use clap::{Parser, Subcommand};
use reveal_engine::analysis::{analyze, Analysis, SloConfig};
use reveal_engine::bundle;
use reveal_engine::charts::{self, ChartQuery};
use reveal_engine::gen::{write_to, GenSpec, Limit};
use reveal_engine::ingest::{ingest_path, ingest_reader, IngestOptions, Progress};
use reveal_engine::model::FormatKind;
use reveal_engine::run::RunMetadata;
use run_args::RunArgs;
use serde::Serialize;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "reveal", version, about = "PerfSage Reveal: load-test result analysis")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the web server (settings come from the environment / `.env`).
    Serve {
        /// Bind address (overrides HOST).
        #[arg(long)]
        host: Option<String>,
        /// Port (overrides PORT).
        #[arg(long)]
        port: Option<u16>,
        /// Listen beyond this machine without authentication (REVEAL_INSECURE_NO_AUTH).
        #[arg(long)]
        insecure_no_auth: bool,
    },
    /// Manage API tokens (stored in the server's database).
    Token {
        #[command(subcommand)]
        command: token::TokenCommand,
    },
    /// Import 1.x reports (samples.parquet) into the 2.0 bundle format.
    Migrate {
        /// Data directory (default: DATA_DIR or ./data).
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// SQLite database path (default: from DATABASE_URL, else <data-dir>/../data/perfsage.db).
        #[arg(long)]
        database: Option<PathBuf>,
    },
    /// Print chart data from a report bundle as JSON (all charts unless `--id` is given).
    Chart {
        /// Report bundle written by `analyze`.
        bundle: PathBuf,
        /// Chart ids to build (repeatable).
        #[arg(long = "id")]
        ids: Vec<String>,
        /// Restrict to a label (repeatable).
        #[arg(long = "label")]
        labels: Vec<String>,
        /// Range start, epoch milliseconds.
        #[arg(long)]
        from: Option<i64>,
        /// Range end, epoch milliseconds.
        #[arg(long)]
        to: Option<i64>,
        /// Point budget per time series.
        #[arg(long, default_value_t = 1000)]
        max_points: usize,
        /// Print build time and payload size per chart instead of the JSON.
        #[arg(long)]
        stats: bool,
    },
    /// Analyse a result file (or `-` for stdin) and write a report bundle.
    Analyze {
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
        /// p90 objective in ms.
        #[arg(long, default_value_t = 1000.0)]
        p90_ms: f64,
        /// p99 objective in ms.
        #[arg(long, default_value_t = 3000.0)]
        p99_ms: f64,
        /// Error-rate objective in percent.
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
        #[command(flatten)]
        run: Box<RunArgs>,
    },
    /// Generate synthetic load-test output (for demos, tests and benchmarks).
    Gen {
        /// Output format.
        #[arg(long, default_value = "jmeter-csv")]
        format: String,
        /// Number of rows to generate.
        #[arg(long, conflicts_with = "size")]
        rows: Option<u64>,
        /// Approximate output size, e.g. 500MB or 20GB.
        #[arg(long)]
        size: Option<String>,
        /// Output file, or `-` for stdout.
        #[arg(long, short, default_value = "-")]
        out: String,
        #[arg(long, default_value_t = 42)]
        seed: u64,
        #[arg(long, default_value_t = 12)]
        labels: usize,
        /// Requests per second of the simulated test.
        #[arg(long, default_value_t = 500.0)]
        rps: f64,
    },
}

fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_uppercase();
    let (num, mult) = if let Some(n) = t.strip_suffix("GB") {
        (n, 1_000_000_000.0)
    } else if let Some(n) = t.strip_suffix("MB") {
        (n, 1_000_000.0)
    } else if let Some(n) = t.strip_suffix("KB") {
        (n, 1_000.0)
    } else {
        (t.as_str(), 1.0)
    };
    num.trim()
        .parse::<f64>()
        .map(|v| (v * mult) as u64)
        .map_err(|e| format!("invalid size {s:?}: {e}; expected e.g. 500MB or 20GB"))
}

/// `--json` output: the analysis plus the run metadata.
#[derive(Serialize)]
struct JsonReport<'a> {
    #[serde(flatten)]
    analysis: &'a Analysis,
    run: &'a RunMetadata,
}

/// What a finished command asks the process to do.
enum Outcome {
    Done,
    SloBreached,
}

fn run(cli: Cli) -> Result<Outcome, String> {
    match cli.command {
        Command::Serve { host, port, insecure_no_auth } => {
            let mut settings = reveal_app::config::Settings::from_env().map_err(|e| e.to_string())?;
            if let Some(h) = host {
                settings.host = h;
            }
            if let Some(p) = port {
                settings.port = p;
            }
            settings.insecure_no_auth |= insecure_no_auth;
            reveal_app::app::serve_blocking(settings).map(|()| Outcome::Done)
        }
        Command::Token { command } => command.run().map(|()| Outcome::Done),
        Command::Migrate { data_dir, database } => {
            let data_dir = data_dir
                .or_else(|| std::env::var_os("DATA_DIR").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("data"));
            let db_path = match database {
                Some(p) => p,
                None => match std::env::var("DATABASE_URL") {
                    Ok(url) => reveal_app::config::database_path_from_url(&url),
                    Err(_) => data_dir.join("perfsage.db"),
                },
            };
            let summary = reveal_app::app::migrate_blocking(&data_dir, &db_path)?;
            eprintln!(
                "migrated {}, skipped {} (already migrated or no data), failed {}",
                summary.migrated,
                summary.skipped,
                summary.failed.len()
            );
            if summary.failed.is_empty() {
                Ok(Outcome::Done)
            } else {
                Err(format!("{} report(s) failed to migrate", summary.failed.len()))
            }
        }
        Command::Chart { bundle: path, ids, labels, from, to, max_points, stats } => {
            let report = bundle::load(&path).map_err(|e| e.to_string())?;
            let analysis = analyze(&report, &SloConfig::default());
            let query = ChartQuery { from_ms: from, to_ms: to, labels, max_points };
            let ids: Vec<String> =
                if ids.is_empty() { charts::CHARTS.iter().map(|c| c.id.to_string()).collect() } else { ids };
            let mut out: Vec<charts::Chart> = Vec::with_capacity(ids.len());
            let (mut total_ms, mut total_bytes) = (0.0, 0usize);
            for id in &ids {
                let t = std::time::Instant::now();
                let chart = charts::build(&report, &analysis, id, &query).map_err(|e| e.to_string())?;
                let ms = t.elapsed().as_secs_f64() * 1e3;
                let bytes =
                    serde_json::to_vec(&chart).map_err(|e| format!("serialising chart {id}: {e}"))?.len();
                total_ms += ms;
                total_bytes += bytes;
                if stats {
                    eprintln!("{id:<28} {ms:>8.2} ms {bytes:>9} B  {:?}", chart.status);
                }
                out.push(chart);
            }
            if stats {
                eprintln!("{:<28} {total_ms:>8.2} ms {total_bytes:>9} B", "total");
            } else {
                let text = serde_json::to_string(&out).map_err(|e| format!("serialising charts: {e}"))?;
                println!("{text}");
            }
            Ok(Outcome::Done)
        }
        Command::Analyze {
            input,
            out,
            format,
            threads,
            json,
            p90_ms,
            p99_ms,
            error_rate_pct,
            apdex_t,
            fail_on_breach,
            junit,
            run,
        } => {
            let run = run.resolve()?;
            let forced = match format {
                Some(f) => Some(FormatKind::parse(&f).ok_or_else(|| format!("unknown format {f:?}"))?),
                None => None,
            };
            let mut opts = IngestOptions { forced, ..Default::default() };
            if let Some(t) = threads {
                opts.threads = t.max(1);
            }
            let started = std::time::Instant::now();
            let last = std::sync::atomic::AtomicU64::new(0);
            let progress = |p: Progress| {
                let now = p.elapsed_secs as u64;
                if last.swap(now, std::sync::atomic::Ordering::Relaxed) != now {
                    let mbs = p.bytes as f64 / 1e6 / p.elapsed_secs.max(1e-3);
                    eprintln!(
                        "  {:>8.1} MB read, {:>12} rows, {:>8.0} MB/s",
                        p.bytes as f64 / 1e6,
                        p.rows,
                        mbs
                    );
                }
            };
            let output = if input == "-" {
                opts.source_name = "stdin".into();
                ingest_reader(Box::new(std::io::stdin()), opts, &progress)
            } else {
                ingest_path(&PathBuf::from(&input), opts, &progress)
            }
            .map_err(|e| e.to_string())?;
            let ingest_secs = started.elapsed().as_secs_f64();
            let r = &output.report;
            let size = bundle::save(r, &out).map_err(|e| e.to_string())?;
            eprintln!(
                "{}: {} rows ({} rejected), {} labels in {:.2}s ({:.0} MB/s); bundle {:.2} MB -> {}",
                r.meta.format.display(),
                r.totals.rows,
                r.meta.rejected,
                r.labels.len(),
                ingest_secs,
                r.meta.size_bytes as f64 / 1e6 / ingest_secs.max(1e-3),
                size as f64 / 1e6,
                out.display()
            );
            let config = SloConfig { p90_ms, p99_ms, error_rate_pct, apdex_t };
            let analysis = analyze(r, &config);
            if json {
                let text = serde_json::to_string_pretty(&JsonReport { analysis: &analysis, run: &run })
                    .map_err(|e| format!("serialising analysis to JSON: {e}"))?;
                println!("{text}");
            }
            if let Some(path) = junit {
                std::fs::write(&path, gate::junit(&analysis, &r.meta.source_name))
                    .map_err(|e| format!("writing JUnit report {}: {e}", path.display()))?;
            }
            if fail_on_breach && !analysis.slo_pass {
                let failing = analysis.slo.iter().filter(|s| !s.overall_compliant).count();
                eprintln!(
                    "SLO breached: {failing} of {} labels outside p90 <= {} ms, p99 <= {} ms, errors <= {}%",
                    analysis.slo.len(),
                    p90_ms,
                    p99_ms,
                    error_rate_pct
                );
                return Ok(Outcome::SloBreached);
            }
            Ok(Outcome::Done)
        }
        Command::Gen { format, rows, size, out, seed, labels, rps } => {
            let kind = FormatKind::parse(&format).ok_or_else(|| {
                format!(
                    "unknown format {format:?}; expected one of jmeter-csv, jmeter-xml, k6-json, k6-csv, locust-requests, locust-stats-history, gatling-log, generic-csv, perfsage-ingest"
                )
            })?;
            let limit = match (rows, size) {
                (Some(r), _) => Limit::Rows(r),
                (None, Some(s)) => Limit::Bytes(parse_size(&s)?),
                (None, None) => Limit::Rows(100_000),
            };
            let mut spec = GenSpec::new(kind, 0);
            spec.seed = seed;
            spec.labels = labels.max(1);
            spec.rps = rps.max(1.0);
            let stats = if out == "-" {
                let stdout = std::io::stdout().lock();
                let mut w = BufWriter::with_capacity(1 << 20, stdout);
                let s = write_to(&spec, &mut w, limit).map_err(|e| format!("writing to stdout: {e}"))?;
                w.flush().map_err(|e| format!("flushing stdout: {e}"))?;
                s
            } else {
                let path = PathBuf::from(&out);
                let file =
                    std::fs::File::create(&path).map_err(|e| format!("creating {}: {e}", path.display()))?;
                let mut w = BufWriter::with_capacity(1 << 20, file);
                let s =
                    write_to(&spec, &mut w, limit).map_err(|e| format!("writing {}: {e}", path.display()))?;
                w.flush().map_err(|e| format!("flushing {}: {e}", path.display()))?;
                s
            };
            eprintln!("generated {} rows, {:.1} MB", stats.rows, stats.bytes as f64 / 1e6);
            Ok(Outcome::Done)
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(Outcome::Done) => ExitCode::SUCCESS,
        Ok(Outcome::SloBreached) => ExitCode::from(2),
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
