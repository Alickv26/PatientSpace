//! Axum handlers for the FHIR REST facade.
//!
//! Endpoints:
//!   - `GET  /health`                        — liveness probe + envelope count
//!   - `POST /fhir/Patient`                  — create a Patient (seals + ingests a PSEP envelope)
//!   - `GET  /fhir/Patient`                  — list Patients (paginated, with optional identifier search)
//!   - `GET  /fhir/Patient/{id}`             — fetch a single Patient by resource_id
//!   - `POST /fhir/{type}`                   — create any FHIR resource (Encounter, Observation, etc.)
//!   - `GET  /fhir/{type}`                   — list any FHIR resource type (with scoping filters)
//!   - `GET  /fhir/{type}/{id}`             — fetch any FHIR resource by resource_id
//!   - `PUT  /fhir/{type}/{id}`             — append a new version of a resource
//!
//! All write paths go through [`patientspace_sync::EnvelopeBuilder`] — the
//! local SQLite log is the source of truth, never bypassed. Reads decrypt
//! the latest version of each resource with the facility's keypair.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json};
use patientspace_fhir::patient::SMARTCARE_SOURCE_ID_EXTENSION;
use patientspace_shared::{ClinicianId, FacilityId, ResourceId, ResourceKind, VersionId};
use patientspace_sync::{
    detect_conflicts, Envelope, EnvelopeBuilder, EventLog, FacilityKeypair, FacilityPublicKeys,
    FacilityRecord, SyncStatus, VectorClock, SYNC_STATE_LAST_PUSH_MS,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

/// Shared state handed to every axum handler.
///
/// Cheaply clonable — `EventLog` wraps a `SqlitePool` internally, and the
/// `FacilityKeypair` is hidden behind an `Arc` so we never clone the
/// secret signing/encryption material.
#[derive(Clone)]
pub struct AppState {
    pub facility_id: FacilityId,
    pub keypair: Arc<FacilityKeypair>,
    pub log: EventLog,
    /// Peer facilities whose public keys should be included as envelope
    /// recipients so they can decrypt records authored here.
    pub recipients: Arc<Vec<(FacilityId, FacilityPublicKeys)>>,
    /// Configured hub URL (for status reporting).
    pub hub_url: Option<String>,
    /// Whether the sync agent is enabled.
    pub sync_enabled: bool,
    /// Live sync status, if the agent was started.
    pub sync_status: Option<Arc<SyncStatus>>,
    /// Optional admin bearer token guarding the import API.
    pub admin_token: Option<String>,
    /// Persisted import jobs, if the import API is enabled.
    pub import_jobs: Option<crate::import::ImportJobs>,
    /// Base URL the import pipeline uses to write back into this facility.
    pub import_base_url: String,
    /// Whether unauthenticated imports are allowed (loopback bind only).
    pub import_allow_unauthenticated: bool,
}

/// Query parameters accepted by `GET /fhir/Patient`.
#[derive(Debug, Deserialize, Default)]
pub struct PatientQuery {
    /// Page size. Defaults to 50, clamped to `[1, 200]`.
    #[serde(rename = "_count")]
    pub count: Option<u32>,
    /// Page offset (zero-based). Defaults to 0.
    #[serde(rename = "_offset")]
    pub offset: Option<u32>,
    /// Optional identifier filter. Accepts either `value` (matches any
    /// identifier regardless of system) or `system|value` (matches the
    /// given system URL exactly).
    pub identifier: Option<String>,
    /// Optional provenance filter: matches the `smartcare-source-id`
    /// extension. Used by the import pipeline to make re-runs idempotent.
    pub source_id: Option<String>,
}

/// Query parameters accepted by `GET /fhir/{resource_type}`.
///
/// Filters are applied after decrypting each latest version (v0.1 has no
/// server-side index on encrypted payloads). The goal is correctness and
/// patient scoping now; Phase 7 adds indexes.
#[derive(Debug, Deserialize, Default)]
pub struct ResourceQuery {
    #[serde(rename = "_count")]
    pub count: Option<u32>,
    #[serde(rename = "_offset")]
    pub offset: Option<u32>,
    /// Patient reference filter. Accepts `U-...`, `Patient/U-...`, and
    /// `urn:uuid:...` forms.
    pub patient: Option<String>,
    /// Generic subject reference filter (treated like `patient`).
    pub subject: Option<String>,
    /// Encounter reference filter for Observations, Conditions,
    /// MedicationRequests, and MedicationDispenses.
    pub encounter: Option<String>,
    /// Code filter: matches `code`, `medicationCodeableConcept`,
    /// `vaccineCode`, or `reasonCode` codings (LOINC / ICD-10 / ATC).
    pub code: Option<String>,
    /// Exact resource status (e.g. `final`, `active`, `completed`).
    pub status: Option<String>,
    /// Lower date bound (inclusive), `YYYY-MM-DD` or RFC 3339.
    #[serde(alias = "date")]
    pub date_from: Option<String>,
    /// Upper date bound (inclusive), `YYYY-MM-DD` or RFC 3339.
    pub date_to: Option<String>,
    /// Identifier filter for resources that carry identifiers.
    pub identifier: Option<String>,
    /// Provenance filter used by the import pipeline.
    pub source_id: Option<String>,
}

// -----------------------------------------------------------------
// Handlers
// -----------------------------------------------------------------

/// `GET /health` — liveness + diagnostics.
pub async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let envelope_count = state.log.count().await.unwrap_or(0);
    Json(json!({
        "status": "ok",
        "facility_id": state.facility_id.as_str(),
        "version": env!("CARGO_PKG_VERSION"),
        "envelope_count": envelope_count,
    }))
}

