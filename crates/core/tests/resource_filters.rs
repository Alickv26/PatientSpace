//! Integration tests for the Phase 2 resource query filters.
//!
//! These boot a real axum server backed by an in-memory event log and verify
//! that `GET /fhir/{type}` scopes results by patient, encounter, code,
//! status, and date. Patient scoping is a privacy boundary: a second
//! patient's observations must never appear in the first patient's bundle.

use std::sync::Arc;

use axum::{routing::get, Router};
use serde_json::{json, Value};

use patientspace_core::http::{create_resource, list_resources, AppState};
use patientspace_shared::FacilityId;
use patientspace_sync::{EventLog, FacilityKeypair};

async fn start_core() -> String {
    let log = EventLog::open_in_memory().await.expect("open log");
    let keypair = Arc::new(FacilityKeypair::generate());
    let state = AppState {
        facility_id: FacilityId::new("F-FILTER-TEST"),
        keypair,
        log,
        recipients: Arc::new(Vec::new()),
        hub_url: None,
        sync_enabled: false,
        sync_status: None,
        admin_token: None,
        import_jobs: None,
        import_base_url: "http://127.0.0.1:0".to_string(),
        import_allow_unauthenticated: true,
    };

    let app = Router::new()
        .route(
            "/fhir/{resource_type}",
            get(list_resources).post(create_resource),
        )
        .route(
            "/fhir/{resource_type}/{id}",
            get(patientspace_core::http::get_resource)
                .put(patientspace_core::http::update_resource),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    format!("http://{addr}")
}

async fn create(client: &reqwest::Client, url: &str, resource: Value) -> Value {
    let resource_type = resource["resourceType"].as_str().unwrap().to_string();
    let resp = client
        .post(format!("{url}/fhir/{resource_type}"))
        .json(&resource)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201);
    resp.json().await.unwrap()
}

async fn search(client: &reqwest::Client, url: &str, path: &str) -> Value {
    let resp = client.get(format!("{url}{path}")).send().await.unwrap();
    assert_eq!(resp.status(), 200, "GET {path}");
    resp.json().await.unwrap()
}

