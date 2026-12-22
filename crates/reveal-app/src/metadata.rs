//! Run metadata over HTTP: upload inputs and `GET|PATCH /api/reports/{id}/metadata`.

use crate::api;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::web;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap};
use axum::response::{IntoResponse, Response};
use axum::Json;
use reveal_engine::run::{tags_from_value, RunError, RunMetadata, TEXT_FIELDS};
use serde_json::value::RawValue;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

const MANUAL: &str = "manual";

impl From<RunError> for AppError {
    fn from(e: RunError) -> Self {
        AppError::Unprocessable(e.to_string())
    }
}

/// Metadata supplied with an upload, in increasing precedence: the Run Context document,
/// then query parameters, then form / body fields.
#[derive(Default)]
pub struct MetadataInput {
    query: HashMap<String, String>,
    fields: HashMap<String, String>,
}

impl MetadataInput {
    pub fn new(query: HashMap<String, String>) -> MetadataInput {
        MetadataInput { query, fields: HashMap::new() }
    }

    pub fn accepts(name: &str) -> bool {
        TEXT_FIELDS.contains(&name) || name == "tags" || name == "run_context"
    }

    /// Records a form field; names that are not metadata are ignored.
    pub fn field(&mut self, name: &str, value: String) {
        if Self::accepts(name) {
            self.fields.insert(name.to_string(), value);
        }
    }

    pub fn resolve(&self) -> AppResult<RunMetadata> {
        let mut m = RunMetadata::default();
        let context = [&self.fields, &self.query]
            .into_iter()
            .find_map(|src| src.get("run_context").filter(|v| !v.trim().is_empty()));
        if let Some(raw) = context {
            m.apply_context(raw, None)?;
        }
        for source in [&self.query, &self.fields] {
            for field in TEXT_FIELDS {
                if let Some(v) = source.get(field).filter(|v| !v.trim().is_empty()) {
                    m.set(field, v, "flag")?;
                }
            }
            if let Some(v) = source.get("tags").filter(|v| !v.trim().is_empty()) {
                m.set_tags_json(v, "flag")?;
            }
        }
        Ok(m)
    }
}

fn unprocessable(reason: String) -> AppError {
    AppError::Unprocessable(format!("invalid metadata: {reason}"))
}

/// A JSON string's content, or any other JSON value as written.
fn text_or_raw(raw: &RawValue) -> String {
    serde_json::from_str::<String>(raw.get()).unwrap_or_else(|_| raw.get().to_string())
}

/// Applies a JSON patch: present keys change, `null` clears.
fn patch_json(m: &mut RunMetadata, body: &[u8]) -> AppResult<()> {
    let patch: BTreeMap<String, Box<RawValue>> = serde_json::from_slice(body)
        .map_err(|e| unprocessable(format!("body must be a JSON object ({e})")))?;
    if let Some(raw) = patch.get("run_context") {
        if raw.get() == "null" {
            m.run_context_json = None;
            m.field_sources.insert("run_context_json".into(), MANUAL.into());
        } else {
            m.apply_context(&text_or_raw(raw), Some(MANUAL))?;
        }
    }
    for (key, raw) in patch.iter().filter(|(k, _)| *k != "run_context") {
        let value: Value =
            serde_json::from_str(raw.get()).map_err(|e| unprocessable(format!("field {key}: {e}")))?;
        match (key.as_str(), value) {
            ("tags", Value::Null) => m.set_tags(BTreeMap::new(), MANUAL)?,
            ("tags", v) => m.set_tags(tags_from_value(&v)?, MANUAL)?,
            (k, Value::Null) if TEXT_FIELDS.contains(&k) => m.set(k, "", MANUAL)?,
            (k, Value::String(s)) if TEXT_FIELDS.contains(&k) => m.set(k, &s, MANUAL)?,
            (k, v) if TEXT_FIELDS.contains(&k) => {
                return Err(unprocessable(format!("field {k} must be a string or null, got {v}")))
            }
            (k, _) => return Err(unprocessable(format!("unknown field {k:?}"))),
        }
    }
    Ok(())
}

/// Applies an edit-form submission. The form posts every field, so only the ones that
/// differ from the stored value are changed (and marked manual).
pub fn patch_form(m: &mut RunMetadata, form: &HashMap<String, String>) -> AppResult<()> {
    for (key, value) in form {
        let value = value.trim();
        if key == "tags" {
            let mut next = RunMetadata::default();
            if !value.is_empty() {
                next.set_tags_json(value, MANUAL)?;
            }
            if next.tags != m.tags {
                m.set_tags(next.tags, MANUAL)?;
            }
        } else if TEXT_FIELDS.contains(&key.as_str()) {
            if value != m.get(key).unwrap_or("") {
                m.set(key, value, MANUAL)?;
            }
        } else {
            return Err(unprocessable(format!("unknown field {key:?}")));
        }
    }
    Ok(())
}

pub fn is_form(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"))
}

pub async fn get_metadata(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<RunMetadata>> {
    Ok(Json(api::row(&st, &id).await?.run_metadata()?))
}

pub async fn patch_metadata(
    State(st): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Response> {
    let stored = api::row(&st, &id).await?.run_metadata()?;
    let mut next = stored.clone();
    let form: Option<HashMap<String, String>> = is_form(&headers)
        .then(|| serde_urlencoded::from_bytes(&body))
        .transpose()
        .map_err(|e| unprocessable(format!("unreadable form body ({e})")))?;
    let patched = match &form {
        Some(form) => patch_form(&mut next, form),
        None => patch_json(&mut next, &body),
    };
    let saved = match patched {
        Ok(()) => st.db.set_run_metadata(&id, &next).await,
        Err(e) => Err(e),
    };
    let htmx_form = form.as_ref().filter(|_| headers.contains_key("hx-request"));
    match (saved, htmx_form) {
        (Ok(()), None) => Ok(Json(next).into_response()),
        (Ok(()), Some(_)) => Ok(web::run_meta_fragment(&id, &next, None)?.into_response()),
        // htmx only swaps successful responses, so the panel carries the error.
        (Err(e @ (AppError::Unprocessable(_) | AppError::Conflict(_))), Some(form)) => {
            Ok(web::run_meta_fragment(&id, &stored, Some((form, &e.to_string())))?.into_response())
        }
        (Err(e), _) => Err(e),
    }
}
