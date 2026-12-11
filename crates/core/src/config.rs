use std::path::PathBuf;

use anyhow::{bail, Context};
use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    pub facility_id: String,
    pub bind: String,
    pub database_url: String,
    pub hub_url: String,
    /// Where the facility keypair is persisted. Defaults to a sibling of the
    /// SQLite database file.
    pub keystore_path: PathBuf,
    /// Optional path to a JSON file listing peer facilities' public keys.
    /// Used to seal envelopes so peers can decrypt them.
    pub recipients_path: Option<PathBuf>,
    /// Whether to start the background PSEP sync agent.
    pub sync_enabled: bool,
    /// Optional admin bearer token guarding the import API. When unset,
    /// import endpoints are allowed only on a loopback bind.
    pub admin_token: Option<String>,
}

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        // Try PATIENTSPACE_ env vars first, then fall back to defaults.
        let facility_id =
            std::env::var("PATIENTSPACE_FACILITY_ID").unwrap_or_else(|_| "F-UNKNOWN".to_string());
        let bind =
            std::env::var("PATIENTSPACE_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
        let database_url = std::env::var("PATIENTSPACE_DATABASE_URL")
            .unwrap_or_else(|_| "sqlite:patientspace.db?mode=rwc".to_string());
        let hub_url = std::env::var("PATIENTSPACE_HUB_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8081".to_string());

        let keystore_path = match std::env::var_os("PATIENTSPACE_KEYSTORE_PATH") {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            _ => default_keystore_path(&database_url),
        };

        let recipients_path = std::env::var_os("PATIENTSPACE_RECIPIENTS")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);

        let sync_enabled = env_bool("PATIENTSPACE_SYNC_ENABLED", true);
        let admin_token = std::env::var("PATIENTSPACE_ADMIN_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty());

        Ok(Self {
            facility_id,
            bind,
            database_url,
            hub_url,
            keystore_path,
            recipients_path,
            sync_enabled,
            admin_token,
        })
    }

    /// True when the configured bind address only accepts loopback clients.
    ///
    /// Import endpoints are admin-only. Without a token we allow them only on
    /// a loopback bind so a default dev install works but a network-exposed
    /// core does not silently gain an unauthenticated write endpoint.
    pub fn bind_is_loopback(&self) -> bool {
        let host = self.bind_host();
        match host.as_str() {
            "localhost" => true,
            other => other
                .parse::<std::net::IpAddr>()
                .map(|ip| ip.is_loopback())
                .unwrap_or(false),
        }
    }

    /// Base URL the import pipeline should use to call this same core.
    ///
    /// Wildcard binds (`0.0.0.0`, `::`) are reached via loopback.
    pub fn self_base_url(&self) -> Option<String> {
        let port = self.bind_port()?;
        let host = match self.bind_host().as_str() {
            "0.0.0.0" | "::" | "[::]" => "127.0.0.1".to_string(),
            other => other.to_string(),
        };
        Some(format!("http://{host}:{port}"))
    }

    fn bind_host(&self) -> String {
        if let Some(rest) = self.bind.strip_prefix('[') {
            // IPv6: [::1]:8080
            return rest.split(']').next().unwrap_or(rest).to_string();
        }
        self.bind
            .rsplit_once(':')
            .map(|(host, _)| host)
            .unwrap_or(&self.bind)
            .to_string()
    }

    fn bind_port(&self) -> Option<u16> {
        self.bind.rsplit_once(':')?.1.parse().ok()
    }
}

/// Derive a default keystore path from a SQLite URL.
///
/// `sqlite:patientspace.db?mode=rwc` → `patientspace.keystore`
/// `sqlite:///data/patientspace.db?mode=rwc` → `/data/patientspace.keystore`
/// In-memory databases fall back to `patientspace.keystore` in the CWD.
fn default_keystore_path(database_url: &str) -> PathBuf {
    let raw = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))
        .unwrap_or(database_url);
    let raw = raw.split('?').next().unwrap_or(raw);

    if raw.is_empty() || raw == ":memory:" || raw.contains("mode=memory") {
        return PathBuf::from("patientspace.keystore");
    }

    let path = PathBuf::from(raw);
    if path.extension().is_some() {
        path.with_extension("keystore")
    } else {
        path.join("patientspace.keystore")
    }
}

/// Read the keystore passphrase from the environment.
///
/// `PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE` (preferred) takes precedence over
/// `PATIENTSPACE_KEYSTORE_PASSPHRASE`. The value is not stored in [`Config`]
/// so it is not accidentally logged.
pub fn keystore_passphrase() -> anyhow::Result<Option<String>> {
    if let Some(path) = std::env::var_os("PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE") {
        if !path.is_empty() {
            let path = PathBuf::from(path);
            let value = std::fs::read_to_string(&path).with_context(|| {
                format!(
                    "read PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE {}",
                    path.display()
                )
            })?;
            let value = value.trim_end_matches(['\r', '\n']).to_string();
            if value.is_empty() {
                bail!(
                    "PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE {} is empty",
                    path.display()
                );
            }
            return Ok(Some(value));
        }
    }

    Ok(std::env::var("PATIENTSPACE_KEYSTORE_PASSPHRASE")
        .ok()
        .filter(|p| !p.is_empty()))
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => default,
        },
        Err(_) => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_keystore_next_to_relative_db() {
        assert_eq!(
            default_keystore_path("sqlite:patientspace.db?mode=rwc"),
            PathBuf::from("patientspace.keystore")
        );
    }

    #[test]
    fn derives_keystore_next_to_absolute_db() {
        assert_eq!(
            default_keystore_path("sqlite:///data/patientspace.db?mode=rwc"),
            PathBuf::from("/data/patientspace.keystore")
        );
    }

    #[test]
    fn memory_db_uses_cwd_keystore() {
        assert_eq!(
            default_keystore_path("sqlite::memory:"),
            PathBuf::from("patientspace.keystore")
        );
    }

    #[test]
    fn env_bool_parses_common_values() {
        std::env::set_var("PATIENTSPACE_TEST_BOOL", "false");
        assert!(!env_bool("PATIENTSPACE_TEST_BOOL", true));
        std::env::remove_var("PATIENTSPACE_TEST_BOOL");
        assert!(env_bool("PATIENTSPACE_TEST_BOOL", true));
    }
}
