# PatientSpace — Gap Remediation Plan

**Status:** Draft for implementation
**Created:** 2026-12-10
**Scope:** Address every gap and half-baked area identified in the codebase audit, sequenced into implementable phases.
**Rule:** This document is a plan only. No code is included. Each task lists the current state, the change required, the files involved, and acceptance criteria.

---

## 1. How this plan was produced

Every claim below was checked against the current tree (not the docs). Where `docs/implementation-plan.md` marks a task ✅ but the code is a stub or partial, that is called out explicitly. File references are current as of this plan.

---

## 2. Verified baseline (what actually exists)

| Area | Verified reality | Evidence |
|---|---|---|
| FHIR Patient create/list/get | Works: PSEP-sealed write, decrypt-on-read, pagination, identifier search | `crates/core/src/http.rs` |
| Generic FHIR resources | Blind store: accepts any JSON, no validation; list has no patient/subject filter | `crates/core/src/http.rs:349-476` |
| Facility keypair | Regenerated every boot; never persisted or loaded | `crates/core/src/main.rs:41` |
| Event log | Real SQLite/WAL, append-only, vector clocks, sync_state | `crates/sync/src/log.rs` |
| Sync agent | Implemented and tested (`run_forever`), but **never started** by `core` | `crates/sync/src/agent.rs`; absent from `crates/core/src/main.rs` |
| Hub registry | In-memory, empty at boot; no registration path; rejects every push | `crates/hub/src/main.rs:37`; `crates/hub/src/registry.rs` |
| SmartCare import | CLI only; Patients only; no UI/API; validation always passes | `crates/smartcare-adapter/src/bin/migrate.rs`; `src/lib.rs` |
| Mock SmartCare HIE | Serves `/fhir/Patient` only | `crates/smartcare-adapter/src/mock_server.rs` |
| Dashboards (backend) | Dashboard defs + SQL exist, nothing calls them; DuckDB disabled | `crates/analytics/src/lib.rs`; `crates/core/Cargo.toml:29-30` |
| Dashboards (frontend) | Static placeholder cards | `frontend/src/routes/dashboards/+page.svelte` |
| Encounter workflow | Triage/consult/prescribe/dispense are local-state stubs; no persistence | `frontend/src/routes/encounters/*`, `pharmacy/dispense` |
| Patient detail data | Fetches **all** encounters/observations/medications, unscoped | `frontend/src/routes/patients/[id]/+page.svelte:32-36` |
| Auth/RBAC | Roles + permissions defined, never enforced; no login/session | `crates/auth/src/lib.rs`; unused in `core` |
| Conflict queue | Link exists, no route | `patients/[id]` → `/conflicts`; no route |
| Offline-first PWA | No service worker, manifest, or IndexedDB; only `favicon.svg` | `frontend/static/`; `app.html` |
| Sync badge | Uses total `envelope_count` as “pending sync” | `frontend/src/routes/+layout.svelte:36-37` |
| CI | `.github/workflows/ci.yml` referenced but absent | repo root |
| Docker | Healthchecks call `curl`, not installed in runtime images; `VITE_PROXY_TARGET` ignored | Dockerfiles; `docker-compose.yml:79`; `vite.config.ts:24-27` |
| Docs | `data-model.md`, `smartcare-migration.md`, `deployment.md`, `architecture.md`, `fhir-conformance.md` referenced but missing | `direction.md:80-89`; `docs/` |

### 2.1 Doc claims that are not true yet

| Plan task | Claimed | Reality |
|---|---|---|
| P1-T03/T04 | Sync agent done | Code exists, not wired into `core` |
| P1-T05/T06 | Hub + two-instance sync works | Hub binary cannot accept pushes (empty registry) |
| P1-T22–T25 | Encounter screens | Explicit stubs, no persistence |
| P0-T06 | CI workflow | File absent |
| P1-T09 | `docs/data-model.md` written | File absent |

The SmartCare claims (P1-T14–T17: mock HIE resources, adapter coverage, CLI
resource types, validation) were made true in the Phase 1 work below.

---

## 3. Guiding principles

1. **Data integrity before features.** A restart must never make stored records unreadable; sync must actually run.
2. **No silent success.** Validation, import, and sync must report real counts and failures.
3. **Every write is scoped and authorized.** No page should fetch another patient’s records; no endpoint should be open once the facility is networked.
4. **Stubs must either land or be labeled.** Features that are demos get explicit “not wired” UI, not marketing copy.
5. **Docs follow code.** Each phase closes with status/doc updates.
6. **Tests per phase.** No phase closes without automated coverage for its acceptance criteria.

---

## 4. Phase 0 — Data integrity, sync, and truth (P0)

**Status:** ✅ Implemented 2026-12-10 (see §17 change log for files).
**Goal:** Make the running system safe and honest before adding features. Nothing else should ship ahead of this.
**Exit criteria:** Create a patient, restart `core` with the same DB, read it back. Two `core` instances sync through the real hub binary. `/health` and the UI report true sync state.

### P0-T1 — Persist the facility keypair

