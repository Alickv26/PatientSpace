//! End-to-end Phase 0 test: two core instances, a real hub with a persisted
//! facility registry, the real `SyncAgent`, and a restart of both facilities.
//!
//! This is the regression test described by P0-T5. It exercises:
//!   - P0-T1: keypairs persist across restart, so records stay readable
//!   - P0-T2: the hub's registry accepts registered facilities
//!   - P0-T3: `SyncAgent::run_once` pushes from A and pulls into B
//!   - P0-T4: `pending_push` drops to 0 after a successful push

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};

use patientspace_core::bootstrap;
use patientspace_core::http::{AppState, create_patient, get_patient, sync_status};
use patientspace_hub::endpoints;
use patientspace_hub::registry::InMemoryFacilityRegistry;
use patientspace_hub::state::HubState;
use patientspace_shared::FacilityId;
use patientspace_sync::{EventLog, FacilityKeypair, FacilityPublicKeys, SyncAgent};

/// Open an event log + load/create its keystore, returning an `AppState`.
async fn open_state(
    db_url: &str,
    keystore: &Path,
    facility_id: &str,
    recipients: Vec<(FacilityId, FacilityPublicKeys)>,
) -> (AppState, Arc<FacilityKeypair>) {
    let log = EventLog::open(db_url).await.expect("open core log");
    let keypair = Arc::new(
        bootstrap::load_or_create_keypair(keystore, &log, None)
            .await
            .expect("load or create keypair"),
    );
    let state = AppState {
        facility_id: FacilityId::new(facility_id),
        keypair: keypair.clone(),
        log,
        recipients: Arc::new(recipients),
        hub_url: None,
        sync_enabled: true,
        sync_status: None,
        admin_token: None,
        import_jobs: None,
        import_base_url: "http://127.0.0.1:0".to_string(),
        import_allow_unauthenticated: true,
    };
    (state, keypair)
}

/// Start a hub backed by `db_url` with a registry built from the database.
async fn start_hub(db_url: &str) -> String {
    let log = EventLog::open(db_url).await.expect("open hub log");
    let mut registry = InMemoryFacilityRegistry::new();
    for (facility_id, keys) in log.list_facility_keys().await.expect("list facilities") {
        registry.register(facility_id, keys);
    }
    let state = HubState::new(log, Arc::new(registry));

    let app = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/psep/v1/handshake", post(endpoints::handshake))
        .route("/psep/v1/push", post(endpoints::push))
        .route("/psep/v1/pull", post(endpoints::pull))
        .route("/psep/v1/pull-ack", post(endpoints::pull_ack))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    url
}

async fn body_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn create_patient_at(state: &AppState, smartcard: &str) -> String {
    let body = json!({
        "resourceType": "Patient",
        "identifier": [{
            "system": "http://patientspace.org/sid/smartcard",
            "value": smartcard,
        }],
        "name": [{ "text": "Banda, Chipo" }],
    });

    let resp = create_patient(
        State(state.clone()),
        Bytes::from(serde_json::to_vec(&body).unwrap()),
    )
    .await
    .into_response();
    assert_eq!(resp.status(), 201);

    let created = body_json(resp).await;
    created["id"].as_str().expect("id").to_string()
}

async fn patient_count(state: &AppState) -> u64 {
    // Reading /api/sync/status gives us the envelope count without needing
    // the pagination extractor.
    let status = body_json(sync_status(State(state.clone())).await.into_response()).await;
    status["total_envelopes"].as_u64().unwrap_or(0)
}

