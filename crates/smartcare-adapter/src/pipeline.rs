//! Reusable SmartCare → PatientSpace import pipeline.
//!
//! Both the `patientspace-migrate` CLI and the `core` HTTP API call this code.
//! It is intentionally blocking (the FHIR adapter uses `reqwest::blocking`):
//! async callers run it on `tokio::task::spawn_blocking`.
//!
//! Import order is Patient → Encounter → Observation so references can be
//! rewritten from SmartCare source ids to the PatientSpace ids assigned by
//! the target server. Re-runs are idempotent:
//!
//! - Patients are matched on nothing (no identifiers) or on Smartcard, then NRC.
//! - Other resources are matched on the `smartcare-source-id` extension via
//!   the `source_id` search parameter.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use patientspace_fhir::patient::{NRC_SYSTEM, SMARTCARD_SYSTEM};
use patientspace_fhir::Patient;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fhir_adapter::{map_r4_resource, FhirAdapterConfig, SmartCareFhirAdapter};
use crate::validation::{
    DryRunReport, DryRunResource, ImportError, ResourceValidation, ValidationReport,
};
use crate::SmartCareIngestAdapter;

/// Everything needed for a dry run or a full import.
#[derive(Debug, Clone)]
pub struct ImportConfig {
    pub source: FhirAdapterConfig,
    pub target_url: String,
    pub target_bearer_token: String,
}

/// Live progress emitted after every processed record.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportProgress {
    pub phase: String,
    pub resource_type: String,
    pub source_count: u32,
    pub processed: u32,
    pub imported: u32,
    pub duplicates: u32,
    pub failed: u32,
}

/// Callback invoked with a snapshot after each record (and at phase changes).
pub type ProgressFn<'a> = &'a mut dyn FnMut(&ImportProgress);

/// Per-resource counters collected during a run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResourceCounters {
    pub source: u32,
    pub imported: u32,
    pub duplicates: u32,
    pub failed: u32,
}

impl ResourceCounters {
    fn to_validation(&self, resource_type: &str) -> ResourceValidation {
        // If the source did not report a total, fall back to what we actually
        // saw so a successful run is not reported as "0 source, N imported".
        let source = self
            .source
            .max(self.imported + self.duplicates + self.failed);
        ResourceValidation::new(
            resource_type,
            source,
            self.imported,
            self.duplicates,
            self.failed,
        )
    }
}

/// Count source records without writing anything.
pub fn dry_run(config: &ImportConfig, progress: ProgressFn<'_>) -> anyhow::Result<DryRunReport> {
    let started = Instant::now();
    let mut report = DryRunReport {
        resources: Vec::new(),
        total: 0,
        errors: Vec::new(),
        duration_ms: 0,
    };

    for resource_type in ["Patient", "Encounter", "Observation"] {
        let mut count = 0u32;
        let mut sample_ids = Vec::new();
        let mut progress_snapshot = ImportProgress {
            phase: "dry_run".to_string(),
            resource_type: resource_type.to_string(),
            ..Default::default()
        };

        if resource_type == "Patient" {
            let mut adapter = SmartCareFhirAdapter::new(config.source.clone());
            for item in adapter.iter_patients() {
                match item {
                    Ok(patient) => {
                        count += 1;
                        if sample_ids.len() < 5 {
                            if let Some(id) = patient
                                .extension
                                .iter()
                                .find(|e| {
                                    e.url
                                        == patientspace_fhir::patient::SMARTCARE_SOURCE_ID_EXTENSION
                                })
                                .and_then(|e| e.value_string.clone())
                            {
                                sample_ids.push(id);
                            }
                        }
                        progress_snapshot.processed = count;
                        progress_snapshot.source_count = count;
                        progress(&progress_snapshot);
                    }
                    Err(e) => report.errors.push(ImportError {
                        resource_type: resource_type.to_string(),
                        source_id: String::new(),
                        message: e.to_string(),
                    }),
                }
            }
        } else {
            let mut adapter = SmartCareFhirAdapter::new(config.source.clone());
            let iter: Box<dyn Iterator<Item = Result<Value, crate::AdapterError>>> =
                match resource_type {
                    "Encounter" => adapter.iter_encounters(),
                    _ => adapter.iter_observations(),
                };
            for item in iter {
                match item {
                    Ok(resource) => {
                        count += 1;
                        if sample_ids.len() < 5 {
                            if let Some(id) = resource.get("id").and_then(Value::as_str) {
                                sample_ids.push(id.to_string());
                            }
                        }
                        progress_snapshot.processed = count;
                        progress_snapshot.source_count = count;
                        progress(&progress_snapshot);
                    }
                    Err(e) => report.errors.push(ImportError {
                        resource_type: resource_type.to_string(),
                        source_id: String::new(),
                        message: e.to_string(),
                    }),
                }
            }
        }

        report.total += count;
        report.resources.push(DryRunResource {
            resource_type: resource_type.to_string(),
            count,
            sample_ids,
        });
    }

    report.duration_ms = started.elapsed().as_millis() as u64;
    Ok(report)
}