- **Current:** `FacilityKeypair::generate()` on every boot (`crates/core/src/main.rs:41`). File-backed DB survives restarts, but the key does not, so `Envelope::open()` fails with `RecipientNotFound`/decrypt error after restart. This is silent data loss.
- **Required:**
  - Add serialization for `FacilityKeypair` (Ed25519 via existing `pkcs8` feature; X25519 via the existing `serde`/`static_secrets` features) or an explicit keystore format.
  - Add `PATIENTSPACE_KEYSTORE_PATH` (default: sibling of the SQLite DB, e.g. `patientspace.keystore`), and an optional `PATIENTSPACE_KEYSTORE_PASSPHRASE`.
  - On boot: load if present; otherwise generate once, write atomically (temp file + rename, `0600`), and log a warning that the key must be backed up.
  - Encrypt-at-rest is strongly preferred (AES-GCM with an Argon2-derived key). If deferred, document the file-permission assumption and keep it out of git (already `*.key`, `keystore/` in `.gitignore`).
  - Add a `patientspace-core keygen` / key-export path or document manual backup (ties to risk R-07).
- **Files:** `crates/sync/src/keys.rs`, `crates/core/src/config.rs`, `crates/core/src/main.rs`, `.env.example`, `docs/sync-protocol.md` (§5.6), `README.md`.
- **Acceptance:** two consecutive boots with the same DB+keystore can read previously written Patients; missing keystore + existing DB fails loudly with recovery guidance instead of generating a new key.
- **Tests:** integration test in `crates/core/tests/` that opens a temp DB+keystore, creates a patient, rebuilds `AppState`, and re-reads it.
- **Size:** ~2–3 dev-days. **Deps:** none. **Priority:** P0.

### P0-T2 — Make the hub registry usable

- **Current:** `crates/hub/src/main.rs:37` creates an empty `InMemoryFacilityRegistry`; pushes are rejected `unknown_facility`. No registration mechanism exists.
- **Required (choose one, recommended A + B):**
  - **(A) Boot config:** load facility public keys from `PATIENTSPACE_HUB_REGISTRY` (JSON/YAML path) at startup.
  - **(B) Persistent registry:** SQLite `facilities(facility_id, verifying_key, encryption_key, registered_at)` table + a CLI subcommand (`patientspace-hub register --facility ... --pubkey ...`) and/or an authenticated admin endpoint. Survive restarts.
  - Add hub tests that exercise the real registry (register → push accepted → bad signature rejected).
  - Update `docker-compose.yml` to seed a registry (or document the `register` step) so `docker compose up` can actually sync.
- **Files:** `crates/hub/src/registry.rs`, `crates/hub/src/main.rs`, `crates/hub/src/state.rs` (if needed), new hub migration, `docker-compose.yml`, `docs/deployment.md` (new).
- **Acceptance:** a core instance with a registered public key pushes successfully to the real hub binary; an unregistered one is rejected; registry survives hub restart.
- **Size:** ~2–3 dev-days. **Deps:** P0-T1 (keypair export). **Priority:** P0.

### P0-T3 — Start the sync agent in `core`

- **Current:** `Config.hub_url` is parsed and unused; no `SyncAgent` construction in `crates/core/src/main.rs`.
- **Required:**
  - In `main`, if `PATIENTSPACE_SYNC_ENABLED` (default true when a hub URL is set), build `SyncAgent` and spawn `run_forever` with a shutdown token; shut down cleanly on SIGINT/SIGTERM (store the token/JOIN handle).
  - Do not block HTTP serving on sync.
  - Guard against multiple agents in dev with a config flag.
- **Files:** `crates/core/src/main.rs`, `crates/core/src/config.rs`, `.env.example`, `docker-compose.yml`.
- **Acceptance:** with a registered hub, a patient created at core is visible on a second core after a sync interval; logs show successful cycles.
- **Size:** ~1–2 dev-days. **Deps:** P0-T1, P0-T2. **Priority:** P0.

### P0-T4 — Real sync status + correct UI badge

- **Current:** `/health` returns `envelope_count` (all envelopes) and the layout labels it “pending sync.”
- **Required:**
  - Add an endpoint (e.g. `GET /api/sync/status`) returning: total envelopes, pending-to-push count, last successful cycle time, last error, online/hub-reachable.
  - To compute pending: use the existing `sync_state` watermark (`last_push_ms`) and count locally authored envelopes ingested after it (add a `count_pending_push` query to `EventLog`); do not add mutation columns to the append-only log.
  - Update `+layout.svelte` and the home KPIs to distinguish **record count** vs **pending sync**.
- **Files:** `crates/core/src/http.rs`, `crates/sync/src/log.rs`, `crates/sync/src/agent.rs` (expose status), `frontend/src/routes/+layout.svelte`, `frontend/src/routes/+page.svelte`, new `frontend/src/lib/api/sync.ts`.
- **Acceptance:** badge shows 0 when fully synced, increments after offline writes, and shows an error state when the hub is down.
- **Size:** ~1–2 dev-days. **Deps:** P0-T3. **Priority:** P0.

