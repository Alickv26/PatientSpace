//! End-to-end SmartCare import test.
//!
//! Boots:
//!   1. a mock SmartCare HIE (FHIR R4) on a random port, and
//!   2. a real `patientspace-core` router on a random port backed by an
//!      in-memory PSEP log.
//!
//! Then drives the public import API exactly as the `/import` UI does:
//!   - `POST /api/import/smartcare/dry-run`
//!   - `POST /api/import/smartcare/run` + poll `GET /api/import/jobs/{id}`
//!
//! and checks the exit criteria: all patients/encounters/observations are
//! imported, identifiers are normalized, references are rewritten, and a
//! second run is idempotent (everything is a duplicate, nothing is re-created).

use std::sync::Arc;
use std::time::Duration;

use axum::{routing::get, Router};
use serde_json::{json, Value};

use patientspace_core::http::{
    create_patient, create_resource, get_patient, get_resource, health, list_patients,
    list_resources, sync_status, AppState,
};
use patientspace_core::import::{self, ImportJobs};
use patientspace_shared::FacilityId;
use patientspace_smartcare_adapter::mock_server::{router as mock_router, MockServerConfig};
use patientspace_sync::{EventLog, FacilityKeypair};

const PATIENTS: u32 = 6;
const ENCOUNTERS: u32 = 12;
const OBSERVATIONS: u32 = 18;

