-- Facility registry: maps a facility_id to its public keys.
--
-- Used by the hub to verify envelope signatures (and by facilities to look up
-- peer encryption keys). Persisted here so the registry survives restarts.

CREATE TABLE IF NOT EXISTS facilities (
    facility_id          TEXT    NOT NULL PRIMARY KEY,
    verifying_key        BLOB    NOT NULL,
    encryption_key       BLOB    NOT NULL,
    registered_at_unix_ms INTEGER NOT NULL
);