/// Run a full import and return the validation report.
pub fn run(config: &ImportConfig, progress: ProgressFn<'_>) -> anyhow::Result<ValidationReport> {
    let started_at = now_ms();
    let target = TargetClient::new(config);

    let mut errors: Vec<ImportError> = Vec::new();
    let mut patient_map: HashMap<String, String> = HashMap::new();
    let mut encounter_map: HashMap<String, String> = HashMap::new();

    // Source counts are best-effort: a failure here should not stop the
    // import, but it means progress totals may be zero.
    let source_counts = source_counts(config);

    let patients = import_patients(
        config,
        &target,
        &source_counts,
        &mut patient_map,
        &mut errors,
        progress,
    )?;
    let encounters = import_encounters(
        config,
        &target,
        &source_counts,
        &patient_map,
        &mut encounter_map,
        &mut errors,
        progress,
    )?;
    let observations = import_observations(
        config,
        &target,
        &source_counts,
        &patient_map,
        &encounter_map,
        &mut errors,
        progress,
    )?;

    let resources = vec![
        patients.to_validation("Patient"),
        encounters.to_validation("Encounter"),
        observations.to_validation("Observation"),
    ];

    Ok(ValidationReport::from_resources(
        resources,
        errors,
        started_at,
        now_ms(),
    ))
}

fn source_counts(config: &ImportConfig) -> HashMap<String, u32> {
    let mut counts = HashMap::new();
    if let Ok(v) = crate::fhir_adapter::count_source(&config.source) {
        for (rt, n) in v {
            counts.insert(rt, n);
        }
    }
    counts
}

fn import_patients(
    config: &ImportConfig,
    target: &TargetClient,
    source_counts: &HashMap<String, u32>,
    patient_map: &mut HashMap<String, String>,
    errors: &mut Vec<ImportError>,
    progress: ProgressFn<'_>,
) -> anyhow::Result<ResourceCounters> {
    let mut counters = ResourceCounters {
        source: *source_counts.get("Patient").unwrap_or(&0),
        ..Default::default()
    };
    let mut adapter = SmartCareFhirAdapter::new(config.source.clone());
    let mut snapshot = ImportProgress {
        phase: "patients".to_string(),
        resource_type: "Patient".to_string(),
        source_count: counters.source,
        ..Default::default()
    };

    for item in adapter.iter_patients() {
        let patient = match item {
            Ok(p) => p,
            Err(e) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Patient".to_string(),
                    source_id: String::new(),
                    message: e.to_string(),
                });
                snapshot.failed = counters.failed;
                snapshot.processed += 1;
                progress(&snapshot);
                continue;
            }
        };

        let source_id = source_id_of_patient(&patient);
        snapshot.processed += 1;

        match import_one_patient(target, &patient) {
            Ok(ImportOutcome::Imported(new_id)) => {
                counters.imported += 1;
                if !source_id.is_empty() {
                    patient_map.insert(source_id.clone(), new_id.clone());
                }
                // Also index by the generated id so references that already
                // use it still resolve.
                patient_map.insert(patient.id.clone(), new_id);
            }
            Ok(ImportOutcome::Duplicate(existing_id)) => {
                counters.duplicates += 1;
                if !source_id.is_empty() {
                    patient_map.insert(source_id, existing_id.clone());
                }
                patient_map.insert(patient.id.clone(), existing_id);
            }
            Err(message) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Patient".to_string(),
                    source_id,
                    message,
                });
            }
        }

        snapshot.imported = counters.imported;
        snapshot.duplicates = counters.duplicates;
        snapshot.failed = counters.failed;
        progress(&snapshot);
    }

    Ok(counters)
}

