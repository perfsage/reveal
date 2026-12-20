//! Parses the fixtures produced by the Python reference generator
//! (`tests/fixtures/generate_jtl.py`) and checks them against the values that
//! generator is known to emit: 100 rows, `elapsed = 100 + i % 900`,
//! labels `Transaction 1..5` and every fifth row failing.

use reveal_engine::model::{RowSink, SampleRef};
use reveal_engine::parse::detect;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Default)]
struct Tally {
    n: u64,
    errors: u64,
    elapsed_sum: i64,
    labels: BTreeMap<String, u64>,
    with_latency: u64,
    with_threads: u64,
    rejects: Vec<String>,
}

impl RowSink for Tally {
    fn sample(&mut self, s: &SampleRef<'_>) {
        self.n += 1;
        if s.success == Some(false) {
            self.errors += 1;
        }
        self.elapsed_sum += s.elapsed;
        *self.labels.entry(s.label.to_string()).or_default() += 1;
        if s.latency.is_some() {
            self.with_latency += 1;
        }
        if s.all_threads.is_some() {
            self.with_threads += 1;
        }
    }
    fn reject(&mut self, reason: &str, _raw: &[u8]) {
        self.rejects.push(reason.to_string());
    }
}

fn parse_fixture(name: &str) -> (reveal_engine::parse::Detected, Tally) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    let det = detect(&data[..data.len().min(65_536)], None, None)
        .unwrap_or_else(|e| panic!("detecting {name}: {e}"));
    let mut tally = Tally::default();
    det.parser.parse_block(&data[det.header_len..], &mut tally);
    (det, tally)
}

fn expected_elapsed_sum() -> i64 {
    (0..100).map(|i| 100 + i % 900).sum()
}

#[test]
fn every_csv_layout_yields_the_same_samples() {
    for name in [
        "jmeter_2.x.csv",
        "jmeter_3.x.csv",
        "jmeter_4.x.csv",
        "jmeter_5.x.csv",
        "jmeter_5.6.csv",
        "jmeter_tab.csv",
        "jmeter_semicolon.csv",
        "jmeter_noheader.csv",
    ] {
        let (det, t) = parse_fixture(name);
        assert_eq!(det.kind.as_str(), "jmeter-csv", "{name}");
        assert_eq!(t.n, 100, "{name}: rows");
        assert!(t.rejects.is_empty(), "{name}: {:?}", t.rejects);
        assert_eq!(t.errors, 20, "{name}: errors");
        assert_eq!(t.elapsed_sum, expected_elapsed_sum(), "{name}: elapsed sum");
        assert_eq!(t.labels.len(), 5, "{name}: labels");
        assert!(t.labels.values().all(|&c| c == 20), "{name}: {:?}", t.labels);
    }
}

#[test]
fn optional_columns_are_only_present_where_jmeter_wrote_them() {
    let (_, old) = parse_fixture("jmeter_2.x.csv");
    assert_eq!((old.with_latency, old.with_threads), (0, 0));
    let (_, new) = parse_fixture("jmeter_5.6.csv");
    assert_eq!((new.with_latency, new.with_threads), (100, 100));
}

#[test]
fn xml_fixture_matches_csv_fixture() {
    let (det, t) = parse_fixture("jmeter_5.6.xml");
    assert_eq!(det.kind.as_str(), "jmeter-xml");
    assert_eq!((t.n, t.errors), (100, 20));
    assert_eq!(t.elapsed_sum, expected_elapsed_sum());
    assert_eq!(t.labels.len(), 5);
}
