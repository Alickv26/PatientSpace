// Typed wrapper around the SmartCare import API.
//
// The Rust core exposes three admin-only endpoints:
//   POST /api/import/smartcare/dry-run
//   POST /api/import/smartcare/run
//   GET  /api/import/jobs/{id}
//
// When PATIENTSPACE_ADMIN_TOKEN is configured, every request must carry
// `Authorization: Bearer <token>`. The token is kept in sessionStorage so a
// page reload does not force the operator to paste it again, but it is never
// written to disk.

const ADMIN_TOKEN_KEY = 'patientspace-admin-token';

export function getAdminToken(): string {
  if (typeof sessionStorage === 'undefined') return '';
  return sessionStorage.getItem(ADMIN_TOKEN_KEY) ?? '';
}

export function setAdminToken(token: string): void {
  if (typeof sessionStorage === 'undefined') return;
  const trimmed = token.trim();
  if (trimmed) sessionStorage.setItem(ADMIN_TOKEN_KEY, trimmed);
  else sessionStorage.removeItem(ADMIN_TOKEN_KEY);
}

// -----------------------------------------------------------------
// Response shapes (mirror crates/smartcare-adapter/src/validation.rs)
// -----------------------------------------------------------------

export type ValidationStatus = 'pass' | 'warn' | 'fail';

export interface ResourceValidation {
  resource_type: string;
  source_count: number;
  imported_count: number;
  duplicate_count: number;
  failed_count: number;
  missing: number;
}

export interface ImportError {
  resource_type: string;
  source_id: string;
  message: string;
}

export interface ValidationReport {
  status: ValidationStatus;
  resources: ResourceValidation[];
  errors: ImportError[];
  details: string[];
  started_at_unix_ms: number;
  finished_at_unix_ms: number;
}

export interface DryRunResource {
  resource_type: string;
  count: number;
  sample_ids: string[];
}

export interface DryRunReport {
  resources: DryRunResource[];
  total: number;
  errors: ImportError[];
  duration_ms: number;
}

export type JobStatus = 'pending' | 'running' | 'succeeded' | 'failed';

export interface ImportProgress {
  phase: string;
  resource_type: string;
  source_count: number;
  processed: number;
  imported: number;
  duplicates: number;
  failed: number;
}

export interface ImportJob {
  id: string;
  status: JobStatus;
  source_url: string;
  target_url: string;
  created_at_unix_ms: number;
  started_at_unix_ms?: number;
  finished_at_unix_ms?: number;
  progress: ImportProgress;
  report?: ValidationReport;
  error?: string;
}

// -----------------------------------------------------------------
// API functions
// -----------------------------------------------------------------

export interface ImportSourceInput {
  source_url: string;
  bearer_token?: string;
  page_size?: number;
}

function headers(): Record<string, string> {
  const h: Record<string, string> = { 'Content-Type': 'application/json' };
  const token = getAdminToken();
  if (token) h.Authorization = `Bearer ${token}`;
  return h;
}

async function ensureOk(r: Response, what: string): Promise<void> {
  if (r.ok) return;
  let detail = '';
  try {
    const body = await r.json();
    detail =
      body?.issue?.[0]?.diagnostics ??
      body?.error ??
      JSON.stringify(body);
  } catch {
    detail = await r.text().catch(() => '');
  }
  if (r.status === 401) {
    throw new Error(`${what}: admin token missing or invalid (${detail})`);
  }
  if (r.status === 403) {
    throw new Error(
      `${what}: import is disabled because this core is not bound to loopback. ` +
        `Set PATIENTSPACE_ADMIN_TOKEN on the server and enter it above. (${detail})`,
    );
  }
  throw new Error(`${what}: HTTP ${r.status} ${detail}`);
}

/** Count source records without writing anything. */
export async function dryRun(input: ImportSourceInput): Promise<DryRunReport> {
  const r = await fetch('/api/import/smartcare/dry-run', {
    method: 'POST',
    headers: headers(),
    body: JSON.stringify({
      source_url: input.source_url,
      bearer_token: input.bearer_token ?? '',
      page_size: input.page_size ?? 100,
    }),
  });
  await ensureOk(r, 'dry run');
  return r.json();
}

/** Start a background import job. */
export async function startImport(
  input: ImportSourceInput,
): Promise<{ job_id: string; status: JobStatus }> {
  const r = await fetch('/api/import/smartcare/run', {
    method: 'POST',
    headers: headers(),
    body: JSON.stringify({
      source_url: input.source_url,
      bearer_token: input.bearer_token ?? '',
      page_size: input.page_size ?? 100,
    }),
  });
  await ensureOk(r, 'start import');
  return r.json();
}

/** Read an import job's status, live progress, and final report. */
export async function getImportJob(id: string): Promise<ImportJob> {
  const r = await fetch(`/api/import/jobs/${encodeURIComponent(id)}`, {
    headers: headers(),
  });
  await ensureOk(r, 'read import job');
  return r.json();
}

/** Poll a job until it succeeds or fails. `onProgress` runs after each poll. */
export async function waitForImport(
  id: string,
  onProgress?: (job: ImportJob) => void,
  intervalMs = 1000,
): Promise<ImportJob> {
  for (;;) {
    const job = await getImportJob(id);
    onProgress?.(job);
    if (job.status === 'succeeded' || job.status === 'failed') return job;
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
}

export function progressPercent(job: ImportJob): number {
  const total = job.progress.source_count;
  if (!total) return job.status === 'succeeded' ? 100 : 0;
  return Math.min(100, Math.round((job.progress.processed / total) * 100));
}