### P0-T5 — Restart + two-instance regression test

- **Required:** promote the existing in-process `crates/hub/tests/two_instance.rs` pattern to a real-binary or full-`AppState` test that covers: registered facilities, create → push → pull → decrypt at B, restart both, continue syncing.
- **Acceptance:** test fails on the current code and passes after P0-T1–T4.
- **Size:** ~1–2 dev-days. **Deps:** P0-T1–T4. **Priority:** P0.

---

## 5. Phase 1 — Clinician SmartCare import (P0/P1)

**Goal:** A clinician/admin can import SmartCare data from the UI or CLI, see a truthful dry-run and validation report, and search/display imported patients correctly.
**Exit criteria:** From `/import`, dry-run shows N patients/encounters/observations, run imports them, report shows 0 missing and real failure counts, imported patients show Smartcard/NRC in the list.

**Status:** ✅ Implemented (2026-12-11). See `docs/smartcare-migration.md` for commands, API, and validation rules; integration test `crates/core/tests/import_e2e.rs` covers the exit criteria end to end.

### P1-T1 — Normalize identifiers on import

- **Current:** `map_r4_to_patient` copies `http://smartcare.org/sid/...` systems; UI helpers and `Patient::smartcard_no()`/`nrc()` only match `http://patientspace.org/sid/...`, so imported patients display “—”.
- **Required:**
  - Map known SmartCare identifier systems to PatientSpace SID systems on import; keep the original system/value as a secondary identifier or a provenance extension so nothing is lost.
  - Centralize SID constants (currently duplicated in TS and Rust) to prevent drift.
- **Files:** `crates/smartcare-adapter/src/fhir_adapter.rs`, `crates/fhir/src/patient.rs`/`types.rs`, `frontend/src/lib/api/patient.ts`.
- **Acceptance:** an imported patient resolves `smartcard_no()`/`nrc()` and renders correct values in list/detail and search.
- **Tests:** mapping unit tests with SmartCare-style input.
- **Size:** ~1 dev-day. **Deps:** none. **Priority:** P1.

### P1-T2 — Extend adapter + mock server to all resource types

- **Current:** trait has only `iter_patients`; mock server serves only `/fhir/Patient`; plan overstates coverage.
- **Required:**
  - Extend `SmartCareIngestAdapter` with `iter_encounters`, `iter_observations` (and `iter_medication_requests` if available), each returning mapped internal resources.
  - Implement pagination per type against the FHIR endpoint.
  - Extend mock server to generate and serve encounters and observations linked to patients (counts configurable; matching the plan’s 100/500/1000 defaults).
  - Preserve `Patient.subject`/`Encounter.subject` references; generate new PatientSpace ids and keep a source→target map for the run.
- **Files:** `crates/smartcare-adapter/src/lib.rs`, `fhir_adapter.rs`, `mock_server.rs`.
- **Acceptance:** dry-run counts per resource type match the source; run imports encounters and observations linked to the correct imported patients.
- **Size:** ~3–4 dev-days. **Deps:** P1-T1. **Priority:** P1.

### P1-T3 — Refactor migration into a reusable pipeline

- **Current:** all logic lives in `src/bin/migrate.rs` (HTTP + CLI), so `core` cannot call it.
- **Required:**
  - Move orchestration into `crates/smartcare-adapter/src/pipeline.rs` (or similar): `dry_run(config) -> Report`, `run(config, target_client, progress_cb) -> Report`, per-resource counts, error collection, idempotency.
  - Support duplicate detection on Smartcard + NRC (query target `GET /fhir/Patient?identifier=...` before insert, or a local crosswalk table).
  - Make re-runs idempotent: skip/merge existing patients rather than duplicating.
  - Keep the CLI as a thin wrapper over the pipeline.
- **Files:** `crates/smartcare-adapter/src/lib.rs`, `pipeline.rs` (new), `src/bin/migrate.rs`.
- **Acceptance:** CLI and API share one code path; a second run does not double-import.
- **Size:** ~3 dev-days. **Deps:** P1-T2. **Priority:** P1.

### P1-T4 — Fix validation reporting

- **Current:** `migrate.rs:144-148` passes `failed` as `duplicates_resolved`; `ValidationReport::new` then computes `missing = source - (target + duplicates) = 0`, so status is always `Pass`.
- **Required:**
  - `ValidationReport` takes explicit `source_count`, `imported_count`, `duplicate_count`, `failed_count` per resource type.
  - `missing = source - imported - duplicates`; `Fail` if `failed > 0` or `missing > 0`; `Warn` only for resolved duplicates.
  - Report includes per-type sections and a machine-readable summary.
  - Add tests for fail/warn/pass with failures present.
- **Files:** `crates/smartcare-adapter/src/validation.rs`, `pipeline.rs`.
- **Acceptance:** a run with any failed insert returns `Fail`; tests cover it.
- **Size:** ~1 dev-day. **Deps:** P1-T3. **Priority:** P1.

### P1-T5 — Import HTTP API in `core`

