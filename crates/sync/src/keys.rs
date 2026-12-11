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
//!
//! Two formats are supported:
//!
//! - **v1 (plaintext):** the raw secret bytes, base64-encoded. Written with
//!   mode `0600`. Kept for backward compatibility.
//! - **v2 (encrypted):** the raw secret bytes encrypted with AES-256-GCM under
//!   an Argon2id-derived key. Selected automatically when a passphrase is
//!   supplied (`PATIENTSPACE_KEYSTORE_PASSPHRASE` / `..._FILE`).

use std::fs;
use std::io::Write;
use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::Rng;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519Secret};

/// Argon2id parameters used when writing a v2 keystore.
///
/// These are the OWASP-recommended baseline (19 MiB, 2 iterations, 1 lane).
/// They are stored in the file so future changes remain decryptable.
const ARGON2_M_COST: u32 = 19_456;
const ARGON2_T_COST: u32 = 2;
const ARGON2_P_COST: u32 = 1;
const KDF_ARGON2ID: &str = "argon2id";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const RAW_SECRET_LEN: usize = 64;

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

    #[error("unsupported keystore KDF: {0}")]
    UnsupportedKdf(String),

    #[error(
        "keystore is encrypted; a passphrase is required \
         (set PATIENTSPACE_KEYSTORE_PASSPHRASE or PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE)"
    )]
    PassphraseRequired,

    #[error("keystore decryption failed (wrong passphrase or corrupted file)")]
    DecryptionFailed,

    #[error("keystore crypto error: {0}")]
    Crypto(String),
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
        let mut out = [0u8; RAW_SECRET_LEN];
        out[..32].copy_from_slice(&self.signing.to_bytes());
        out[32..].copy_from_slice(&self.encryption_secret.to_bytes());
        out
    }

    /// Serialize the keypair to the **plaintext** v1 keystore format.
    ///
    /// Prefer [`Self::to_encrypted_keystore_json`] unless a passphrase is
    /// unavailable.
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

    /// Serialize the keypair encrypted with `passphrase` (v2 format).
    pub fn to_encrypted_keystore_json(&self, passphrase: &str) -> Result<String, KeyError> {
        let engine = base64::engine::general_purpose::STANDARD;

        let mut salt = [0u8; SALT_LEN];
        rand::rng().fill_bytes(&mut salt);
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::rng().fill_bytes(&mut nonce_bytes);

        let key = SecretKeyBytes::derive(passphrase, &salt)?;
        let cipher =
            Aes256Gcm::new_from_slice(&key.0).map_err(|e| KeyError::Crypto(e.to_string()))?;

        let mut raw = self.to_raw_bytes();
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), raw.as_ref())
            .map_err(|_| KeyError::Crypto("AES-GCM encryption failed".to_string()))?;
        raw.fill(0);

        let file = KeypairFileV2 {
            version: 2,
            kdf: KDF_ARGON2ID.to_string(),
            m_cost: ARGON2_M_COST,
            t_cost: ARGON2_T_COST,
            p_cost: ARGON2_P_COST,
            salt: engine.encode(salt),
            nonce: engine.encode(nonce_bytes),
            ciphertext: engine.encode(ciphertext),
        };
        Ok(serde_json::to_string_pretty(&file)?)
    }

    /// Parse a keypair from the JSON keystore format (v1 only).
    pub fn from_keystore_json(json: &str) -> Result<Self, KeyError> {
        Self::from_keystore_json_with_passphrase(json, None)
    }

    /// Read only the `version` field of a keystore JSON document.
    ///
    /// Used by the bootstrapper to decide whether a keystore needs upgrading
    /// to the encrypted v2 format.
    pub fn keystore_version(json: &str) -> Result<u8, KeyError> {
        let peek: VersionPeek = serde_json::from_str(json)?;
        Ok(peek.version)
    }

    /// Parse a keypair from either v1 (plaintext) or v2 (encrypted) JSON.
    ///
    /// A passphrase is required for v2 and ignored for v1.
    pub fn from_keystore_json_with_passphrase(
        json: &str,
        passphrase: Option<&str>,
    ) -> Result<Self, KeyError> {
        let peek: VersionPeek = serde_json::from_str(json)?;
        match peek.version {
            1 => Self::from_v1_json(json),
            2 => Self::from_v2_json(json, passphrase),
            other => Err(KeyError::UnsupportedVersion(other)),
        }
    }

    fn from_v1_json(json: &str) -> Result<Self, KeyError> {
        let file: KeypairFileV1 = serde_json::from_str(json)?;
        let engine = base64::engine::general_purpose::STANDARD;

        let signing = engine
            .decode(file.signing_key.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;
        let encryption = engine
            .decode(file.encryption_secret.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;

        let signing = decode_fixed::<32>(signing)?;
        let encryption = decode_fixed::<32>(encryption)?;

        Ok(Self::from_raw_bytes(&signing, &encryption))
    }

    fn from_v2_json(json: &str, passphrase: Option<&str>) -> Result<Self, KeyError> {
        let file: KeypairFileV2 = serde_json::from_str(json)?;
        if file.kdf != KDF_ARGON2ID {
            return Err(KeyError::UnsupportedKdf(file.kdf));
        }
        let passphrase = passphrase.ok_or(KeyError::PassphraseRequired)?;

        let engine = base64::engine::general_purpose::STANDARD;
        let salt = engine
            .decode(file.salt.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;
        let nonce = engine
            .decode(file.nonce.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;
        let ciphertext = engine
            .decode(file.ciphertext.as_bytes())
            .map_err(|e| KeyError::Base64(e.to_string()))?;

        if salt.len() < 8 {
            return Err(KeyError::BadLength {
                expected: 8,
                actual: salt.len(),
            });
        }
        let nonce: [u8; NONCE_LEN] =
            nonce.try_into().map_err(|v: Vec<u8>| KeyError::BadLength {
                expected: NONCE_LEN,
                actual: v.len(),
            })?;

        let key = SecretKeyBytes::derive_with_params(
            passphrase,
            &salt,
            file.m_cost,
            file.t_cost,
            file.p_cost,
        )?;
        let cipher =
            Aes256Gcm::new_from_slice(&key.0).map_err(|e| KeyError::Crypto(e.to_string()))?;

        let mut plaintext = cipher
            .decrypt(Nonce::from_slice(&nonce), ciphertext.as_ref())
            .map_err(|_| KeyError::DecryptionFailed)?;

        let raw: [u8; RAW_SECRET_LEN] =
            plaintext
                .as_slice()
                .try_into()
                .map_err(|_| KeyError::BadLength {
                    expected: RAW_SECRET_LEN,
                    actual: plaintext.len(),
                })?;
        plaintext.fill(0);

        let signing: [u8; 32] = raw[..32].try_into().expect("32-byte slice");
        let encryption: [u8; 32] = raw[32..].try_into().expect("32-byte slice");
        Ok(Self::from_raw_bytes(&signing, &encryption))
    }

    /// Load a keypair from a plaintext or encrypted keystore file.
    pub fn load_from_path(path: impl AsRef<Path>) -> Result<Self, KeyError> {
        Self::load_from_path_with_passphrase(path, None)
    }

    /// Load a keypair from a keystore file, decrypting it if necessary.
    pub fn load_from_path_with_passphrase(
        path: impl AsRef<Path>,
        passphrase: Option<&str>,
    ) -> Result<Self, KeyError> {
        let json = fs::read_to_string(path)?;
        Self::from_keystore_json_with_passphrase(&json, passphrase)
    }

    /// Atomically write a plaintext v1 keystore with mode `0600`.
    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<(), KeyError> {
        let json = self.to_keystore_json()?;
        write_atomically(path.as_ref(), &json)
    }

    /// Atomically write an encrypted v2 keystore with mode `0600`.
    pub fn save_encrypted_to_path(
        &self,
        path: impl AsRef<Path>,
        passphrase: &str,
    ) -> Result<(), KeyError> {
        let json = self.to_encrypted_keystore_json(passphrase)?;
        write_atomically(path.as_ref(), &json)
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

/// Write `json` to `path` via a temp sibling + rename, with mode `0600`.
fn write_atomically(path: &Path, json: &str) -> Result<(), KeyError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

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

fn decode_fixed<const N: usize>(bytes: Vec<u8>) -> Result<[u8; N], KeyError> {
    bytes.try_into().map_err(|v: Vec<u8>| KeyError::BadLength {
        expected: N,
        actual: v.len(),
    })
}

/// A 32-byte derived key that is zeroed on drop.
struct SecretKeyBytes([u8; 32]);

impl SecretKeyBytes {
    fn derive(passphrase: &str, salt: &[u8]) -> Result<Self, KeyError> {
        Self::derive_with_params(
            passphrase,
            salt,
            ARGON2_M_COST,
            ARGON2_T_COST,
            ARGON2_P_COST,
        )
    }

    fn derive_with_params(
        passphrase: &str,
        salt: &[u8],
        m_cost: u32,
        t_cost: u32,
        p_cost: u32,
    ) -> Result<Self, KeyError> {
        // Bound the parameters so a corrupted/hostile keystore cannot request
        // gigabytes of memory or an absurd CPU cost.
        if !(8_000..=1_048_576).contains(&m_cost)
            || !(1..=16).contains(&t_cost)
            || !(1..=8).contains(&p_cost)
        {
            return Err(KeyError::Crypto(
                "argon2 parameters out of accepted range".to_string(),
            ));
        }

        let params = Params::new(m_cost, t_cost, p_cost, Some(32))
            .map_err(|e| KeyError::Crypto(e.to_string()))?;
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

        let mut key = [0u8; 32];
        argon2
            .hash_password_into(passphrase.as_bytes(), salt, &mut key)
            .map_err(|e| KeyError::Crypto(e.to_string()))?;
        Ok(Self(key))
    }
}

impl Drop for SecretKeyBytes {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

#[derive(Debug, Deserialize)]
struct VersionPeek {
    version: u8,
}

#[derive(Debug, Serialize, Deserialize)]
struct KeypairFileV1 {
    version: u8,
    signing_key: String,
    encryption_secret: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct KeypairFileV2 {
    version: u8,
    kdf: String,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    salt: String,
    nonce: String,
    ciphertext: String,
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

        let verifying = decode_fixed::<32>(verifying)?;
        let encryption = decode_fixed::<32>(encryption)?;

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
    fn encrypted_keystore_round_trips() {
        let kp = FacilityKeypair::generate();
        let json = kp
            .to_encrypted_keystore_json("correct horse battery staple")
            .expect("encrypt");
        assert!(json.contains("\"version\": 2"));
        // The raw secret must not be recoverable from the file text.
        let raw_b64 = base64::engine::general_purpose::STANDARD.encode(kp.to_raw_bytes());
        assert!(!json.contains(&raw_b64));

        let restored = FacilityKeypair::from_keystore_json_with_passphrase(
            &json,
            Some("correct horse battery staple"),
        )
        .expect("decrypt");
        assert_eq!(kp.public_keys(), restored.public_keys());
    }

    #[test]
    fn encrypted_keystore_requires_passphrase() {
        let kp = FacilityKeypair::generate();
        let json = kp.to_encrypted_keystore_json("secret").expect("encrypt");
        assert!(matches!(
            FacilityKeypair::from_keystore_json(&json),
            Err(KeyError::PassphraseRequired)
        ));
    }

    #[test]
    fn encrypted_keystore_rejects_wrong_passphrase() {
        let kp = FacilityKeypair::generate();
        let json = kp.to_encrypted_keystore_json("right").expect("encrypt");
        assert!(matches!(
            FacilityKeypair::from_keystore_json_with_passphrase(&json, Some("wrong")),
            Err(KeyError::DecryptionFailed)
        ));
    }

    #[test]
    fn v1_keystore_still_loads_when_passphrase_supplied() {
        let kp = FacilityKeypair::generate();
        let json = kp.to_keystore_json().expect("serialize");
        let restored = FacilityKeypair::from_keystore_json_with_passphrase(&json, Some("ignored"))
            .expect("load");
        assert_eq!(kp.public_keys(), restored.public_keys());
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
    fn encrypted_keystore_file_round_trips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("facility.keystore");
        let kp = FacilityKeypair::generate();
        kp.save_encrypted_to_path(&path, "hunter2").expect("save");
        let restored =
            FacilityKeypair::load_from_path_with_passphrase(&path, Some("hunter2")).expect("load");
        assert_eq!(kp.public_keys(), restored.public_keys());
        assert!(matches!(
            FacilityKeypair::load_from_path(&path),
            Err(KeyError::PassphraseRequired)
        ));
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
