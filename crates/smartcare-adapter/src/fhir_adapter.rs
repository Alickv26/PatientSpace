//! FHIR adapter — reads from a SmartCare Pro HIE FHIR R4 endpoint.
//!
//! This is the preferred migration path. Petauke IT gives us an OAuth client
//! and we pull FHIR R4 resources from the SmartCare HIE.
//!
//! The adapter converts FHIR R4 to PatientSpace's internal shape (FHIR R5).
//! Two things are important for a correct migration:
//!
//! 1. **Identifiers are normalized.** SmartCare uses
//!    `http://smartcare.org/sid/smartcard`; PatientSpace lookups use
//!    `http://patientspace.org/sid/smartcard`. We add a normalized identifier
//!    and keep the original one as provenance.
//! 2. **Source ids are preserved.** The pipeline needs the original SmartCare
//!    ids to rewrite references (`Encounter.subject`, `Observation.subject`)
//!    to the newly assigned PatientSpace ids. Patients carry the source id in
//!    an extension; other resources keep their original `id` as well.

use patientspace_fhir::patient::{
    MIGRATED_FROM_SMARTCARE_EXTENSION, NRC_SYSTEM, SMARTCARD_SYSTEM, SMARTCARE_NRC_SYSTEM,
    SMARTCARE_SMARTCARD_SYSTEM, SMARTCARE_SOURCE_ID_EXTENSION,
};
use patientspace_fhir::types::{
    Address, AdministrativeGender, ContactPoint, Extension, HumanName, Identifier,
};
use patientspace_fhir::Patient;
use serde::Deserialize;
use serde_json::{json, Value};
use tracing::info;

use crate::{AdapterError, SmartCareIngestAdapter};

/// Configuration for the FHIR adapter.
#[derive(Debug, Clone, Deserialize)]
pub struct FhirAdapterConfig {
    /// Base URL of the SmartCare HIE FHIR endpoint.
    /// e.g., "http://127.0.0.1:9090/fhir"
    pub base_url: String,
    /// OAuth bearer token (if required). Empty = no auth.
    #[serde(default)]
    pub bearer_token: String,
    /// Maximum number of records to fetch per page.
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

fn default_page_size() -> u32 {
    100
}

/// FHIR R4 Bundle (simplified — we only need `entry[].resource` + `total`).
#[derive(Debug, Deserialize)]
struct FhirBundle {
    #[serde(default)]
    entry: Vec<BundleEntry>,
    total: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct BundleEntry {
    resource: Value,
}

/// SmartCare FHIR adapter — reads FHIR R4 resources from a SmartCare HIE.
pub struct SmartCareFhirAdapter {
    config: FhirAdapterConfig,
    http: reqwest::blocking::Client,
}

impl SmartCareFhirAdapter {
    pub fn new(mut config: FhirAdapterConfig) -> Self {
        // Guard against a bad page size (including zero, which would make the
        // source return an empty first page and silently import nothing).
        config.page_size = config.page_size.clamp(1, 500);
        let http = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("build blocking HTTP client");
        Self { config, http }
    }

    pub fn config(&self) -> &FhirAdapterConfig {
        &self.config
    }

    fn base_url(&self) -> &str {
        self.config.base_url.trim_end_matches('/')
    }

    /// Fetch one page of a resource type. Returns the resources plus the
    /// source's reported total (if present).
    fn fetch_page(
        &self,
        resource_type: &str,
        offset: u32,
    ) -> Result<(Vec<Value>, Option<u32>), AdapterError> {
        let url = format!("{}/{}", self.base_url(), resource_type);
        let mut url = reqwest::Url::parse(&url)
            .map_err(|e| AdapterError::Connection(format!("invalid source URL {url}: {e}")))?;
        url.query_pairs_mut()
            .append_pair("_count", &self.config.page_size.to_string())
            .append_pair("_offset", &offset.to_string());

        info!(%url, "fetching FHIR page");

        let mut req = self.http.get(url.clone());
        if !self.config.bearer_token.is_empty() {
            req = req.bearer_auth(&self.config.bearer_token);
        }

        let resp = req
            .send()
            .map_err(|e| AdapterError::Connection(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(AdapterError::Connection(format!(
                "HTTP {} from {}",
                resp.status(),
                url
            )));
        }

        let bundle: FhirBundle = resp
            .json()
            .map_err(|e| AdapterError::Query(format!("parse FHIR Bundle: {e}")))?;

        Ok((
            bundle.entry.into_iter().map(|e| e.resource).collect(),
            bundle.total,
        ))
    }

    fn total_for(&self, resource_type: &str) -> Result<u32, AdapterError> {
        let (page, total) = self.fetch_page(resource_type, 0)?;
        Ok(total.unwrap_or(page.len() as u32))
    }

    /// Lazily paginate a resource type.
    fn iter_raw(
        &self,
        resource_type: &'static str,
    ) -> Box<dyn Iterator<Item = Result<Value, AdapterError>> + '_> {
        Box::new(ResourceIterator {
            adapter: self,
            resource_type,
            buffer: Vec::new(),
            started: false,
            total: None,
            returned: 0,
            done: false,
        })
    }
}

impl SmartCareIngestAdapter for SmartCareFhirAdapter {
    fn iter_patients(&mut self) -> Box<dyn Iterator<Item = Result<Patient, AdapterError>> + '_> {
        Box::new(PatientIterator {
            inner: self.iter_raw("Patient"),
        })
    }