fn entry_ids(bundle: &Value) -> Vec<String> {
    bundle["entry"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|e| e["resource"]["id"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn observations_are_scoped_to_their_patient() {
    let url = start_core().await;
    let client = reqwest::Client::new();

    let alice = create(
        &client,
        &url,
        json!({ "resourceType": "Patient", "name": [{ "text": "Alice" }] }),
    )
    .await;
    let bob = create(
        &client,
        &url,
        json!({ "resourceType": "Patient", "name": [{ "text": "Bob" }] }),
    )
    .await;
    let alice_id = alice["id"].as_str().unwrap();

    let alice_obs = create(
        &client,
        &url,
        json!({
            "resourceType": "Observation",
            "status": "final",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "8867-4" }] },
            "subject": { "reference": format!("Patient/{alice_id}") },
            "effectiveDateTime": "2026-01-15T10:00:00Z",
            "valueQuantity": { "value": 72, "unit": "beats/min" },
        }),
    )
    .await;
    let bob_obs = create(
        &client,
        &url,
        json!({
            "resourceType": "Observation",
            "status": "final",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "8867-4" }] },
            "subject": { "reference": format!("Patient/{}", bob["id"].as_str().unwrap()) },
            "effectiveDateTime": "2026-01-16T10:00:00Z",
        }),
    )
    .await;

    // Bare and `Patient/`-prefixed filters both resolve to the same scope.
    for filter in [alice_id.to_string(), format!("Patient/{alice_id}")] {
        let b = search(
            &client,
            &url,
            &format!("/fhir/Observation?patient={filter}"),
        )
        .await;
        assert_eq!(b["total"], 1, "filter {filter}: {b}");
        assert_eq!(entry_ids(&b), vec![alice_obs["id"].as_str().unwrap()]);
    }

    let bob_bundle = search(
        &client,
        &url,
        &format!("/fhir/Observation?patient={}", bob["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(
        entry_ids(&bob_bundle),
        vec![bob_obs["id"].as_str().unwrap()]
    );

    // Code + status + date filters.
    let by_code = search(&client, &url, "/fhir/Observation?code=8867-4").await;
    assert_eq!(by_code["total"], 2);

    let by_status = search(&client, &url, "/fhir/Observation?status=final").await;
    assert_eq!(by_status["total"], 2);

    let by_date = search(
        &client,
        &url,
        "/fhir/Observation?date_from=2026-01-16&date_to=2026-01-16",
    )
    .await;
    assert_eq!(entry_ids(&by_date), vec![bob_obs["id"].as_str().unwrap()]);

    // An unknown patient returns an empty bundle, not everyone's records.
    let unknown = search(&client, &url, "/fhir/Observation?patient=U-does-not-exist").await;
    assert_eq!(unknown["total"], 0);
}

#[tokio::test]
async fn resource_updates_append_a_new_version() {
    let url = start_core().await;
    let client = reqwest::Client::new();

    let observation = create(
        &client,
        &url,
        json!({
            "resourceType": "Observation",
            "status": "preliminary",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "8867-4" }] },
        }),
    )
    .await;
    let id = observation["id"].as_str().unwrap();

    let mut updated = observation.clone();
    updated["status"] = json!("final");
    updated["valueQuantity"] = json!({ "value": 80, "unit": "beats/min" });
    let resp = client
        .put(format!("{url}/fhir/Observation/{id}"))
        .json(&updated)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["id"], id);
    assert_eq!(body["status"], "final");

    // The update replaces the latest version rather than duplicating it.
    let all = search(&client, &url, "/fhir/Observation").await;
    assert_eq!(all["total"], 1);
    let final_only = search(&client, &url, "/fhir/Observation?status=final").await;
    assert_eq!(final_only["total"], 1);
    let preliminary = search(&client, &url, "/fhir/Observation?status=preliminary").await;
    assert_eq!(preliminary["total"], 0);

    // Body id must match the path id; wrong types are rejected.
    let mut wrong_id = updated.clone();
    wrong_id["id"] = json!("U-00000000-0000-0000-0000-000000000000");
    let resp = client
        .put(format!("{url}/fhir/Observation/{id}"))
        .json(&wrong_id)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    let resp = client
        .put(format!("{url}/fhir/Encounter/{id}"))
        .json(&updated)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    let mut missing_body = updated.clone();
    missing_body["id"] = json!("U-00000000-0000-0000-0000-000000000000");
    let resp = client
        .put(format!(
            "{url}/fhir/Observation/U-00000000-0000-0000-0000-000000000000"
        ))
        .json(&missing_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn medications_are_scoped_to_their_encounter() {
    let url = start_core().await;
    let client = reqwest::Client::new();

    let patient = create(
        &client,
        &url,
        json!({ "resourceType": "Patient", "name": [{ "text": "Carol" }] }),
    )
    .await;
    let patient_id = patient["id"].as_str().unwrap();

    let encounter = create(
        &client,
        &url,
        json!({
            "resourceType": "Encounter",
            "status": "in-progress",
            "class": { "code": "AMB" },
            "subject": { "reference": format!("Patient/{patient_id}") },
        }),
    )
    .await;
    let encounter_id = encounter["id"].as_str().unwrap();

    let request = create(
        &client,
        &url,
        json!({
            "resourceType": "MedicationRequest",
            "status": "active",
            "intent": "order",
            "subject": { "reference": format!("Patient/{patient_id}") },
            "encounter": { "reference": format!("Encounter/{encounter_id}") },
            "medicationCodeableConcept": {
                "coding": [{ "system": "http://www.whocc.no/atc", "code": "C08CA01" }],
                "text": "Amlodipine 5mg"
            },
        }),
    )
    .await;

    let scoped = search(
        &client,
        &url,
        &format!("/fhir/MedicationRequest?encounter={encounter_id}"),
    )
    .await;
    assert_eq!(
        entry_ids(&scoped),
        vec![request["id"].as_str().unwrap().to_string()]
    );

    let patient_scoped = search(
        &client,
        &url,
        &format!("/fhir/MedicationRequest?patient={patient_id}"),
    )
    .await;
    assert_eq!(patient_scoped["total"], 1);

    let other_encounter = search(
        &client,
        &url,
        "/fhir/MedicationRequest?encounter=Encounter/other",
    )
    .await;
    assert_eq!(other_encounter["total"], 0);

    let by_atc = search(&client, &url, "/fhir/MedicationRequest?code=C08CA01").await;
    assert_eq!(by_atc["total"], 1);
}