/// `GET /api/sync/status` — sync agent health + pending-push count.
///
/// The frontend uses this to show an accurate badge instead of equating total
/// records with pending sync.
pub async fn sync_status(State(state): State<AppState>) -> impl IntoResponse {
    let total_envelopes = state.log.count().await.unwrap_or(0);

    let watermark = decode_watermark(
        state
            .log
            .get_sync_state(&state.facility_id, SYNC_STATE_LAST_PUSH_MS)
            .await
            .ok()
            .flatten(),
    );
    let pending_push = state
        .log
        .count_pending_push(&state.facility_id, watermark.unwrap_or(0))
        .await
        .unwrap_or(0);

    let snapshot = state.sync_status.as_ref().map(|s| s.snapshot());

    Json(json!({
        "facility_id": state.facility_id.as_str(),
        "enabled": state.sync_enabled,
        "hub_url": state.hub_url,
        "running": snapshot.as_ref().map(|s| s.running).unwrap_or(false),
        "total_envelopes": total_envelopes,
        "pending_push": pending_push,
        "last_push_watermark_unix_ms": watermark,
        "last_attempt_unix_ms": snapshot.as_ref().and_then(|s| s.last_attempt_unix_ms),
        "last_success_unix_ms": snapshot.as_ref().and_then(|s| s.last_success_unix_ms),
        "last_error": snapshot.as_ref().and_then(|s| s.last_error.clone()),
        "last_envelopes_pushed": snapshot.as_ref().map(|s| s.envelopes_pushed).unwrap_or(0),
        "last_envelopes_pulled": snapshot.as_ref().map(|s| s.envelopes_pulled).unwrap_or(0),
        "last_envelopes_rejected": snapshot.as_ref().map(|s| s.envelopes_rejected).unwrap_or(0),
    }))
}

/// `GET /api/facility` — this facility's public keys.
///
/// The response is the same shape as one entry in the hub registry /
/// recipients files, so it can be handed to `patientspace-hub register` or
/// pasted into a registry JSON array. Only public keys are exposed.
pub async fn facility_identity(State(state): State<AppState>) -> impl IntoResponse {
    let keys = state.keypair.public_keys();
    let record = FacilityRecord::from_keys(state.facility_id.as_str(), &keys);
    Json(json!({
        "facility_id": record.facility_id,
        "verifying_key": record.verifying_key,
        "encryption_key": record.encryption_key,
    }))
}

