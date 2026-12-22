//! Uploading a result file to a Reveal server (resumable chunked session) and asking it for
//! the baseline of the new report.

use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

const JOB_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const POLL: Duration = Duration::from_millis(500);

pub struct Hub {
    base: String,
    token_var: String,
    token: Option<String>,
    client: reqwest::blocking::Client,
}

#[derive(Deserialize)]
struct SessionInfo {
    session_id: String,
    report_id: String,
    job_id: String,
    offset: u64,
    complete: bool,
    chunk_size: usize,
}

pub struct Uploaded {
    pub report_id: String,
    pub job_id: String,
}

/// A ULID (Crockford base32, 26 characters): 48-bit milliseconds, then 80 random bits.
pub fn ulid() -> Result<String, String> {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| format!("reading the clock for a run id: {e}"))?
        .as_millis();
    let mut random = [0u8; 10];
    getrandom::getrandom(&mut random).map_err(|e| format!("reading 10 random bytes for a run id: {e}"))?;
    let mut value = (ms & ((1 << 48) - 1)) << 80;
    for (i, b) in random.iter().enumerate() {
        value |= u128::from(*b) << (72 - 8 * i);
    }
    Ok((0..26).rev().map(|i| ALPHABET[((value >> (5 * i)) & 31) as usize] as char).collect())
}

