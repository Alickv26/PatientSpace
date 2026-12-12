//! End-to-end test for the triage → consultation → prescribe → dispense
//! workflow, using the same FHIR shapes the frontend sends.
//!
//! Each step writes a real resource through the generic FHIR endpoints and
//! links to the previous step. The test then asserts that scoped reads
//! return exactly the resources created for the patient.

use std::sync::Arc;

use axum::{routing::get, Router};
use serde_json::{json, Value};

use patientspace_core::http::{
    create_resource, get_resource, list_resources, update_resource, AppState,
};
use patientspace_shared::FacilityId;
use patientspace_sync::{EventLog, FacilityKeypair};

async fn start_core() -> String {
    let log = EventLog::open_in_memory().await.expect("open log");
    let keypair = Arc::new(FacilityKeypair::generate());
    let state = AppState {
        facility_id: FacilityId::new("F-WORKFLOW-TEST"),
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
            get(get_resource).put(update_resource),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    format!("http://{addr}")
}

async fn post(client: &reqwest::Client, url: &str, resource: Value) -> Value {
    let resource_type = resource["resourceType"].as_str().unwrap();
    let resp = client
        .post(format!("{url}/fhir/{resource_type}"))
        .json(&resource)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 201, "POST {resource_type}");
    resp.json().await.unwrap()
}

async fn get_json(client: &reqwest::Client, url: &str, path: &str) -> Value {
    let resp = client.get(format!("{url}{path}")).send().await.unwrap();
    assert_eq!(resp.status(), 200, "GET {path}");
    resp.json().await.unwrap()
}