- **Current:** no endpoint; only a binary.
- **Required:**
  - `POST /api/import/smartcare/dry-run` → report.
  - `POST /api/import/smartcare/run` → starts a job, returns `job_id`.
  - `GET /api/import/jobs/{id}` → status, progress (counts), report, error.
  - Persist job state (SQLite table `import_jobs`) so progress survives a restart; run in a background tokio task.
  - Guard with an admin token/role until Phase 4 auth lands (`PATIENTSPACE_ADMIN_TOKEN`, localhost-only by default).
  - Reuse the same FHIR write path (PSEP envelopes) — do not bypass the log.
- **Files:** `crates/core/src/http.rs`, new `crates/core/src/import.rs`, new core migration, `crates/core/src/main.rs` routes, `crates/core/src/config.rs`.
- **Acceptance:** dry-run and run work over HTTP against the mock HIE; job progress and final report are retrievable; imported data appears in `/fhir/Patient`.
- **Size:** ~3–4 dev-days. **Deps:** P1-T3, P1-T4. **Priority:** P1.

### P1-T6 — Import UI

- **Current:** no import route or nav entry.
- **Required:**
  - `/import` page: source URL, optional bearer token, page size, dry-run button, preview table (counts + sample), run button, live progress, final validation report with Pass/Warn/Fail styling.
  - Add to nav (admin section) and home quick actions.
  - Typed client in `frontend/src/lib/api/import.ts`.
- **Files:** `frontend/src/routes/import/+page.svelte`, `frontend/src/routes/+layout.svelte`, `frontend/src/routes/+page.svelte`, `lib/api/import.ts`.
- **Acceptance:** a clinician/admin can run a dry-run and full import without a terminal; failures are visible and actionable.
- **Size:** ~2–3 dev-days. **Deps:** P1-T5. **Priority:** P1.

### P1-T7 — CLI/docs parity

- **Required:** align flags with documented usage (or update docs); either add a `patientspace migrate` subcommand wrapper or document `patientspace-migrate run`; add `--source`/`--config` as documented, or remove those from docs. Document the UI path in README.
- **Files:** `crates/smartcare-adapter/src/bin/migrate.rs`, `README.md`, `docs/smartcare-migration.md` (new), `docs/implementation-plan.md`.
- **Acceptance:** every documented command runs as written.
- **Size:** ~0.5 dev-day. **Deps:** P1-T3. **Priority:** P1.

### P1-T8 — Import integration test

- **Required:** start mock HIE + core; dry-run; run; assert counts, validation, identifier display fields, idempotent second run.
- **Size:** ~1–2 dev-days. **Deps:** P1-T5. **Priority:** P1.

---

## 6. Phase 2 — Patient scoping + real clinical workflow (P1)

**Status:** ✅ Implemented (2026-12-12). Resource queries are scoped by patient/encounter/code/status/date; the patient detail page only fetches that patient's records; triage → consultation → prescribe → dispense persist linked FHIR resources; encounters list and `/conflicts` exist. Covered by `crates/core/tests/resource_filters.rs` and `crates/core/tests/clinical_workflow.rs`.
**Goal:** No cross-patient data leakage, and triage → consultation → prescribe → dispense actually persists.
**Exit criteria:** Patient detail shows only that patient’s resources; each workflow step writes a FHIR resource and the next step links to it.

### P2-T1 — Add resource query filters (backend)

- **Current:** `list_resources` accepts only `_count`, `_offset`, `identifier`; no `patient`/`subject`/`encounter`/`code`.
- **Required:** a new query struct supporting `patient`/`subject` (reference match), `encounter`, `code` (LOINC/ATC), `status`, and date range. Filter after decrypt (v1) but scope before returning. Document that server-side indexing comes in Phase 7.
- **Files:** `crates/core/src/http.rs`.
- **Acceptance:** `GET /fhir/Observation?patient=U-...` returns only that patient’s observations.
- **Size:** ~1–2 dev-days. **Deps:** none. **Priority:** P1 (privacy).

### P2-T2 — Scope the patient detail page

- **Current:** `patients/[id]` fetches all resources (`:32-36`).
- **Required:** pass `patient={patient.id}` on all three fetches; ensure the patient header/link ids match resource references (`Patient/{id}` vs bare id — normalize).
- **Files:** `frontend/src/routes/patients/[id]/+page.svelte`, `frontend/src/lib/api/patient.ts`, new `lib/api/resources.ts`.
- **Acceptance:** a second patient’s records never appear on the first patient’s page.
- **Size:** ~1 dev-day. **Deps:** P2-T1. **Priority:** P1.

### P2-T3 — Persist triage (Encounter + Observations)

- **Current:** triage form sets a boolean only (`encounters/triage`).
- **Required:**
  - POST an `Encounter` (status `arrived`/`in-progress`, class ambulatory, subject, period.start, triage category as `priority`/extension).
  - POST `Observation` resources for BP (component), HR, temp, weight (LOINC), and a presenting-complaint observation/condition.
  - On success, navigate to consultation with `?patient=&encounter=`.
