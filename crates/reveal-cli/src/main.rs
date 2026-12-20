use clap::{Parser, Subcommand};
use reveal_engine::gen::{write_to, GenSpec, Limit};
use reveal_engine::model::FormatKind;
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

fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Gen { format, rows, size, out, seed, labels, rps } => {
            let kind = FormatKind::parse(&format).ok_or_else(|| {
                format!(
                    "unknown format {format:?}; expected one of jmeter-csv, jmeter-xml, k6-json, k6-csv, locust-requests, locust-stats-history, gatling-log, generic-csv"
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
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
