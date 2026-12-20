//! AI narrative: prompt built from the analysis, provider calls, safe markdown.

use crate::crypto::decrypt_key;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use reveal_engine::analysis::{Analysis, Severity};
use reveal_engine::rollup::Report;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub const PROVIDERS: [&str; 3] = ["openai", "anthropic", "gemini"];
const TIMEOUT: Duration = Duration::from_secs(90);
const MAX_TOKENS: u32 = 2048;

pub const SYSTEM_PROMPT: &str = "You are an expert performance engineer with 15+ years of experience in \
load testing (JMeter, k6, Locust, Gatling) and web application performance. You analyse load test results \
and provide crisp, actionable insights.\n\n\
Your analysis should:\n\
1. Identify the most critical performance issues with specific metrics\n\
2. Pinpoint saturation points, bottlenecks, and anomalies\n\
3. Give concrete recommendations with thresholds\n\
4. Use performance engineering terminology (p90, p99, apdex, saturation knee, etc.)\n\
5. Be direct and technical — no fluff\n\n\
Format your response with clear sections: Summary, Key Issues, Recommendations, and Conclusion.\n";

/// Aggregated statistics only; never raw rows.
pub fn build_prompt(report: &Report, a: &Analysis) -> String {
    let o = &a.overall;
    let mut sections = vec![format!(
        "## Overall Response Time Percentiles\nP50: {:.0}ms | P75: {:.0}ms | P90: {:.0}ms | P95: {:.0}ms | P99: {:.0}ms | P99.9: {:.0}ms\n\
         Requests: {} over {:.0}s ({:.1} req/s), error rate {:.2}%",
        o.p50, o.p75, o.p90, o.p95, o.p99, o.p999, o.rows, o.duration_s, o.throughput_rps, o.error_rate_pct
    )];
    if !a.labels.is_empty() {
        let mut ranked: Vec<_> = a.labels.iter().collect();
        ranked.sort_by(|x, y| y.count.cmp(&x.count).then_with(|| x.label.cmp(&y.label)));
        let rows: Vec<String> = ranked
            .iter()
            .take(15)
            .map(|l| {
                format!(
                    "  - {}: count={}, p90={:.0}ms, p99={:.0}ms, errors={:.1}%",
                    l.label,
                    l.count,
                    l.p90,
                    l.p99,
                    l.error_rate * 100.0
                )
            })
            .collect();
        sections.push(format!("## Per-Label Summary (top 15 by volume)\n{}", rows.join("\n")));
    }
    let violators: Vec<_> = a.slo.iter().filter(|r| !r.overall_compliant).collect();
    if violators.is_empty() {
        sections.push("## SLO Compliance: PASS (all labels within thresholds)".to_string());
    } else {
        let rows: Vec<String> = violators
            .iter()
            .take(5)
            .map(|r| {
                format!(
                    "  - {}: p99={:.0}ms (threshold={:.0}ms), errors={:.1}%, apdex={:.2}",
                    r.label, r.p99_ms, a.config.p99_ms, r.error_rate_pct, r.apdex_score
                )
            })
            .collect();
        sections.push(format!("## SLO Violations\n{}", rows.join("\n")));
    }
    if let Some(k) = &a.anomalies.knee {
        sections.push(format!(
            "## Saturation Knee Detected\nSystem saturates at ~{:.1} RPS (p90 RT at knee: {:.0}ms)",
            k.knee_rps, k.knee_p90_ms
        ));
    }
    if !a.recommendations.is_empty() {
        let lines: Vec<String> = a
            .recommendations
            .iter()
            .take(8)
            .map(|r| {
                let sev = match r.severity {
                    Severity::Critical => "CRITICAL",
                    Severity::Warning => "WARNING",
                    Severity::Info => "INFO",
                };
                format!("  - [{sev}] {}", r.message)
            })
            .collect();
        sections.push(format!("## Automated Rule Findings\n{}", lines.join("\n")));
    }
    format!(
        "Please analyse the following {} load test results and provide a detailed performance engineering assessment:\n\n{}\n\n\
         Based on these metrics, provide a comprehensive performance analysis.",
        report.meta.tool.display(),
        sections.join("\n\n")
    )
}

fn failure(what: &str, status: reqwest::StatusCode, body: &str) -> AppError {
    let snippet: String = body.chars().take(300).collect();
    AppError::Internal(format!("{what} returned HTTP {status}: {snippet}"))
}