- **Files:** triage page, `lib/api/resources.ts`, backend generic endpoints (already present).
- **Acceptance:** after saving, the patient detail “Encounters” tab shows the encounter and the “Observations” tab shows vitals; refresh persists.
- **Size:** ~2–3 dev-days. **Deps:** P2-T2. **Priority:** P1.

### P2-T4 — Persist consultation (Condition + Observations/notes)

- **Current:** stub.
- **Required:** POST a `Condition` (ICD-10 code) and an `Encounter` update or note observation tying to the encounter; wire submit → prescribe with the real encounter id.
- **Files:** consultation page, `lib/api/resources.ts`.
- **Acceptance:** diagnosis appears on the patient detail; navigation carries the real encounter id.
- **Size:** ~2 dev-days. **Deps:** P2-T3. **Priority:** P1.

### P2-T5 — Persist prescription (MedicationRequest)

- **Current:** stub; link uses `?encounter={patient.id}`.
- **Required:** POST `MedicationRequest` (ATC code, dose, frequency, duration, subject, encounter), fix the link/id, then link to dispense with the request id.
- **Acceptance:** medication appears in the patient’s Medications tab.
- **Size:** ~2 dev-days. **Deps:** P2-T4. **Priority:** P1.

### P2-T6 — Persist dispense (MedicationDispense)

- **Current:** stub; no entry point.
- **Required:** POST `MedicationDispense` referencing the request; decrement stock is out of scope (stub with TODO), but record quantity/batch.
- **Acceptance:** dispense is recorded and visible; request status can be marked completed.
- **Size:** ~1–2 dev-days. **Deps:** P2-T5. **Priority:** P1.

### P2-T7 — Encounters list page

- **Current:** “Not yet implemented.”
- **Required:** list encounters with patient name, date, type, status; link to patient/detail.
- **Size:** ~1–2 dev-days. **Deps:** P2-T3. **Priority:** P1.

### P2-T8 — Add `/conflicts` placeholder or route

- **Current:** dead link.
- **Required:** either implement a minimal queue (Phase 4 of the original plan) or add a clearly labeled “conflict review coming in Phase X” page so the link is not broken. Recommended: minimal read-only list of conflicted resources using `detect_conflicts`, with resolution deferred.
- **Size:** ~1–2 dev-days (placeholder) / ~4–6 (full). **Deps:** P2-T1. **Priority:** P2.

---

## 7. Phase 3 — Dashboards and analytics (P1, headline feature)

**Goal:** Replace placeholder dashboards with real DuckDB-backed data, or explicitly disable them with an honest message. Prefer real.

### P3-T1 — Reconcile analytics SQL with a materialized schema

- **Current:** `crates/analytics/src/lib.rs` queries tables/columns (`encounter.period_start`, `patient.name_text`, `medication_request.authored_on`, `observation.value_numeric`) that do not correspond to the stored FHIR JSON.
- **Required:** define a DuckDB schema (`patients`, `encounters`, `observations`, `medication_requests`) and either rewrite the SQL to that schema or materialize views with those names/columns. Document the mapping in `docs/data-model.md` (also fixes the missing doc).
- **Acceptance:** each built-in dashboard runs against seeded data and returns the expected columns/shape.
- **Size:** ~2 dev-days. **Deps:** none (design can start now). **Priority:** P1.

### P3-T2 — Wire DuckDB into `core`

- **Current:** DuckDB commented out; no refresh.
- **Required:** enable the dependency; materialize the event log on startup and after ingest/sync (incremental or periodic); handle materialization failure without taking down the FHIR API.
- **Files:** `crates/core/Cargo.toml`, new `crates/core/src/analytics.rs`, `crates/core/src/main.rs`.
- **Acceptance:** after seeding, DuckDB tables contain the same counts as the FHIR list endpoints.
- **Size:** ~3–4 dev-days. **Deps:** P3-T1. **Priority:** P1.

### P3-T3 — Dashboard API

- **Current:** no endpoint.
- **Required:** `GET /api/dashboards` (list metadata) and `POST /api/dashboards/{id}/run` with parameters (`facility_id`, dates, clinician) passed as bound parameters only; whitelist dashboard ids; never interpolate user input into SQL.
- **Acceptance:** endpoint returns JSON rows for each built-in dashboard; an invalid id/parameter returns a structured error; injection attempt test passes.
- **Size:** ~2 dev-days. **Deps:** P3-T2. **Priority:** P1.

### P3-T4 — Dashboard UI

- **Current:** static cards.
- **Required:**
  - Replace `dashboards/+page.svelte` with a list backed by `/api/dashboards`.
  - Add `/dashboards/[id]` rendering KPI/table/bar/line per `Visualization`.
  - Loading, empty, error, and offline states.
  - Auto-refresh every 60s only when the tab is visible; manual refresh.
  - Pick and record a chart approach (Q-02): recommend a small library (Chart.js or uPlot) or dependency-free SVG for v1.