#[allow(clippy::too_many_arguments)]
fn import_encounters(
    config: &ImportConfig,
    target: &TargetClient,
    source_counts: &HashMap<String, u32>,
    patient_map: &HashMap<String, String>,
    encounter_map: &mut HashMap<String, String>,
    errors: &mut Vec<ImportError>,
    progress: ProgressFn<'_>,
) -> anyhow::Result<ResourceCounters> {
    let mut counters = ResourceCounters {
        source: *source_counts.get("Encounter").unwrap_or(&0),
        ..Default::default()
    };
    let mut adapter = SmartCareFhirAdapter::new(config.source.clone());
    let mut snapshot = ImportProgress {
        phase: "encounters".to_string(),
        resource_type: "Encounter".to_string(),
        source_count: counters.source,
        ..Default::default()
    };

    for item in adapter.iter_encounters() {
        snapshot.processed += 1;
        let raw = match item {
            Ok(raw) => raw,
            Err(e) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Encounter".to_string(),
                    source_id: String::new(),
                    message: e.to_string(),
                });
                snapshot.failed = counters.failed;
                progress(&snapshot);
                continue;
            }
        };

        let source_id = raw
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let mut resource = match map_r4_resource(raw, "Encounter") {
            Ok(r) => r,
            Err(e) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Encounter".to_string(),
                    source_id,
                    message: e.to_string(),
                });
                snapshot.failed = counters.failed;
                progress(&snapshot);
                continue;
            }
        };

        if let Err(message) = rewrite_reference(&mut resource, "subject", "Patient", patient_map) {
            counters.failed += 1;
            errors.push(ImportError {
                resource_type: "Encounter".to_string(),
                source_id,
                message,
            });
            snapshot.failed = counters.failed;
            progress(&snapshot);
            continue;
        }

        match import_one_resource(target, "Encounter", &mut resource, &source_id) {
            Ok(ImportOutcome::Imported(new_id)) => {
                counters.imported += 1;
                encounter_map.insert(source_id, new_id);
            }
            Ok(ImportOutcome::Duplicate(existing_id)) => {
                counters.duplicates += 1;
                encounter_map.insert(source_id, existing_id);
            }
            Err(message) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Encounter".to_string(),
                    source_id,
                    message,
                });
            }
        }

        snapshot.imported = counters.imported;
        snapshot.duplicates = counters.duplicates;
        snapshot.failed = counters.failed;
        progress(&snapshot);
    }

    Ok(counters)
}