fn ids(bundle: &Value) -> Vec<String> {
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

fn reference(resource_type: &str, id: &str) -> Value {
    json!({ "reference": format!("{resource_type}/{id}") })
}

#[tokio::test]
async fn triage_consultation_prescription_dispense_persist_and_link() {
    let url = start_core().await;
    let client = reqwest::Client::new();

    let patient = post(
        &client,
        &url,
        json!({
            "resourceType": "Patient",
            "name": [{ "text": "Workflow Patient" }],
            "gender": "female",
        }),
    )
    .await;
    let patient_id = patient["id"].as_str().unwrap().to_string();

    // --- Triage: Encounter + vital-sign Observations -----------------
    let encounter = post(
        &client,
        &url,
        json!({
            "resourceType": "Encounter",
            "status": "arrived",
            "class": {
                "system": "http://terminology.hl7.org/CodeSystem/v3-ActCode",
                "code": "AMB",
            },
            "subject": reference("Patient", &patient_id),
            "period": { "start": "2026-12-12T08:00:00Z" },
            "priority": {
                "coding": [{
                    "system": "http://patientspace.org/fhir/CodeSystem/triage-category",
                    "code": "urgent",
                }],
                "text": "Urgent",
            },
            "reasonCode": [{ "text": "Chest pain" }],
        }),
    )
    .await;
    let encounter_id = encounter["id"].as_str().unwrap().to_string();

    let bp = post(
        &client,
        &url,
        json!({
            "resourceType": "Observation",
            "status": "final",
            "code": {
                "coding": [{
                    "system": "http://loinc.org",
                    "code": "85354-9",
                    "display": "Blood pressure panel",
                }],
            },
            "subject": reference("Patient", &patient_id),
            "encounter": reference("Encounter", &encounter_id),
            "effectiveDateTime": "2026-12-12T08:05:00Z",
            "component": [
                {
                    "code": { "coding": [{ "system": "http://loinc.org", "code": "8480-6" }] },
                    "valueQuantity": { "value": 150, "unit": "mmHg" },
                },
                {
                    "code": { "coding": [{ "system": "http://loinc.org", "code": "8462-4" }] },
                    "valueQuantity": { "value": 95, "unit": "mmHg" },
                },
            ],
        }),
    )
    .await;

    let _complaint = post(
        &client,
        &url,
        json!({
            "resourceType": "Observation",
            "status": "final",
            "code": {
                "coding": [{
                    "system": "http://patientspace.org/fhir/CodeSystem/presenting-complaint",
                    "code": "presenting-complaint",
                }],
                "text": "Presenting complaint",
            },
            "subject": reference("Patient", &patient_id),
            "encounter": reference("Encounter", &encounter_id),
            "effectiveDateTime": "2026-12-12T08:05:00Z",
            "valueString": "Chest pain",
        }),
    )
    .await;

    // Scoped reads: both observations belong to this patient/encounter.
    let obs_for_patient = get_json(
        &client,
        &url,
        &format!("/fhir/Observation?patient={patient_id}"),
    )
    .await;
    assert_eq!(obs_for_patient["total"], 2);
    let obs_for_encounter = get_json(
        &client,
        &url,
        &format!("/fhir/Observation?encounter={encounter_id}"),
    )
    .await;
    assert_eq!(obs_for_encounter["total"], 2);

    let obs_by_code = get_json(&client, &url, "/fhir/Observation?code=85354-9").await;
    assert_eq!(ids(&obs_by_code), vec![bp["id"].as_str().unwrap()]);

    let obs_by_date = get_json(
        &client,
        &url,
        "/fhir/Observation?date_from=2026-12-12&date_to=2026-12-12",
    )
    .await;
    assert_eq!(obs_by_date["total"], 2);

    // --- Consultation: Condition + note Observation ------------------
    let condition = post(
        &client,
        &url,
        json!({
            "resourceType": "Condition",
            "clinicalStatus": {
                "coding": [{
                    "system": "http://terminology.hl7.org/CodeSystem/condition-clinical",
                    "code": "active",
                }],
            },
            "code": {
                "coding": [{
                    "system": "http://hl7.org/fhir/sid/icd-10",
                    "code": "I10",
                    "display": "Essential hypertension",
                }],
                "text": "Essential hypertension",
            },
            "subject": reference("Patient", &patient_id),
            "encounter": reference("Encounter", &encounter_id),
            "recordedDate": "2026-12-12T08:20:00Z",
        }),
    )
    .await;

    let note = post(
        &client,
        &url,
        json!({
            "resourceType": "Observation",
            "status": "final",
            "code": {
                "coding": [{
                    "system": "http://patientspace.org/fhir/CodeSystem/clinical-note",
                    "code": "consultation-note",
                }],
                "text": "Consultation note",
            },
            "subject": reference("Patient", &patient_id),
            "encounter": reference("Encounter", &encounter_id),
            "effectiveDateTime": "2026-12-12T08:20:00Z",
            "valueString": "Stage 2 hypertension. Start amlodipine.",
        }),
    )
    .await;

    let conditions = get_json(
        &client,
        &url,
        &format!("/fhir/Condition?patient={patient_id}"),
    )
    .await;
    assert_eq!(conditions["total"], 1);
    let condition_by_code = get_json(&client, &url, "/fhir/Condition?code=I10").await;
    assert_eq!(
        ids(&condition_by_code),
        vec![condition["id"].as_str().unwrap()]
    );

    // Encounter moves to in-progress during consultation.
    let updated_encounter: Value = client
        .put(format!("{url}/fhir/Encounter/{encounter_id}"))
        .json(&json!({
            "resourceType": "Encounter",
            "id": encounter_id,
            "status": "in-progress",
            "class": encounter["class"],
            "subject": reference("Patient", &patient_id),
            "period": encounter["period"],
            "priority": encounter["priority"],
            "reasonCode": encounter["reasonCode"],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_encounter["status"], "in-progress");
    let encounters = get_json(
        &client,
        &url,
        &format!("/fhir/Encounter?patient={patient_id}&status=in-progress"),
    )
    .await;
    assert_eq!(ids(&encounters), vec![encounter["id"].as_str().unwrap()]);

    // --- Prescription: MedicationRequest -----------------------------
    let request = post(
        &client,
        &url,
        json!({
            "resourceType": "MedicationRequest",
            "status": "active",
            "intent": "order",
            "medicationCodeableConcept": {
                "coding": [{
                    "system": "http://www.whocc.no/atc",
                    "code": "C08CA01",
                    "display": "Amlodipine",
                }],
                "text": "Amlodipine 5mg",
            },
            "subject": reference("Patient", &patient_id),
            "encounter": reference("Encounter", &encounter_id),
            "authoredOn": "2026-12-12T08:30:00Z",
            "dosageInstruction": [{ "text": "1 tablet OD for 30 days" }],
        }),
    )
    .await;
    let request_id = request["id"].as_str().unwrap().to_string();

    let active_requests = get_json(
        &client,
        &url,
        &format!("/fhir/MedicationRequest?patient={patient_id}&status=active"),
    )
    .await;
    assert_eq!(ids(&active_requests), vec![request["id"].as_str().unwrap()]);
    let by_atc = get_json(&client, &url, "/fhir/MedicationRequest?code=C08CA01").await;
    assert_eq!(ids(&by_atc), vec![request["id"].as_str().unwrap()]);

    // --- Dispense: MedicationDispense + request completion -----------
    let dispense = post(
        &client,
        &url,
        json!({
            "resourceType": "MedicationDispense",
            "status": "completed",
            "medicationCodeableConcept": request["medicationCodeableConcept"],
            "subject": reference("Patient", &patient_id),
            "context": reference("Encounter", &encounter_id),
            "authorizingPrescription": [reference("MedicationRequest", &request_id)],
            "quantity": { "value": 30, "unit": "unit" },
            "whenHandedOver": "2026-12-12T08:40:00Z",
            "note": [{ "text": "Batch: BN-2026-001" }],
        }),
    )
    .await;

    let completed: Value = client
        .put(format!("{url}/fhir/MedicationRequest/{request_id}"))
        .json(&json!({
            "resourceType": "MedicationRequest",
            "id": request_id,
            "status": "completed",
            "intent": "order",
            "medicationCodeableConcept": request["medicationCodeableConcept"],
            "subject": reference("Patient", &patient_id),
            "encounter": reference("Encounter", &encounter_id),
            "authoredOn": request["authoredOn"],
            "dosageInstruction": request["dosageInstruction"],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(completed["status"], "completed");

    let still_active = get_json(
        &client,
        &url,
        &format!("/fhir/MedicationRequest?patient={patient_id}&status=active"),
    )
    .await;
    assert_eq!(still_active["total"], 0);
    let now_completed = get_json(
        &client,
        &url,
        &format!("/fhir/MedicationRequest?patient={patient_id}&status=completed"),
    )
    .await;
    assert_eq!(ids(&now_completed), vec![request["id"].as_str().unwrap()]);

    let dispenses = get_json(
        &client,
        &url,
        &format!("/fhir/MedicationDispense?patient={patient_id}"),
    )
    .await;
    assert_eq!(ids(&dispenses), vec![dispense["id"].as_str().unwrap()]);

    // --- Privacy: a second patient's workflow is invisible -----------
    let other = post(
        &client,
        &url,
        json!({ "resourceType": "Patient", "name": [{ "text": "Other Patient" }] }),
    )
    .await;
    let other_id = other["id"].as_str().unwrap();
    let other_obs = post(
        &client,
        &url,
        json!({
            "resourceType": "Observation",
            "status": "final",
            "code": { "coding": [{ "system": "http://loinc.org", "code": "8867-4" }] },
            "subject": reference("Patient", other_id),
        }),
    )
    .await;

    let first_patient_obs = get_json(
        &client,
        &url,
        &format!("/fhir/Observation?patient={patient_id}"),
    )
    .await;
    let first_ids = ids(&first_patient_obs);
    assert_eq!(first_ids.len(), 3); // BP + complaint + note
    assert!(!first_ids.contains(&other_obs["id"].as_str().unwrap().to_string()));

    let other_patient_obs = get_json(
        &client,
        &url,
        &format!("/fhir/Observation?patient={other_id}"),
    )
    .await;
    assert_eq!(
        ids(&other_patient_obs),
        vec![other_obs["id"].as_str().unwrap()]
    );
    assert_eq!(
        get_json(
            &client,
            &url,
            &format!("/fhir/Condition?patient={other_id}")
        )
        .await["total"],
        0
    );

    // Keep the note resource id referenced so the intent is explicit.
    assert_eq!(note["resourceType"], "Observation");
}