    fn iter_encounters(&mut self) -> Box<dyn Iterator<Item = Result<Value, AdapterError>> + '_> {
        self.iter_raw("Encounter")
    }

    fn iter_observations(&mut self) -> Box<dyn Iterator<Item = Result<Value, AdapterError>> + '_> {
        self.iter_raw("Observation")
    }
}

/// Count source resources without importing them.
pub fn count_source(config: &FhirAdapterConfig) -> Result<Vec<(String, u32)>, AdapterError> {
    let adapter = SmartCareFhirAdapter::new(config.clone());
    let mut counts = Vec::new();
    for resource_type in ["Patient", "Encounter", "Observation"] {
        counts.push((resource_type.to_string(), adapter.total_for(resource_type)?));
    }
    Ok(counts)
}

struct ResourceIterator<'a> {
    adapter: &'a SmartCareFhirAdapter,
    resource_type: &'static str,
    buffer: Vec<Value>,
    started: bool,
    total: Option<u32>,
    returned: u32,
    done: bool,
}

impl Iterator for ResourceIterator<'_> {
    type Item = Result<Value, AdapterError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.done {
                return None;
            }

            if let Some(resource) = self.buffer.pop() {
                self.returned += 1;
                return Some(Ok(resource));
            }

            if self.started && self.buffer.is_empty() {
                if let Some(total) = self.total {
                    if total > 0 && self.returned >= total {
                        self.done = true;
                        return None;
                    }
                }
            }

            let offset = self.returned;
            match self.adapter.fetch_page(self.resource_type, offset) {
                Ok((resources, total)) => {
                    if !self.started {
                        self.total = total;
                        self.started = true;
                        if let Some(total) = total {
                            info!(resource_type = self.resource_type, total, "source count");
                        }
                    }
                    if resources.is_empty() {
                        self.done = true;
                        return None;
                    }
                    // We popped from the end; reverse so iteration preserves
                    // the source order.
                    self.buffer = resources;
                    self.buffer.reverse();
                }
                Err(e) => {
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }
}

struct PatientIterator<'a> {
    inner: Box<dyn Iterator<Item = Result<Value, AdapterError>> + 'a>,
}

impl Iterator for PatientIterator<'_> {
    type Item = Result<Patient, AdapterError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.inner.next()? {
            Ok(value) => Some(map_r4_to_patient(value)),
            Err(e) => Some(Err(e)),
        }
    }
}

