# SmartCare migration

PatientSpace imports SmartCare data through its FHIR R4 HIE endpoint. The same
pipeline powers three entry points:

- the **`/import` UI** (recommended for clinicians/administrators),
- the **`patientspace-migrate` CLI**, and
- the **HTTP API** (`/api/import/smartcare/...`).

All three count source records the same way, write through the normal FHIR/PSEP
path (never bypassing the event log), and use the same validation rules.

## What is imported

| SmartCare resource | Imported as | Notes |
|---|---|---|
| `Patient` | PatientSpace `Patient` | Smartcard/NRC identifiers normalized; original systems kept as provenance |
| `Encounter` | PatientSpace `Encounter` | `subject` rewritten to the new PatientSpace patient id |
| `Observation` | PatientSpace `Observation` | `subject` and `encounter` rewritten to PatientSpace ids |

The adapter is read-only against SmartCare and paginates with `_count` /
`_offset`. The default page size is 100.

### Identifier normalization

SmartCare uses:

- `http://smartcare.org/sid/smartcard`
- `http://smartcare.org/sid/nrc-zm`

PatientSpace lookups use:

- `http://patientspace.org/sid/smartcard`
- `http://patientspace.org/sid/nrc-zm`

On import the adapter adds the PatientSpace identifier and keeps the original
SmartCare identifier. Imported patients therefore show Smartcard/NRC values in
the patient list, detail page, and identifier search.

Each imported resource also carries provenance extensions:

- `http://patientspace.org/fhir/StructureDefinition/smartcare-source-id`
- `http://patientspace.org/fhir/StructureDefinition/migrated-from-smartcare`

The source id extension is what makes re-runs idempotent.

## CLI

Build once with `cargo build -p patientspace-smartcare-adapter`. The binary is
`target/debug/patientspace-migrate`.

### Start a mock SmartCare HIE

Useful for demos and tests. Defaults: 100 patients, 500 encounters, 1000
observations, linked by `subject` / `encounter` references.

```bash
cargo run -p patientspace-smartcare-adapter --bin patientspace-migrate -- \
  mock-server --bind 127.0.0.1:9090
```

Override the seed sizes with `--patients`, `--encounters`, `--observations`.

### Dry run

```bash
cargo run -p patientspace-smartcare-adapter --bin patientspace-migrate -- \
  run \
  --source-url http://127.0.0.1:9090/fhir \
  --target-url http://127.0.0.1:8080 \
  --dry-run
```

Prints a JSON report with per-resource counts and a few sample source ids.
Nothing is written. This is the pre-flight check from the sync protocol.

### Run the import

```bash
cargo run -p patientspace-smartcare-adapter --bin patientspace-migrate -- \
  run \
  --source-url http://127.0.0.1:9090/fhir \
  --target-url http://127.0.0.1:8080
```

Progress is logged every 100 records. The final JSON report is printed and the
process exits non-zero if validation reports `fail`.

Use `--bearer-token` if the SmartCare HIE requires OAuth authentication and
`--page-size` to change the page size.

### Validate a completed import

```bash
cargo run -p patientspace-smartcare-adapter --bin patientspace-migrate -- \
  validate \
  --source-url http://127.0.0.1:9090/fhir \
  --target-url http://127.0.0.1:8080
```

This compares per-type source and target totals and exits non-zero on a
mismatch. It checks counts only; use a run report for duplicate/failure detail.

## UI

Open `/import` in the frontend. Enter:

- the SmartCare FHIR base URL, e.g. `http://127.0.0.1:9090/fhir`,
- an optional SmartCare OAuth bearer token,
- the page size (default 100),
- the PatientSpace admin token, only if the core requires one.

Buttons:

- **Dry run** shows source counts and sample ids without writing.
- **Start import** creates a persisted job and shows live progress, then a
  Pass/Warn/Fail report with per-resource imported/duplicate/failed/missing
  counts and the individual failure messages.

The job id is stored in the URL as `?job=<id>`, so reloading the page keeps
showing the same job.

## HTTP API

All endpoints require `Authorization: Bearer <PATIENTSPACE_ADMIN_TOKEN>` when
the server has an admin token configured. Without a token, they are allowed only
when the core is bound to a loopback address (`127.0.0.1`, `::1`, `localhost`).

### Dry run

```bash
curl -s -X POST http://127.0.0.1:8080/api/import/smartcare/dry-run \
  -H 'Content-Type: application/json' \
  -d '{"source_url":"http://127.0.0.1:9090/fhir","page_size":100}'
```

### Start a run

```bash
curl -s -X POST http://127.0.0.1:8080/api/import/smartcare/run \
  -H 'Content-Type: application/json' \
  -d '{"source_url":"http://127.0.0.1:9090/fhir","page_size":100}'
# → 202 {"job_id":"...","status":"pending"}
```

### Poll a job

```bash
curl -s http://127.0.0.1:8080/api/import/jobs/<job_id>
```

Response fields: `status` (`pending` | `running` | `succeeded` | `failed`),
`progress` (phase, resource type, processed/imported/duplicates/failed), and
`report` (the full validation report) once finished.

`GET /api/import/jobs` returns the 20 most recent jobs.

### Configuration

| Variable | Meaning |
|---|---|
| `PATIENTSPACE_ADMIN_TOKEN` | Guards the import API. Required before exposing the core beyond loopback. |
| `PATIENTSPACE_BIND` | Import is unauthenticated only when this is a loopback address. |

Jobs are stored in the facility SQLite database (`import_jobs`). If the core
restarts mid-import, the job is marked `failed` with `interrupted by restart`
rather than showing a stale `running` state forever.

## Validation semantics

Each resource type reports:

- `source_count` — records found in SmartCare,
- `imported_count` — records newly written to PatientSpace,
- `duplicate_count` — records already present and therefore skipped,
- `failed_count` — records that could not be imported,
- `missing = source_count - imported_count - duplicate_count`.

Status rules:

- **Fail** if any record failed or anything is missing.
- **Warn** if every record was accounted for but some were duplicates
  (the normal result of re-running an import).
- **Pass** only when every source record was imported and there were no
  duplicates or failures.

Re-running an import is safe:

- Patients are matched on Smartcard, then NRC.
- Encounters/Observations are matched on the `smartcare-source-id` extension.
- Existing records are counted as duplicates and are not created again.
