//! Facility registry — maps `facility_id` to that facility's public keys.
//!
//! The hub uses the registry to:
//!   1. Verify Ed25519 signatures on incoming push envelopes.
//!   2. (Future) authorize which facilities may push at all.
//!
//! v0.1 ships an [`InMemoryFacilityRegistry`] whose contents are refreshed
//! from the hub database by a background task, so registrations made with
//! `patientspace-hub register` take effect without restarting the server.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use patientspace_sync::FacilityPublicKeys;

/// Read-only lookup from facility ID to that facility's published public keys.
///
/// Implementations must be cheap to call (the hub does one lookup per pushed
/// envelope for signature verification).
pub trait FacilityRegistry: Send + Sync {
    /// Returns the public keys for `facility_id`, or `None` if the facility
    /// is not registered with this hub.
    fn get(&self, facility_id: &str) -> Option<FacilityPublicKeys>;
}

/// A thread-safe, in-memory registry.
///
/// Contents are not inherently persistent, but the hub reloads this map from
/// its SQLite database on a timer (see `crates/hub/src/main.rs`), so a
/// registration written by the CLI becomes visible without a restart.
pub struct InMemoryFacilityRegistry {
    facilities: RwLock<HashMap<String, FacilityPublicKeys>>,
}

impl InMemoryFacilityRegistry {
    pub fn new() -> Self {
        Self {
            facilities: RwLock::new(HashMap::new()),
        }
    }

    /// Register (or replace) one facility's public keys.
    pub fn register(&mut self, facility_id: impl Into<String>, keys: FacilityPublicKeys) {
        self.write().insert(facility_id.into(), keys);
    }

    /// Replace the entire registry contents.
    ///
    /// Used by the background refresher after reading the database + optional
    /// registry file. A poisoned lock is recovered: the registry is a cache of
    /// persisted state, never the source of truth.
    pub fn replace_all(&self, entries: HashMap<String, FacilityPublicKeys>) {
        let mut guard = self
            .facilities
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = entries;
    }

    /// Number of registered facilities.
    pub fn len(&self) -> usize {
        self.read().len()
    }

    /// True when no facilities are registered.
    pub fn is_empty(&self) -> bool {
        self.read().is_empty()
    }

    /// Snapshot the current registry as a map (mainly for diagnostics/tests).
    pub fn snapshot(&self) -> HashMap<String, FacilityPublicKeys> {
        self.read().clone()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, FacilityPublicKeys>> {
        self.facilities
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, FacilityPublicKeys>> {
        self.facilities
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for InMemoryFacilityRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FacilityRegistry for InMemoryFacilityRegistry {
    fn get(&self, facility_id: &str) -> Option<FacilityPublicKeys> {
        self.read().get(facility_id).cloned()
    }
}

/// Type alias for the most common way to share a registry across tasks.
pub type SharedRegistry = Arc<dyn FacilityRegistry>;

#[cfg(test)]
mod tests {
    use super::*;
    use patientspace_sync::FacilityKeypair;

    #[test]
    fn register_then_get_returns_keys() {
        let kp = FacilityKeypair::generate();
        let pub_keys = kp.public_keys();
        let mut reg = InMemoryFacilityRegistry::new();
        reg.register("F-A", pub_keys.clone());
        let got = reg.get("F-A");
        assert!(got.is_some());
        assert_eq!(got.unwrap().verifying, pub_keys.verifying);
    }

    #[test]
    fn get_missing_facility_returns_none() {
        let reg = InMemoryFacilityRegistry::new();
        assert!(reg.get("F-NOPE").is_none());
    }

    #[test]
    fn replace_all_swaps_contents_atomically() {
        let a = FacilityKeypair::generate().public_keys();
        let b = FacilityKeypair::generate().public_keys();

        let mut reg = InMemoryFacilityRegistry::new();
        reg.register("F-OLD", a);

        let mut next = HashMap::new();
        next.insert("F-NEW".to_string(), b.clone());
        reg.replace_all(next);

        assert!(reg.get("F-OLD").is_none());
        assert_eq!(reg.get("F-NEW"), Some(b));
        assert_eq!(reg.len(), 1);
    }
}