/// Map a FHIR R4 Patient JSON to PatientSpace's internal Patient.
///
/// `Patient.id` becomes a fresh PatientSpace resource id. The original
/// SmartCare id and identifiers are preserved as extensions/secondary
/// identifiers so nothing is lost.
pub fn map_r4_to_patient(r4: Value) -> Result<Patient, AdapterError> {
    let obj = r4
        .as_object()
        .ok_or_else(|| AdapterError::Mapping("expected JSON object".to_string()))?;

    let source_id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let resource_id = patientspace_shared::ResourceId::new();
    let mut patient = Patient::new(resource_id.to_string());

    // Map identifiers, adding normalized PatientSpace systems while keeping
    // the original SmartCare identifier for provenance.
    if let Some(identifiers) = obj.get("identifier").and_then(Value::as_array) {
        for id in identifiers {
            let system = id.get("system").and_then(Value::as_str);
            let value = id.get("value").and_then(Value::as_str).unwrap_or("");
            if value.is_empty() {
                continue;
            }
            let use_ = id.get("use").and_then(Value::as_str).map(str::to_string);

            if let Some(system) = system {
                patient.identifier.push(Identifier {
                    system: Some(system.to_string()),
                    value: value.to_string(),
                    use_: use_.clone(),
                });
            } else {
                patient.identifier.push(Identifier {
                    system: None,
                    value: value.to_string(),
                    use_: use_.clone(),
                });
            }

            if let Some(target) = normalize_identifier_system(system) {
                if system != Some(target)
                    && !patient
                        .identifier
                        .iter()
                        .any(|i| i.system.as_deref() == Some(target) && i.value == value)
                {
                    patient.identifier.push(Identifier {
                        system: Some(target.to_string()),
                        value: value.to_string(),
                        use_,
                    });
                }
            }
        }
    }

    // Map names.
    if let Some(names) = obj.get("name").and_then(Value::as_array) {
        for name in names {
            let text = name.get("text").and_then(Value::as_str).map(str::to_string);
            let given: Vec<String> = name
                .get("given")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let family = name
                .get("family")
                .and_then(Value::as_str)
                .map(str::to_string);
            let use_ = name.get("use").and_then(Value::as_str).map(str::to_string);
            patient.name.push(HumanName {
                text,
                given,
                family,
                use_,
            });
        }
    }

    // Map telecom.
    if let Some(telecom) = obj.get("telecom").and_then(Value::as_array) {
        for tc in telecom {
            let system = tc.get("system").and_then(Value::as_str).map(str::to_string);
            let value = tc.get("value").and_then(Value::as_str).unwrap_or("");
            let use_ = tc.get("use").and_then(Value::as_str).map(str::to_string);
            patient.telecom.push(ContactPoint {
                system,
                value: value.to_string(),
                use_,
            });
        }
    }

    // Map gender.
    if let Some(gender) = obj.get("gender").and_then(Value::as_str) {
        patient.gender = match gender {
            "male" => Some(AdministrativeGender::Male),
            "female" => Some(AdministrativeGender::Female),
            "other" => Some(AdministrativeGender::Other),
            _ => Some(AdministrativeGender::Unknown),
        };
    }

    patient.birth_date = obj
        .get("birthDate")
        .and_then(Value::as_str)
        .map(str::to_string);

    // Map address.
    if let Some(addresses) = obj.get("address").and_then(Value::as_array) {
        for addr in addresses {
            let line: Vec<String> = addr
                .get("line")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let get = |key: &str| addr.get(key).and_then(Value::as_str).map(str::to_string);
            patient.address.push(Address {
                line,
                city: get("city"),
                district: get("district"),
                state: get("state"),
                postal_code: get("postalCode"),
                country: get("country"),
                use_: get("use"),
            });
        }
    }

    // Provenance: keep the original SmartCare id and migration timestamp.
    if !source_id.is_empty() {
        patient.extension.push(Extension {
            url: SMARTCARE_SOURCE_ID_EXTENSION.to_string(),
            value_string: Some(source_id),
            value_base64_binary: None,
        });
    }
    patient.extension.push(Extension {
        url: MIGRATED_FROM_SMARTCARE_EXTENSION.to_string(),
        value_string: Some(chrono::Utc::now().to_rfc3339()),
        value_base64_binary: None,
    });

    Ok(patient)
}

/// Add provenance extensions to a raw SmartCare resource (Encounter,
/// Observation, ...). The source `id` and references are left intact; the
/// pipeline rewrites references after patients have been created.
pub fn map_r4_resource(mut resource: Value, expected_type: &str) -> Result<Value, AdapterError> {
    let obj = resource
        .as_object_mut()
        .ok_or_else(|| AdapterError::Mapping("expected JSON object".to_string()))?;

    match obj.get("resourceType").and_then(Value::as_str) {
        Some(rt) if rt == expected_type => {}
        Some(other) => {
            return Err(AdapterError::Mapping(format!(
                "expected resourceType={expected_type}, got {other}"
            )));
        }
        None => {
            obj.insert(
                "resourceType".to_string(),
                Value::String(expected_type.to_string()),
            );
        }
    }

    let source_id = obj
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let extensions = obj
        .entry("extension")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(arr) = extensions.as_array_mut() {
        if !source_id.is_empty() {
            arr.push(json!({
                "url": SMARTCARE_SOURCE_ID_EXTENSION,
                "valueString": source_id,
            }));
        }
        arr.push(json!({
            "url": MIGRATED_FROM_SMARTCARE_EXTENSION,
            "valueString": chrono::Utc::now().to_rfc3339(),
        }));
    }

    Ok(resource)
}

