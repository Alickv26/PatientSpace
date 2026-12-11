//! SmartCare import API and persisted import jobs.
//!
//! Endpoints (admin only):
//!   - `POST /api/import/smartcare/dry-run` — count source records, write nothing
//!   - `POST /api/import/smartcare/run`     — start a background import job
//!   - `GET  /api/import/jobs/{id}`         — status, progress, report, error
//!
//! Jobs are persisted in the facility SQLite database so a restart cannot
//! silently lose an in-flight import; on boot, any `pending`/`running` row is
//! marked failed with an "interrupted by restart" message.

use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::{header::AUTHORIZATION, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use patientspace_smartcare_adapter::{
    dry_run, run, DryRunReport, FhirAdapterConfig, ImportConfig, ImportProgress, ValidationReport,
};

use crate::http::AppState;

// -----------------------------------------------------------------
// Persisted job store
// -----------------------------------------------------------------

/// SQLite-backed import job store.
#[derive(Clone)]
pub struct ImportJobs {
    pool: SqlitePool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportJob {
    pub id: String,
    /// `pending` | `running` | `succeeded` | `failed`
    pub status: String,
    pub source_url: String,
    pub target_url: String,
    pub created_at_unix_ms: u64,
    pub started_at_unix_ms: Option<u64>,
    pub finished_at_unix_ms: Option<u64>,
    pub progress: ImportProgress,
    pub report: Option<ValidationReport>,
    pub error: Option<String>,
}

impl ImportJobs {
    /// Create the job table if needed and return a store.
    pub async fn new(pool: SqlitePool) -> anyhow::Result<Self> {
        sqlx::query(
            r#"
            CREATE TABLE IF NOT EXISTS import_jobs (
                id                  TEXT PRIMARY KEY,
                status              TEXT NOT NULL,
                source_url          TEXT NOT NULL,
                target_url          TEXT NOT NULL,
                created_at_unix_ms  INTEGER NOT NULL,
                started_at_unix_ms  INTEGER,
                finished_at_unix_ms INTEGER,
                progress_json       TEXT NOT NULL DEFAULT '{}',
                report_json         TEXT,
                error               TEXT
            )
            "#,
        )
        .execute(&pool)
        .await?;
        Ok(Self { pool })
    }

    pub async fn create(&self, source_url: &str, target_url: &str) -> anyhow::Result<ImportJob> {
        let id = Uuid::now_v7().to_string();
        let now = now_ms() as i64;
        sqlx::query(
            r#"INSERT INTO import_jobs
               (id, status, source_url, target_url, created_at_unix_ms, progress_json)
               VALUES (?, 'pending', ?, ?, ?, '{}')"#,
        )
        .bind(&id)
        .bind(source_url)
        .bind(target_url)
        .bind(now)
        .execute(&self.pool)
        .await?;

        self.get(&id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("created job {id} but could not read it back"))
    }

    pub async fn mark_running(&self, id: &str) -> anyhow::Result<()> {
        sqlx::query(
            r#"UPDATE import_jobs
               SET status = 'running',
                   started_at_unix_ms = COALESCE(started_at_unix_ms, ?)
               WHERE id = ?"#,
        )
        .bind(now_ms() as i64)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn update_progress(&self, id: &str, progress: &ImportProgress) -> anyhow::Result<()> {
        let json = serde_json::to_string(progress)?;
        sqlx::query("UPDATE import_jobs SET progress_json = ? WHERE id = ?")
            .bind(json)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn finish_success(&self, id: &str, report: &ValidationReport) -> anyhow::Result<()> {
        let report_json = serde_json::to_string(report)?;
        sqlx::query(
            r#"UPDATE import_jobs
               SET status = 'succeeded',
                   report_json = ?,
                   finished_at_unix_ms = ?,
                   error = NULL
               WHERE id = ?"#,
        )
        .bind(report_json)
        .bind(now_ms() as i64)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn finish_failure(&self, id: &str, error: &str) -> anyhow::Result<()> {
        sqlx::query(
            r#"UPDATE import_jobs
               SET status = 'failed',
                   error = ?,
                   finished_at_unix_ms = ?
               WHERE id = ?"#,
        )
        .bind(error)
        .bind(now_ms() as i64)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// On boot, mark jobs that were in flight when the process stopped.
    pub async fn mark_interrupted(&self) -> anyhow::Result<u64> {
        let result = sqlx::query(
            r#"UPDATE import_jobs
               SET status = 'failed',
                   error = 'interrupted by restart',
                   finished_at_unix_ms = ?
               WHERE status IN ('pending', 'running')"#,
        )
        .bind(now_ms() as i64)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    pub async fn get(&self, id: &str) -> anyhow::Result<Option<ImportJob>> {
        let row = sqlx::query(
            r#"SELECT id, status, source_url, target_url, created_at_unix_ms,
                      started_at_unix_ms, finished_at_unix_ms, progress_json,
                      report_json, error
               FROM import_jobs WHERE id = ?"#,
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        let progress = row
            .try_get::<String, _>("progress_json")
            .ok()
            .and_then(|s| serde_json::from_str::<ImportProgress>(&s).ok())
            .unwrap_or_default();
        let report = row
            .try_get::<Option<String>, _>("report_json")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<ValidationReport>(&s).ok());

        Ok(Some(ImportJob {
            id: row.try_get("id")?,
            status: row.try_get("status")?,
            source_url: row.try_get("source_url")?,
            target_url: row.try_get("target_url")?,
            created_at_unix_ms: row.try_get::<i64, _>("created_at_unix_ms")?.max(0) as u64,
            started_at_unix_ms: row
                .try_get::<Option<i64>, _>("started_at_unix_ms")?
                .map(|v| v.max(0) as u64),
            finished_at_unix_ms: row
                .try_get::<Option<i64>, _>("finished_at_unix_ms")?
                .map(|v| v.max(0) as u64),
            progress,
            report,
            error: row.try_get("error")?,
        }))
    }

    pub async fn list_recent(&self, limit: u32) -> anyhow::Result<Vec<ImportJob>> {
        let rows =
            sqlx::query("SELECT id FROM import_jobs ORDER BY created_at_unix_ms DESC LIMIT ?")
                .bind(limit as i64)
                .fetch_all(&self.pool)
                .await?;
        let mut jobs = Vec::new();
        for row in rows {
            let id: String = row.try_get("id")?;
            if let Some(job) = self.get(&id).await? {
                jobs.push(job);
            }
        }
        Ok(jobs)
    }
}

// -----------------------------------------------------------------
// HTTP handlers
// -----------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ImportRequest {
    /// SmartCare HIE FHIR base URL, e.g. `http://127.0.0.1:9090/fhir`.
    pub source_url: String,
    #[serde(default)]
    pub bearer_token: String,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

fn default_page_size() -> u32 {
    100
}

impl ImportRequest {
    fn to_config(&self, target_url: &str) -> ImportConfig {
        ImportConfig {
            source: FhirAdapterConfig {
                base_url: self.source_url.clone(),
                bearer_token: self.bearer_token.clone(),
                page_size: self.page_size,
            },
            target_url: target_url.to_string(),
            target_bearer_token: String::new(),
        }
    }
}

/// `POST /api/import/smartcare/dry-run`.
pub async fn dry_run_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportRequest>,
) -> Response {
    if let Some(response) = authorize(&state, &headers) {
        return response;
    }

    let config = req.to_config(&state.import_base_url);
    match tokio::task::spawn_blocking(move || dry_run(&config, &mut |_| {})).await {
        Ok(Ok(report)) => (StatusCode::OK, Json(report)).into_response(),
        Ok(Err(e)) => internal_error(format!("dry run failed: {e}")),
        Err(e) => internal_error(format!("dry run task failed: {e}")),
    }
}

/// `POST /api/import/smartcare/run` — returns `202` with a `job_id`.
pub async fn start_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportRequest>,
) -> Response {
    if let Some(response) = authorize(&state, &headers) {
        return response;
    }

    let Some(jobs) = state.import_jobs.clone() else {
        return internal_error("import job store is not configured".to_string());
    };

    let job = match jobs.create(&req.source_url, &state.import_base_url).await {
        Ok(job) => job,
        Err(e) => return internal_error(format!("create import job: {e}")),
    };
    let job_id = job.id.clone();
    let response_job_id = job_id.clone();
    let config = req.to_config(&state.import_base_url);

    let handle = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = handle.block_on(jobs.mark_running(&job_id)) {
            tracing::error!(job_id = %job_id, error = %e, "could not mark import job running");
        }

        let mut last_phase = String::new();
        let mut last_persist = Instant::now();
        let mut first = true;
        let result = run(&config, &mut |progress| {
            let phase_changed = progress.phase != last_phase;
            let due =
                first || phase_changed || last_persist.elapsed() >= Duration::from_millis(250);
            if due {
                if let Err(e) = handle.block_on(jobs.update_progress(&job_id, progress)) {
                    tracing::warn!(job_id = %job_id, error = %e, "could not persist import progress");
                }
                first = false;
                last_phase = progress.phase.clone();
                last_persist = Instant::now();
            }
        });

        match result {
            Ok(report) => {
                tracing::info!(
                    job_id = %job_id,
                    status = ?report.status,
                    "SmartCare import finished"
                );
                if let Err(e) = handle.block_on(jobs.finish_success(&job_id, &report)) {
                    tracing::error!(job_id = %job_id, error = %e, "could not persist import report");
                }
            }
            Err(e) => {
                tracing::error!(job_id = %job_id, error = %e, "SmartCare import failed");
                if let Err(db_err) = handle.block_on(jobs.finish_failure(&job_id, &e.to_string())) {
                    tracing::error!(job_id = %job_id, error = %db_err, "could not persist import failure");
                }
            }
        }
    });

    (
        StatusCode::ACCEPTED,
        Json(json!({ "job_id": response_job_id, "status": "pending" })),
    )
        .into_response()
}

/// `GET /api/import/jobs/{id}`.
pub async fn get_job(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(response) = authorize(&state, &headers) {
        return response;
    }

    let Some(jobs) = state.import_jobs.as_ref() else {
        return internal_error("import job store is not configured".to_string());
    };

    match jobs.get(&id).await {
        Ok(Some(job)) => (StatusCode::OK, Json(job)).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "resourceType": "OperationOutcome",
                "issue": [{
                    "severity": "error",
                    "code": "not-found",
                    "diagnostics": format!("import job {id} not found"),
                }],
            })),
        )
            .into_response(),
        Err(e) => internal_error(format!("read import job: {e}")),
    }
}

