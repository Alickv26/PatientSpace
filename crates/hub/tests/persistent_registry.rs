//! Regression tests for the persistent facility registry (P0-T2).
//!
//! The hub used to boot with an empty in-memory registry, so every push was
//! rejected as `unknown_facility`. These tests prove that:
//!   1. registrations written to the hub database survive a restart, and
//!   2. a registered facility's push is accepted while an unregistered
//!      facility's push is rejected.

use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use reqwest::Client;

use patientspace_hub::endpoints;
use patientspace_hub::registry::InMemoryFacilityRegistry;
use patientspace_hub::state::HubState;
use patientspace_shared::{ClinicianId, FacilityId, ResourceId, ResourceKind, VersionId};
use patientspace_sync::{
    Envelope, EnvelopeBuilder, EventLog, FacilityKeypair, PushResponse, VectorClock,
};

/// Start a hub backed by an existing event log + registry on a random port.
async fn start_hub(log: EventLog, registry: Arc<InMemoryFacilityRegistry>) -> String {
    let state = HubState::new(log, registry);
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

/// Build a signed genesis envelope authored by `keypair`'s facility.
fn signed_envelope(kp: &FacilityKeypair, facility_id: &FacilityId) -> Envelope {
    let pub_keys = kp.public_keys();
    EnvelopeBuilder {
        version_id: VersionId::new(),
        resource_id: ResourceId::new(),
        resource_type: "Patient".to_string(),
        vector_clock: VectorClock::from_facility(facility_id, 1),
        parent_version_ids: vec![],
        author_facility_id: facility_id.clone(),
        author_clinician_id: ClinicianId::new(),
        created_at_unix_ms: 1_700_000_000_000,
        kind: ResourceKind::Clinical,
        plaintext: br#"{"resourceType":"Patient"}"#.to_vec(),
    }
    .seal(kp, &[(facility_id, &pub_keys)])
    .expect("seal envelope")
}

/// Push a batch of envelopes and decode the hub's `PushResponse`.
async fn push(hub_url: &str, envelopes: &[Envelope]) -> PushResponse {
    let mut body = Vec::new();
    for env in envelopes {
        ciborium::ser::into_writer(env, &mut body).unwrap();
    }

    let resp = Client::new()
        .post(format!("{hub_url}/psep/v1/push"))
        .header("content-type", "application/cbor-seq")
        .body(body)
        .send()
        .await
        .expect("push request");
    assert!(
        resp.status().is_success(),
        "push returned {}",
        resp.status()
    );

    let bytes = resp.bytes().await.unwrap();
    ciborium::de::from_reader(&bytes[..]).expect("decode PushResponse")
}

#[tokio::test]
async fn registry_survives_restart_and_accepts_registered_facility() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("hub.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());

    let kp_a = FacilityKeypair::generate();
    let fid_a = FacilityId::new("F-REGISTERED");

    // --- Boot 1: register a facility, then shut down. ---
    {
        let log = EventLog::open(&db_url).await.expect("open hub log");
        log.register_facility(&fid_a, &kp_a.public_keys())
            .await
            .expect("register facility");
        log.close().await;
    }

    // --- Boot 2: rebuild the registry from the database. ---
    let log = EventLog::open(&db_url).await.expect("reopen hub log");
    let mut registry = InMemoryFacilityRegistry::new();
    for (facility_id, keys) in log.list_facility_keys().await.expect("list facilities") {
        registry.register(facility_id, keys);
    }
    assert_eq!(registry.len(), 1, "registration must survive restart");

    let hub_url = start_hub(log, Arc::new(registry)).await;

    // A registered facility is accepted.
    let env_a = signed_envelope(&kp_a, &fid_a);
    let accepted = push(&hub_url, std::slice::from_ref(&env_a)).await;
    assert!(
        accepted.rejected.is_empty(),
        "rejected: {:?}",
        accepted.rejected
    );
    assert_eq!(accepted.accepted, vec![env_a.version_id]);

    // An unregistered facility is rejected.
    let kp_c = FacilityKeypair::generate();
    let fid_c = FacilityId::new("F-UNREGISTERED");
    let env_c = signed_envelope(&kp_c, &fid_c);
    let rejected = push(&hub_url, std::slice::from_ref(&env_c)).await;
    assert!(rejected.accepted.is_empty());
    assert_eq!(rejected.rejected.len(), 1);
    assert_eq!(rejected.rejected[0].version_id, env_c.version_id);
    assert_eq!(rejected.rejected[0].reason, "unknown_facility");
}

#[tokio::test]
async fn replace_all_makes_late_registration_visible_without_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("hub.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());

    let log = EventLog::open(&db_url).await.expect("open hub log");
    let registry = Arc::new(InMemoryFacilityRegistry::new());
    let hub_url = start_hub(log.clone(), registry.clone()).await;

    let kp = FacilityKeypair::generate();
    let fid = FacilityId::new("F-LATE");
    let env = signed_envelope(&kp, &fid);

    // Not registered yet: rejected.
    let rejected = push(&hub_url, std::slice::from_ref(&env)).await;
    assert!(rejected.accepted.is_empty());
    assert_eq!(rejected.rejected.len(), 1);
    assert_eq!(rejected.rejected[0].reason, "unknown_facility");

    // Simulate `patientspace-hub register` followed by the hub's background
    // refresh (without restarting the server).
    log.register_facility(&fid, &kp.public_keys())
        .await
        .expect("register");
    let mut entries = std::collections::HashMap::new();
    for (id, keys) in log.list_facility_keys().await.expect("list") {
        entries.insert(id, keys);
    }
    registry.replace_all(entries);

    // The same envelope is now accepted.
    let accepted = push(&hub_url, std::slice::from_ref(&env)).await;
    assert!(
        accepted.rejected.is_empty(),
        "rejected: {:?}",
        accepted.rejected
    );
    assert_eq!(accepted.accepted, vec![env.version_id]);
}
