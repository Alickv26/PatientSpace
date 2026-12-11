//! Facility bootstrapping: keystore loading and peer-recipient configuration.
//!
//! These helpers keep `main.rs` small and make the critical "do not lose the
//! key" behaviour testable in isolation.

use std::path::Path;

use anyhow::{Context, bail};
use patientspace_shared::FacilityId;
use patientspace_sync::{EventLog, FacilityKeypair, FacilityPublicKeys, FacilityRecord};

/// Load the facility keypair from `path`, or generate and persist one on the
/// first boot.
///
/// When `passphrase` is `Some`, the keystore is encrypted with it (v2 format);
/// otherwise a plaintext v1 keystore is written with mode `0600`.
///
/// Safety rule: if the keystore is missing but the event log already contains
/// envelopes, we refuse to generate a new key. Generating one would silently
/// make every stored record undecryptable.
pub async fn load_or_create_keypair(
    path: &Path,
    log: &EventLog,
    passphrase: Option<&str>,
) -> anyhow::Result<FacilityKeypair> {
    if path.exists() {
        let json = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read facility keystore at {}", path.display()))?;
        let version = FacilityKeypair::keystore_version(&json)
            .with_context(|| format!("invalid facility keystore at {}", path.display()))?;
        let keypair = FacilityKeypair::from_keystore_json_with_passphrase(&json, passphrase)
            .with_context(|| format!("failed to load facility keystore at {}", path.display()))?;

        // Adopt encryption for an existing plaintext keystore. The rewrite is
        // atomic, so a failure leaves the v1 file intact.
        if let Some(passphrase) = passphrase {
            if version == 1 {
                match keypair.save_encrypted_to_path(path, passphrase) {
                    Ok(()) => tracing::warn!(
                        path = %path.display(),
                        "upgraded plaintext facility keystore to encrypted v2"
                    ),
                    Err(e) => tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "could not upgrade keystore to encrypted v2; continuing with the \
                         plaintext file"
                    ),
                }
            }
        }

        return Ok(keypair);
    }

    let existing = log.count().await.context("count envelopes in event log")?;
    if existing > 0 {
        bail!(
            "facility keystore missing at {} but the event log already contains {} \
             envelope(s). Refusing to generate a new key: previously stored records \
             would become unreadable. Restore the keystore from backup \
             (see docs/sync-protocol.md §5.6).",
            path.display(),
            existing
        );
    }

    let keypair = FacilityKeypair::generate();
    let save_result = match passphrase {
        Some(passphrase) => keypair.save_encrypted_to_path(path, passphrase),
        None => keypair.save_to_path(path),
    };
    save_result.with_context(|| {
        format!(
            "failed to write new facility keystore to {}",
            path.display()
        )
    })?;

    match passphrase {
        Some(_) => tracing::warn!(
            path = %path.display(),
            "generated a new encrypted facility keypair; back this file up together \
             with its passphrase. If either is lost, historical records cannot be decrypted"
        ),
        None => tracing::warn!(
            path = %path.display(),
            "generated a new UNENCRYPTED facility keypair (mode 0600); back this file \
             up. Set PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE to encrypt the keystore at rest"
        ),
    }

    Ok(keypair)
}