/// `GET /api/import/jobs` — recent jobs (admin convenience).
pub async fn list_jobs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(response) = authorize(&state, &headers) {
        return response;
    }

    let Some(jobs) = state.import_jobs.as_ref() else {
        return internal_error("import job store is not configured".to_string());
    };

    match jobs.list_recent(20).await {
        Ok(jobs) => (StatusCode::OK, Json(json!({ "jobs": jobs }))).into_response(),
        Err(e) => internal_error(format!("list import jobs: {e}")),
    }
}

// -----------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------

fn authorize(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    if let Some(expected) = state.admin_token.as_deref() {
        let provided = headers
            .get(AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|value| {
                value
                    .split_once(' ')
                    .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
                    .map(|(_, token)| token.trim())
            });
        return match provided {
            Some(token) if constant_time_eq(token, expected) => None,
            _ => Some(
                (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({
                        "resourceType": "OperationOutcome",
                        "issue": [{
                            "severity": "error",
                            "code": "login",
                            "diagnostics": "missing or invalid admin bearer token",
                        }],
                    })),
                )
                    .into_response(),
            ),
        };
    }

    if !state.import_allow_unauthenticated {
        return Some(
            (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "resourceType": "OperationOutcome",
                    "issue": [{
                        "severity": "error",
                        "code": "forbidden",
                        "diagnostics": "import is disabled on a non-loopback bind; \
                                       set PATIENTSPACE_ADMIN_TOKEN to enable it",
                    }],
                })),
            )
                .into_response(),
        );
    }

    None
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

fn internal_error(message: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "resourceType": "OperationOutcome",
            "issue": [{
                "severity": "error",
                "code": "exception",
                "diagnostics": message,
            }],
        })),
    )
        .into_response()
}

fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// JSON shape used by the UI for a dry-run preview.
pub fn dry_run_json(report: &DryRunReport) -> Value {
    json!({
        "resources": report.resources,
        "total": report.total,
        "errors": report.errors,
        "duration_ms": report.duration_ms,
    })
}