- **Files:** `frontend/src/routes/dashboards/+page.svelte`, new `dashboards/[id]/+page.svelte`, `lib/api/dashboards.ts`, `docs/implementation-plan.md` (Q-02).
- **Acceptance:** dashboards show real seeded numbers; placeholders/copy gone.
- **Size:** ~3–4 dev-days. **Deps:** P3-T3. **Priority:** P1.

### P3-T5 — Honest fallback

- **Required:** if DuckDB is disabled or the schema is not ready, the UI shows “Analytics not available yet” with a reason, never fake cards.
- **Size:** ~0.5 dev-day. **Deps:** P3-T3. **Priority:** P1.

---

## 8. Phase 4 — Auth, sessions, RBAC, audit (P0 before any network exposure)

**Goal:** Clinicians log in; every request is authorized; actions are attributable and auditable.

### P4-T1 — Login + sessions

- **Required:** clinician table (username, argon2 password hash, role), `POST /api/auth/login`, `POST /api/auth/logout`, HttpOnly session cookie, sessions table, idle timeout (15 min).
- **Files:** `crates/auth/src/lib.rs`, new `crates/core/src/auth_http.rs`, core migration, `frontend` login route + hooks.
- **Size:** ~3 dev-days. **Deps:** P0-T1. **Priority:** P0 if networked, else P1.

### P4-T2 — Enforce RBAC on FHIR endpoints

- **Required:** middleware mapping `Role` → `Permission` (already defined) to every FHIR route; default deny; return FHIR `OperationOutcome` 401/403. This also closes the currently public read/write surface.
- **Size:** ~2 dev-days. **Deps:** P4-T1.

### P4-T3 — Delegated clinician signing keys

- **Required:** per P2-T02 of the original plan: issue an Ed25519 delegated key on login, reference it in `author_clinician_id`, support revocation.
- **Size:** ~3–4 dev-days. **Deps:** P4-T1.

### P4-T4 — Audit log

- **Required:** append-only audit of writes/reads of sensitive resources; expose `ViewAuditLog`.
- **Size:** ~2 dev-days. **Deps:** P4-T2.

### P4-T5 — Frontend auth flow

- **Required:** login page, session-aware nav, logout, 401 redirect, role-gated links (import/admin).
- **Size:** ~2 dev-days. **Deps:** P4-T2.

> **Sequencing note:** If the facility is only reachable on localhost during early development, P4 can follow Phase 3. The moment `PATIENTSPACE_BIND` is not loopback, Phase 4-T1/T2 become P0.

---

## 9. Phase 5 — Offline-first PWA (P1/P2)

**Goal:** The “offline-first PWA” claim becomes true, or the claim is removed.

### P5-T1 — Manifest + service worker
- Precache app shell/assets; SvelteKit PWA integration; offline fallback page.
- **Size:** ~2 dev-days.

### P5-T2 — IndexedDB read cache + write queue
- Cache patient list/detail; queue writes while offline; retry with backoff; surface queue count in the UI.
- **Size:** ~4–5 dev-days.

### P5-T3 — Accurate connectivity/sync UI
- Drive the banner/badge from `/api/sync/status` and actual fetch failures, not just `/health`.
- **Size:** ~1 dev-day. **Deps:** P0-T4.

### P5-T4 — Background sync
- Flush queue when online/visible; handle conflicts from replayed writes.
- **Size:** ~2–3 dev-days. **Deps:** P5-T2.

---

## 10. Phase 6 — Infra, CI, and documentation truth (P0/P1)

### P6-T1 — Add CI workflow
- **Current:** `.github/workflows/ci.yml` absent.
- **Required:** Rust `fmt --check`, `clippy -D warnings`, `test --workspace`; frontend `bun install --frozen-lockfile`, `check`, `build`. Cache cargo/bun. Run on push/PR.
- **Size:** ~0.5 dev-day. **Priority:** P0.

### P6-T2 — Fix Docker healthchecks + frontend image
- **Current:** runtime images lack `curl`; frontend uses `node:22-slim` + `npm` while repo uses Bun; no production frontend image/start.
- **Required:** install `curl` (or switch healthcheck to a tiny probe/binary), add a `frontend/Dockerfile` using Bun + `adapter-node` (or have axum serve static assets and resolve Q-03), and ensure healthchecks pass.
- **Size:** ~1–2 dev-days. **Priority:** P0.

### P6-T3 — Fix frontend proxy config
- **Current:** `VITE_PROXY_TARGET` ignored; hardcoded `127.0.0.1:8080`.
- **Required:** read `process.env.VITE_PROXY_TARGET` in `vite.config.ts` (server-only) with a localhost fallback.
- **Size:** ~0.25 dev-day. **Priority:** P0.

### P6-T4 — Reconcile docs with reality
- **Required:**
  - Update `docs/implementation-plan.md`: change false ✅ to 🚧/⏳ with notes (P1-T03/T04/T05/T06, T14–T17, T22–T25, P0-T06, P1-T09).
  - Write missing docs or mark TODO: `data-model.md`, `smartcare-migration.md`, `deployment.md`, `architecture.md`, `fhir-conformance.md`.
  - Update `README.md` quickstart: keystore, hub registry, seeding, import (UI + CLI).
  - Update `.env.example` with keystore, sync enable, admin token, registry.
