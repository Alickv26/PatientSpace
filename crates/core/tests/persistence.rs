//! Phase 0 regression tests: keystore persistence, restart readability, and
//! accurate sync-status reporting.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use serde_json::{Value, json};

use patientspace_core::bootstrap;
use patientspace_core::http::{
    AppState, create_patient, facility_identity, get_patient, sync_status,
};
use patientspace_shared::FacilityId;
use patientspace_sync::{EventLog, FacilityPublicKeys, SYNC_STATE_LAST_PUSH_MS};

async fn open_state(db_url: &str, keystore: &std::path::Path) -> (AppState, EventLog) {
    let log = EventLog::open(db_url).await.expect("open log");
    let keypair = Arc::new(
        bootstrap::load_or_create_keypair(keystore, &log, None)
            .await
            .expect("load or create keypair"),
    );
    let facility_id = FacilityId::new("F-RESTART");
    let state = AppState {
        facility_id,
        keypair,
        log: log.clone(),
        recipients: Arc::new(Vec::new()),
        hub_url: None,
        sync_enabled: false,
        sync_status: None,
        admin_token: None,
        import_jobs: None,
        import_base_url: "http://127.0.0.1:0".to_string(),
        import_allow_unauthenticated: true,
    };
    (state, log)
}

#[tokio::test]
async fn patient_survives_restart_with_persisted_keystore() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("patientspace.db");
    let keystore = dir.path().join("facility.keystore");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());

    let patient_id;

    // --- First boot: create a patient. ---
    {
        let (state, log) = open_state(&db_url, &keystore).await;
        let body = json!({
            "resourceType": "Patient",
            "identifier": [{
                "system": "http://patientspace.org/sid/smartcard",
                "value": "SC-RESTART-1"
            }],
            "name": [{ "text": "Banda, Chipo" }],
        });

        let resp = create_patient(State(state.clone()), Bytes::from(body.to_string()))
            .await
            .into_response();
        assert_eq!(resp.status(), 201);

        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let created: Value = serde_json::from_slice(&bytes).unwrap();
        patient_id = created["id"].as_str().expect("id").to_string();

        state.log.close().await;
        log.close().await;
    }

    // --- Second boot: same DB + same keystore must still decrypt. ---
    {
        let (state, log) = open_state(&db_url, &keystore).await;

        let resp = get_patient(State(state.clone()), Path(patient_id.clone()))
            .await
            .into_response();
        assert_eq!(
            resp.status(),
            200,
            "patient must remain readable after restart"
        );

        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let fetched: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fetched["id"], patient_id);
        assert_eq!(fetched["identifier"][0]["value"], "SC-RESTART-1");

        state.log.close().await;
        log.close().await;
    }
}

#[tokio::test]
async fn sync_status_reports_pending_until_watermark_advances() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("patientspace.db");
    let keystore = dir.path().join("facility.keystore");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());

    let (state, _log) = open_state(&db_url, &keystore).await;

    let body = json!({
        "resourceType": "Patient",
        "name": [{ "text": "Phiri, Mary" }],
    });
    let resp = create_patient(State(state.clone()), Bytes::from(body.to_string()))
        .await
        .into_response();
    assert_eq!(resp.status(), 201);

    // One locally authored envelope is pending.
    let resp = sync_status(State(state.clone())).await.into_response();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let status: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status["total_envelopes"], 1);
    assert_eq!(status["pending_push"], 1);
    assert_eq!(status["enabled"], false);

    // Simulate a successful push by advancing the watermark.
    state
        .log
        .set_sync_state(
            &state.facility_id,
            SYNC_STATE_LAST_PUSH_MS,
            &u64::MAX.to_le_bytes(),
        )
        .await
        .unwrap();

    let resp = sync_status(State(state.clone())).await.into_response();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let status: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status["pending_push"], 0);
}

#[tokio::test]
async fn facility_identity_returns_registry_compatible_public_keys() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("patientspace.db");
    let keystore = dir.path().join("facility.keystore");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());

    let (state, _log) = open_state(&db_url, &keystore).await;

    let resp = facility_identity(State(state.clone()))
        .await
        .into_response();
    assert_eq!(resp.status(), 200);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let identity: Value = serde_json::from_slice(&bytes).unwrap();

    assert_eq!(identity["facility_id"], "F-RESTART");

    // The base64 keys must parse back to exactly this facility's public keys,
    // so the output can be pasted into a hub registry / recipients file.
    let verifying = identity["verifying_key"].as_str().expect("verifying_key");
    let encryption = identity["encryption_key"].as_str().expect("encryption_key");
    let parsed = FacilityPublicKeys::from_base64(verifying, encryption).expect("parse keys");
    assert_eq!(parsed, state.keypair.public_keys());
}