#[allow(clippy::too_many_arguments)]
fn import_observations(
    config: &ImportConfig,
    target: &TargetClient,
    source_counts: &HashMap<String, u32>,
    patient_map: &HashMap<String, String>,
    encounter_map: &HashMap<String, String>,
    errors: &mut Vec<ImportError>,
    progress: ProgressFn<'_>,
) -> anyhow::Result<ResourceCounters> {
    let mut counters = ResourceCounters {
        source: *source_counts.get("Observation").unwrap_or(&0),
        ..Default::default()
    };
    let mut adapter = SmartCareFhirAdapter::new(config.source.clone());
    let mut snapshot = ImportProgress {
        phase: "observations".to_string(),
        resource_type: "Observation".to_string(),
        source_count: counters.source,
        ..Default::default()
    };

    for item in adapter.iter_observations() {
        snapshot.processed += 1;
        let raw = match item {
            Ok(raw) => raw,
            Err(e) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Observation".to_string(),
                    source_id: String::new(),
                    message: e.to_string(),
                });
                snapshot.failed = counters.failed;
                progress(&snapshot);
                continue;
            }
        };

        let source_id = raw
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        let mut resource = match map_r4_resource(raw, "Observation") {
            Ok(r) => r,
            Err(e) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Observation".to_string(),
                    source_id,
                    message: e.to_string(),
                });
                snapshot.failed = counters.failed;
                progress(&snapshot);
                continue;
            }
        };

        let mut reference_error = None;
        if let Err(message) = rewrite_reference(&mut resource, "subject", "Patient", patient_map) {
            reference_error = Some(message);
        }
        if reference_error.is_none() {
            if let Err(message) =
                rewrite_reference(&mut resource, "encounter", "Encounter", encounter_map)
            {
                reference_error = Some(message);
            }
        }
        if let Some(message) = reference_error {
            counters.failed += 1;
            errors.push(ImportError {
                resource_type: "Observation".to_string(),
                source_id,
                message,
            });
            snapshot.failed = counters.failed;
            progress(&snapshot);
            continue;
        }

        match import_one_resource(target, "Observation", &mut resource, &source_id) {
            Ok(ImportOutcome::Imported(_)) => counters.imported += 1,
            Ok(ImportOutcome::Duplicate(_)) => counters.duplicates += 1,
            Err(message) => {
                counters.failed += 1;
                errors.push(ImportError {
                    resource_type: "Observation".to_string(),
                    source_id,
                    message,
                });
            }
        }

        snapshot.imported = counters.imported;
        snapshot.duplicates = counters.duplicates;
        snapshot.failed = counters.failed;
        progress(&snapshot);
    }

    Ok(counters)
}

/// Import one patient, deduplicating on Smartcard then NRC.
fn import_one_patient(target: &TargetClient, patient: &Patient) -> Result<ImportOutcome, String> {
    if let Some(smartcard) = patient.smartcard_no() {
        if let Some(existing) = target.find_patient(SMARTCARD_SYSTEM, smartcard)? {
            return Ok(ImportOutcome::Duplicate(existing_id(&existing)?));
        }
    }
    if let Some(nrc) = patient.nrc() {
        if let Some(existing) = target.find_patient(NRC_SYSTEM, nrc)? {
            return Ok(ImportOutcome::Duplicate(existing_id(&existing)?));
        }
    }

    let value = serde_json::to_value(patient).map_err(|e| e.to_string())?;
    let created = target.post("Patient", &value)?;
    Ok(ImportOutcome::Imported(existing_id(&created)?))
}

/// Import a non-Patient resource, deduplicating on its preserved source id.
fn import_one_resource(
    target: &TargetClient,
    resource_type: &str,
    resource: &mut Value,
    source_id: &str,
) -> Result<ImportOutcome, String> {
    if !source_id.is_empty() {
        if let Some(existing) = target.find_by_source_id(resource_type, source_id)? {
            return Ok(ImportOutcome::Duplicate(existing_id(&existing)?));
        }
    }

    // The target assigns its own id. Keep the source id in the provenance
    // extension, which is what `find_by_source_id` searches.
    if let Some(obj) = resource.as_object_mut() {
        obj.remove("id");
    }
    let created = target.post(resource_type, resource)?;
    Ok(ImportOutcome::Imported(existing_id(&created)?))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ImportOutcome {
    Imported(String),
    Duplicate(String),
}

fn existing_id(resource: &Value) -> Result<String, String> {
    resource
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "target response did not contain a resource id".to_string())
}

fn source_id_of_patient(patient: &Patient) -> String {
    patient
        .extension
        .iter()
        .find(|e| e.url == patientspace_fhir::patient::SMARTCARE_SOURCE_ID_EXTENSION)
        .and_then(|e| e.value_string.clone())
        .unwrap_or_default()
}

