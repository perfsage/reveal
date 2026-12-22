//! CI gate: the verdict, JUnit XML and the Markdown summary for job pages and PR comments.

use reveal_engine::analysis::Analysis;
use reveal_engine::compare::{Change, Comparison, Metric};
use reveal_engine::project::SloMetric;
use reveal_engine::run::RunMetadata;
use reveal_engine::slo::{round_for, SloOutcome};
use serde::Serialize;

/// Marks the Markdown summary so CI integrations can find and update their own comment.
pub const MARKER: &str = "<!-- perfsage-reveal -->";

/// The verdict of a run: `perfsage.yaml` SLOs when the file defines any, else the
/// `--p90-ms`/`--p99-ms`/`--error-rate-pct` objectives per label.
#[derive(Debug, Clone, Serialize)]
pub struct Gate {
    pub source: &'static str,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slo_ref: Option<String>,
    pub slos: Vec<SloOutcome>,
    pub breaches: Vec<String>,
}

impl Gate {
    pub fn from_slos(slos: Vec<SloOutcome>, slo_ref: String) -> Gate {
        let breaches = slos.iter().filter(|s| !s.passed).map(SloOutcome::describe).collect();
        Gate {
            source: "perfsage.yaml",
            passed: slos.iter().all(|s| s.passed),
            slo_ref: Some(slo_ref),
            slos,
            breaches,
        }
    }

    pub fn from_flags(a: &Analysis) -> Gate {
        let breaches = cases(a)
            .into_iter()
            .flat_map(|(name, list)| list.into_iter().map(move |b| format!("{name}: {b}")))
            .collect();
        Gate { source: "flags", passed: a.slo_pass, slo_ref: None, slos: Vec::new(), breaches }
    }
}

/// What the run was compared with, and the result.
#[derive(Debug, Clone, Serialize)]
pub struct Baseline {
    /// `file` (`--baseline`) or `hub` (the last passing run on the Reveal server).
    pub source: &'static str,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// Links on the hub.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compare_url: Option<String>,
    pub comparison: Comparison,
}

impl Baseline {
    pub fn regressed(&self) -> bool {
        self.comparison.summary.regressions > 0
    }

    /// `p99 +38.2 %, error rate +1.1 %`
    pub fn regressions(&self) -> String {
        self.comparison
            .overall
            .iter()
            .filter(|m| m.status == Change::Regressed)
            .map(|m| format!("{} {}", m.label, signed_pct(m)))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn esc(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            '\'' => "&apos;".to_string(),
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\r' | '\t') => String::new(),
            c => c.to_string(),
        })
        .collect()
}

/// One `(name, breaches)` pair per test case: the whole run first, then each label.
fn cases(a: &Analysis) -> Vec<(String, Vec<String>)> {
    let c = &a.config;
    let o = &a.overall;
    let mut overall = Vec::new();
    if o.p90 > c.p90_ms {
        overall.push(format!("p90 {:.0} ms exceeds {:.0} ms", o.p90, c.p90_ms));
    }
    if o.p99 > c.p99_ms {
        overall.push(format!("p99 {:.0} ms exceeds {:.0} ms", o.p99, c.p99_ms));
    }
    if o.error_rate_pct > c.error_rate_pct {
        overall.push(format!("error rate {:.2}% exceeds {}%", o.error_rate_pct, c.error_rate_pct));
    }
    let mut out = vec![("all requests".to_string(), overall)];
    for s in &a.slo {
        let mut breaches = Vec::new();
        if !s.p90_compliant {
            breaches.push(format!("p90 {:.0} ms exceeds {:.0} ms", s.p90_ms, c.p90_ms));
        }
        if !s.p99_compliant {
            breaches.push(format!("p99 {:.0} ms exceeds {:.0} ms", s.p99_ms, c.p99_ms));
        }
        if !s.error_rate_compliant {
            breaches.push(format!("error rate {:.2}% exceeds {}%", s.error_rate_pct, c.error_rate_pct));
        }
        out.push((s.label.clone(), breaches));
    }
    out
}