- **Size:** ~2 dev-days. **Priority:** P0/P1.

### P6-T5 — Fix the home page claims
- **Current:** says the full clinical workflow works.
- **Required:** only claim what is implemented per phase; add a “what’s not wired yet” section or remove.
- **Size:** ~0.25 dev-day.

---

## 11. Phase 7 — Hardening, performance, polish (P2)

### P7-T1 — Search race condition
- Replace debounce-only search with request cancellation / request id (`AbortController`) in `patients/+page.svelte`.
- **Size:** ~0.5 dev-day.

### P7-T2 — Minimal FHIR validation + duplicate detection
- Validate required fields per resource type; reject malformed dates/references; warn on duplicate Smartcard/NRC at registration.
- **Size:** ~2 dev-days.

### P7-T3 — List endpoint performance
- Avoid decrypting 10k envelopes per request: add SQL indexes / precomputed references, paginate before decrypt where possible, cache latest-per-resource.
- **Size:** ~3–4 dev-days.

### P7-T4 — Error boundaries + consistent loading states
- Add route-level error handling and empty states across list/detail/import/dashboards.
- **Size:** ~1–2 dev-days.

### P7-T5 — Naming/consistency cleanup
- Align binary names/docs (`patientspace migrate` vs `patientspace-migrate`), route names, SID constants.
- **Size:** ~0.5 dev-day.

---

## 12. Cross-cutting test strategy

| Layer | Tests |
|---|---|
| Key persistence | create → restart → read; missing keystore + existing DB fails loudly |
| Sync | real hub registry; registered push accepted; unregistered/bad-sig rejected; restart continues |
| Import | adapter mapping; dry-run counts; run counts; validation fail/warn/pass; idempotent re-run; identifier display |
| Scoping | `?patient=` filters; detail page isolation (integration or e2e) |
| Clinical workflow | each step persists and links; refresh shows data |
| Dashboards | seeded data → expected shapes; parameter binding/injection guard; disabled fallback |
| Auth | login/logout, session expiry, RBAC matrix, 401/403 |
| PWA | offline queue replay, cache fallback |
| Infra | `docker compose up` reaches healthy; CI runs on PR |

---

## 13. Dependency graph and recommended order

```
P0-T1 (keys) ─┬─> P0-T2 (registry) ─> P0-T3 (sync agent) ─> P0-T4 (status) ─> P0-T5 (regression)
              │
              └─> P4-T1 (auth)
P1-T1 (identifiers) ─> P1-T2 (adapters) ─> P1-T3 (pipeline) ─> P1-T4 (validation)
                                                   └─> P1-T5 (API) ─> P1-T6 (UI) ─> P1-T8 (test)
                                                   └─> P1-T7 (CLI/docs)
P2-T1 (filters) ─> P2-T2 (scope detail) ─> P2-T3 ─> P2-T4 ─> P2-T5 ─> P2-T6
P3-T1 (schema) ─> P3-T2 (DuckDB) ─> P3-T3 (API) ─> P3-T4 (UI) ─> P3-T5 (fallback)
P6-T1/T2/T3/T4 can run in parallel from day 1.
```

**Recommended milestone order**
1. **Milestone A (safety):** P0-T1 → P0-T2 → P0-T3 → P0-T4 → P0-T5, plus P6-T1/T2/T3.
2. **Milestone B (import):** P1-T1 → T2 → T3 → T4 → T5 → T6 → T7 → T8.
3. **Milestone C (privacy + workflow):** P2-T1 → T2 → T3 → T4 → T5 → T6 → T7.
4. **Milestone D (dashboards):** P3-T1 → T2 → T3 → T4 → T5.
5. **Milestone E (auth):** P4-T1 → T2 → T3 → T4 → T5 (move earlier if networked).
6. **Milestone F (offline + hardening):** P5, P7.

---

## 14. Definition of done (per task)

- Acceptance criteria met and manually verified.
- Automated tests added (unit and/or integration) and passing.
- `cargo fmt` + `cargo clippy -D warnings` clean; frontend `check` + `build` clean.
- No new doc claims that outrun the code.
- `docs/implementation-plan.md` status updated; changelog entry added.
- If user-facing: loading/empty/error/offline states handled.
- If security-relevant: authz considered and documented.

---

## 15. Risks and mitigations (additions to the existing register)

| Risk | Impact | Mitigation |
|---|---|---|
| Keystore loss (R-07) | Total historical data loss | Atomic write, backup prompt, documented recovery, optional encrypted export |
| Hub registry misconfiguration | Sync silently fails | Boot-time validation, `/api/sync/status` error, integration test with real binary |
| Import duplicates | Corrupted patient identity | Smartcard+NRC dedup, idempotent re-runs, validation `Fail` on any failure |
| DuckDB materialization drift | Dashboards lie | Counts parity test vs FHIR endpoints; rebuild on startup; surface staleness |
| Cross-patient data exposure | Privacy breach | Scoped queries + detail page test; auth before network exposure |
| Scope creep in encounter workflow | Phase 2 stalls | Implement one step at a time with persistence and tests |
| Doc/code drift repeats | Lost trust | CI doc check for referenced files; phase-close checklist |