#[tokio::test]
async fn two_instances_sync_through_real_hub_and_survive_restart() {
    let dir = tempfile::tempdir().expect("tempdir");

    let hub_db = dir.path().join("hub.db");
    let hub_db_url = format!("sqlite://{}?mode=rwc", hub_db.display());

    let a_db_url = format!("sqlite://{}?mode=rwc", dir.path().join("a.db").display());
    let b_db_url = format!("sqlite://{}?mode=rwc", dir.path().join("b.db").display());
    let a_keystore = dir.path().join("a.keystore");
    let b_keystore = dir.path().join("b.keystore");

    // Create and persist both facility keypairs, then register them with the
    // hub database (simulating `patientspace-hub register ...`).
    let kp_a = FacilityKeypair::generate();
    kp_a.save_to_path(&a_keystore).expect("save a keystore");
    let kp_b = FacilityKeypair::generate();
    kp_b.save_to_path(&b_keystore).expect("save b keystore");

    let fid_a = FacilityId::new("F-E2E-A");
    let fid_b = FacilityId::new("F-E2E-B");
    {
        let hub_log = EventLog::open(&hub_db_url).await.expect("open hub log");
        hub_log
            .register_facility(&fid_a, &kp_a.public_keys())
            .await
            .unwrap();
        hub_log
            .register_facility(&fid_b, &kp_b.public_keys())
            .await
            .unwrap();
        hub_log.close().await;
    }

    let hub_url = start_hub(&hub_db_url).await;

    // A and B know each other's public keys so envelopes are sealed to both.
    let (state_a, keypair_a) = open_state(
        &a_db_url,
        &a_keystore,
        fid_a.as_str(),
        vec![(fid_b.clone(), kp_b.public_keys())],
    )
    .await;
    let (state_b, keypair_b) = open_state(
        &b_db_url,
        &b_keystore,
        fid_b.as_str(),
        vec![(fid_a.clone(), kp_a.public_keys())],
    )
    .await;

    // A writes a patient locally.
    let patient_id = create_patient_at(&state_a, "SC-E2E-1").await;
    assert_eq!(patient_count(&state_a).await, 1);

    // Before syncing, one record is pending push.
    let before = body_json(sync_status(State(state_a.clone())).await.into_response()).await;
    assert_eq!(before["pending_push"], 1);

    // Run one real sync cycle from A, then from B.
    let hub: reqwest::Url = hub_url.parse().unwrap();
    let agent_a = SyncAgent::new(hub.clone(), fid_a.clone(), keypair_a, state_a.log.clone());
    let stats_a = agent_a.run_once().await.expect("A sync");
    assert_eq!(stats_a.envelopes_pushed, 1, "A must push its one record");

    let agent_b = SyncAgent::new(hub, fid_b.clone(), keypair_b, state_b.log.clone());
    let stats_b = agent_b.run_once().await.expect("B sync");
    assert_eq!(stats_b.envelopes_pulled, 1, "B must pull A's record");

    // After the push watermark advances, nothing is pending.
    let after = body_json(sync_status(State(state_a.clone())).await.into_response()).await;
    assert_eq!(after["pending_push"], 0);

    // B can read the patient A authored (ciphertext was sealed to B).
    let resp = get_patient(State(state_b.clone()), AxumPath(patient_id.clone()))
        .await
        .into_response();
    assert_eq!(resp.status(), 200, "B must decrypt A's patient");
    let fetched = body_json(resp).await;
    assert_eq!(fetched["identifier"][0]["value"], "SC-E2E-1");

    // --- Restart both facilities: same DB + keystore, no data loss. ---
    state_a.log.close().await;
    state_b.log.close().await;

    let (state_a2, _) = open_state(
        &a_db_url,
        &a_keystore,
        fid_a.as_str(),
        vec![(fid_b.clone(), kp_b.public_keys())],
    )
    .await;
    let (state_b2, _) = open_state(
        &b_db_url,
        &b_keystore,
        fid_b.as_str(),
        vec![(fid_a.clone(), kp_a.public_keys())],
    )
    .await;

    for (name, state) in [("A", &state_a2), ("B", &state_b2)] {
        let resp = get_patient(State(state.clone()), AxumPath(patient_id.clone()))
            .await
            .into_response();
        assert_eq!(
            resp.status(),
            200,
            "{name} must read the patient after restart"
        );
        let fetched = body_json(resp).await;
        assert_eq!(fetched["id"], patient_id.as_str());
        assert_eq!(fetched["identifier"][0]["value"], "SC-E2E-1");
    }
}
