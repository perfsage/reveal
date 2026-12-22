//! Baseline-lite: a run is compared by default with the newest earlier passing run of the
//! same project, scenario and environment. "Passing" is the CI gate recorded with that
//! upload when there is one, else the server's SLO check of that report.

use crate::api;
use crate::db::ReportRow;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use reveal_engine::compare;
use serde_json::{json, Value};

/// Largest accepted gate document.
pub const GATE_MAX_BYTES: usize = 64 * 1024;
/// Earlier runs examined before giving up.
const SCAN: i64 = 25;

/// Validates a CI gate document (a JSON object with a boolean `passed`); returns it compacted.
pub fn parse_gate(text: &str) -> AppResult<String> {
    let invalid = |why: String| AppError::Unprocessable(format!("invalid gate: {why}"));
    if text.len() > GATE_MAX_BYTES {
        return Err(invalid(format!("{} bytes is over the {GATE_MAX_BYTES}-byte limit", text.len())));
    }
    let v: Value = serde_json::from_str(text).map_err(|e| invalid(format!("not valid JSON ({e})")))?;
    let obj = v.as_object().ok_or_else(|| invalid(format!("must be a JSON object, got {}", kind(&v))))?;
    match obj.get("passed") {
        Some(Value::Bool(_)) => Ok(v.to_string()),
        Some(other) => Err(invalid(format!("field passed must be true or false, got {other}"))),
        None => Err(invalid("field passed (true or false) is missing".into())),
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// The recorded gate of a report, if any.
pub fn gate(r: &ReportRow) -> AppResult<Option<Value>> {
    r.gate_json.as_deref().map(serde_json::from_str::<Value>).transpose().map_err(|e| {
        AppError::Internal(format!("report {} has a malformed gate {:?}: {e}", r.id, r.gate_json))
    })
}

/// Whether a ready report passed, and what decided it (`gate` or `slo`). Its data is
/// loaded either way, since a baseline has to be compared with.
async fn passed(st: &AppState, r: &ReportRow) -> AppResult<(bool, &'static str)> {
    let (_, loaded) = api::ready(st, &r.id).await?;
    if let Some(g) = gate(r)? {
        if let Some(p) = g.get("passed").and_then(Value::as_bool) {
            return Ok((p, "gate"));
        }
    }
    Ok((loaded.analysis(&api::effective_slo(st, r).await?).slo_pass, "slo"))
}

fn shown(v: &Option<String>) -> String {
    v.as_deref().map_or_else(|| "(none)".to_string(), |s| format!("{s:?}"))
}

/// The baseline of `r` and what decided it passed, or why there is none.
pub async fn find(st: &AppState, r: &ReportRow) -> AppResult<Result<(ReportRow, &'static str), String>> {
    let Some(project) = r.project.as_deref() else {
        return Ok(Err("this run has no project; set its project, scenario and environment so it can be \
                       matched with earlier runs"
            .into()));
    };
    let earlier = st
        .db
        .earlier_runs(&r.id, project, r.scenario.as_deref(), r.environment.as_deref(), &r.created_at, SCAN)
        .await?;
    let checked = earlier.len();
    let mut unreadable = 0;
    for candidate in earlier {
        match passed(st, &candidate).await {
            Ok((true, by)) => return Ok(Ok((candidate, by))),
            Ok((false, _)) => {}
            Err(e) => {
                unreadable += 1;
                tracing::warn!(report_id = %r.id, candidate = %candidate.id, error = %e,
                    "skipping an earlier run that cannot be read as a baseline candidate");
            }
        }
    }
    let skipped = match unreadable {
        0 => String::new(),
        n => format!(", {n} of them unreadable and skipped"),
    };
    Ok(Err(format!(
        "no earlier passing run of project {project:?}, scenario {}, environment {} ({checked} earlier run{} checked{skipped})",
        shown(&r.scenario),
        shown(&r.environment),
        if checked == 1 { "" } else { "s" },
    )))
}

/// `{criteria, baseline, reason, comparison}` for a ready report; the comparison has the
/// baseline as A and the report as B.
pub async fn baseline_json(st: &AppState, id: &str) -> AppResult<Value> {
    let (r, loaded) = api::ready(st, id).await?;
    let criteria = json!({"project": r.project, "scenario": r.scenario, "environment": r.environment});
    let (baseline, reason, comparison) = match find(st, &r).await? {
        Ok((b, by)) => {
            let (_, base) = api::ready(st, &b.id).await?;
            let cmp = compare::compare(
                &base.analysis(&api::effective_slo(st, &b).await?),
                &loaded.analysis(&api::effective_slo(st, &r).await?),
            );
            let mut bj = api::report_json(&b);
            bj["passed_by"] = json!(by);
            (bj, Value::Null, api::comparison_json(&cmp)?)
        }
        Err(reason) => (Value::Null, json!(reason), Value::Null),
    };
    Ok(json!({
        "report_id": r.id,
        "criteria": criteria,
        "baseline": baseline,
        "reason": reason,
        "comparison": comparison,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gates_are_objects_with_a_boolean_passed() {
        assert_eq!(parse_gate(r#"{ "passed": true, "x": [1] }"#).unwrap(), r#"{"passed":true,"x":[1]}"#);
        for (bad, why) in [
            ("[1]", "an array"),
            (r#"{"passed":"yes"}"#, "\"yes\""),
            ("{}", "missing"),
            ("nope", "not valid JSON"),
        ] {
            let e = parse_gate(bad).unwrap_err().to_string();
            assert!(e.contains("invalid gate") && e.contains(why), "{bad}: {e}");
        }
        let big = format!(r#"{{"passed":true,"pad":"{}"}}"#, "x".repeat(GATE_MAX_BYTES));
        assert!(parse_gate(&big).unwrap_err().to_string().contains("limit"));
    }
}
