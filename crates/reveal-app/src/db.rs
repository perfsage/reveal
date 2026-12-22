//! SQLite persistence. The schema is the 1.x one (same table and column names,
//! enum members stored by name) plus nullable columns added on open, so an
//! existing database opens unchanged.

use crate::error::{AppError, AppResult};
use reveal_engine::run::{RunMetadata, TEXT_FIELDS};
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{FromRow, Row, SqlitePool};
use std::path::Path;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportStatus {
    Pending,
    Processing,
    Ready,
    Failed,
}

impl ReportStatus {
    pub fn db(self) -> &'static str {
        match self {
            ReportStatus::Pending => "PENDING",
            ReportStatus::Processing => "PROCESSING",
            ReportStatus::Ready => "READY",
            ReportStatus::Failed => "FAILED",
        }
    }
    pub fn api(self) -> &'static str {
        match self {
            ReportStatus::Pending => "pending",
            ReportStatus::Processing => "processing",
            ReportStatus::Ready => "ready",
            ReportStatus::Failed => "failed",
        }
    }
    pub fn parse(s: &str) -> Option<ReportStatus> {
        match s.to_ascii_uppercase().as_str() {
            "PENDING" => Some(ReportStatus::Pending),
            "PROCESSING" => Some(ReportStatus::Processing),
            "READY" => Some(ReportStatus::Ready),
            "FAILED" => Some(ReportStatus::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobStatus {
    pub fn db(self) -> &'static str {
        match self {
            JobStatus::Queued => "QUEUED",
            JobStatus::Running => "RUNNING",
            JobStatus::Done => "DONE",
            JobStatus::Failed => "FAILED",
            JobStatus::Cancelled => "CANCELLED",
        }
    }
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ReportRow {
    pub id: String,
    pub name: String,
    pub source_filename: String,
    pub status: String,
    pub created_at: String,
    pub size_bytes: i64,
    pub row_count: i64,
    pub parsed_row_count: i64,
    pub error_row_count: i64,
    pub duration_seconds: f64,
    pub jmeter_version_detected: Option<String>,
    pub slo_config_json: Option<String>,
    pub has_ai_insights: bool,
    pub tenant_id: Option<String>,
    pub tool: Option<String>,
    pub format: Option<String>,
    pub engine_version: Option<String>,
    pub project: Option<String>,
    pub scenario: Option<String>,
    pub run_id: Option<String>,
    pub release_version: Option<String>,
    pub git_sha: Option<String>,
    pub environment: Option<String>,
    pub testbed_fingerprint: Option<String>,
    pub ci_provider: Option<String>,
    pub ci_build_url: Option<String>,
    pub branch: Option<String>,
    /// JSON object of strings.
    pub tags: Option<String>,
    pub run_context_json: Option<String>,
    /// JSON object: field name → source.
    pub field_sources: Option<String>,
    /// The CI gate verdict sent with the upload: a JSON object with a boolean `passed`.
    pub gate_json: Option<String>,
}

impl ReportRow {
    /// The stored run metadata; fails if a JSON column was corrupted.
    pub fn run_metadata(&self) -> AppResult<RunMetadata> {
        let map = |column: &str, raw: &Option<String>| {
            raw.as_deref().map(serde_json::from_str).transpose().map(Option::unwrap_or_default).map_err(|e| {
                AppError::Internal(format!("report {} has malformed {column} {raw:?}: {e}", self.id))
            })
        };
        Ok(RunMetadata {
            project: self.project.clone(),
            scenario: self.scenario.clone(),
            run_id: self.run_id.clone(),
            release_version: self.release_version.clone(),
            git_sha: self.git_sha.clone(),
            environment: self.environment.clone(),
            testbed_fingerprint: self.testbed_fingerprint.clone(),
            ci_provider: self.ci_provider.clone(),
            ci_build_url: self.ci_build_url.clone(),
            branch: self.branch.clone(),
            tags: map("tags", &self.tags)?,
            run_context_json: self.run_context_json.clone(),
            field_sources: map("field_sources", &self.field_sources)?,
        })
    }

    pub fn status_kind(&self) -> Option<ReportStatus> {
        ReportStatus::parse(&self.status)
    }
    /// `created_at` as ISO 8601 UTC.
    pub fn created_iso(&self) -> String {
        iso(&self.created_at)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct JobRow {
    pub id: String,
    pub report_id: String,
    pub status: String,
    pub progress_pct: f64,
    pub phase: String,
    pub message: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub error_text: Option<String>,
}

#[derive(Debug, Clone, FromRow)]
pub struct InsightRow {
    pub id: String,
    pub report_id: String,
    pub kind: String,
    pub severity: String,
    pub message: String,
    pub data_json: Option<String>,
}

/// Fields written when an ingest finishes.
#[derive(Debug, Clone)]
pub struct ReportStats {
    pub size_bytes: i64,
    pub row_count: i64,
    pub parsed_row_count: i64,
    pub error_row_count: i64,
    pub duration_seconds: f64,
    pub tool: String,
    pub format: String,
    pub engine_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Created,
    Name,
    Size,
    Rows,
}

impl SortKey {
    pub fn parse(s: &str) -> Option<SortKey> {
        match s {
            "created_at" | "created" => Some(SortKey::Created),
            "name" => Some(SortKey::Name),
            "size" | "size_bytes" => Some(SortKey::Size),
            "rows" | "parsed_row_count" => Some(SortKey::Rows),
            _ => None,
        }
    }
    fn column(self) -> &'static str {
        match self {
            SortKey::Created => "created_at",
            SortKey::Name => "name COLLATE NOCASE",
            SortKey::Size => "size_bytes",
            SortKey::Rows => "parsed_row_count",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ListQuery {
    pub search: Option<String>,
    pub status: Option<ReportStatus>,
    /// Exact-match metadata filters.
    pub project: Option<String>,
    pub scenario: Option<String>,
    pub environment: Option<String>,
    pub sort: SortKey,
    pub descending: bool,
    pub offset: i64,
    pub limit: i64,
}

pub(crate) fn now() -> String {
    chrono::Utc::now().format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

pub(crate) fn iso(db_time: &str) -> String {
    let t = db_time.replace(' ', "T");
    if t.ends_with('Z') {
        t
    } else {
        format!("{t}Z")
    }
}

pub fn iso_opt(v: &Option<String>) -> Option<String> {
    v.as_deref().map(iso)
}

#[derive(Clone)]
pub struct Db {
    pool: SqlitePool,
}

const REPORT_COLS: &str = "id, name, source_filename, status, created_at, size_bytes, row_count, parsed_row_count, \
    error_row_count, duration_seconds, jmeter_version_detected, slo_config_json, has_ai_insights, tenant_id, tool, format, \
    engine_version, project, scenario, run_id, release_version, git_sha, environment, testbed_fingerprint, ci_provider, \
    ci_build_url, branch, tags, run_context_json, field_sources, gate_json";

const SCHEMA: [&str; 6] = [
    "CREATE TABLE IF NOT EXISTS report (
        id VARCHAR NOT NULL, name VARCHAR NOT NULL, source_filename VARCHAR NOT NULL,
        status VARCHAR(10) NOT NULL, created_at DATETIME NOT NULL, size_bytes INTEGER NOT NULL,
        row_count INTEGER NOT NULL, parsed_row_count INTEGER NOT NULL, error_row_count INTEGER NOT NULL,
        duration_seconds FLOAT NOT NULL, jmeter_version_detected VARCHAR, slo_config_json VARCHAR,
        has_ai_insights BOOLEAN NOT NULL, tenant_id VARCHAR, PRIMARY KEY (id))",
    "CREATE TABLE IF NOT EXISTS appsettings (
        \"key\" VARCHAR NOT NULL, value_encrypted VARCHAR NOT NULL, PRIMARY KEY (\"key\"))",
    "CREATE TABLE IF NOT EXISTS job (
        id VARCHAR NOT NULL, report_id VARCHAR NOT NULL, status VARCHAR(9) NOT NULL,
        progress_pct FLOAT NOT NULL, phase VARCHAR NOT NULL, message VARCHAR NOT NULL,
        started_at DATETIME, ended_at DATETIME, error_text VARCHAR, PRIMARY KEY (id),
        FOREIGN KEY(report_id) REFERENCES report (id))",
    "CREATE TABLE IF NOT EXISTS insight (
        id VARCHAR NOT NULL, report_id VARCHAR NOT NULL, kind VARCHAR NOT NULL, severity VARCHAR(8) NOT NULL,
        message VARCHAR NOT NULL, data_json VARCHAR, PRIMARY KEY (id),
        FOREIGN KEY(report_id) REFERENCES report (id))",
    "CREATE TABLE IF NOT EXISTS api_token (
        id VARCHAR NOT NULL, name VARCHAR NOT NULL, scope VARCHAR NOT NULL, secret_hash VARCHAR NOT NULL,
        created_at DATETIME NOT NULL, revoked_at DATETIME, PRIMARY KEY (id))",
    "CREATE TABLE IF NOT EXISTS share_link (
        id VARCHAR NOT NULL, report_id VARCHAR NOT NULL, secret_hash VARCHAR NOT NULL,
        created_at DATETIME NOT NULL, expires_at DATETIME NOT NULL, revoked_at DATETIME, PRIMARY KEY (id),
        FOREIGN KEY(report_id) REFERENCES report (id))",
];

/// Columns added since 1.x, all nullable.
const ADDED_COLUMNS: [(&str, &str); 17] = [
    ("tool", "VARCHAR"),
    ("format", "VARCHAR"),
    ("engine_version", "VARCHAR"),
    ("project", "VARCHAR"),
    ("scenario", "VARCHAR"),
    ("run_id", "VARCHAR"),
    ("release_version", "VARCHAR"),
    ("git_sha", "VARCHAR"),
    ("environment", "VARCHAR"),
    ("testbed_fingerprint", "VARCHAR"),
    ("ci_provider", "VARCHAR"),
    ("ci_build_url", "VARCHAR"),
    ("branch", "VARCHAR"),
    ("tags", "VARCHAR"),
    ("run_context_json", "VARCHAR"),
    ("field_sources", "VARCHAR"),
    ("gate_json", "VARCHAR"),
];

const INDEXES: [&str; 2] = [
    "CREATE UNIQUE INDEX IF NOT EXISTS report_run_id ON report (run_id) WHERE run_id IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS report_project_scenario ON report (project, scenario)",
];

impl Db {
    /// Opens (creating if needed) the database at `path` and brings the schema up to date.
    pub async fn open(path: &Path) -> AppResult<Db> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| {
                AppError::Internal(format!("creating database directory {}: {e}", dir.display()))
            })?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(opts)
            .await
            .map_err(|e| AppError::Internal(format!("opening database {}: {e}", path.display())))?;
        let db = Db { pool };
        db.ensure_schema().await?;
        Ok(db)
    }

    /// In-memory database for tests (single connection so the data is shared).
    pub async fn memory() -> AppResult<Db> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|e| AppError::Internal(format!("memory database options: {e}")))?;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await?;
        let db = Db { pool };
        db.ensure_schema().await?;
        Ok(db)
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    async fn ensure_schema(&self) -> AppResult<()> {
        for ddl in SCHEMA {
            sqlx::query(ddl).execute(&self.pool).await?;
        }
        let have: Vec<String> = sqlx::query("PRAGMA table_info(report)")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();
        for (col, ty) in ADDED_COLUMNS {
            if !have.iter().any(|c| c == col) {
                sqlx::query(&format!("ALTER TABLE report ADD COLUMN {col} {ty}")).execute(&self.pool).await?;
            }
        }
        for ddl in INDEXES {
            sqlx::query(ddl).execute(&self.pool).await?;
        }
        Ok(())
    }

    // ---- reports -------------------------------------------------------

    pub async fn create_report(
        &self,
        name: &str,
        source_filename: &str,
        size_bytes: i64,
    ) -> AppResult<ReportRow> {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO report (id, name, source_filename, status, created_at, size_bytes, row_count,
             parsed_row_count, error_row_count, duration_seconds, has_ai_insights)
             VALUES (?, ?, ?, 'PENDING', ?, ?, 0, 0, 0, 0.0, 0)",
        )
        .bind(&id)
        .bind(name)
        .bind(source_filename)
        .bind(now())
        .bind(size_bytes)
        .execute(&self.pool)
        .await?;
        self.report(&id)
            .await?
            .ok_or_else(|| AppError::Internal(format!("report {id} vanished after insert")))
    }

    pub async fn report(&self, id: &str) -> AppResult<Option<ReportRow>> {
        Ok(sqlx::query_as::<_, ReportRow>(&format!("SELECT {REPORT_COLS} FROM report WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn list_reports(&self, q: &ListQuery) -> AppResult<(Vec<ReportRow>, i64)> {
        let mut filter = String::from(" WHERE 1=1");
        if q.search.is_some() {
            filter.push_str(" AND (name LIKE ? ESCAPE '\\' OR source_filename LIKE ? ESCAPE '\\')");
        }
        if q.status.is_some() {
            filter.push_str(" AND status = ?");
        }
        let mut binds: Vec<String> = Vec::new();
        if let Some(s) = &q.search {
            let esc = s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            let pattern = format!("%{esc}%");
            binds.push(pattern.clone());
            binds.push(pattern);
        }
        if let Some(s) = q.status {
            binds.push(s.db().to_string());
        }
        for (column, value) in
            [("project", &q.project), ("scenario", &q.scenario), ("environment", &q.environment)]
        {
            if let Some(v) = value {
                filter.push_str(&format!(" AND {column} = ?"));
                binds.push(v.clone());
            }
        }
        let order = format!(
            " ORDER BY {} {}, created_at DESC, id",
            q.sort.column(),
            if q.descending { "DESC" } else { "ASC" }
        );
        let count_sql = format!("SELECT COUNT(*) AS n FROM report{filter}");
        let mut count = sqlx::query(&count_sql);
        for b in &binds {
            count = count.bind(b);
        }
        let total: i64 = count.fetch_one(&self.pool).await?.get("n");
        let sql = format!("SELECT {REPORT_COLS} FROM report{filter}{order} LIMIT ? OFFSET ?");
        let mut list = sqlx::query(&sql);
        for b in &binds {
            list = list.bind(b);
        }
        let rows = list
            .bind(q.limit)
            .bind(q.offset)
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(ReportRow::from_row)
            .collect::<Result<Vec<_>, _>>()?;
        Ok((rows, total))
    }

    pub async fn count_by_status(&self) -> AppResult<Vec<(String, i64)>> {
        Ok(sqlx::query("SELECT status, COUNT(*) AS n FROM report GROUP BY status")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| (r.get::<String, _>("status"), r.get::<i64, _>("n")))
            .collect())
    }

    pub async fn set_report_status(&self, id: &str, status: ReportStatus) -> AppResult<()> {
        sqlx::query("UPDATE report SET status = ? WHERE id = ?")
            .bind(status.db())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn set_report_size(&self, id: &str, size_bytes: i64) -> AppResult<()> {
        sqlx::query("UPDATE report SET size_bytes = ? WHERE id = ?")
            .bind(size_bytes)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn finish_report(&self, id: &str, s: &ReportStats) -> AppResult<()> {
        sqlx::query(
            "UPDATE report SET status = 'READY', size_bytes = ?, row_count = ?, parsed_row_count = ?,
             error_row_count = ?, duration_seconds = ?, tool = ?, format = ?, engine_version = ?,
             jmeter_version_detected = ? WHERE id = ?",
        )
        .bind(s.size_bytes)
        .bind(s.row_count)
        .bind(s.parsed_row_count)
        .bind(s.error_row_count)
        .bind(s.duration_seconds)
        .bind(&s.tool)
        .bind(&s.format)
        .bind(&s.engine_version)
        .bind(&s.format)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records tool/format/engine for a report whose bundle was rebuilt by `migrate`.
    pub async fn set_source_meta(
        &self,
        id: &str,
        tool: &str,
        format: &str,
        engine_version: &str,
    ) -> AppResult<()> {
        sqlx::query("UPDATE report SET tool = ?, format = ?, engine_version = ? WHERE id = ?")
            .bind(tool)
            .bind(format)
            .bind(engine_version)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn rename_report(&self, id: &str, name: &str) -> AppResult<bool> {
        Ok(sqlx::query("UPDATE report SET name = ? WHERE id = ?")
            .bind(name)
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    pub async fn set_report_slo(&self, id: &str, json: Option<&str>) -> AppResult<bool> {
        Ok(sqlx::query("UPDATE report SET slo_config_json = ? WHERE id = ?")
            .bind(json)
            .bind(id)
            .execute(&self.pool)
            .await?
            .rows_affected()
            > 0)
    }

    pub async fn set_has_ai(&self, id: &str, v: bool) -> AppResult<()> {
        sqlx::query("UPDATE report SET has_ai_insights = ? WHERE id = ?")
            .bind(v)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Deletes a report with its jobs, insights and share links; `true` if the report existed.
    pub async fn delete_report(&self, id: &str) -> AppResult<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM share_link WHERE report_id = ?").bind(id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM insight WHERE report_id = ?").bind(id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM job WHERE report_id = ?").bind(id).execute(&mut *tx).await?;
        let n =
            sqlx::query("DELETE FROM report WHERE id = ?").bind(id).execute(&mut *tx).await?.rows_affected();
        tx.commit().await?;
        Ok(n > 0)
    }

    pub async fn set_gate(&self, id: &str, json: Option<&str>) -> AppResult<()> {
        sqlx::query("UPDATE report SET gate_json = ? WHERE id = ?")
            .bind(json)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Ready reports of the same project, scenario and environment created before
    /// `before` (a missing scenario or environment matches only a missing one), newest first.
    pub async fn earlier_runs(
        &self,
        id: &str,
        project: &str,
        scenario: Option<&str>,
        environment: Option<&str>,
        before: &str,
        limit: i64,
    ) -> AppResult<Vec<ReportRow>> {
        Ok(sqlx::query_as::<_, ReportRow>(&format!(
            "SELECT {REPORT_COLS} FROM report WHERE status = 'READY' AND id <> ? AND project = ? \
             AND scenario IS ? AND environment IS ? AND created_at < ? ORDER BY created_at DESC, id LIMIT ?"
        ))
        .bind(id)
        .bind(project)
        .bind(scenario)
        .bind(environment)
        .bind(before)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Ids of all reports, newest first.
    pub async fn report_ids_newest_first(&self) -> AppResult<Vec<String>> {
        Ok(sqlx::query("SELECT id FROM report ORDER BY created_at DESC, id")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| r.get::<String, _>("id"))
            .collect())
    }

    /// Writes all metadata columns of a report. A `run_id` held by another report is a
    /// conflict, unless that report failed, in which case it releases the id.
    pub async fn set_run_metadata(&self, id: &str, m: &RunMetadata) -> AppResult<()> {
        if let Some(run_id) = &m.run_id {
            let holder = sqlx::query("SELECT id, status FROM report WHERE run_id = ? AND id <> ?")
                .bind(run_id)
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
            if let Some(holder) = holder {
                let other: String = holder.get("id");
                if holder.get::<String, _>("status") != ReportStatus::Failed.db() {
                    return Err(AppError::Conflict(format!(
                        "run_id {run_id:?} already belongs to report {other}"
                    )));
                }
                sqlx::query("UPDATE report SET run_id = NULL WHERE id = ?")
                    .bind(&other)
                    .execute(&self.pool)
                    .await?;
            }
        }
        let json = |column: &str, map: &std::collections::BTreeMap<String, String>| {
            (!map.is_empty())
                .then(|| serde_json::to_string(map))
                .transpose()
                .map_err(|e| AppError::Internal(format!("serialising {column} of report {id}: {e}")))
        };
        let assignments: Vec<String> = TEXT_FIELDS.iter().map(|f| format!("{f} = ?")).collect();
        let sql = format!(
            "UPDATE report SET {}, tags = ?, run_context_json = ?, field_sources = ? WHERE id = ?",
            assignments.join(", ")
        );
        let mut query = sqlx::query(&sql);
        for field in TEXT_FIELDS {
            query = query.bind(m.get(field));
        }
        query
            .bind(json("tags", &m.tags)?)
            .bind(&m.run_context_json)
            .bind(json("field_sources", &m.field_sources)?)
            .bind(id)
            .execute(&self.pool)
            .await
            .map_err(|e| match e.as_database_error() {
                Some(d) if d.is_unique_violation() => {
                    AppError::Conflict(format!("run_id {:?} already belongs to another report", m.run_id))
                }
                _ => e.into(),
            })?;
        Ok(())
    }

    // ---- jobs ----------------------------------------------------------

    pub async fn create_job(&self, report_id: &str) -> AppResult<JobRow> {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO job (id, report_id, status, progress_pct, phase, message) VALUES (?, ?, 'QUEUED', 0.0, '', '')",
        )
        .bind(&id)
        .bind(report_id)
        .execute(&self.pool)
        .await?;
        self.job(&id).await?.ok_or_else(|| AppError::Internal(format!("job {id} vanished after insert")))
    }

    pub async fn job(&self, id: &str) -> AppResult<Option<JobRow>> {
        Ok(sqlx::query_as::<_, JobRow>("SELECT * FROM job WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn job_for_report(&self, report_id: &str) -> AppResult<Option<JobRow>> {
        Ok(sqlx::query_as::<_, JobRow>("SELECT * FROM job WHERE report_id = ? ORDER BY rowid DESC LIMIT 1")
            .bind(report_id)
            .fetch_optional(&self.pool)
            .await?)
    }

    pub async fn update_job_progress(&self, id: &str, pct: f64, phase: &str, message: &str) -> AppResult<()> {
        sqlx::query(
            "UPDATE job SET progress_pct = ?, phase = ?, message = ?,
             status = CASE WHEN status = 'QUEUED' THEN 'RUNNING' ELSE status END,
             started_at = CASE WHEN status = 'QUEUED' THEN ? ELSE started_at END WHERE id = ?",
        )
        .bind(pct)
        .bind(phase)
        .bind(message)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_job(
        &self,
        id: &str,
        status: JobStatus,
        phase: &str,
        message: &str,
        error: Option<&str>,
    ) -> AppResult<()> {
        let pct_sql = if status == JobStatus::Done { "100.0" } else { "progress_pct" };
        sqlx::query(&format!(
            "UPDATE job SET status = ?, phase = ?, message = ?, error_text = ?, ended_at = ?, progress_pct = {pct_sql} WHERE id = ?"
        ))
        .bind(status.db())
        .bind(phase)
        .bind(message)
        .bind(error)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Jobs that were mid-flight when the server stopped, as `(job_id, report_id)`.
    pub async fn interrupted_jobs(&self) -> AppResult<Vec<(String, String)>> {
        Ok(sqlx::query("SELECT id, report_id FROM job WHERE status IN ('RUNNING', 'QUEUED')")
            .fetch_all(&self.pool)
            .await?
            .iter()
            .map(|r| (r.get::<String, _>("id"), r.get::<String, _>("report_id")))
            .collect())
    }

    // ---- insights ------------------------------------------------------

    pub async fn add_insight(
        &self,
        report_id: &str,
        kind: &str,
        severity: &str,
        message: &str,
    ) -> AppResult<()> {
        sqlx::query("INSERT INTO insight (id, report_id, kind, severity, message) VALUES (?, ?, ?, ?, ?)")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(report_id)
            .bind(kind)
            .bind(severity)
            .bind(message)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn insights(&self, report_id: &str) -> AppResult<Vec<InsightRow>> {
        Ok(sqlx::query_as::<_, InsightRow>("SELECT * FROM insight WHERE report_id = ?")
            .bind(report_id)
            .fetch_all(&self.pool)
            .await?)
    }

    // ---- app settings --------------------------------------------------

    pub async fn setting(&self, key: &str) -> AppResult<Option<String>> {
        Ok(sqlx::query("SELECT value_encrypted FROM appsettings WHERE \"key\" = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?
            .map(|r| r.get::<String, _>("value_encrypted")))
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> AppResult<()> {
        sqlx::query(
            "INSERT INTO appsettings (\"key\", value_encrypted) VALUES (?, ?)
             ON CONFLICT(\"key\") DO UPDATE SET value_encrypted = excluded.value_encrypted",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q() -> ListQuery {
        ListQuery {
            search: None,
            status: None,
            project: None,
            scenario: None,
            environment: None,
            sort: SortKey::Created,
            descending: true,
            offset: 0,
            limit: 25,
        }
    }

    #[tokio::test]
    async fn report_lifecycle_and_listing() {
        let db = Db::memory().await.unwrap();
        let a = db.create_report("Alpha run", "a.jtl", 10).await.unwrap();
        let b = db.create_report("Beta_run 100%", "b.jtl", 20).await.unwrap();
        assert_eq!(a.status, "PENDING");
        assert!(a.created_iso().ends_with('Z') && a.created_iso().contains('T'));
        db.finish_report(
            &b.id,
            &ReportStats {
                size_bytes: 99,
                row_count: 5,
                parsed_row_count: 5,
                error_row_count: 0,
                duration_seconds: 1.5,
                tool: "jmeter".into(),
                format: "JMeter CSV (JTL)".into(),
                engine_version: "2.0.0".into(),
            },
        )
        .await
        .unwrap();
        let (rows, total) = db.list_reports(&q()).await.unwrap();
        assert_eq!((rows.len(), total), (2, 2));
        let search = ListQuery { search: Some("100%".into()), ..q() };
        let (rows, total) = db.list_reports(&search).await.unwrap();
        assert_eq!((rows.len(), total), (1, 1), "% is matched literally");
        assert_eq!(rows[0].id, b.id);
        let by_size = ListQuery { sort: SortKey::Size, descending: false, ..q() };
        assert_eq!(db.list_reports(&by_size).await.unwrap().0[0].id, a.id);
        let ready = ListQuery { status: Some(ReportStatus::Ready), ..q() };
        assert_eq!(db.list_reports(&ready).await.unwrap().1, 1);
        assert!(db.rename_report(&a.id, "Renamed").await.unwrap());
        assert_eq!(db.report(&a.id).await.unwrap().unwrap().name, "Renamed");
        assert!(db.delete_report(&a.id).await.unwrap());
        assert!(!db.delete_report(&a.id).await.unwrap());
    }

    #[tokio::test]
    async fn job_progress_marks_started_once_and_finishes() {
        let db = Db::memory().await.unwrap();
        let r = db.create_report("r", "f", 0).await.unwrap();
        let j = db.create_job(&r.id).await.unwrap();
        assert_eq!(j.status, "QUEUED");
        db.update_job_progress(&j.id, 10.0, "parse", "x").await.unwrap();
        let started = db.job(&j.id).await.unwrap().unwrap();
        assert_eq!(started.status, "RUNNING");
        let t0 = started.started_at.clone();
        db.update_job_progress(&j.id, 20.0, "parse", "y").await.unwrap();
        assert_eq!(db.job(&j.id).await.unwrap().unwrap().started_at, t0);
        db.finish_job(&j.id, JobStatus::Done, "done", "ok", None).await.unwrap();
        let done = db.job(&j.id).await.unwrap().unwrap();
        assert_eq!((done.status.as_str(), done.progress_pct), ("DONE", 100.0));
        assert!(db.interrupted_jobs().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn settings_upsert() {
        let db = Db::memory().await.unwrap();
        assert_eq!(db.setting("k").await.unwrap(), None);
        db.set_setting("k", "1").await.unwrap();
        db.set_setting("k", "2").await.unwrap();
        assert_eq!(db.setting("k").await.unwrap().as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn opens_a_database_created_by_the_python_app() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("py.db");
        {
            let opts = SqliteConnectOptions::new().filename(&path).create_if_missing(true);
            let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
            sqlx::query(SCHEMA[0]).execute(&pool).await.unwrap();
            sqlx::query(
                "INSERT INTO report VALUES ('old','Old','o.jtl','READY','2025-01-02 03:04:05.123456',5,3,3,0,1.0,NULL,NULL,0,NULL)",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let db = Db::open(&path).await.unwrap();
        let r = db.report("old").await.unwrap().unwrap();
        assert_eq!(r.run_metadata().unwrap(), RunMetadata::default());
        db.set_run_metadata("old", &meta("p", "s", "id-1")).await.unwrap();
        Db::open(&path).await.unwrap();
        assert_eq!(r.status_kind(), Some(ReportStatus::Ready));
        assert_eq!(r.tool, None);
        assert_eq!(r.created_iso(), "2025-01-02T03:04:05.123456Z");
    }

    fn meta(project: &str, scenario: &str, run_id: &str) -> RunMetadata {
        let mut m = RunMetadata::default();
        for (field, value) in [("project", project), ("scenario", scenario), ("run_id", run_id)] {
            if !value.is_empty() {
                m.set(field, value, "flag").unwrap();
            }
        }
        m
    }

    #[tokio::test]
    async fn run_metadata_round_trips_and_filters_the_list() {
        let db = Db::memory().await.unwrap();
        let a = db.create_report("a", "a", 0).await.unwrap();
        let _b = db.create_report("b", "b", 0).await.unwrap();
        let mut m = meta("checkout", "peak", "r1");
        m.set_tags_json(r#"{"k":"v"}"#, "flag").unwrap();
        let doc =
            r#"{"schema":"perfsage.run-context/1.0","run_id":"r1","project":"ignored-later","z":1,  "a":2}"#;
        m.apply_context(doc, None).unwrap();
        m.set("project", "checkout", "flag").unwrap();
        db.set_run_metadata(&a.id, &m).await.unwrap();
        assert_eq!(db.report(&a.id).await.unwrap().unwrap().run_metadata().unwrap(), m);

        let q = |project: &str, scenario: Option<&str>| ListQuery {
            search: None,
            status: None,
            project: Some(project.into()),
            scenario: scenario.map(Into::into),
            environment: None,
            sort: SortKey::Created,
            descending: true,
            offset: 0,
            limit: 10,
        };
        assert_eq!(db.list_reports(&q("checkout", None)).await.unwrap().1, 1);
        assert_eq!(db.list_reports(&q("checkout", Some("soak"))).await.unwrap().1, 0);
        assert_eq!(db.list_reports(&q("check", None)).await.unwrap().1, 0, "filters match exactly");
    }

    #[tokio::test]
    async fn run_ids_are_unique_until_the_holder_fails() {
        let db = Db::memory().await.unwrap();
        let a = db.create_report("a", "a", 0).await.unwrap();
        let b = db.create_report("b", "b", 0).await.unwrap();
        db.set_run_metadata(&a.id, &meta("p", "s", "same")).await.unwrap();
        db.set_run_metadata(&a.id, &meta("p", "s", "same")).await.unwrap();
        let err = db.set_run_metadata(&b.id, &meta("p", "s", "same")).await.unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)), "{err}");
        assert!(err.to_string().contains("same") && err.to_string().contains(&a.id), "{err}");
        db.set_report_status(&a.id, ReportStatus::Failed).await.unwrap();
        db.set_run_metadata(&b.id, &meta("p", "s", "same")).await.unwrap();
        assert_eq!(db.report(&a.id).await.unwrap().unwrap().run_id, None);
    }
}
