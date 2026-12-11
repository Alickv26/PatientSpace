//! Migration validation + import reports.
//!
//! The old report conflated failures with "duplicates resolved" and therefore
//! always reported `Pass`. This module models the four numbers that actually
//! matter per resource type:
//!
//! - `source_count`    — records found in SmartCare
//! - `imported_count`  — records newly written to PatientSpace
//! - `duplicate_count` — records already present in PatientSpace (idempotent)
//! - `failed_count`    — records that could not be imported
//!
//! `missing = source - imported - duplicates`. A run fails if anything is
//! missing or any write failed; it only warns when all shortfalls are
//! explained by resolved duplicates.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValidationStatus {
    Pass,
    Warn,
    Fail,
}

/// Per-resource-type counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceValidation {
    pub resource_type: String,
    pub source_count: u32,
    pub imported_count: u32,
    pub duplicate_count: u32,
    pub failed_count: u32,
    pub missing: u32,
}

impl ResourceValidation {
    pub fn new(
        resource_type: impl Into<String>,
        source_count: u32,
        imported_count: u32,
        duplicate_count: u32,
        failed_count: u32,
    ) -> Self {
        let missing = source_count.saturating_sub(imported_count + duplicate_count);
        Self {
            resource_type: resource_type.into(),
            source_count,
            imported_count,
            duplicate_count,
            failed_count,
            missing,
        }
    }

    fn is_failure(&self) -> bool {
        self.failed_count > 0 || self.missing > 0
    }

    fn has_duplicates(&self) -> bool {
        self.duplicate_count > 0
    }
}

/// One failed record. Kept structured so the UI can show which source record
/// failed and why.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportError {
    pub resource_type: String,
    pub source_id: String,
    pub message: String,
}

/// Final report for a completed (or failed) import run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub status: ValidationStatus,
    pub resources: Vec<ResourceValidation>,
    pub errors: Vec<ImportError>,
    pub details: Vec<String>,
    pub started_at_unix_ms: u64,
    pub finished_at_unix_ms: u64,
}

impl ValidationReport {
    /// Build a single-resource report (used by the CLI `validate` command and
    /// by tests).
    pub fn new(
        resource_type: impl Into<String>,
        source_count: u32,
        imported_count: u32,
        duplicate_count: u32,
        failed_count: u32,
    ) -> Self {
        Self::from_resources(
            vec![ResourceValidation::new(
                resource_type,
                source_count,
                imported_count,
                duplicate_count,
                failed_count,
            )],
            Vec::new(),
            0,
            0,
        )
    }

    /// Build a report from per-resource counters and collected errors.
    pub fn from_resources(
        resources: Vec<ResourceValidation>,
        errors: Vec<ImportError>,
        started_at_unix_ms: u64,
        finished_at_unix_ms: u64,
    ) -> Self {
        let mut status = ValidationStatus::Pass;
        let mut details = Vec::new();

        for r in &resources {
            if r.is_failure() {
                status = ValidationStatus::Fail;
                details.push(format!(
                    "FAIL: {} — source {}, imported {}, duplicates {}, failed {}, missing {}",
                    r.resource_type,
                    r.source_count,
                    r.imported_count,
                    r.duplicate_count,
                    r.failed_count,
                    r.missing
                ));
            } else if r.has_duplicates() {
                if status == ValidationStatus::Pass {
                    status = ValidationStatus::Warn;
                }
                details.push(format!(
                    "WARN: {} — {} duplicate(s) resolved idempotently",
                    r.resource_type, r.duplicate_count
                ));
            } else {
                details.push(format!(
                    "PASS: {} — all {} record(s) migrated",
                    r.resource_type, r.source_count
                ));
            }
        }

        if !errors.is_empty() {
            status = ValidationStatus::Fail;
            details.push(format!(
                "FAIL: {} record(s) could not be imported",
                errors.len()
            ));
        }

        Self {
            status,
            resources,
            errors,
            details,
            started_at_unix_ms,
            finished_at_unix_ms,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn resource(&self, resource_type: &str) -> Option<&ResourceValidation> {
        self.resources
            .iter()
            .find(|r| r.resource_type == resource_type)
    }
}

/// Result of a dry run: counts per resource type + a few sample ids for the
/// UI preview. No data is written.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DryRunReport {
    pub resources: Vec<DryRunResource>,
    pub total: u32,
    pub errors: Vec<ImportError>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DryRunResource {
    pub resource_type: String,
    pub count: u32,
    /// Up to five source ids, for UI previews and diagnostics.
    pub sample_ids: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pass_when_counts_match() {
        let report = ValidationReport::new("Patient", 100, 100, 0, 0);
        assert_eq!(report.status, ValidationStatus::Pass);
        assert_eq!(report.resource("Patient").unwrap().missing, 0);
        assert!(report.errors.is_empty());
    }

    #[test]
    fn warn_when_duplicates_resolved() {
        let report = ValidationReport::new("Patient", 100, 98, 2, 0);
        assert_eq!(report.status, ValidationStatus::Warn);
        assert_eq!(report.resource("Patient").unwrap().duplicate_count, 2);
    }

    #[test]
    fn fail_when_patients_missing() {
        let report = ValidationReport::new("Patient", 100, 95, 0, 0);
        assert_eq!(report.status, ValidationStatus::Fail);
        assert_eq!(report.resource("Patient").unwrap().missing, 5);
    }

    #[test]
    fn fail_when_any_insert_failed_even_if_counts_look_balanced() {
        // 95 imported + 5 failed = 100 source records, but 5 failures must
        // still be a Fail — this is the bug the old report had, where the
        // failure count was passed in as "duplicates resolved".
        let report = ValidationReport::new("Patient", 100, 95, 0, 5);
        assert_eq!(report.status, ValidationStatus::Fail);
        let patient = report.resource("Patient").unwrap();
        assert_eq!(patient.failed_count, 5);
        assert_eq!(patient.missing, 5);
    }

    #[test]
    fn fail_if_error_list_is_non_empty() {
        let report = ValidationReport::from_resources(
            vec![ResourceValidation::new("Patient", 1, 1, 0, 0)],
            vec![ImportError {
                resource_type: "Observation".to_string(),
                source_id: "obs-1".to_string(),
                message: "boom".to_string(),
            }],
            0,
            0,
        );
        assert_eq!(report.status, ValidationStatus::Fail);
    }

    #[test]
    fn per_resource_status_is_worst_case() {
        let report = ValidationReport::from_resources(
            vec![
                ResourceValidation::new("Patient", 10, 9, 1, 0),
                ResourceValidation::new("Encounter", 20, 19, 0, 1),
            ],
            Vec::new(),
            0,
            0,
        );
        assert_eq!(report.status, ValidationStatus::Fail);
        assert!(report.details.iter().any(|d| d.contains("FAIL: Encounter")));
    }
}