impl Hub {
    /// `url` is the server's base URL; the token is read from the environment variable `token_var`.
    pub fn new(url: &str, token_var: &str) -> Result<Hub, String> {
        let base = url.trim().trim_end_matches('/').to_string();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(format!("the Reveal URL must start with http:// or https://, got {url:?}"));
        }
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(300))
            .user_agent(concat!("reveal-cli/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("creating the HTTP client: {e}"))?;
        let token = std::env::var(token_var).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        Ok(Hub { base, token_var: token_var.to_string(), token, client })
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn report_url(&self, id: &str) -> String {
        format!("{}/reports/{id}", self.base)
    }

    pub fn compare_url(&self, a: &str, b: &str) -> String {
        format!("{}/compare?a={a}&b={b}", self.base)
    }

    fn send(
        &self,
        req: reqwest::blocking::RequestBuilder,
        what: &str,
    ) -> Result<reqwest::blocking::Response, String> {
        let req = match &self.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        };
        let resp = req.send().map_err(|e| format!("{what}: could not reach Reveal at {}: {e}", self.base))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["detail"].as_str().map(str::to_string))
            .unwrap_or_else(|| body.chars().take(300).collect());
        let var = &self.token_var;
        let hint = match (status.as_u16(), &self.token) {
            (401, None) => format!(
                " Set {var} to a Reveal API token with the ingest scope (create one with `reveal token create --scope ingest`)."
            ),
            (401, Some(_)) => format!(" The token in {var} was not accepted: it is revoked, mistyped or for another server."),
            (403, _) => format!(" The token in {var} needs the ingest scope."),
            _ => String::new(),
        };
        Err(format!("{what}: Reveal at {} answered {status}: {detail}.{hint}", self.base))
    }

    fn json(resp: reqwest::blocking::Response, what: &str) -> Result<Value, String> {
        resp.json::<Value>().map_err(|e| format!("{what}: the response is not JSON: {e}"))
    }

    /// Uploads `path` as it is (compressed files stay compressed) with its Run Context and gate.
    pub fn upload(
        &self,
        path: &Path,
        name: &str,
        run_context: &Value,
        gate: &Value,
    ) -> Result<Uploaded, String> {
        let mut file =
            std::fs::File::open(path).map_err(|e| format!("opening {} for upload: {e}", path.display()))?;
        let size = file.metadata().map_err(|e| format!("reading the size of {}: {e}", path.display()))?.len();
        if size == 0 {
            return Err(format!("{} is empty; there is nothing to upload", path.display()));
        }
        let filename =
            path.file_name().map_or_else(|| "results".into(), |n| n.to_string_lossy().into_owned());
        let body = json!({"filename": filename, "size": size, "name": name, "run_context": run_context, "gate": gate});
        let what = format!("starting the upload of {}", path.display());
        let created =
            self.send(self.client.post(format!("{}/api/uploads/sessions", self.base)).json(&body), &what)?;
        let mut info: SessionInfo =
            created.json().map_err(|e| format!("{what}: unexpected response from {}: {e}", self.base))?;
        let (report_id, job_id) = (info.report_id.clone(), info.job_id.clone());
        let mut buf = vec![0u8; info.chunk_size.max(1 << 20)];
        while !info.complete {
            file.seek(SeekFrom::Start(info.offset))
                .map_err(|e| format!("seeking to byte {} of {}: {e}", info.offset, path.display()))?;
            let want = buf.len().min((size - info.offset) as usize);
            file.read_exact(&mut buf[..want])
                .map_err(|e| format!("reading {want} bytes at {} of {}: {e}", info.offset, path.display()))?;
            let what = format!("uploading {} (byte {} of {size})", path.display(), info.offset);
            let url =
                format!("{}/api/uploads/sessions/{}?offset={}", self.base, info.session_id, info.offset);
            let resp = self.send(
                self.client
                    .put(url)
                    .header("content-type", "application/octet-stream")
                    .body(buf[..want].to_vec()),
                &what,
            )?;
            let next: SessionInfo =
                resp.json().map_err(|e| format!("{what}: unexpected response from {}: {e}", self.base))?;
            if next.offset <= info.offset && !next.complete {
                return Err(format!("{what}: the server did not advance past byte {}", info.offset));
            }
            info = SessionInfo { session_id: info.session_id, ..next };
        }
        Ok(Uploaded { report_id, job_id })
    }

    /// Waits until the server has analysed the upload.
    pub fn wait(&self, job_id: &str) -> Result<(), String> {
        let started = Instant::now();
        let mut last_report = Instant::now();
        loop {
            let what = format!("checking upload job {job_id}");
            let job = Self::json(
                self.send(self.client.get(format!("{}/api/jobs/{job_id}", self.base)), &what)?,
                &what,
            )?;
            match job["status"].as_str() {
                Some("done") => return Ok(()),
                Some("failed" | "cancelled") => {
                    return Err(format!(
                        "Reveal at {} could not analyse the upload (job {job_id} {}): {}",
                        self.base,
                        job["status"].as_str().unwrap_or_default(),
                        job["error_text"].as_str().or(job["message"].as_str()).unwrap_or("no reason given")
                    ))
                }
                _ => {}
            }
            if started.elapsed() > JOB_TIMEOUT {
                return Err(format!(
                    "Reveal at {} has not finished job {job_id} after {} minutes",
                    self.base,
                    JOB_TIMEOUT.as_secs() / 60
                ));
            }
            if last_report.elapsed() > Duration::from_secs(10) {
                eprintln!(
                    "  waiting for Reveal: {:.0} % {}",
                    job["progress_pct"].as_f64().unwrap_or(0.0),
                    job["phase"].as_str().unwrap_or("")
                );
                last_report = Instant::now();
            }
            std::thread::sleep(POLL);
        }
    }

    /// `GET /api/reports/{id}/baseline`.
    pub fn baseline(&self, report_id: &str) -> Result<Value, String> {
        let what = format!("asking for the baseline of report {report_id}");
        Self::json(
            self.send(self.client.get(format!("{}/api/reports/{report_id}/baseline", self.base)), &what)?,
            &what,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::ulid;

    #[test]
    fn ulids_are_26_crockford_characters_and_sort_by_time() {
        let a = ulid().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = ulid().unwrap();
        assert_eq!(a.len(), 26);
        assert!(a.chars().all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c)), "{a}");
        assert!(a[..10] < b[..10], "{a} {b}");
        assert!(a.starts_with('0'), "the top bits are zero until the year 10889: {a}");
    }
}