fn junit_xml(source: &str, cases: &[(String, Vec<String>)]) -> String {
    let failures = cases.iter().filter(|(_, b)| !b.is_empty()).count();
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!(
        "<testsuites name=\"reveal\" tests=\"{n}\" failures=\"{failures}\">\n  <testsuite name=\"{src}\" tests=\"{n}\" failures=\"{failures}\">\n",
        n = cases.len(),
        src = esc(source)
    ));
    for (name, breaches) in cases {
        if breaches.is_empty() {
            xml.push_str(&format!("    <testcase classname=\"reveal.slo\" name=\"{}\"/>\n", esc(name)));
        } else {
            let message = breaches.join("; ");
            xml.push_str(&format!(
                "    <testcase classname=\"reveal.slo\" name=\"{}\">\n      <failure type=\"SLO\" message=\"{}\">{}</failure>\n    </testcase>\n",
                esc(name),
                esc(&message),
                esc(&message)
            ));
        }
    }
    xml.push_str("  </testsuite>\n</testsuites>\n");
    xml
}

/// JUnit XML. With `perfsage.yaml` SLOs, one test case per SLO; otherwise one for the whole
/// run and one per label. A breached objective is a failure.
pub fn junit(gate: &Gate, a: &Analysis, source: &str) -> String {
    if gate.source == "flags" {
        return junit_xml(source, &cases(a));
    }
    let cases: Vec<(String, Vec<String>)> = gate
        .slos
        .iter()
        .map(|s| (s.name.clone(), if s.passed { Vec::new() } else { vec![s.describe()] }))
        .collect();
    junit_xml(source, &cases)
}

/// Text from the project file or the results, safe inline and in a table cell: Markdown and
/// HTML punctuation are escaped, line breaks become spaces and `@` cannot mention anyone.
fn cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' | '\r' => out.push(' '),
            '@' => out.push_str("@\u{2060}"),
            '\\' | '`' | '*' | '_' | '[' | ']' | '(' | ')' | '<' | '>' | '#' | '!' | '|' | '~' | '&' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Text for one terminal line: control characters are escaped, so a name cannot end the line
/// and start a CI log command (`::add-mask::…`).
pub fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect()
}

/// Text in a code span inside a table cell.
fn code(s: &str) -> String {
    format!("`{}`", s.replace('`', "'").replace('|', "\\|").replace(['\n', '\r'], " "))
}

fn signed_pct(m: &Metric) -> String {
    match m.delta_pct {
        Some(d) if d > 0.0 => format!("+{d:.1} %"),
        Some(d) => format!("{d:.1} %"),
        None => "–".into(),
    }
}

fn amount(v: f64, unit: &str) -> String {
    let n = if unit == "%" {
        format!("{v:.2}")
    } else if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else {
        format!("{v:.1}")
    };
    if unit.is_empty() {
        n
    } else {
        format!("{n} {unit}")
    }
}