/// Sends one completion request; returns the model's text.
pub async fn complete(
    http: &reqwest::Client,
    provider: &str,
    key: &str,
    system: &str,
    user: &str,
) -> AppResult<String> {
    let (what, req) = match provider {
        "openai" => (
            "OpenAI",
            http.post("https://api.openai.com/v1/chat/completions").bearer_auth(key).json(&json!({
                "model": "gpt-4o",
                "max_tokens": MAX_TOKENS,
                "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
            })),
        ),
        "anthropic" => (
            "Anthropic",
            http.post("https://api.anthropic.com/v1/messages")
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
                .json(&json!({
                    "model": "claude-3-5-sonnet-20241022",
                    "max_tokens": MAX_TOKENS,
                    "system": system,
                    "messages": [{"role": "user", "content": user}],
                })),
        ),
        "gemini" => (
            "Gemini",
            http.post(
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.0-flash:generateContent",
            )
            .header("x-goog-api-key", key)
            .json(&json!({
                "contents": [{"parts": [{"text": format!("{system}\n\n{user}")}]}],
                "generationConfig": {"maxOutputTokens": MAX_TOKENS},
            })),
        ),
        other => return Err(AppError::BadRequest(format!("Unknown AI provider {other:?}"))),
    };
    let resp = req.timeout(TIMEOUT).send().await.map_err(|e| {
        if e.is_timeout() {
            AppError::Internal("AI analysis timed out (90s). Try again.".into())
        } else {
            AppError::Internal(format!("{what} request failed: {e}"))
        }
    })?;
    let status = resp.status();
    let body = resp.text().await.map_err(|e| AppError::Internal(format!("reading {what} response: {e}")))?;
    if !status.is_success() {
        return Err(failure(what, status, &body));
    }
    let v: Value = serde_json::from_str(&body)
        .map_err(|e| AppError::Internal(format!("{what} returned invalid JSON: {e}")))?;
    let text = match provider {
        "openai" => v.pointer("/choices/0/message/content"),
        "anthropic" => v.pointer("/content/0/text"),
        _ => v.pointer("/candidates/0/content/parts/0/text"),
    };
    Ok(text.and_then(Value::as_str).unwrap_or_default().to_string())
}

/// First configured provider and its decrypted key.
pub async fn configured_provider(st: &AppState) -> AppResult<Option<(&'static str, String)>> {
    for p in PROVIDERS {
        if let Some(enc) = st.db.setting(&format!("{p}_key")).await? {
            let key = decrypt_key(&enc, &st.settings.secret).map_err(|e| {
                AppError::Internal(format!("decrypting the stored {p} key: {e}; re-save it in Settings"))
            })?;
            return Ok(Some((p, key)));
        }
    }
    Ok(None)
}

/// Markdown → sanitised HTML (same allow-list as 1.x).
pub fn render_markdown(text: &str) -> String {
    use pulldown_cmark::{html, Event, Options, Parser};
    if text.trim().is_empty() {
        return String::new();
    }
    let parser = Parser::new_ext(text, Options::ENABLE_TABLES).map(|e| match e {
        Event::SoftBreak => Event::HardBreak,
        other => other,
    });
    let mut raw = String::new();
    html::push_html(&mut raw, parser);
    let tags: HashSet<&str> = [
        "h1",
        "h2",
        "h3",
        "h4",
        "p",
        "ul",
        "ol",
        "li",
        "strong",
        "em",
        "code",
        "pre",
        "blockquote",
        "table",
        "thead",
        "tbody",
        "tr",
        "th",
        "td",
        "a",
        "hr",
        "br",
    ]
    .into_iter()
    .collect();
    let attrs: HashMap<&str, HashSet<&str>> = HashMap::from([
        ("a", ["href", "title", "target"].into_iter().collect()),
        ("th", ["colspan", "rowspan"].into_iter().collect()),
        ("td", ["colspan", "rowspan"].into_iter().collect()),
    ]);
    ammonia::Builder::default()
        .tags(tags)
        .tag_attributes(attrs)
        .generic_attributes(HashSet::new())
        .link_rel(Some("noopener noreferrer"))
        .clean(&raw)
        .to_string()
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The HTMX fragment shown on the report page.
pub fn insights_fragment(narrative: &str) -> String {
    format!(
        "<div class=\"ai-insights-block\"><div class=\"ai-insights-toolbar\">\
         <button type=\"button\" class=\"btn-outline btn-sm\" id=\"ai-copy-btn\" data-ai-raw=\"{}\">Copy markdown</button>\
         </div><div class=\"ai-markdown\">{}</div></div>",
        escape_attr(narrative),
        render_markdown(narrative)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_is_sanitised_and_keeps_structure() {
        let html = render_markdown("## Title\n\nline one\nline two\n\n<script>alert(1)</script>\n\n[x](javascript:alert(1)) [ok](https://e.com)\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(html.contains("<h2>Title</h2>"), "{html}");
        assert!(html.contains("<br"), "soft breaks become <br>: {html}");
        assert!(!html.contains("<script") && !html.contains("alert(1)</"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(
            html.contains("href=\"https://e.com\"") && html.contains("rel=\"noopener noreferrer\""),
            "{html}"
        );
        assert!(html.contains("<table>") && html.contains("<td>1</td>"), "{html}");
    }

    #[test]
    fn fragment_escapes_the_raw_copy_payload() {
        let f = insights_fragment("a \"quoted\" <b>");
        assert!(f.contains("data-ai-raw=\"a &quot;quoted&quot; &lt;b&gt;\""), "{f}");
    }
}