/// Rewrite a FHIR reference (`"Patient/source-id"` or `"source-id"`) using the
/// provided source→target map. Missing references are an error: importing an
/// encounter whose patient was not migrated would corrupt the record.
fn rewrite_reference(
    resource: &mut Value,
    field: &str,
    expected_type: &str,
    map: &HashMap<String, String>,
) -> Result<(), String> {
    let Some(reference) = resource.get_mut(field).and_then(|v| v.get_mut("reference")) else {
        return Ok(());
    };
    let Some(raw) = reference.as_str() else {
        return Ok(());
    };

    let (prefix, id) = match raw.split_once('/') {
        Some((prefix, id)) => (Some(prefix), id),
        None => (None, raw),
    };
    if let Some(prefix) = prefix {
        if prefix != expected_type {
            return Ok(());
        }
    }

    let Some(target_id) = map.get(id) else {
        return Err(format!(
            "{field} references {raw}, which was not imported (expected {expected_type})"
        ));
    };

    let rewritten = match prefix {
        Some(prefix) => format!("{prefix}/{target_id}"),
        None => target_id.clone(),
    };
    *reference = Value::String(rewritten);
    Ok(())
}

// -----------------------------------------------------------------
// Target FHIR client
// -----------------------------------------------------------------

struct TargetClient {
    http: reqwest::blocking::Client,
    base_url: String,
    bearer_token: String,
}

impl TargetClient {
    fn new(config: &ImportConfig) -> Self {
        let http = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .expect("build target HTTP client");
        Self {
            http,
            base_url: config.target_url.trim_end_matches('/').to_string(),
            bearer_token: config.target_bearer_token.clone(),
        }
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::blocking::RequestBuilder {
        let mut req = self
            .http
            .request(method, format!("{}{}", self.base_url, path));
        if !self.bearer_token.is_empty() {
            req = req.bearer_auth(&self.bearer_token);
        }
        req
    }

    fn get_json(&self, path: &str) -> Result<Value, String> {
        let resp = self
            .request(reqwest::Method::GET, path)
            .send()
            .map_err(|e| format!("GET {path}: {e}"))?;
        let status = resp.status();
        let body = resp.text().map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("GET {path} returned {status}: {body}"));
        }
        serde_json::from_str(&body).map_err(|e| format!("parse GET {path}: {e}"))
    }

    fn post(&self, resource_type: &str, body: &Value) -> Result<Value, String> {
        let path = format!("/fhir/{resource_type}");
        let resp = self
            .request(reqwest::Method::POST, &path)
            .json(body)
            .send()
            .map_err(|e| format!("POST {path}: {e}"))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("POST {path} returned {status}: {text}"));
        }
        serde_json::from_str(&text).map_err(|e| format!("parse POST {path}: {e}"))
    }

    fn find_patient(&self, system: &str, value: &str) -> Result<Option<Value>, String> {
        let identifier = format!("{system}|{value}");
        let mut url = reqwest::Url::parse(&format!("{}/fhir/Patient", self.base_url))
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("identifier", &identifier)
            .append_pair("_count", "1");
        let bundle = self.get_json(&format!("{}?{}", url.path(), url.query().unwrap_or("")))?;
        Ok(first_entry(bundle))
    }

    fn find_by_source_id(
        &self,
        resource_type: &str,
        source_id: &str,
    ) -> Result<Option<Value>, String> {
        let mut url = reqwest::Url::parse(&format!("{}/fhir/{resource_type}", self.base_url))
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("source_id", source_id)
            .append_pair("_count", "1");
        let bundle = self.get_json(&format!("{}?{}", url.path(), url.query().unwrap_or("")))?;
        Ok(first_entry(bundle))
    }
}

fn first_entry(bundle: Value) -> Option<Value> {
    bundle
        .get("entry")
        .and_then(Value::as_array)
        .and_then(|entries| entries.first())
        .and_then(|entry| entry.get("resource"))
        .cloned()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Convenience for the CLI: run and print a compact summary.
pub fn summarize(report: &ValidationReport) -> String {
    let mut lines = Vec::new();
    for r in &report.resources {
        lines.push(format!(
            "{}: source={}, imported={}, duplicates={}, failed={}, missing={}",
            r.resource_type,
            r.source_count,
            r.imported_count,
            r.duplicate_count,
            r.failed_count,
            r.missing
        ));
    }
    lines.push(format!("status: {:?}", report.status));
    lines.join("\n")
}