/// `POST /fhir/Patient` — create a new Patient.
///
/// Parses the request body as a FHIR Patient JSON object, assigns a fresh
/// `resource_id` (overwriting any client-supplied `id`), seals it into a
/// PSEP envelope addressed to the local facility, and ingests the envelope
/// into the event log. Returns `201 Created` with the canonical Patient JSON.
pub async fn create_patient(State(state): State<AppState>, body: Bytes) -> impl IntoResponse {
    // 1. Parse body as JSON.
    let mut patient: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return outcome(StatusCode::BAD_REQUEST, "invalid", &e.to_string()),
    };

    // 2. Validate / set resourceType.
    match patient.get("resourceType").and_then(Value::as_str) {
        Some("Patient") => {}
        Some(other) => {
            return outcome(
                StatusCode::BAD_REQUEST,
                "invalid",
                &format!("expected resourceType=Patient, got {other}"),
            );
        }
        None => {
            patient["resourceType"] = json!("Patient");
        }
    }

    // 3. Assign a fresh resource_id. The server is authoritative for ids.
    let resource_id = ResourceId::new();
    patient["id"] = json!(resource_id.to_string());

    // 4. Serialize canonical bytes for the envelope payload.
    let plaintext = match serde_json::to_vec(&patient) {
        Ok(b) => b,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    // 5. Build the envelope. Genesis version (no parents) with the next
    //    monotonic vector clock for the authoring facility.
    let author_pub = state.keypair.public_keys();
    let vector_clock = next_vector_clock(&state).await;
    let builder = EnvelopeBuilder {
        version_id: VersionId::new(),
        resource_id: resource_id.clone(),
        resource_type: "Patient".to_string(),
        vector_clock,
        parent_version_ids: vec![],
        author_facility_id: state.facility_id.clone(),
        author_clinician_id: ClinicianId::new(),
        created_at_unix_ms: now_unix_ms(),
        kind: ResourceKind::Clinical,
        plaintext,
    };

    // 6. Seal — the facility plus every configured peer can decrypt the event.
    let mut recipients: Vec<(&FacilityId, &FacilityPublicKeys)> =
        vec![(&state.facility_id, &author_pub)];
    for (facility_id, keys) in state.recipients.iter() {
        recipients.push((facility_id, keys));
    }
    let envelope = match builder.seal(state.keypair.as_ref(), &recipients) {
        Ok(e) => e,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    // 7. Ingest into the append-only log.
    if let Err(e) = state.log.ingest(&envelope).await {
        return outcome(
            StatusCode::INTERNAL_SERVER_ERROR,
            "exception",
            &e.to_string(),
        );
    }

    // 8. 201 Created with the canonical Patient JSON.
    (StatusCode::CREATED, Json(patient))
}

/// `GET /fhir/Patient/{id}` — fetch a single Patient by resource_id.
///
/// Resolves to the latest version of the resource known to the local log.
/// If the resource has concurrent versions (a conflict), the response is
/// annotated with a PatientSpace conflict extension.
pub async fn get_patient(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let resource_id = match parse_resource_id(&id) {
        Some(r) => r,
        None => {
            return outcome(
                StatusCode::NOT_FOUND,
                "not-found",
                &format!("Patient {id} not found"),
            );
        }
    };

    // Latest version of the resource.
    let latest = match state.log.latest_for_resource(&resource_id).await {
        Ok(env) => env,
        Err(patientspace_sync::LogError::NotFound(_)) => {
            return outcome(
                StatusCode::NOT_FOUND,
                "not-found",
                &format!("Patient {id} not found"),
            );
        }
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    // Decrypt with the facility keypair.
    let plaintext = match latest.open(&state.facility_id, state.keypair.as_ref()) {
        Ok(b) => b,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    let mut patient: Value = match serde_json::from_slice(&plaintext) {
        Ok(v) => v,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    // Conflict check: scan all known versions of this resource for any
    // concurrent pair. If found, annotate the response with a PatientSpace
    // conflict extension so the clinician UI can surface it.
    let all_versions = state
        .log
        .list_by_resource(&resource_id)
        .await
        .unwrap_or_default();
    let conflicts = detect_conflicts(&all_versions);
    if !conflicts.is_empty() {
        let ext = json!({
            "url": "http://patientspace.org/fhir/StructureDefinition/conflict",
            "valueString": format!("{} unresolved conflict(s)", conflicts.len()),
        });
        match patient.get_mut("extension").and_then(Value::as_array_mut) {
            Some(arr) => arr.push(ext),
            None => {
                patient["extension"] = json!([ext]);
            }
        }
    }

    (StatusCode::OK, Json(patient))
}

/// `GET /fhir/Patient` — list/search Patients.
///
/// Pagination via `_count` / `_offset`. Optional `identifier` filter supports
/// both `value` and `system|value` formats. Returns a FHIR searchset Bundle.
pub async fn list_patients(
    State(state): State<AppState>,
    Query(q): Query<PatientQuery>,
) -> impl IntoResponse {
    let count = q.count.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);

    // Pull a generous batch of recent Patient envelopes, decrypt each, and
    // dedup to the latest version per resource_id.
    let envelopes = match state.log.list_by_type("Patient", 10_000).await {
        Ok(v) => v,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    // list_by_type returns newest-first. Group all versions by resource so we
    // can both pick the latest and flag concurrent versions (conflicts).
    let mut versions_per_resource: HashMap<Uuid, Vec<Envelope>> = HashMap::new();
    for env in envelopes {
        versions_per_resource
            .entry(env.resource_id)
            .or_default()
            .push(env);
    }

    let mut conflicted: HashSet<Uuid> = HashSet::new();
    let mut latest: Vec<Envelope> = Vec::new();
    for (resource_id, versions) in versions_per_resource {
        if !detect_conflicts(&versions).is_empty() {
            conflicted.insert(resource_id);
        }
        if let Some(latest_version) = versions
            .into_iter()
            .max_by_key(|env| env.created_at_unix_ms)
        {
            latest.push(latest_version);
        }
    }
    // Stable order by created_at desc (descending).
    latest.sort_by(|a, b| b.created_at_unix_ms.cmp(&a.created_at_unix_ms));

    // Decrypt + filter.
    let mut matches: Vec<Value> = Vec::new();
    for env in &latest {
        let plaintext = match env.open(&state.facility_id, state.keypair.as_ref()) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let mut patient: Value = match serde_json::from_slice(&plaintext) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if let Some(filter) = q.identifier.as_deref() {
            if !patient_matches_identifier(&patient, filter) {
                continue;
            }
        }
        if let Some(source_id) = q.source_id.as_deref() {
            if !resource_matches_source_id(&patient, source_id) {
                continue;
            }
        }
        if conflicted.contains(&env.resource_id) {
            let ext = json!({
                "url": "http://patientspace.org/fhir/StructureDefinition/conflict",
                "valueString": "unresolved conflict(s)",
            });
            match patient.get_mut("extension").and_then(Value::as_array_mut) {
                Some(arr) => arr.push(ext),
                None => patient["extension"] = json!([ext]),
            }
        }
        matches.push(patient);
    }

    let total = matches.len() as u32;
    let paged: Vec<Value> = matches
        .into_iter()
        .skip(offset as usize)
        .take(count as usize)
        .collect();

    let bundle = json!({
        "resourceType": "Bundle",
        "type": "searchset",
        "total": total,
        "entry": paged.into_iter().map(|p| json!({ "resource": p })).collect::<Vec<_>>(),
    });

    (StatusCode::OK, Json(bundle))
}

// -----------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------

/// Build a FHIR OperationOutcome JSON response tuple.
fn outcome(status: StatusCode, severity: &str, diagnostics: &str) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(json!({
            "resourceType": "OperationOutcome",
            "issue": [{
                "severity": severity,
                "code": "exception",
                "diagnostics": diagnostics,
            }],
        })),
    )
}

/// Parse a Patient id from a path segment.
///
/// Accepts both `U-{uuid}` (the canonical PatientSpace format) and a bare
/// `{uuid}`. Returns `None` if neither parses.
fn parse_resource_id(s: &str) -> Option<ResourceId> {
    let raw = s.strip_prefix("U-").unwrap_or(s);
    Uuid::parse_str(raw).ok().map(ResourceId)
}

/// Check whether a Patient's `identifier` array matches the given filter.
///
/// `filter` is either `"value"` (matches any identifier whose `value` equals
/// the filter) or `"system|value"` (matches an identifier whose `system` and
/// `value` both match).
fn patient_matches_identifier(patient: &Value, filter: &str) -> bool {
    let Some(identifiers) = patient.get("identifier").and_then(Value::as_array) else {
        return false;
    };
    let (filter_system, filter_value) = match filter.split_once('|') {
        Some((sys, val)) => (Some(sys), val),
        None => (None, filter),
    };
    identifiers.iter().any(|id| {
        let val = id.get("value").and_then(Value::as_str).unwrap_or("");
        if val != filter_value {
            return false;
        }
        match filter_system {
            None => true,
            Some(sys) => id
                .get("system")
                .and_then(Value::as_str)
                .is_some_and(|s| s == sys),
        }
    })
}

/// Match a resource's `smartcare-source-id` provenance extension.
fn resource_matches_source_id(resource: &Value, filter: &str) -> bool {
    resource
        .get("extension")
        .and_then(Value::as_array)
        .is_some_and(|extensions| {
            extensions.iter().any(|ext| {
                ext.get("url").and_then(Value::as_str) == Some(SMARTCARE_SOURCE_ID_EXTENSION)
                    && ext.get("valueString").and_then(Value::as_str) == Some(filter)
            })
        })
}

/// Reduce a FHIR reference to a bare id for comparison.
///
/// Accepts `U-...`, `Patient/U-...`, `urn:uuid:...`, and absolute URLs. The
/// last path segment is used so a patient link and a resource's
/// `subject.reference` compare equal regardless of prefix style.
fn bare_reference(reference: &str) -> &str {
    let reference = reference.trim();
    let reference = reference.strip_prefix("urn:uuid:").unwrap_or(reference);
    reference.rsplit('/').next().unwrap_or(reference)
}

/// Match a reference field (`subject`, `encounter`, ...) against a filter.
fn reference_matches(resource: &Value, field: &str, filter: &str) -> bool {
    let Some(reference) = resource
        .get(field)
        .and_then(|v| v.get("reference"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    bare_reference(reference) == bare_reference(filter)
}

/// Match a CodeableConcept (or array of Coding) against `code` or
/// `system|code`, covering LOINC, ICD-10, and ATC codings.
fn coding_matches(concept: &Value, filter: &str) -> bool {
    let codings: &[Value] = if let Some(arr) = concept.as_array() {
        arr
    } else if let Some(arr) = concept.get("coding").and_then(Value::as_array) {
        arr
    } else {
        return false;
    };

    let (filter_system, filter_code) = match filter.split_once('|') {
        Some((sys, code)) => (Some(sys), code),
        None => (None, filter),
    };

    codings.iter().any(|coding| {
        let code = coding.get("code").and_then(Value::as_str).unwrap_or("");
        if code != filter_code {
            return false;
        }
        match filter_system {
            None => true,
            Some(sys) => coding
                .get("system")
                .and_then(Value::as_str)
                .is_some_and(|s| s == sys),
        }
    })
}

/// Match a resource's clinical code fields.
fn resource_matches_code(resource: &Value, filter: &str) -> bool {
    const CONCEPT_FIELDS: &[&str] = &["code", "medicationCodeableConcept", "vaccineCode"];
    if CONCEPT_FIELDS.iter().any(|field| {
        resource
            .get(field)
            .is_some_and(|v| coding_matches(v, filter))
    }) {
        return true;
    }

    const CONCEPT_ARRAYS: &[&str] = &["reasonCode", "category"];
    CONCEPT_ARRAYS.iter().any(|field| {
        resource
            .get(field)
            .and_then(Value::as_array)
            .is_some_and(|values| values.iter().any(|v| coding_matches(v, filter)))
    })
}

/// The clinically relevant date of a resource, as an ISO 8601 string.
fn resource_date(resource: &Value) -> Option<&str> {
    const DATE_FIELDS: &[&str] = &[
        "effectiveDateTime",
        "authoredOn",
        "issued",
        "occurrenceDateTime",
        "recordedDate",
        "whenHandedOver",
        "whenPrepared",
        "date",
    ];
    for field in DATE_FIELDS {
        if let Some(value) = resource.get(field).and_then(Value::as_str) {
            return Some(value);
        }
    }

    const PERIOD_FIELDS: &[&str] = &["period", "effectivePeriod", "occurrencePeriod"];
    for field in PERIOD_FIELDS {
        if let Some(start) = resource
            .get(field)
            .and_then(|v| v.get("start"))
            .and_then(Value::as_str)
        {
            return Some(start);
        }
    }
    None
}

/// Expand a date-only bound to a full instant so string comparison is safe.
fn date_bound(value: &str, end: bool) -> String {
    if value.len() == 10 {
        if end {
            format!("{value}T23:59:59.999Z")
        } else {
            format!("{value}T00:00:00Z")
        }
    } else {
        value.to_string()
    }
}

/// Compare a resource date against optional inclusive bounds.
fn date_in_range(date: &str, from: Option<&str>, to: Option<&str>) -> bool {
    // A date-only resource value sorts before any instant on the same day;
    // expand it to midnight so it is included by a date-only lower bound.
    let date = if date.len() == 10 {
        format!("{date}T00:00:00Z")
    } else {
        date.to_string()
    };
    if let Some(from) = from {
        if date.as_str() < date_bound(from, false).as_str() {
            return false;
        }
    }
    if let Some(to) = to {
        if date.as_str() > date_bound(to, true).as_str() {
            return false;
        }
    }
    true
}

/// Apply all supported filters to a decrypted resource.
///
/// Returns `false` if any supplied filter does not match. Missing structured
/// fields never match a supplied filter; resources without the relevant
/// field are excluded rather than leaking into a scoped query.
fn resource_matches_query(resource: &Value, q: &ResourceQuery) -> bool {
    if let Some(identifier) = q.identifier.as_deref() {
        if !patient_matches_identifier(resource, identifier) {
            return false;
        }
    }
    if let Some(source_id) = q.source_id.as_deref() {
        if !resource_matches_source_id(resource, source_id) {
            return false;
        }
    }

    if let Some(filter) = q.patient.as_deref().or(q.subject.as_deref()) {
        if !(reference_matches(resource, "subject", filter)
            || reference_matches(resource, "patient", filter))
        {
            return false;
        }
    }

    if let Some(filter) = q.encounter.as_deref() {
        if !(reference_matches(resource, "encounter", filter)
            || reference_matches(resource, "context", filter))
        {
            return false;
        }
    }

    if let Some(filter) = q.code.as_deref() {
        if !resource_matches_code(resource, filter) {
            return false;
        }
    }

    if let Some(filter) = q.status.as_deref() {
        if resource.get("status").and_then(Value::as_str) != Some(filter) {
            return false;
        }
    }

    if q.date_from.is_some() || q.date_to.is_some() {
        let Some(date) = resource_date(resource) else {
            return false;
        };
        if !date_in_range(date, q.date_from.as_deref(), q.date_to.as_deref()) {
            return false;
        }
    }

    true
}

/// Compute the next vector clock for a locally authored version.
///
/// PSEP vector clocks are monotonic per facility: take the facility's highest
/// observed counter (across all resources) and increment it. Using a fresh
/// clock at counter 1 for every write would make later writes invisible to
/// peers, who only pull counters above what they have already seen.
async fn next_vector_clock(state: &AppState) -> VectorClock {
    let mut vc = state
        .log
        .global_vector_clock()
        .await
        .unwrap_or_else(|_| VectorClock::new());
    let next = vc.get(&state.facility_id).saturating_add(1);
    vc.observe(&state.facility_id, next);
    vc
}

/// Decode the little-endian u64 push watermark stored in `sync_state`.
fn decode_watermark(bytes: Option<Vec<u8>>) -> Option<u64> {
    let bytes = bytes?;
    if bytes.len() != 8 {
        return None;
    }
    let arr: [u8; 8] = bytes.as_slice().try_into().ok()?;
    let value = u64::from_le_bytes(arr);
    if value == 0 {
        None
    } else {
        Some(value)
    }
}

/// Current unix time in milliseconds. Wraps to 0 if the system clock is
/// before the epoch (which would be a much bigger problem than this function).
fn now_unix_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// -----------------------------------------------------------------
// Generic FHIR resource endpoints (Encounter, Observation, etc.)
// -----------------------------------------------------------------

/// `POST /fhir/{type}` — create any FHIR resource.
pub async fn create_resource(
    State(state): State<AppState>,
    Path(resource_type): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let mut resource: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return outcome(StatusCode::BAD_REQUEST, "invalid", &e.to_string()),
    };

    match resource.get("resourceType").and_then(Value::as_str) {
        Some(rt) if rt == resource_type => {}
        Some(other) => {
            return outcome(
                StatusCode::BAD_REQUEST,
                "invalid",
                &format!("expected resourceType={resource_type}, got {other}"),
            );
        }
        None => {
            resource["resourceType"] = json!(resource_type);
        }
    }

    let resource_id = ResourceId::new();
    resource["id"] = json!(resource_id.to_string());

    let plaintext = match serde_json::to_vec(&resource) {
        Ok(b) => b,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    let author_pub = state.keypair.public_keys();
    let vector_clock = next_vector_clock(&state).await;
    let builder = EnvelopeBuilder {
        version_id: VersionId::new(),
        resource_id: resource_id.clone(),
        resource_type: resource_type.clone(),
        vector_clock,
        parent_version_ids: vec![],
        author_facility_id: state.facility_id.clone(),
        author_clinician_id: ClinicianId::new(),
        created_at_unix_ms: now_unix_ms(),
        kind: ResourceKind::Clinical,
        plaintext,
    };

    let mut recipients: Vec<(&FacilityId, &FacilityPublicKeys)> =
        vec![(&state.facility_id, &author_pub)];
    for (facility_id, keys) in state.recipients.iter() {
        recipients.push((facility_id, keys));
    }
    let envelope = match builder.seal(state.keypair.as_ref(), &recipients) {
        Ok(e) => e,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    if let Err(e) = state.log.ingest(&envelope).await {
        return outcome(
            StatusCode::INTERNAL_SERVER_ERROR,
            "exception",
            &e.to_string(),
        );
    }

    tracing::info!(%resource_type, %resource_id, "FHIR resource created");
    (StatusCode::CREATED, Json(resource))
}

/// `PUT /fhir/{type}/{id}` — append a new version of an existing resource.
///
/// The resource id is stable; each update seals a new envelope whose parent
/// is the current latest version. This is used by the clinical workflow to
/// move an Encounter or MedicationRequest to a new status without creating a
/// duplicate resource.
pub async fn update_resource(
    State(state): State<AppState>,
    Path((resource_type, id)): Path<(String, String)>,
    body: Bytes,
) -> impl IntoResponse {
    let resource_id = match parse_resource_id(&id) {
        Some(r) => r,
        None => {
            return outcome(
                StatusCode::NOT_FOUND,
                "not-found",
                &format!("{resource_type} {id} not found"),
            )
        }
    };

    let mut resource: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return outcome(StatusCode::BAD_REQUEST, "invalid", &e.to_string()),
    };

    match resource.get("resourceType").and_then(Value::as_str) {
        Some(rt) if rt == resource_type => {}
        Some(other) => {
            return outcome(
                StatusCode::BAD_REQUEST,
                "invalid",
                &format!("expected resourceType={resource_type}, got {other}"),
            )
        }
        None => resource["resourceType"] = json!(resource_type),
    }

    let canonical_id = resource_id.to_string();
    if let Some(body_id) = resource.get("id").and_then(Value::as_str) {
        if body_id != canonical_id && body_id != id {
            return outcome(
                StatusCode::BAD_REQUEST,
                "invalid",
                "body id does not match the resource being updated",
            );
        }
    }
    resource["id"] = json!(canonical_id);

    let latest = match state.log.latest_for_resource(&resource_id).await {
        Ok(env) => env,
        Err(patientspace_sync::LogError::NotFound(_)) => {
            return outcome(
                StatusCode::NOT_FOUND,
                "not-found",
                &format!("{resource_type} {id} not found"),
            )
        }
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    let plaintext = match serde_json::to_vec(&resource) {
        Ok(b) => b,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    let author_pub = state.keypair.public_keys();
    let vector_clock = next_vector_clock(&state).await;
    let builder = EnvelopeBuilder {
        version_id: VersionId::new(),
        resource_id: resource_id.clone(),
        resource_type: resource_type.clone(),
        vector_clock,
        parent_version_ids: vec![VersionId(latest.version_id)],
        author_facility_id: state.facility_id.clone(),
        author_clinician_id: ClinicianId::new(),
        created_at_unix_ms: now_unix_ms(),
        kind: ResourceKind::Clinical,
        plaintext,
    };

    let mut recipients: Vec<(&FacilityId, &FacilityPublicKeys)> =
        vec![(&state.facility_id, &author_pub)];
    for (facility_id, keys) in state.recipients.iter() {
        recipients.push((facility_id, keys));
    }
    let envelope = match builder.seal(state.keypair.as_ref(), &recipients) {
        Ok(e) => e,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    if let Err(e) = state.log.ingest(&envelope).await {
        return outcome(
            StatusCode::INTERNAL_SERVER_ERROR,
            "exception",
            &e.to_string(),
        );
    }

    tracing::info!(%resource_type, %resource_id, "FHIR resource updated");
    (StatusCode::OK, Json(resource))
}

/// `GET /fhir/{type}` — list any FHIR resource type.
///
/// Supports `_count`/`_offset` plus `patient`, `subject`, `encounter`, `code`,
/// `status`, `date_from`/`date_to` (alias `date`), `identifier`, and
/// `source_id` filters. Filtering happens after decrypting each latest
/// version; server-side indexes are a Phase 7 concern.
pub async fn list_resources(
    State(state): State<AppState>,
    Path(resource_type): Path<String>,
    Query(q): Query<ResourceQuery>,
) -> impl IntoResponse {
    let count = q.count.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0);

    let envelopes = match state.log.list_by_type(&resource_type, 10_000).await {
        Ok(v) => v,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    let mut latest_per_resource: HashMap<Uuid, Envelope> = HashMap::new();
    for env in envelopes {
        latest_per_resource.entry(env.resource_id).or_insert(env);
    }
    let mut latest: Vec<Envelope> = latest_per_resource.into_values().collect();
    latest.sort_by(|a, b| b.created_at_unix_ms.cmp(&a.created_at_unix_ms));

    let mut matches: Vec<Value> = Vec::new();
    for env in &latest {
        if let Ok(plaintext) = env.open(&state.facility_id, state.keypair.as_ref()) {
            if let Ok(resource) = serde_json::from_slice::<Value>(&plaintext) {
                if !resource_matches_query(&resource, &q) {
                    continue;
                }
                matches.push(resource);
            }
        }
    }

    let total = matches.len() as u32;
    let paginated: Vec<Value> = matches
        .into_iter()
        .skip(offset as usize)
        .take(count as usize)
        .collect();

    (
        StatusCode::OK,
        Json(json!({
            "resourceType": "Bundle",
            "type": "searchset",
            "total": total,
            "entry": paginated.into_iter().map(|r| json!({"resource": r})).collect::<Vec<_>>(),
        })),
    )
}

/// `GET /fhir/{type}/{id}` — fetch any FHIR resource by id.
pub async fn get_resource(
    State(state): State<AppState>,
    Path((resource_type, id)): Path<(String, String)>,
) -> impl IntoResponse {
    let resource_id = match parse_resource_id(&id) {
        Some(r) => r,
        None => {
            return outcome(
                StatusCode::NOT_FOUND,
                "not-found",
                &format!("{resource_type} {id} not found"),
            )
        }
    };

    let latest = match state.log.latest_for_resource(&resource_id).await {
        Ok(env) => env,
        Err(patientspace_sync::LogError::NotFound(_)) => {
            return outcome(
                StatusCode::NOT_FOUND,
                "not-found",
                &format!("{resource_type} {id} not found"),
            );
        }
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    let plaintext = match latest.open(&state.facility_id, state.keypair.as_ref()) {
        Ok(b) => b,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    let resource: Value = match serde_json::from_slice(&plaintext) {
        Ok(v) => v,
        Err(e) => {
            return outcome(
                StatusCode::INTERNAL_SERVER_ERROR,
                "exception",
                &e.to_string(),
            )
        }
    };

    (StatusCode::OK, Json(resource))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_resource_id_handles_both_forms() {
        let uuid = Uuid::now_v7();
        let a = parse_resource_id(&format!("U-{uuid}")).unwrap();
        let b = parse_resource_id(&format!("{uuid}")).unwrap();
        assert_eq!(a.0, uuid);
        assert_eq!(b.0, uuid);
        assert!(parse_resource_id("not-a-uuid").is_none());
    }

    #[test]
    fn matches_identifier_value_only() {
        let patient = json!({
            "identifier": [
                { "system": "http://patientspace.org/sid/smartcard", "value": "SC-001" },
                { "system": "http://patientspace.org/sid/nrc-zm", "value": "123456/78/1" },
            ],
        });
        assert!(patient_matches_identifier(&patient, "SC-001"));
        assert!(!patient_matches_identifier(&patient, "SC-002"));
        assert!(!patient_matches_identifier(&patient, "system|value"));
    }

    #[test]
    fn matches_identifier_system_and_value() {
        let patient = json!({
            "identifier": [
                { "system": "http://patientspace.org/sid/smartcard", "value": "SC-001" },
                { "system": "http://patientspace.org/sid/nrc-zm", "value": "123456/78/1" },
            ],
        });
        assert!(patient_matches_identifier(
            &patient,
            "http://patientspace.org/sid/smartcard|SC-001",
        ));
        assert!(patient_matches_identifier(
            &patient,
            "http://patientspace.org/sid/nrc-zm|123456/78/1",
        ));
        // Wrong system, right value → no match.
        assert!(!patient_matches_identifier(
            &patient,
            "http://wrong.system|SC-001",
        ));
        // Right system, wrong value → no match.
        assert!(!patient_matches_identifier(
            &patient,
            "http://patientspace.org/sid/smartcard|SC-999",
        ));
    }

    #[test]
    fn patient_filter_matches_all_reference_styles() {
        let observation = json!({
            "resourceType": "Observation",
            "subject": { "reference": "Patient/U-abc" },
        });
        for filter in [
            "U-abc",
            "Patient/U-abc",
            "urn:uuid:U-abc",
            "http://h/fhir/Patient/U-abc",
        ] {
            let q = ResourceQuery {
                patient: Some(filter.to_string()),
                ..Default::default()
            };
            assert!(resource_matches_query(&observation, &q), "filter {filter}");
        }
        let q = ResourceQuery {
            patient: Some("U-other".to_string()),
            ..Default::default()
        };
        assert!(!resource_matches_query(&observation, &q));
    }

    #[test]
    fn patient_filter_excludes_resources_without_a_subject() {
        let patient = json!({ "resourceType": "Patient", "id": "U-abc" });
        let q = ResourceQuery {
            patient: Some("U-abc".to_string()),
            ..Default::default()
        };
        assert!(!resource_matches_query(&patient, &q));
    }

    #[test]
    fn encounter_filter_matches_encounter_reference() {
        let medication = json!({
            "resourceType": "MedicationRequest",
            "encounter": { "reference": "Encounter/E-1" },
        });
        let q = ResourceQuery {
            encounter: Some("E-1".to_string()),
            ..Default::default()
        };
        assert!(resource_matches_query(&medication, &q));
    }

    #[test]
    fn code_filter_matches_loinc_and_atc() {
        let observation = json!({
            "resourceType": "Observation",
            "code": {
                "coding": [{ "system": "http://loinc.org", "code": "8867-4" }]
            },
        });
        for filter in ["8867-4", "http://loinc.org|8867-4"] {
            let q = ResourceQuery {
                code: Some(filter.to_string()),
                ..Default::default()
            };
            assert!(resource_matches_query(&observation, &q), "filter {filter}");
        }

        let request = json!({
            "resourceType": "MedicationRequest",
            "medicationCodeableConcept": {
                "coding": [{ "system": "http://www.whocc.no/atc", "code": "C08CA01" }]
            },
        });
        let q = ResourceQuery {
            code: Some("C08CA01".to_string()),
            ..Default::default()
        };
        assert!(resource_matches_query(&request, &q));
    }

    #[test]
    fn status_and_date_filters_are_inclusive() {
        let observation = json!({
            "resourceType": "Observation",
            "status": "final",
            "effectiveDateTime": "2026-01-15T10:00:00Z",
        });
        let matching = ResourceQuery {
            status: Some("final".to_string()),
            date_from: Some("2026-01-15".to_string()),
            date_to: Some("2026-01-15".to_string()),
            ..Default::default()
        };
        assert!(resource_matches_query(&observation, &matching));

        let wrong_status = ResourceQuery {
            status: Some("cancelled".to_string()),
            ..Default::default()
        };
        assert!(!resource_matches_query(&observation, &wrong_status));

        let out_of_range = ResourceQuery {
            date_from: Some("2026-01-16".to_string()),
            ..Default::default()
        };
        assert!(!resource_matches_query(&observation, &out_of_range));
    }

    #[test]
    fn date_filter_includes_date_only_resources() {
        let observation = json!({
            "resourceType": "Observation",
            "effectiveDateTime": "2026-01-15",
        });
        let q = ResourceQuery {
            date_from: Some("2026-01-15T00:00:00Z".to_string()),
            date_to: Some("2026-01-15T23:59:59Z".to_string()),
            ..Default::default()
        };
        assert!(resource_matches_query(&observation, &q));
    }
}
