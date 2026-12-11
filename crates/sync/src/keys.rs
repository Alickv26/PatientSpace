//! Facility keypairs: Ed25519 (signing) + X25519 (encryption).
//!
//! Each facility generates a keypair at first boot. The signing key signs every
//! PSEP envelope; the encryption key is used for sealed-box encryption of
//! envelope payloads (see `docs/sync-protocol.md` §5).
//!
//! # Persistence
//!
//! The keypair is persisted to a JSON keystore so that restarting the facility
//! binary does not lose access to previously ingested events. Losing the
//! keystore means losing the ability to decrypt historical events (§5.6).

use std::fs;
use std::io::Write;
use std::path::Path;

use base64::Engine as _;
use ed25519_dalek::{SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519Secret};

/// Errors that can arise while loading, saving, or parsing facility keys.
#[derive(Debug, Error)]
pub enum KeyError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("keystore JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("base64 decode error: {0}")]
    Base64(String),

    #[error("invalid key length: expected {expected} bytes, got {actual}")]
    BadLength { expected: usize, actual: usize },

    #[error("invalid ed25519 key: {0}")]
    InvalidEd25519(String),

    #[error("unsupported keystore version: {0}")]
    UnsupportedVersion(u8),
}

/// A facility's complete keypair — signing + encryption.
///
/// The signing keypair is Ed25519; the encryption keypair is X25519.
/// Both are generated from independent random sources at first boot.
///
/// Store this securely: OS keychain, TPM, or an encrypted keystore on disk.
/// If lost, the facility cannot decrypt its own historical events (see §5.6).
pub struct FacilityKeypair {
    pub signing: SigningKey,
    pub encryption_secret: X25519Secret,
}

impl FacilityKeypair {
    /// Generate a fresh keypair using the OS CSPRNG.
    pub fn generate() -> Self {
        let mut rng = rand::rng();
        let signing = SigningKey::generate(&mut rng);
        let encryption_secret = X25519Secret::random_from_rng(&mut rng);
        Self {
            signing,
            encryption_secret,
        }
    }

    /// Reconstruct a keypair from raw secret bytes.
    pub fn from_raw_bytes(signing: &[u8; 32], encryption: &[u8; 32]) -> Self {
        Self {
            signing: SigningKey::from_bytes(signing),
            encryption_secret: X25519Secret::from(*encryption),
        }
    }

    /// Raw secret bytes: Ed25519 secret (32) followed by X25519 secret (32).
    pub fn to_raw_bytes(&self) -> [u8; 64] {
        let mut out = [0u8; 64];
        out[..32].copy_from_slice(&self.signing.to_bytes());
        out[32..].copy_from_slice(&self.encryption_secret.to_bytes());
        out
    }

    /// Serialize the keypair to the JSON keystore format (version 1).
    pub fn to_keystore_json(&self) -> Result<String, KeyError> {
        let raw = self.to_raw_bytes();
        let engine = base64::engine::general_purpose::STANDARD;
        let file = KeypairFileV1 {
            version: 1,
            signing_key: engine.encode(&raw[..32]),
            encryption_secret: engine.encode(&raw[32..]),
        };
        Ok(serde_json::to_string_pretty(&file)?)
    }

