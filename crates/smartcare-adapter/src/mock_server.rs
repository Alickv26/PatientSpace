//! Mock SmartCare HIE server for testing.
//!
//! Serves synthetic FHIR R4 Patient / Encounter / Observation resources at
//! `http://127.0.0.1:9090/fhir`. Used by the migration adapter tests, the
//! `patientspace migrate` CLI, and the core import integration test.
//!
//! Defaults match the plan: 100 patients, 500 encounters, 1000 observations,
//! all linked by `subject` / `encounter` references.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::Query;
use axum::{routing::get, Json, Router};
use serde::{Deserialize, Serialize};
use tracing::info;

/// Configuration for the mock server.
#[derive(Debug, Clone)]
pub struct MockServerConfig {
    pub bind: String,
    pub num_patients: u32,
    pub num_encounters: u32,
    pub num_observations: u32,
}

impl Default for MockServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:9090".to_string(),
            num_patients: 100,
            num_encounters: 500,
            num_observations: 1000,
        }
    }
}

/// Build the mock HIE router. Exposed so tests can bind it to a random port.
pub fn router(config: &MockServerConfig) -> Router {
    let patients = Arc::new(generate_mock_patients(config.num_patients));
    let encounters = Arc::new(generate_mock_encounters(
        config.num_encounters,
        config.num_patients,
    ));
    let observations = Arc::new(generate_mock_observations(
        config.num_observations,
        config.num_patients,
        config.num_encounters,
    ));

    Router::new()
        .route(
            "/fhir/Patient",
            get({
                let patients = Arc::clone(&patients);
                move |q: Query<PageQuery>| {
                    let patients = Arc::clone(&patients);
                    async move { Json(page_bundle(&patients, q)) }
                }
            }),
        )
        .route(
            "/fhir/Encounter",
            get({
                let encounters = Arc::clone(&encounters);
                move |q: Query<PageQuery>| {
                    let encounters = Arc::clone(&encounters);
                    async move { Json(page_bundle(&encounters, q)) }
                }
            }),
        )
        .route(
            "/fhir/Observation",
            get({
                let observations = Arc::clone(&observations);
                move |q: Query<PageQuery>| {
                    let observations = Arc::clone(&observations);
                    async move { Json(page_bundle(&observations, q)) }
                }
            }),
        )
        .route(
            "/fhir/metadata",
            get(|| async { Json(serde_json::json!({"resourceType": "CapabilityStatement"})) }),
        )
}

/// Start the mock SmartCare HIE server and serve until the process exits.
pub async fn start_server(config: MockServerConfig) -> anyhow::Result<()> {
    let addr: SocketAddr = config.bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    info!(
        %addr,
        patients = config.num_patients,
        encounters = config.num_encounters,
        observations = config.num_observations,
        "mock SmartCare HIE listening"
    );
    axum::serve(listener, router(&config)).await?;
    Ok(())
}

#[derive(Debug, Deserialize, Default)]
struct PageQuery {
    #[serde(rename = "_count")]
    count: Option<usize>,
    #[serde(rename = "_offset")]
    offset: Option<usize>,
}

#[derive(Serialize)]
struct FhirBundle {
    #[serde(rename = "resourceType")]
    resource_type: String,
    #[serde(rename = "type")]
    bundle_type: String,
    total: u32,
    entry: Vec<FhirEntry>,
}

#[derive(Serialize)]
struct FhirEntry {
    resource: serde_json::Value,
}

fn page_bundle(resources: &[serde_json::Value], q: Query<PageQuery>) -> FhirBundle {
    let count = q.count.unwrap_or(100).clamp(1, 500);
    let offset = q.offset.unwrap_or(0);
    let page: Vec<FhirEntry> = resources
        .iter()
        .skip(offset)
        .take(count)
        .map(|p| FhirEntry {
            resource: p.clone(),
        })
        .collect();

    FhirBundle {
        resource_type: "Bundle".to_string(),
        bundle_type: "searchset".to_string(),
        total: resources.len() as u32,
        entry: page,
    }
}

