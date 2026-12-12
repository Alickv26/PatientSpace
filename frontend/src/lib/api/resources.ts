// Typed client for the generic FHIR resource endpoints.
//
// `patientspace-core` exposes `GET/POST /fhir/{type}` and
// `GET/PUT /fhir/{type}/{id}`. This module wraps them with the subset of
// resource shapes the clinical workflow uses, plus a scoping query builder.
//
// Patient scoping is a privacy boundary: every read on a patient detail page
// must pass `patient=<id>` so another patient's records can never appear.

export interface Coding {
  system?: string;
  code?: string;
  display?: string;
}

export interface CodeableConcept {
  coding?: Coding[];
  text?: string;
}

export interface Reference {
  reference?: string;
  display?: string;
  type?: string;
}

export interface Period {
  start?: string;
  end?: string;
}

export interface FhirResource {
  resourceType: string;
  id: string;
  [key: string]: unknown;
}

export interface Encounter extends FhirResource {
  resourceType: 'Encounter';
  status?: string;
  class?: Coding;
  subject?: Reference;
  period?: Period;
  reasonCode?: CodeableConcept[];
  priority?: CodeableConcept;
}

export interface Observation extends FhirResource {
  resourceType: 'Observation';
  status?: string;
  category?: CodeableConcept[];
  code?: CodeableConcept;
  subject?: Reference;
  encounter?: Reference;
  effectiveDateTime?: string;
  valueQuantity?: { value?: number; unit?: string; system?: string; code?: string };
  valueString?: string;
  component?: Array<{
    code?: CodeableConcept;
    valueQuantity?: { value?: number; unit?: string };
  }>;
}

export interface Condition extends FhirResource {
  resourceType: 'Condition';
  clinicalStatus?: CodeableConcept;
  verificationStatus?: CodeableConcept;
  category?: CodeableConcept[];
  code?: CodeableConcept;
  subject?: Reference;
  encounter?: Reference;
  recordedDate?: string;
  note?: Array<{ text?: string }>;
}

export interface MedicationRequest extends FhirResource {
  resourceType: 'MedicationRequest';
  status?: string;
  intent?: string;
  medicationCodeableConcept?: CodeableConcept;
  subject?: Reference;
  encounter?: Reference;
  authoredOn?: string;
  dosageInstruction?: Array<{
    text?: string;
    timing?: { repeat?: { frequency?: number; period?: number; periodUnit?: string } };
    doseAndRate?: Array<{ doseQuantity?: { value?: number; unit?: string } }>;
  }>;
  dispenseRequest?: {
    quantity?: { value?: number; unit?: string };
    expectedSupplyDuration?: { value?: number; unit?: string };
  };
  note?: Array<{ text?: string }>;
}

export interface MedicationDispense extends FhirResource {
  resourceType: 'MedicationDispense';
  status?: string;
  medicationCodeableConcept?: CodeableConcept;
  subject?: Reference;
  context?: Reference;
  authorizingPrescription?: Reference[];
  quantity?: { value?: number; unit?: string };
  whenHandedOver?: string;
  note?: Array<{ text?: string }>;
}

export interface Bundle<T> {
  resourceType: 'Bundle';
  type?: string;
  total: number;
  entry?: Array<{ resource: T }>;
}

export interface ResourceQuery {
  count?: number;
  offset?: number;
  /** Patient id in `U-...`, bare, or `Patient/U-...` form. */
  patient?: string;
  /** Encounter id in `Encounter/...` or bare form. */
  encounter?: string;
  /** LOINC / ICD-10 / ATC code, or `system|code`. */
  code?: string;
  status?: string;
  /** Inclusive lower bound, `YYYY-MM-DD` or RFC 3339. */
  dateFrom?: string;
  /** Inclusive upper bound, `YYYY-MM-DD` or RFC 3339. */
  dateTo?: string;
  identifier?: string;
}

function buildQuery(params: ResourceQuery): string {
  const qs = new URLSearchParams();
  qs.set('_count', String(params.count ?? 50));
  qs.set('_offset', String(params.offset ?? 0));
  if (params.patient) qs.set('patient', params.patient);
  if (params.encounter) qs.set('encounter', params.encounter);
  if (params.code) qs.set('code', params.code);
  if (params.status) qs.set('status', params.status);
  if (params.dateFrom) qs.set('date_from', params.dateFrom);
  if (params.dateTo) qs.set('date_to', params.dateTo);
  if (params.identifier) qs.set('identifier', params.identifier);
  return qs.toString();
}

async function readError(r: Response, action: string): Promise<Error> {
  const text = await r.text().catch(() => '');
  let detail = text;
  try {
    const body = JSON.parse(text);
    detail = body?.issue?.[0]?.diagnostics ?? text;
  } catch {
    // Keep raw text.
  }
  return new Error(`${action} failed: ${r.status} ${detail}`);
}

export async function listResources<T extends FhirResource>(
  type: string,
  params: ResourceQuery = {},
): Promise<{ resources: T[]; total: number }> {
  const r = await fetch(`/fhir/${encodeURIComponent(type)}?${buildQuery(params)}`);
  if (!r.ok) throw await readError(r, `listResources(${type})`);
  const body: Bundle<T> = await r.json();
  return {
    resources: body.entry?.map((e) => e.resource) ?? [],
    total: body.total ?? 0,
  };
}

export async function getResource<T extends FhirResource>(
  type: string,
  id: string,
): Promise<T> {
  const r = await fetch(`/fhir/${encodeURIComponent(type)}/${encodeURIComponent(id)}`);
  if (!r.ok) throw await readError(r, `getResource(${type}/${id})`);
  return r.json();
}

export async function createResource<T extends FhirResource>(
  type: string,
  resource: Record<string, unknown>,
): Promise<T> {
  const r = await fetch(`/fhir/${encodeURIComponent(type)}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/fhir+json' },
    body: JSON.stringify(resource),
  });
  if (!r.ok) throw await readError(r, `createResource(${type})`);
  return r.json();
}

export async function updateResource<T extends FhirResource>(
  type: string,
  id: string,
  resource: Record<string, unknown>,
): Promise<T> {
  const r = await fetch(
    `/fhir/${encodeURIComponent(type)}/${encodeURIComponent(id)}`,
    {
      method: 'PUT',
      headers: { 'Content-Type': 'application/fhir+json' },
      body: JSON.stringify(resource),
    },
  );
  if (!r.ok) throw await readError(r, `updateResource(${type}/${id})`);
  return r.json();
}

/** Reduce a FHIR reference to its bare id (`Patient/U-1` → `U-1`). */
export function referenceId(reference: Reference | string | undefined): string | undefined {
  const raw = typeof reference === 'string' ? reference : reference?.reference;
  if (!raw) return undefined;
  const withoutUrn = raw.startsWith('urn:uuid:') ? raw.slice('urn:uuid:'.length) : raw;
  return withoutUrn.split('/').pop();
}

/** Display text for a CodeableConcept. */
export function codeText(concept: CodeableConcept | undefined): string {
  if (!concept) return '—';
  return concept.text ?? concept.coding?.[0]?.display ?? concept.coding?.[0]?.code ?? '—';
}

/** Build a `Patient/{id}` reference. */
export function patientReference(id: string): Reference {
  return { reference: `Patient/${id}` };
}

/** Build an `Encounter/{id}` reference. */
export function encounterReference(id: string): Reference {
  return { reference: `Encounter/${id}` };
}
