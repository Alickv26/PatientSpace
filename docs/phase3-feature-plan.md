# PatientSpace Phase 3+ — Feature Expansion Plan

**Status:** Draft for review
**Last updated:** 2026-10-16

## Priority order (per user direction)

1. **IPD module** — biggest net-new clinical functionality
2. **Patient identity completeness** — unblocks registry quality
3. **Staff directory + cadre coverage** — needed before IPD care-team workflows
4. **Surveillance dashboard enhancements** — condition matrix, age bands, CSV export
5. **Encounter intake enhancements** — OPD/IPD toggle, medicine dictionary, free-text prescriptions
6. **Patient registry enhancements** — name search, dept/disease filters, archiving, PDF
7. **Backup/export parity** — CSV/JSON export endpoints
8. **Compliance hardening** — audit log, consent, reject unauthenticated writes (parallel)

---

## Epic P3-A: IPD Module (7-10 days)

The inpatient module is entirely absent. This is the biggest single gap.

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3A-T01 | FHIR Location + Encounter models (Rust) | 1d | — |
| P3A-T02 | Ward/bed management: SQLite table + CRUD endpoints | 2d | P3A-T01 |
| P3A-T03 | Ward admin UI (/wards page) | 1.5d | P3A-T02 |
| P3A-T04 | Encounter intake: OPD vs IPD toggle | 0.5d | P3A-T01 |
| P3A-T05 | Admission workflow (POST /api/encounters/{id}/admit) | 1d | P3A-T02 |
| P3A-T06 | Discharge workflow (POST /api/encounters/{id}/discharge) | 0.5d | P3A-T05 |
| P3A-T07 | Inpatient list/dashboard (ward view) | 1d | P3A-T05 |
| P3A-T08 | Tests + sync interop | 1.5d | P3A-T06 |

### Deliverables

- `crates/fhir/src/location.rs` — FHIR R5 Location (ward, bed, room)
- `crates/fhir/src/encounter.rs` — FHIR R5 Encounter struct with serviceType, class (AMB/IMP), location, status transitions
- `crates/core/src/wards.rs` — ward CRUD + bed assignment handlers
- `frontend/src/routes/wards/+page.svelte` — ward admin
- `frontend/src/routes/inpatients/+page.svelte` — inpatient dashboard
- Encounter intake forms updated with OPD/IPD radio
- Admission: Encounter.status → `in-progress`, Encounter.location → ward/bed
- Discharge: Encounter.status → `finished`, Encounter.period.end → timestamp

---

## Epic P3-B: Patient Identity Completeness (3-4 days)

