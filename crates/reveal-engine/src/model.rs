//! Canonical sample model shared by every input format.

use serde::{Deserialize, Serialize};

/// A load-testing tool whose output Reveal understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Tool {
    Jmeter,
    K6,
    Locust,
    Gatling,
    Generic,
    /// A `perfsage.ingest/0` producer (Reveal Listener, `reveal-locust`, custom exporters).
    Perfsage,
}

impl Tool {
    pub fn as_str(self) -> &'static str {
        match self {
            Tool::Jmeter => "jmeter",
            Tool::K6 => "k6",
            Tool::Locust => "locust",
            Tool::Gatling => "gatling",
            Tool::Generic => "generic",
            Tool::Perfsage => "perfsage",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Tool::Jmeter => "JMeter",
            Tool::K6 => "k6",
            Tool::Locust => "Locust",
            Tool::Gatling => "Gatling",
            Tool::Generic => "Generic CSV",
            Tool::Perfsage => "PerfSage ingest",
        }
    }

    pub fn parse(s: &str) -> Option<Tool> {
        match s.to_ascii_lowercase().as_str() {
            "jmeter" => Some(Tool::Jmeter),
            "k6" => Some(Tool::K6),
            "locust" => Some(Tool::Locust),
            "gatling" => Some(Tool::Gatling),
            "generic" => Some(Tool::Generic),
            "perfsage" => Some(Tool::Perfsage),
            _ => None,
        }
    }
}

/// Concrete on-disk layout of an input file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FormatKind {
    JmeterCsv,
    JmeterXml,
    K6Json,
    K6Csv,
    LocustRequests,
    LocustStatsHistory,
    GatlingLog,
    GenericCsv,
    /// `perfsage.ingest/0` NDJSON records (new variants go last: bundles store the index).
    PerfsageIngest,
}

impl FormatKind {
    pub fn tool(self) -> Tool {
        match self {
            FormatKind::JmeterCsv | FormatKind::JmeterXml => Tool::Jmeter,
            FormatKind::K6Json | FormatKind::K6Csv => Tool::K6,
            FormatKind::LocustRequests | FormatKind::LocustStatsHistory => Tool::Locust,
            FormatKind::GatlingLog => Tool::Gatling,
            FormatKind::GenericCsv => Tool::Generic,
            FormatKind::PerfsageIngest => Tool::Perfsage,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FormatKind::JmeterCsv => "jmeter-csv",
            FormatKind::JmeterXml => "jmeter-xml",
            FormatKind::K6Json => "k6-json",
            FormatKind::K6Csv => "k6-csv",
            FormatKind::LocustRequests => "locust-requests",
            FormatKind::LocustStatsHistory => "locust-stats-history",
            FormatKind::GatlingLog => "gatling-log",
            FormatKind::GenericCsv => "generic-csv",
            FormatKind::PerfsageIngest => "perfsage-ingest",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            FormatKind::JmeterCsv => "JMeter CSV (JTL)",
            FormatKind::JmeterXml => "JMeter XML (JTL)",
            FormatKind::K6Json => "k6 JSON output",
            FormatKind::K6Csv => "k6 CSV output",
            FormatKind::LocustRequests => "Locust per-request log",
            FormatKind::LocustStatsHistory => "Locust stats history (aggregated)",
            FormatKind::GatlingLog => "Gatling simulation.log",
            FormatKind::GenericCsv => "Generic CSV",
            FormatKind::PerfsageIngest => "PerfSage ingest records (NDJSON)",
        }
    }

    pub fn parse(s: &str) -> Option<FormatKind> {
        [
            FormatKind::JmeterCsv,
            FormatKind::JmeterXml,
            FormatKind::K6Json,
            FormatKind::K6Csv,
            FormatKind::LocustRequests,
            FormatKind::LocustStatsHistory,
            FormatKind::GatlingLog,
            FormatKind::GenericCsv,
            FormatKind::PerfsageIngest,
        ]
        .into_iter()
        .find(|f| f.as_str() == s)
    }

    /// Whether the source carries per-request rows (`false` = pre-aggregated).
    pub fn per_request(self) -> bool {
        !matches!(self, FormatKind::LocustStatsHistory)
    }
}

/// One normalised request/response sample, borrowed from the input block.
#[derive(Debug, Clone, Copy, Default)]
pub struct SampleRef<'a> {
    pub ts_ms: i64,
    pub elapsed: i64,
    pub label: &'a str,
    pub response_code: &'a str,
    pub success: Option<bool>,
    pub bytes: Option<i64>,
    pub sent_bytes: Option<i64>,
    pub grp_threads: Option<i64>,
    pub all_threads: Option<i64>,
    pub latency: Option<i64>,
    pub idle_time: Option<i64>,
    pub connect: Option<i64>,
    pub url: &'a str,
    /// Weight for pre-aggregated sources that expand one row into `n` samples.
    pub weight: u32,
}

impl<'a> SampleRef<'a> {
    pub fn new(ts_ms: i64, elapsed: i64, label: &'a str) -> Self {
        SampleRef { ts_ms, elapsed, label, weight: 1, ..Default::default() }
    }
}

/// Receives parsed samples and rejected rows from a parser.
pub trait RowSink {
    fn sample(&mut self, sample: &SampleRef<'_>);
    fn reject(&mut self, reason: &str, raw: &[u8]);
    /// A value in an accepted row that was dropped; `what` starts with a stable key, then `:`.
    fn note(&mut self, _what: &str, _raw: &[u8]) {}
}