---

## 16. Open decisions to resolve during implementation

| ID | Decision | Needed before | Recommendation |
|---|---|---|---|
| D-01 | Keystore encryption vs file permissions for v1 | P0-T1 | **Resolved.** Optional v2 encrypted keystore (Argon2id + AES-256-GCM) via `PATIENTSPACE_KEYSTORE_PASSPHRASE_FILE`; plaintext v1 remains the default with `0600` and a startup warning. v1 files upgrade in place when a passphrase is configured. |
| D-02 | Hub registry: config file vs DB + CLI vs admin endpoint | P0-T2 | **Resolved.** DB-backed registry + `patientspace-hub register`, with an optional `PATIENTSPACE_HUB_REGISTRY` file layered on top. Running hubs auto-reload every `PATIENTSPACE_HUB_REGISTRY_REFRESH_SECS` (default 10s), so no restart is needed. |
| D-03 | Import job execution: in-process background task vs worker | P1-T5 | **Resolved.** In-process tokio task with a persisted `import_jobs` row; progress is written at most every 250ms, and jobs interrupted by a restart are marked failed on boot. |
| D-04 | Chart library | P3-T4 | uPlot (tiny) or Chart.js; avoid ECharts bundle size |
| D-05 | Frontend serving: adapter-node vs axum static | P6-T2 | axum serving static build for single-binary deployment |
| D-06 | Auth timing vs network exposure | Phase 4 | Mandatory before non-loopback bind |

---

## 17. Change log

| Date | Change |
|---|---|
| 2026-12-10 | Initial remediation plan. Verified baseline against current code; 7 phases, dependency graph, acceptance criteria, risks. |
| 2026-12-10 | Phase 0 implemented: persistent keystore (`crates/sync/src/keys.rs`, `crates/core/src/bootstrap.rs`, `config.rs`); DB-backed hub registry + `patientspace-hub register` + `PATIENTSPACE_HUB_REGISTRY` (`crates/sync/src/log.rs`, `crates/hub/src/main.rs`, migration `20261210000001_facility_registry.sql`); `SyncAgent` started by `core`; `GET /api/sync/status` + `GET /api/facility` + frontend badge; tests `crates/core/tests/persistence.rs`, `crates/core/tests/sync_e2e.rs`, `crates/hub/tests/persistent_registry.rs`. Compose/README/env updated. |
| 2026-12-11 | Phase 1 implemented: centralized SID constants + SmartCare identifier normalization (`crates/fhir/src/patient.rs`, `fhir_adapter.rs`); adapter pagination for Patient/Encounter/Observation; mock HIE generates linked resources (100/500/1000 defaults, configurable); reusable `pipeline.rs` with dry-run, dedupe on Smartcard/NRC + source id, and idempotent re-runs; truthful `ValidationReport` (`Fail` on failures/missing, `Warn` on duplicates); admin-guarded import API with persisted `import_jobs` (`crates/core/src/import.rs`); `/import` UI + typed client; `docs/smartcare-migration.md`; integration test `crates/core/tests/import_e2e.rs`. |
| 2026-12-11 | Phase 0 follow-up: runtime images now install `curl` so Compose healthchecks pass; `vite.config.ts` proxies `/api` and honours `VITE_PROXY_TARGET`; home KPIs report real pending-sync and hub state; core logs/replacement guard documented in `docs/sync-protocol.md` §5.7; real-binary restart and `hub register` smoke-tested. |
| 2026-12-11 | Phase 0 polish: hub registry now hot-reloads from SQLite/file (`PATIENTSPACE_HUB_REGISTRY_REFRESH_SECS`, default 10s) so registration needs no restart; optional encrypted keystore at rest (Argon2id + AES-256-GCM, v2 format, v1 backward compatible and auto-upgraded when a passphrase is set). Also fixed push truthfulness: the push watermark no longer advances past hub-rejected envelopes, so `pending_push` cannot drop to zero while data is unsynced. Tests: late-registration hot reload, encrypted keystore round-trips/rejection, passphrase upgrade, and reject-then-retry watermark. |
| 2026-12-12 | Phase 2 implemented: `ResourceQuery` filters (`patient`/`subject`, `encounter`, `code`, `status`, `date_from`/`date_to`, `identifier`, `source_id`) applied after decrypt in `crates/core/src/http.rs`; new `PUT /fhir/{type}/{id}` appends a version with the current latest as parent; patient detail scoped via typed `frontend/src/lib/api/resources.ts`; triage persists Encounter + LOINC vitals + presenting complaint; consultation persists Condition + note Observation and moves the encounter to `in-progress`; prescribing persists MedicationRequest; dispensing persists MedicationDispense and marks the request `completed`; encounters list and read-only `/conflicts` page added; patient list annotates conflict extensions. Tests: `crates/core/tests/resource_filters.rs`, `crates/core/tests/clinical_workflow.rs`. |