fn generate_mock_patients(count: u32) -> Vec<serde_json::Value> {
    let surnames = [
        "Banda", "Phiri", "Tembo", "Mwale", "Zulu", "Nyirenda", "Chirwa", "Lungu", "Mumba",
        "Sakala", "Chisanga", "Kabwe", "Musonda",
    ];
    let given_names = [
        "Chipo", "John", "Mary", "Emmanuel", "Grace", "David", "Ruth", "Joseph", "Esther",
        "Daniel", "Sarah", "Peter", "Anna", "Moses",
    ];
    let districts = ["Petauke", "Nyimba", "Mambwe", "Katete", "Sinda"];

    let mut patients = Vec::with_capacity(count as usize);
    for i in 0..count {
        let surname = surnames[(i as usize) % surnames.len()];
        let given = given_names[(i as usize) % given_names.len()];
        let district = districts[(i as usize) % districts.len()];
        let gender = if i % 2 == 0 { "female" } else { "male" };
        let year = 1940 + (i % 80);
        let month = 1 + (i % 12);
        let day = 1 + (i % 28);
        let smartcard = format!("SC-{:08}", 10000000 + i);
        let nrc = format!("{:06}/{:02}/{}", 100000 + i, 10 + (i % 80), (i % 9) + 1);

        patients.push(serde_json::json!({
            "resourceType": "Patient",
            "id": format!("smartcare-{}", i),
            "identifier": [
                {"system": "http://smartcare.org/sid/smartcard", "value": smartcard},
                {"system": "http://smartcare.org/sid/nrc-zm", "value": nrc}
            ],
            "name": [{
                "text": format!("{}, {}", surname, given),
                "given": [given],
                "family": surname,
                "use": "official"
            }],
            "telecom": [{
                "system": "phone",
                "value": format!("+260 97 {:07}", 1000000 + i),
                "use": "mobile"
            }],
            "gender": gender,
            "birthDate": format!("{:04}-{:02}-{:02}", year, month, day),
            "address": [{
                "district": district,
                "city": district,
                "country": "Zambia"
            }]
        }));
    }
    patients
}

fn generate_mock_encounters(count: u32, num_patients: u32) -> Vec<serde_json::Value> {
    let patients = num_patients.max(1);
    (0..count)
        .map(|i| {
            let patient = i % patients;
            let year = 2022 + (i % 4);
            let month = 1 + (i % 12);
            let day = 1 + (i % 28);
            serde_json::json!({
                "resourceType": "Encounter",
                "id": format!("smartcare-enc-{}", i),
                "status": "finished",
                "class": {
                    "system": "http://terminology.hl7.org/CodeSystem/v3-ActCode",
                    "code": "AMB",
                    "display": "ambulatory"
                },
                "subject": {"reference": format!("Patient/smartcare-{}", patient)},
                "period": {
                    "start": format!("{:04}-{:02}-{:02}T09:00:00+02:00", year, month, day),
                    "end": format!("{:04}-{:02}-{:02}T09:30:00+02:00", year, month, day)
                },
                "serviceProvider": {"display": "Petauke District Hospital"}
            })
        })
        .collect()
}

fn generate_mock_observations(
    count: u32,
    num_patients: u32,
    num_encounters: u32,
) -> Vec<serde_json::Value> {
    let patients = num_patients.max(1);
    let encounters = num_encounters.max(1);
    let codes = [
        ("8480-6", "Systolic blood pressure", "mmHg", 90.0, 180.0),
        ("8462-4", "Diastolic blood pressure", "mmHg", 50.0, 110.0),
        ("8867-4", "Heart rate", "/min", 50.0, 120.0),
        ("8310-5", "Body temperature", "Cel", 35.0, 40.0),
        ("29463-7", "Body weight", "kg", 35.0, 120.0),
    ];

    (0..count)
        .map(|i| {
            let encounter = i % encounters;
            let patient = encounter % patients;
            let (code, display, unit, min, span) = codes[(i as usize) % codes.len()];
            let value = min + ((i % 40) as f64 / 40.0) * (span - min);
            let year = 2022 + (i % 4);
            let month = 1 + (i % 12);
            let day = 1 + (i % 28);
            serde_json::json!({
                "resourceType": "Observation",
                "id": format!("smartcare-obs-{}", i),
                "status": "final",
                "code": {
                    "coding": [{
                        "system": "http://loinc.org",
                        "code": code,
                        "display": display
                    }],
                    "text": display
                },
                "subject": {"reference": format!("Patient/smartcare-{}", patient)},
                "encounter": {"reference": format!("Encounter/smartcare-enc-{}", encounter)},
                "effectiveDateTime": format!("{:04}-{:02}-{:02}T09:15:00+02:00", year, month, day),
                "valueQuantity": {
                    "value": value,
                    "unit": unit,
                    "system": "http://unitsofmeasure.org",
                    "code": unit
                }
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_mock_patients_produces_valid_count() {
        let patients = generate_mock_patients(50);
        assert_eq!(patients.len(), 50);
        assert_eq!(patients[0]["resourceType"], "Patient");
        assert!(patients[0]["identifier"].is_array());
    }

    #[test]
    fn encounters_and_observations_reference_patients() {
        let encounters = generate_mock_encounters(10, 5);
        let observations = generate_mock_observations(10, 5, 10);
        assert_eq!(encounters.len(), 10);
        assert_eq!(observations.len(), 10);

        for enc in &encounters {
            let reference = enc["subject"]["reference"].as_str().unwrap();
            assert!(reference.starts_with("Patient/smartcare-"));
            assert_eq!(enc["resourceType"], "Encounter");
        }
        for obs in &observations {
            assert!(obs["subject"]["reference"]
                .as_str()
                .unwrap()
                .starts_with("Patient/smartcare-"));
            assert!(obs["encounter"]["reference"]
                .as_str()
                .unwrap()
                .starts_with("Encounter/smartcare-enc-"));
        }
    }
}