fn duration(s: f64) -> String {
    let s = s.round() as u64;
    match (s / 3600, s % 3600 / 60, s % 60) {
        (0, 0, sec) => format!("{sec}s"),
        (0, m, sec) => format!("{m}m {sec}s"),
        (h, m, _) => format!("{h}h {m}m"),
    }
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The Markdown summary: verdict, SLO table, comparison with the baseline and hub links.
pub fn markdown(
    gate: &Gate,
    a: &Analysis,
    run: &RunMetadata,
    source: &str,
    baseline: Option<&Baseline>,
    report_url: Option<&str>,
) -> String {
    let mut md = format!("{MARKER}\n");
    let failed = gate.slos.iter().filter(|s| !s.passed).count();
    let headline = match (gate.source, gate.passed) {
        ("flags", true) => "✅ PerfSage Reveal: SLOs met".to_string(),
        ("flags", false) => "❌ PerfSage Reveal: SLO breached".to_string(),
        (_, true) => format!("✅ PerfSage Reveal: All {} SLOs met", gate.slos.len()),
        (_, false) => format!("❌ PerfSage Reveal: SLO breached ({failed} of {})", gate.slos.len()),
    };
    md.push_str(&format!("### {headline}\n\n"));
    let mut context: Vec<String> = Vec::new();
    if let Some(p) = &run.project {
        context.push(format!("**{}**", cell(p)));
    }
    for v in [&run.scenario, &run.environment].into_iter().flatten() {
        context.push(cell(v));
    }
    if let Some(r) = &run.release_version {
        context.push(format!("release {}", cell(r)));
    }
    context.push(format!("{} requests over {}", thousands(a.overall.rows), duration(a.overall.duration_s)));
    context.push(code(source));
    md.push_str(&context.join(" · "));
    md.push_str("\n\n");

    if gate.source == "flags" {
        let c = &a.config;
        md.push_str(&format!(
            "Objectives per label over the steady state: p90 ≤ {} ms, p99 ≤ {} ms, errors ≤ {} %.\n\n",
            c.p90_ms, c.p99_ms, c.error_rate_pct
        ));
        for b in &gate.breaches {
            md.push_str(&format!("- ❌ {}\n", cell(b)));
        }
        if !gate.breaches.is_empty() {
            md.push('\n');
        }
    } else {
        md.push_str("| | SLO | Target | Value | Objective | Window |\n|---|---|---|---|---|---|\n");
        for s in &gate.slos {
            let target = if s.label == "*" { "all requests".to_string() } else { code(&s.label) };
            let unit = if s.metric == SloMetric::Apdex { "" } else { s.unit };
            let value =
                s.value.map_or_else(|| "–".to_string(), |v| format!("{} {unit}", round_for(s.metric, v)));
            let mut how = format!("{}, {}", s.window.as_str(), s.computed_as);
            if let Some(note) = &s.note {
                how.push_str(&format!("; {note}"));
            }
            md.push_str(&format!(
                "| {} | {} | {} | {} | {} {} {} {} | {} |\n",
                if s.passed { "✅" } else { "❌" },
                cell(&s.name),
                target,
                cell(value.trim()),
                s.metric.as_str(),
                s.comparison.symbol(),
                round_for(s.metric, s.threshold),
                unit,
                cell(&how),
            ));
        }
        md.push('\n');
    }

    if let Some(b) = baseline {
        let mut title = format!("#### Baseline: {}", cell(&b.name));
        if let Some(r) = &b.release {
            title.push_str(&format!(" (release {})", cell(r)));
        }
        md.push_str(&title);
        md.push_str("\n\n| Metric | Baseline | This run | Change |\n|---|---|---|---|\n");
        for m in &b.comparison.overall {
            let status = match m.status {
                Change::Regressed => "⚠️ regressed",
                Change::Improved => "improved",
                Change::Same => "same",
            };
            md.push_str(&format!(
                "| {} | {} | {} | {} {status} |\n",
                m.label,
                amount(m.a, &m.unit),
                amount(m.b, &m.unit),
                signed_pct(m)
            ));
        }
        let s = &b.comparison.summary;
        md.push_str(&format!(
            "\n{} overall metric{} regressed, {} improved; {} label{} regressed.",
            s.regressions,
            if s.regressions == 1 { "" } else { "s" },
            s.improvements,
            s.label_regressions,
            if s.label_regressions == 1 { "" } else { "s" },
        ));
        if let Some(url) = &b.compare_url {
            md.push_str(&format!(" [Compare in Reveal]({url})"));
        }
        md.push_str("\n\n");
    }
    if let Some(url) = report_url {
        md.push_str(&format!("[Open the report in Reveal]({url})\n"));
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_xml_and_drops_control_characters() {
        assert_eq!(esc("a<b>&\"'\u{1}c"), "a&lt;b&gt;&amp;&quot;&apos;c");
    }

    #[test]
    fn markdown_cells_and_numbers() {
        assert_eq!(cell("a|b\nc"), "a\\|b c");
        assert_eq!(cell("[x](u) <b>*y*_@z\u{1}"), "\\[x\\]\\(u\\) \\<b\\>\\*y\\*\\_@\u{2060}z");
        assert_eq!(code("a`b|c"), "`a'b\\|c`");
        assert_eq!(one_line("a\r\n::x\té"), "a\\r\\n::x\\té");
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(duration(75.4), "1m 15s");
        assert_eq!(duration(3_725.0), "1h 2m");
        assert_eq!(amount(1234.6, "ms"), "1235 ms");
        assert_eq!(amount(12.34, "ms"), "12.3 ms");
        assert_eq!(amount(0.5, "%"), "0.50 %");
    }
}
