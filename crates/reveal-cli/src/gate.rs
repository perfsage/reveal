//! CI gate helpers: JUnit XML for SLO results.

use reveal_engine::analysis::Analysis;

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

/// JUnit XML: one test case for the whole run and one per label; a breached objective is a failure.
pub fn junit(a: &Analysis, source: &str) -> String {
    let cases = cases(a);
    let failures = cases.iter().filter(|(_, b)| !b.is_empty()).count();
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!(
        "<testsuites name=\"reveal\" tests=\"{n}\" failures=\"{failures}\">\n  <testsuite name=\"{src}\" tests=\"{n}\" failures=\"{failures}\">\n",
        n = cases.len(),
        src = esc(source)
    ));
    for (name, breaches) in &cases {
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

#[cfg(test)]
mod tests {
    use super::esc;

    #[test]
    fn escapes_xml_and_drops_control_characters() {
        assert_eq!(esc("a<b>&\"'\u{1}c"), "a&lt;b&gt;&amp;&quot;&apos;c");
    }
}