/// Load peer facility public keys from a recipients JSON file.
///
/// Records for the local facility are ignored (the local keypair is already
/// the primary recipient).
pub fn load_recipients(
    path: Option<&Path>,
    self_id: &FacilityId,
) -> anyhow::Result<Vec<(FacilityId, FacilityPublicKeys)>> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };

    let json = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read recipients file at {}", path.display()))?;
    let records: Vec<FacilityRecord> = serde_json::from_str(&json)
        .with_context(|| format!("failed to parse recipients JSON at {}", path.display()))?;

    let mut recipients = Vec::with_capacity(records.len());
    for record in records {
        if record.facility_id == self_id.as_str() {
            continue;
        }
        let keys = record.public_keys().with_context(|| {
            format!(
                "invalid public keys for facility {} in {}",
                record.facility_id,
                path.display()
            )
        })?;
        recipients.push((FacilityId::new(record.facility_id), keys));
    }

    Ok(recipients)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn creates_keypair_on_empty_log_and_reloads_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("facility.keystore");
        let log = EventLog::open_in_memory().await.unwrap();

        let first = load_or_create_keypair(&path, &log, None).await.unwrap();
        assert!(path.exists());

        let second = load_or_create_keypair(&path, &log, None).await.unwrap();
        assert_eq!(first.public_keys(), second.public_keys());
    }

    #[tokio::test]
    async fn encrypted_keystore_reloads_only_with_the_right_passphrase() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("facility.keystore");
        let log = EventLog::open_in_memory().await.unwrap();

        let first = load_or_create_keypair(&path, &log, Some("correct horse"))
            .await
            .unwrap();
        assert!(path.exists());

        // Same passphrase reloads the same keys.
        let second = load_or_create_keypair(&path, &log, Some("correct horse"))
            .await
            .unwrap();
        assert_eq!(first.public_keys(), second.public_keys());

        // A wrong passphrase must fail loudly.
        assert!(
            load_or_create_keypair(&path, &log, Some("wrong"))
                .await
                .is_err()
        );
        // And omitting it when the file is encrypted must also fail.
        assert!(load_or_create_keypair(&path, &log, None).await.is_err());
    }

    #[tokio::test]
    async fn setting_a_passphrase_upgrades_a_plaintext_keystore() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("facility.keystore");
        let log = EventLog::open_in_memory().await.unwrap();

        let plaintext = load_or_create_keypair(&path, &log, None).await.unwrap();
        assert_eq!(
            FacilityKeypair::keystore_version(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            1
        );

        // A passphrase on the next boot re-encrypts the same key material.
        let upgraded = load_or_create_keypair(&path, &log, Some("pw"))
            .await
            .unwrap();
        assert_eq!(plaintext.public_keys(), upgraded.public_keys());
        assert_eq!(
            FacilityKeypair::keystore_version(&std::fs::read_to_string(&path).unwrap()).unwrap(),
            2
        );

        // The file now requires the passphrase, and still decrypts to the same keys.
        assert!(load_or_create_keypair(&path, &log, None).await.is_err());
        let reloaded = load_or_create_keypair(&path, &log, Some("pw"))
            .await
            .unwrap();
        assert_eq!(plaintext.public_keys(), reloaded.public_keys());
    }

    #[tokio::test]
    async fn refuses_to_replace_key_when_log_has_data() {
        use patientspace_shared::{ClinicianId, ResourceId, ResourceKind, VersionId};
        use patientspace_sync::{EnvelopeBuilder, VectorClock};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.keystore");
        let log = EventLog::open_in_memory().await.unwrap();

        let kp = FacilityKeypair::generate();
        let fid = FacilityId::new("F-TEST");
        let pub_keys = kp.public_keys();
        let envelope = EnvelopeBuilder {
            version_id: VersionId::new(),
            resource_id: ResourceId::new(),
            resource_type: "Patient".to_string(),
            vector_clock: VectorClock::from_facility(&fid, 1),
            parent_version_ids: vec![],
            author_facility_id: fid.clone(),
            author_clinician_id: ClinicianId::new(),
            created_at_unix_ms: 1,
            kind: ResourceKind::Clinical,
            plaintext: b"{}".to_vec(),
        }
        .seal(&kp, &[(&fid, &pub_keys)])
        .unwrap();
        log.ingest(&envelope).await.unwrap();

        let result = load_or_create_keypair(&path, &log, None).await;
        let err = match result {
            Ok(_) => panic!("must refuse to replace a key when the log has data"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("Refusing to generate a new key"));
    }

    #[test]
    fn load_recipients_skips_self() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recipients.json");

        let a = FacilityKeypair::generate();
        let b = FacilityKeypair::generate();
        let records = vec![
            FacilityRecord::from_keys("F-SELF", &a.public_keys()),
            FacilityRecord::from_keys("F-PEER", &b.public_keys()),
        ];
        std::fs::write(&path, serde_json::to_string(&records).unwrap()).unwrap();

        let self_id = FacilityId::new("F-SELF");
        let recipients = load_recipients(Some(&path), &self_id).unwrap();
        assert_eq!(recipients.len(), 1);
        assert_eq!(recipients[0].0.as_str(), "F-PEER");
        assert_eq!(recipients[0].1, b.public_keys());
    }
}