async fn start_mock_hie() -> String {
    let config = MockServerConfig {
        bind: "127.0.0.1:0".to_string(),
        num_patients: PATIENTS,
        num_encounters: ENCOUNTERS,
        num_observations: OBSERVATIONS,
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = mock_router(&config);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/fhir")
}

async fn start_core() -> (String, EventLog) {
    start_core_with(None, true).await
}

async fn start_core_with(
    admin_token: Option<&str>,
    import_allow_unauthenticated: bool,
) -> (String, EventLog) {
    let log = EventLog::open_in_memory().await.expect("open log");
    let keypair = Arc::new(FacilityKeypair::generate());

    // Bind first so the import pipeline can target this same server.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let jobs = ImportJobs::new(log.pool().clone())
        .await
        .expect("open import jobs");

    let state = AppState {
        facility_id: FacilityId::new("F-IMPORT-TEST"),
        keypair,
        log: log.clone(),
        recipients: Arc::new(Vec::new()),
        hub_url: None,
        sync_enabled: false,
        sync_status: None,
        admin_token: admin_token.map(str::to_string),
        import_jobs: Some(jobs),
        import_base_url: url.clone(),
        import_allow_unauthenticated,
    };

    let app = Router::new()
        .route("/health", get(health))
        .route("/api/sync/status", get(sync_status))
        .route(
            "/api/import/smartcare/dry-run",
            axum::routing::post(import::dry_run_handler),
        )
        .route(
            "/api/import/smartcare/run",
            axum::routing::post(import::start_run),
        )
        .route("/api/import/jobs/{id}", get(import::get_job))
        .route("/fhir/Patient", get(list_patients).post(create_patient))
        .route("/fhir/Patient/{id}", get(get_patient))
        .route(
            "/fhir/{resource_type}",
            get(list_resources).post(create_resource),
        )
        .route("/fhir/{resource_type}/{id}", get(get_resource))
        .with_state(state);

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (url, log)
}

async fn wait_for_job(client: &reqwest::Client, core_url: &str, id: &str) -> Value {
    for _ in 0..200 {
        let job: Value = client
            .get(format!("{core_url}/api/import/jobs/{id}"))
            .send()
            .await
            .expect("poll job")
            .json()
            .await
            .expect("job json");
        match job["status"].as_str() {
            Some("succeeded") | Some("failed") => return job,
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    panic!("import job {id} did not finish in time");
}

async fn run_import(client: &reqwest::Client, core_url: &str, source_url: &str) -> Value {
    let resp = client
        .post(format!("{core_url}/api/import/smartcare/run"))
        .json(&json!({ "source_url": source_url, "page_size": 2 }))
        .send()
        .await
        .expect("start import");
    assert_eq!(resp.status(), 202, "expected 202 Accepted");
    let started: Value = resp.json().await.expect("start json");
    let id = started["job_id"].as_str().expect("job_id").to_string();
    let job = wait_for_job(client, core_url, &id).await;
    assert_eq!(
        job["status"], "succeeded",
        "import failed: {}",
        job["error"]
    );
    job["report"].clone()
}

async fn count(client: &reqwest::Client, core_url: &str, resource_type: &str) -> u64 {
    let bundle: Value = client
        .get(format!("{core_url}/fhir/{resource_type}?_count=1"))
        .send()
        .await
        .expect("count request")
        .json()
        .await
        .expect("count json");
    bundle["total"].as_u64().unwrap_or(0)
}

fn resource_counts(report: &Value) -> Vec<(String, u64, u64, u64, u64)> {
    report["resources"]
        .as_array()
        .expect("resources array")
        .iter()
        .map(|r| {
            (
                r["resource_type"].as_str().unwrap_or_default().to_string(),
                r["source_count"].as_u64().unwrap_or(0),
                r["imported_count"].as_u64().unwrap_or(0),
                r["duplicate_count"].as_u64().unwrap_or(0),
                r["failed_count"].as_u64().unwrap_or(0),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smartcare_import_is_complete_truthful_and_idempotent() {
    let source_url = start_mock_hie().await;
    let (core_url, _log) = start_core().await;
    let client = reqwest::Client::new();

    // --- Dry run: counts only, no writes. ---
    let dry: Value = client
        .post(format!("{core_url}/api/import/smartcare/dry-run"))
        .json(&json!({ "source_url": source_url, "page_size": 2 }))
        .send()
        .await
        .expect("dry run")
        .json()
        .await
        .expect("dry run json");
    let dry_counts: Vec<(String, u64)> = dry["resources"]
        .as_array()
        .expect("dry resources")
        .iter()
        .map(|r| {
            (
                r["resource_type"].as_str().unwrap_or_default().to_string(),
                r["count"].as_u64().unwrap_or(0),
            )
        })
        .collect();
    assert_eq!(
        dry_counts,
        vec![
            ("Patient".to_string(), PATIENTS as u64),
            ("Encounter".to_string(), ENCOUNTERS as u64),
            ("Observation".to_string(), OBSERVATIONS as u64),
        ],
        "dry run must count all source records"
    );
    assert_eq!(
        count(&client, &core_url, "Patient").await,
        0,
        "dry run must not write"
    );

    // --- Real import. ---
    let report = run_import(&client, &core_url, &source_url).await;
    assert_eq!(report["status"], "pass", "report: {report}");
    assert!(report["errors"].as_array().unwrap().is_empty());
    assert_eq!(
        resource_counts(&report),
        vec![
            (
                "Patient".to_string(),
                PATIENTS as u64,
                PATIENTS as u64,
                0,
                0
            ),
            (
                "Encounter".to_string(),
                ENCOUNTERS as u64,
                ENCOUNTERS as u64,
                0,
                0
            ),
            (
                "Observation".to_string(),
                OBSERVATIONS as u64,
                OBSERVATIONS as u64,
                0,
                0
            ),
        ]
    );

    assert_eq!(count(&client, &core_url, "Patient").await, PATIENTS as u64);
    assert_eq!(
        count(&client, &core_url, "Encounter").await,
        ENCOUNTERS as u64
    );
    assert_eq!(
        count(&client, &core_url, "Observation").await,
        OBSERVATIONS as u64
    );

    // --- Identifiers are normalized but provenance is preserved. ---
    let bundle: Value = client
        .get(format!(
            "{core_url}/fhir/Patient?identifier=http://patientspace.org/sid/smartcard|SC-10000000"
        ))
        .send()
        .await
        .expect("search patient")
        .json()
        .await
        .expect("search json");
    assert_eq!(
        bundle["total"], 1,
        "normalized Smartcard must be searchable"
    );
    let patient = &bundle["entry"][0]["resource"];
    let identifiers = patient["identifier"].as_array().expect("identifiers");
    assert!(identifiers.iter().any(|i| {
        i["system"] == "http://patientspace.org/sid/smartcard" && i["value"] == "SC-10000000"
    }));
    assert!(identifiers.iter().any(|i| {
        i["system"] == "http://smartcare.org/sid/smartcard" && i["value"] == "SC-10000000"
    }));
    assert!(identifiers
        .iter()
        .any(|i| i["system"] == "http://patientspace.org/sid/nrc-zm"));

    // --- References were rewritten to PatientSpace ids. ---
    let encounters: Value = client
        .get(format!("{core_url}/fhir/Encounter?_count=1"))
        .send()
        .await
        .expect("list encounters")
        .json()
        .await
        .expect("encounters json");
    let encounter = &encounters["entry"][0]["resource"];
    let subject = encounter["subject"]["reference"]
        .as_str()
        .expect("subject reference");
    assert!(
        subject.starts_with("Patient/U-"),
        "encounter subject should point at a PatientSpace id, got {subject}"
    );
    let patient_id = subject.trim_start_matches("Patient/");
    let resp = client
        .get(format!("{core_url}/fhir/Patient/{patient_id}"))
        .send()
        .await
        .expect("get patient");
    assert_eq!(resp.status(), 200, "rewritten subject must resolve");

    // --- Second run is idempotent: everything is a duplicate. ---
    let second = run_import(&client, &core_url, &source_url).await;
    assert_eq!(second["status"], "warn", "report: {second}");
    for (resource_type, source, imported, duplicates, failed) in resource_counts(&second) {
        assert_eq!(imported, 0, "{resource_type} must not be re-imported");
        assert_eq!(failed, 0, "{resource_type} must not fail");
        assert_eq!(
            source, duplicates,
            "{resource_type} should report all records as duplicates"
        );
    }
    assert_eq!(count(&client, &core_url, "Patient").await, PATIENTS as u64);
    assert_eq!(
        count(&client, &core_url, "Encounter").await,
        ENCOUNTERS as u64
    );
    assert_eq!(
        count(&client, &core_url, "Observation").await,
        OBSERVATIONS as u64
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_api_requires_the_admin_token_when_configured() {
    let source_url = start_mock_hie().await;
    let (core_url, _log) = start_core_with(Some("s3cret"), true).await;
    let client = reqwest::Client::new();
    let body = json!({ "source_url": source_url, "page_size": 2 });
    let url = format!("{core_url}/api/import/smartcare/dry-run");

    let no_token = client.post(&url).json(&body).send().await.unwrap();
    assert_eq!(no_token.status(), 401);

    let wrong = client
        .post(&url)
        .bearer_auth("wrong")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);

    let ok: Value = client
        .post(&url)
        .bearer_auth("s3cret")
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["total"], (PATIENTS + ENCOUNTERS + OBSERVATIONS) as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_api_is_disabled_without_a_token_on_a_network_bind() {
    let (core_url, _log) = start_core_with(None, false).await;
    let client = reqwest::Client::new();

    let resp = client
        .post(format!("{core_url}/api/import/smartcare/dry-run"))
        .json(&json!({ "source_url": "http://127.0.0.1:9090/fhir" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);

    let resp = client
        .post(format!("{core_url}/api/import/smartcare/run"))
        .json(&json!({ "source_url": "http://127.0.0.1:9090/fhir" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
}