    /// Parse a keypair from the JSON keystore format.
    pub fn from_keystore_json(json: &str) -> Result<Self, KeyError> {
        let file: KeypairFileV1 = serde_json::from_str(json)?;
        if file.version != 1 {
            return Err(KeyError::UnsupportedVersion(file.version));
        }
        let engine = base64::engine::general_purpose::STANDARD;
        let signing = engine
            .decode(file.signing_key.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;
        let encryption = engine
            .decode(file.encryption_secret.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;

        let signing: [u8; 32] = signing
            .try_into()
            .map_err(|v: Vec<u8>| KeyError::BadLength {
                expected: 32,
                actual: v.len(),
            })?;
        let encryption: [u8; 32] =
            encryption
                .try_into()
                .map_err(|v: Vec<u8>| KeyError::BadLength {
                    expected: 32,
                    actual: v.len(),
                })?;

        Ok(Self::from_raw_bytes(&signing, &encryption))
    }

    /// Load a keypair from a keystore file.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, KeyError> {
        let json = fs::read_to_string(path)?;
        Self::from_keystore_json(&json)
    }

    /// Atomically write the keypair to a keystore file.
    ///
    /// On Unix the file is created with mode `0600`. The write goes to a
    /// temporary sibling first and is then renamed into place so a crash
    /// cannot leave a half-written keystore.
    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<(), KeyError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let json = self.to_keystore_json()?;
        let tmp = path.with_extension("keystore.tmp");

        {
            let mut file = fs::File::create(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(json.as_bytes())?;
            file.sync_all()?;
        }

        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// The public counterpart of this keypair — safe to share with the hub
    /// and other facilities.
    pub fn public_keys(&self) -> FacilityPublicKeys {
        FacilityPublicKeys {
            verifying: self.signing.verifying_key(),
            encryption: X25519PublicKey::from(&self.encryption_secret),
        }
    }

    /// Convenience: the X25519 public key (32 bytes).
    pub fn encryption_public(&self) -> X25519PublicKey {
        X25519PublicKey::from(&self.encryption_secret)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct KeypairFileV1 {
    version: u8,
    signing_key: String,
    encryption_secret: String,
}

/// A facility's public keys — the shareable counterpart to `FacilityKeypair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FacilityPublicKeys {
    /// Ed25519 verifying key (32 bytes) — used to verify envelope signatures.
    pub verifying: VerifyingKey,

    /// X25519 public key (32 bytes) — used by other facilities to encrypt
    /// sealed-box payloads to us.
    pub encryption: X25519PublicKey,
}

impl FacilityPublicKeys {
    /// Parse public keys from base64-encoded raw key bytes.
    pub fn from_base64(verifying: &str, encryption: &str) -> Result<Self, KeyError> {
        let engine = base64::engine::general_purpose::STANDARD;
        let verifying = engine
            .decode(verifying.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;
        let encryption = engine
            .decode(encryption.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;

        let verifying: [u8; 32] =
            verifying
                .try_into()
                .map_err(|v: Vec<u8>| KeyError::BadLength {
                    expected: 32,
                    actual: v.len(),
                })?;
        let encryption: [u8; 32] =
            encryption
                .try_into()
                .map_err(|v: Vec<u8>| KeyError::BadLength {
                    expected: 32,
                    actual: v.len(),
                })?;

        let verifying = VerifyingKey::from_bytes(&verifying)
            .map_err(|e| KeyError::InvalidEd25519(e.to_string()))?;

        Ok(Self {
            verifying,
            encryption: X25519PublicKey::from(encryption),
        })
    }

    /// Base64-encode the verifying key.
    pub fn verifying_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.verifying.to_bytes())
    }

    /// Base64-encode the encryption key.
    pub fn encryption_base64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.encryption.to_bytes())
    }
}

/// A facility's public keys as stored in a registry/recipients JSON file.
///
/// Shared format used by the hub registry file and the core recipients file:
///
/// ```json
/// [
///   {
///     "facility_id": "F-AAAA1111",
///     "verifying_key": "<base64, 32 bytes>",
///     "encryption_key": "<base64, 32 bytes>"
///   }
/// ]
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FacilityRecord {
    pub facility_id: String,
    pub verifying_key: String,
    pub encryption_key: String,
}

impl FacilityRecord {
    /// Parse this record's public keys.
    pub fn public_keys(&self) -> Result<FacilityPublicKeys, KeyError> {
        FacilityPublicKeys::from_base64(&self.verifying_key, &self.encryption_key)
    }

    /// Build a record from a facility id and its public keys.
    pub fn from_keys(facility_id: impl Into<String>, keys: &FacilityPublicKeys) -> Self {
        Self {
            facility_id: facility_id.into(),
            verifying_key: keys.verifying_base64(),
            encryption_key: keys.encryption_base64(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keypair_is_unique() {
        let a = FacilityKeypair::generate();
        let b = FacilityKeypair::generate();
        assert_ne!(a.public_keys().verifying, b.public_keys().verifying);
        assert_ne!(a.public_keys().encryption, b.public_keys().encryption);
    }

    #[test]
    fn public_keys_are_consistent_with_secret() {
        let kp = FacilityKeypair::generate();
        let pub_keys = kp.public_keys();
        let rederived = X25519PublicKey::from(&kp.encryption_secret);
        assert_eq!(pub_keys.encryption, rederived);
    }

    #[test]
    fn keystore_json_round_trips() {
        let kp = FacilityKeypair::generate();
        let before = kp.public_keys();
        let json = kp.to_keystore_json().expect("serialize");
        let restored = FacilityKeypair::from_keystore_json(&json).expect("deserialize");
        assert_eq!(before, restored.public_keys());
        assert_eq!(kp.to_raw_bytes(), restored.to_raw_bytes());
    }

    #[test]
    fn keystore_file_round_trips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("facility.keystore");
        let kp = FacilityKeypair::generate();
        kp.save_to_path(&path).expect("save");
        assert!(path.exists());
        let restored = FacilityKeypair::load_from_path(&path).expect("load");
        assert_eq!(kp.public_keys(), restored.public_keys());
    }

    #[test]
    fn rejects_unsupported_keystore_version() {
        let json = r#"{"version":99,"signing_key":"","encryption_secret":""}"#;
        assert!(matches!(
            FacilityKeypair::from_keystore_json(json),
            Err(KeyError::UnsupportedVersion(99))
        ));
    }

    #[test]
    fn public_keys_base64_round_trips() {
        let kp = FacilityKeypair::generate();
        let keys = kp.public_keys();
        let restored =
            FacilityPublicKeys::from_base64(&keys.verifying_base64(), &keys.encryption_base64())
                .expect("parse");
        assert_eq!(keys, restored);
    }

    #[test]
    fn facility_record_round_trips() {
        let kp = FacilityKeypair::generate();
        let keys = kp.public_keys();
        let record = FacilityRecord::from_keys("F-TEST", &keys);
        let json = serde_json::to_string(&record).expect("serialize");
        let parsed: FacilityRecord = serde_json::from_str(&json).expect("parse");
        assert_eq!(parsed.facility_id, "F-TEST");
        assert_eq!(parsed.public_keys().expect("keys"), keys);
    }
}