fn normalize_identifier_system(system: Option<&str>) -> Option<&'static str> {
    let system = system?;
    let lowered = system.trim_end_matches('/').to_ascii_lowercase();
    if lowered.ends_with("/sid/smartcard") {
        Some(SMARTCARD_SYSTEM)
    } else if lowered.ends_with("/sid/nrc-zm") || lowered.ends_with("/sid/nrc") {
        Some(NRC_SYSTEM)
    } else if system == SMARTCARE_SMARTCARD_SYSTEM {
        Some(SMARTCARD_SYSTEM)
    } else if system == SMARTCARE_NRC_SYSTEM {
        Some(NRC_SYSTEM)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn smartcare_patient() -> Value {
        json!({
            "resourceType": "Patient",
            "id": "smartcare-7",
            "identifier": [
                {"system": "http://smartcare.org/sid/smartcard", "value": "SC-10000007"},
                {"system": "http://smartcare.org/sid/nrc-zm", "value": "100007/12/3"},
                {"system": "http://example.org/other", "value": "X-1"}
            ],
            "name": [{"text": "Banda, Chipo", "family": "Banda", "given": ["Chipo"]}],
            "gender": "female",
            "birthDate": "1990-04-12"
        })
    }

    #[test]
    fn normalizes_smartcare_identifiers_and_keeps_originals() {
        let patient = map_r4_to_patient(smartcare_patient()).expect("map");

        assert_eq!(patient.smartcard_no(), Some("SC-10000007"));
        assert_eq!(patient.nrc(), Some("100007/12/3"));
        // Originals are still present for provenance.
        assert!(patient
            .identifier
            .iter()
            .any(|i| i.system.as_deref() == Some(SMARTCARE_SMARTCARD_SYSTEM)));
        assert!(patient
            .identifier
            .iter()
            .any(|i| i.system.as_deref() == Some(SMARTCARE_NRC_SYSTEM)));
        // Unknown systems are preserved untouched.
        assert!(patient
            .identifier
            .iter()
            .any(|i| i.system.as_deref() == Some("http://example.org/other")));
    }

    #[test]
    fn preserves_source_id_in_extension() {
        let patient = map_r4_to_patient(smartcare_patient()).expect("map");
        let source = patient
            .extension
            .iter()
            .find(|e| e.url == SMARTCARE_SOURCE_ID_EXTENSION)
            .and_then(|e| e.value_string.as_deref());
        assert_eq!(source, Some("smartcare-7"));
    }

    #[test]
    fn does_not_duplicate_already_canonical_identifiers() {
        let value = json!({
            "resourceType": "Patient",
            "id": "p1",
            "identifier": [
                {"system": SMARTCARD_SYSTEM, "value": "SC-1"},
                {"system": "http://smartcare.org/sid/smartcard", "value": "SC-1"}
            ]
        });
        let patient = map_r4_to_patient(value).expect("map");
        let count = patient
            .identifier
            .iter()
            .filter(|i| i.system.as_deref() == Some(SMARTCARD_SYSTEM) && i.value == "SC-1")
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn clamps_page_size_to_a_sane_range() {
        let mk = |page_size| {
            SmartCareFhirAdapter::new(FhirAdapterConfig {
                base_url: "http://127.0.0.1:1/fhir".to_string(),
                bearer_token: String::new(),
                page_size,
            })
            .config()
            .page_size
        };
        assert_eq!(mk(0), 1);
        assert_eq!(mk(100), 100);
        assert_eq!(mk(10_000), 500);
    }

    #[test]
    fn maps_generic_resource_and_adds_source_id() {
        let value = json!({
            "resourceType": "Encounter",
            "id": "enc-1",
            "status": "finished",
            "subject": {"reference": "Patient/smartcare-7"}
        });
        let mapped = map_r4_resource(value, "Encounter").expect("map");
        assert_eq!(mapped["id"], "enc-1");
        assert_eq!(mapped["subject"]["reference"], "Patient/smartcare-7");
        let extensions = mapped["extension"].as_array().expect("extensions");
        assert!(extensions
            .iter()
            .any(|e| e["url"] == SMARTCARE_SOURCE_ID_EXTENSION && e["valueString"] == "enc-1"));
    }
}