Smallest, highest-value gap. Unblocks registry quality before IPD.

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3B-T01 | Hospital number auto-generation (PTK-{year}-{####}) | 1d | — |
| P3B-T02 | Next-of-kin field (Patient.contact) | 0.5d | — |
| P3B-T03 | DOB/age override (estimate birthDate from age) | 0.5d | — |
| P3B-T04 | Leadership/household head field | 0.5d | — |
| P3B-T05 | Clinician attribution hardening (reject unauthenticated, add provenance extension) | 0.5d | — |
| P3B-T06 | Registration form UI update (all fields above) | 1d | P3B-T01–T05 |

### Deliverables

- Hospital number: `PTK-2026-0001` format, stored as `Patient.identifier[system=hospital-no]`, sequential per year in a `sequences` table
- Next-of-kin: `Patient.contact[]` with name, phone, relationship
- Age override: if DOB unknown, user enters age → server calculates approximate birthDate → marks as estimated via extension
- Leadership: `Patient.extension[leadership-role]` (household head, community leader)
- Auth: `create_patient` returns 401 if no session cookie; Patient JSON gets `provenance:registered-by` extension with clinician UUID

---

## Epic P3-C: Staff Directory (4-5 days)

Needed before IPD care-team attribution.

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3C-T01 | /api/clinicians CRUD handlers (GET list, POST create, PATCH update, DELETE deactivate) | 1.5d | — |
| P3C-T02 | RBAC enforcement (Admin + ManageClinicians permission) | 0.5d | P3C-T01 |
| P3C-T03 | Frontend /staff page (list + add + edit + deactivate) | 1.5d | P3C-T01 |
| P3C-T04 | CSV/JSON export of staff | 1d | P3C-T01 |
| P3C-T05 | Wire to nav drawer | 0.5d | P3C-T03 |

### Deliverables

- `crates/core/src/staff.rs` — staff management handlers
- `frontend/src/routes/staff/+page.svelte` — staff directory with 7 cadres
- Roles enforced: only Admin can create/edit/deactivate clinicians
- Export: `GET /api/clinicians/export.csv` and `.json`
- Nav: "Staff" added to drawer

---

## Epic P3-D: Surveillance Dashboard (4-5 days)

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3D-T01 | Fix age bands to 0-1, 1-4, 5-15, 15+ | 0.5d | — |
| P3D-T02 | Condition aggregation dashboard (Dx × OPD/IPD matrix) | 1.5d | P3A-T04 |
| P3D-T03 | CSV export endpoint for all dashboards | 1d | — |
| P3D-T04 | Custom conditions (user-defined disease tracking) | 1.5d | — |

### Deliverables

- Age bands: 0-1, 1-4, 5-15, 15+ (Zambian HMIS standard)
- New dashboard: `condition_matrix` — table of diagnoses (ICD-10 chapters) × encounter class (OPD/IPD), filterable by date range, department
- `GET /api/dashboards/{id}/export.csv` — streams CSV
- Custom conditions: admin can define named conditions → system auto-tracks Condition resources matching that definition
- Dashboard UI: export button per dashboard, custom condition admin panel

---

## Epic P3-E: Encounter Intake Enhancements (3-4 days)

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3E-T01 | OPD/IPD toggle on triage form | 0.5d | P3A-T04 |
| P3E-T02 | Medicine reference table (ZEML seed) | 1.5d | — |
| P3E-T03 | Medication typeahead endpoint + UI | 1d | P3E-T02 |
| P3E-T04 | Free-text prescription as primary input | 0.5d | P3E-T03 |

### Deliverables

- `crates/core/src/medications.rs` — medication dictionary CRUD
- `migrations/medications_seed.sql` — Zambia Essential Medicines List
- `GET /api/medications?q=` — typeahead search
- Prescription form: free-text first, ATC code auto-filled from dictionary when matched
- OPD/IPD radio on triage and consultation forms

---

## Epic P3-F: Patient Registry Enhancements (3-4 days)

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3F-T01 | Name search (?name= parameter) | 1d | — |
| P3F-T02 | Department/disease filters | 1d | P3A-T04 |
| P3F-T03 | Patient archiving (active=false) | 0.5d | — |
| P3F-T04 | Print/PDF patient record | 1.5d | — |

### Deliverables

- Backend: `list_patients` accepts `?name=` (case-insensitive prefix on family/given/text)
- Backend: `?department=` and `?condition=` filters
- `POST /api/patients/{id}/archive` — creates new version with `active=false`
- Print view: CSS `@media print` stylesheet + "Print" button on patient detail
- Optional: server-side PDF generation via `printpdf` crate

---

## Epic P3-G: Backup/Export Parity (2 days)

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3G-T01 | /api/export/patients.csv endpoint | 1d | — |
| P3G-T02 | /api/export/patients.json endpoint | 0.5d | — |
| P3G-T03 | Export buttons on UI | 0.5d | P3G-T01 |

### Deliverables

- `crates/core/src/export.rs` — streaming CSV/JSON export handlers
- CSV: columns = hospital_no, smartcard, nrc, name, gender, dob, phone, district, active
- JSON: full FHIR Bundle (no pagination limit, all patients)
- Buttons on `/patients` page and dashboards

---

## Epic P3-H: Compliance Hardening (parallel, 6-8 days)

### Tasks

| ID | Task | Effort | Depends on |
|---|---|---|---|
| P3H-T01 | Reject unauthenticated writes | 0.5d | — |
| P3H-T02 | Audit log endpoint (GET /api/audit-log) | 1.5d | — |
| P3H-T03 | System audit events (clinician create/revoke, sync, archive) | 1.5d | P3C-T01 |
| P3H-T04 | Audit log UI (/audit page) | 1d | P3H-T02 |
| P3H-T05 | Consent resource + UI | 1.5d | — |
| P3H-T06 | Retention/redaction design + tooling | 1.5d | — |

### Deliverables

- `create_patient` and `create_resource` return 401 if no session
- `crates/core/src/audit.rs` — audit log handler returning envelope metadata (author, timestamp, kind) without decrypting payloads
- `GET /api/audit-log?resource_id=&clinician_id=&from=&to=` — paginated, gated by `ViewAuditLog` permission
- `frontend/src/routes/audit/+page.svelte` — admin/auditor-only audit trail viewer
- System audit events emitted on clinician create/deactivate, sync completion, patient archive
- `Consent` FHIR resource modelled; Patient detail page shows consent status; default deny for HIV/mental health compartments

---

## Sequencing

```
Week 1-2:  P3-B (patient identity, 3-4d) + P3-C (staff directory, 4-5d)
           → unblocks everything downstream
Week 2-3:  P3-A (IPD module, 7-10d)
           → biggest piece, starts after identity is complete
Week 3-4:  P3-D (surveillance, 4-5d) + P3-E (encounter intake, 3-4d)
           → depends on IPD for OPD/IPD split
Week 4:    P3-F (registry enhancements, 3-4d) + P3-G (export, 2d)
           → depends on identity + encounter changes
Parallel:  P3-H (compliance, 6-8d)
           → runs alongside everything
```

**Total: ~34-45 engineer-days (~7-9 weeks)**

## Quick wins (can do immediately, ≤1 day each)

1. **Fix age bands** in `analytics.rs` to 0-1/1-4/5-15/15+ (1 hour)
2. **Reject unauthenticated writes** — return 401 instead of `ClinicianId::new()` (1 hour)
3. **Add `/api/export/patients.csv`** endpoint (½ day)
