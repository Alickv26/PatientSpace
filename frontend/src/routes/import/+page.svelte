<script lang="ts">
  import { onMount } from 'svelte';
  import {
    dryRun,
    getAdminToken,
    getImportJob,
    progressPercent,
    setAdminToken,
    startImport,
    waitForImport,
    type DryRunReport,
    type ImportJob,
  } from '$lib/api/import';

  let sourceUrl = $state('http://127.0.0.1:9090/fhir');
  let bearerToken = $state('');
  let pageSize = $state(100);
  let adminToken = $state('');

  let dryReport = $state<DryRunReport | null>(null);
  let job = $state<ImportJob | null>(null);
  let busy = $state<'dry' | 'run' | null>(null);
  let error = $state('');
  let jobIdFromUrl = $state('');

  let statusColor = $derived(
    job?.report?.status === 'fail'
      ? 'var(--ps-danger)'
      : job?.report?.status === 'warn'
        ? 'var(--ps-warning)'
        : job?.report?.status === 'pass'
          ? 'var(--ps-success)'
          : 'var(--ps-muted)',
  );

  let disabled = $derived(busy !== null);

  function saveToken() {
    setAdminToken(adminToken);
  }

  function describeError(err: unknown): string {
    if (!(err instanceof Error)) return 'Unknown error';
    const msg = err.message;
    if (msg.includes('Failed to fetch') || msg.includes('NetworkError')) {
      return (
        'Cannot reach patientspace-core. Make sure the core is running, ' +
        'and that the source SmartCare URL is reachable from the core.'
      );
    }
    return msg;
  }

  async function onDryRun() {
    saveToken();
    error = '';
    dryReport = null;
    busy = 'dry';
    try {
      dryReport = await dryRun({
        source_url: sourceUrl.trim(),
        bearer_token: bearerToken,
        page_size: pageSize,
      });
    } catch (err) {
      error = describeError(err);
    } finally {
      busy = null;
    }
  }

  async function onRun() {
    saveToken();
    error = '';
    job = null;
    busy = 'run';
    try {
      const { job_id } = await startImport({
        source_url: sourceUrl.trim(),
        bearer_token: bearerToken,
        page_size: pageSize,
      });
      job = await waitForImport(job_id, (next) => {
        job = next;
      });
      if (job.status === 'failed') {
        error = job.error ?? 'Import failed';
      }
    } catch (err) {
      error = describeError(err);
    } finally {
      busy = null;
    }
  }

  async function resumeJob(id: string) {
    busy = 'run';
    try {
      job = await waitForImport(id, (next) => {
        job = next;
      });
    } catch (err) {
      error = describeError(err);
    } finally {
      busy = null;
    }
  }

  function formatTime(ms?: number): string {
    if (!ms) return '—';
    return new Date(ms).toLocaleTimeString();
  }

  onMount(() => {
    adminToken = getAdminToken();
    const params = new URLSearchParams(window.location.search);
    const id = params.get('job');
    if (id) {
      jobIdFromUrl = id;
      getImportJob(id)
        .then((loaded) => {
          job = loaded;
          if (loaded.status === 'pending' || loaded.status === 'running') {
            resumeJob(id);
          }
        })
        .catch((err) => {
          error = describeError(err);
        });
    }
  });
</script>

<div class="flex items-center justify-between mb-4 flex-wrap gap-2">
  <h1 style="font-size:20px;font-weight:700;margin:0">Import from SmartCare</h1>
  <a href="/patients"><button>← Patients</button></a>
</div>

{#if error}
  <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">
    {error}
  </div>
{/if}

<div class="card">
  <h2>Source</h2>
  <p class="muted" style="margin:0 0 12px;font-size:13px">
    Pulls Patients, Encounters, and Observations from a SmartCare Pro FHIR R4
    endpoint into this facility. Smartcard and NRC numbers are normalized to
    PatientSpace identifiers; the original SmartCare values are kept as
    provenance. Re-running an import is safe — existing records are matched
    and skipped.
  </p>
  <div class="form-group">
    <label for="source-url">SmartCare FHIR base URL</label>
    <input id="source-url" bind:value={sourceUrl} placeholder="http://127.0.0.1:9090/fhir" />
  </div>
  <div class="form-grid cols-2">
    <div class="form-group">
      <label for="source-token">OAuth bearer token (optional)</label>
      <input id="source-token" bind:value={bearerToken} placeholder="SmartCare HIE token" />
    </div>
    <div class="form-group">
      <label for="page-size">Page size</label>
      <input id="page-size" type="number" min="1" max="500" bind:value={pageSize} />
    </div>
  </div>
  <div class="form-group">
    <label for="admin-token">PatientSpace admin token (only if the server requires one)</label>
    <input
      id="admin-token"
      type="password"
      bind:value={adminToken}
      placeholder="PATIENTSPACE_ADMIN_TOKEN"
      autocomplete="off"
    />
  </div>

  <div class="flex gap-2 flex-wrap mt-2">
    <button onclick={onDryRun} disabled={disabled}>
      {busy === 'dry' ? 'Counting…' : 'Dry run'}
    </button>
    <button class="primary" onclick={onRun} disabled={disabled}>
      {busy === 'run' ? 'Importing…' : 'Start import'}
    </button>
  </div>
</div>

{#if dryReport}
  <div class="card">
    <h2>Dry run — {dryReport.total} source record(s)</h2>
    <p class="muted" style="margin:0 0 12px;font-size:13px">
      Nothing has been written. Counted in {dryReport.duration_ms} ms.
    </p>
    <div class="table-wrap">
      <table class="data">
        <thead>
          <tr>
            <th>Resource</th>
            <th>Count</th>
            <th>Sample source ids</th>
          </tr>
        </thead>
        <tbody>
          {#each dryReport.resources as r (r.resource_type)}
            <tr>
              <td>{r.resource_type}</td>
              <td>{r.count}</td>
              <td style="font-family:monospace;font-size:12px">
                {r.sample_ids.length > 0 ? r.sample_ids.join(', ') : '—'}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if dryReport.errors.length > 0}
      <div class="mt-2" style="color:var(--ps-danger);font-size:13px">
        {dryReport.errors.length} page/record error(s) while counting:
        <ul style="margin:6px 0 0;padding-left:20px">
          {#each dryReport.errors.slice(0, 10) as e, i (i)}
            <li>{e.resource_type}{e.source_id ? ` (${e.source_id})` : ''}: {e.message}</li>
          {/each}
        </ul>
      </div>
    {/if}
  </div>
{/if}

{#if job}
  <div class="card">
    <h2>
      Import job
      <span style="font-family:monospace;font-size:12px;color:var(--ps-muted)">
        {job.id.slice(0, 12)}…
      </span>
    </h2>

    <div class="kpi-grid">
      <div class="kpi">
        <div class="label">Status</div>
        <div class="value" style="font-size:14px;color:{statusColor}">
          {job.status === 'succeeded' ? (job.report?.status ?? 'done') : job.status}
        </div>
      </div>
      <div class="kpi">
        <div class="label">Phase</div>
        <div class="value" style="font-size:14px">
          {job.progress.phase || 'starting'}
          {#if job.progress.resource_type}· {job.progress.resource_type}{/if}
        </div>
      </div>
      <div class="kpi">
        <div class="label">Processed</div>
        <div class="value" style="font-size:14px">
          {job.progress.processed}{job.progress.source_count
            ? ` / ${job.progress.source_count}`
            : ''}
        </div>
      </div>
      <div class="kpi">
        <div class="label">Imported / duplicates / failed</div>
        <div class="value" style="font-size:14px">
          {job.progress.imported} / {job.progress.duplicates} / {job.progress.failed}
        </div>
      </div>
    </div>

    {#if job.status === 'pending' || job.status === 'running'}
      <div
        style="height:8px;border-radius:999px;background:var(--ps-border);overflow:hidden"
        role="progressbar"
        aria-valuenow={progressPercent(job)}
        aria-valuemin="0"
        aria-valuemax="100"
        aria-label="Import progress"
      >
        <div
          style="height:100%;width:{progressPercent(job)}%;background:var(--ps-primary);transition:width 200ms"
        ></div>
      </div>
      <p class="muted" style="margin:8px 0 0;font-size:13px">
        {progressPercent(job)}% · started {formatTime(job.started_at_unix_ms)}
      </p>
    {/if}

    {#if job.error}
      <p style="color:var(--ps-danger);font-size:13px;margin:12px 0 0">{job.error}</p>
    {/if}

    {#if job.report}
      <h2 style="margin-top:20px;color:{statusColor}">
        Result: {job.report.status.toUpperCase()}
      </h2>
      <div class="table-wrap">
        <table class="data">
          <thead>
            <tr>
              <th>Resource</th>
              <th>Source</th>
              <th>Imported</th>
              <th>Duplicates</th>
              <th>Failed</th>
              <th>Missing</th>
            </tr>
          </thead>
          <tbody>
            {#each job.report.resources as r (r.resource_type)}
              <tr>
                <td>{r.resource_type}</td>
                <td>{r.source_count}</td>
                <td>{r.imported_count}</td>
                <td>{r.duplicate_count}</td>
                <td style="color:{r.failed_count > 0 ? 'var(--ps-danger)' : 'inherit'}">
                  {r.failed_count}
                </td>
                <td style="color:{r.missing > 0 ? 'var(--ps-danger)' : 'inherit'}">
                  {r.missing}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>

      {#if job.report.errors.length > 0}
        <h2 style="margin-top:16px;color:var(--ps-danger)">
          Failures ({job.report.errors.length})
        </h2>
        <ul style="margin:0;padding-left:20px;font-size:13px">
          {#each job.report.errors.slice(0, 50) as e, i (i)}
            <li>
              <b>{e.resource_type}</b>{e.source_id ? ` · ${e.source_id}` : ''}: {e.message}
            </li>
          {/each}
        </ul>
        {#if job.report.errors.length > 50}
          <p class="muted" style="font-size:13px">
            Showing the first 50 of {job.report.errors.length}. See server logs for the rest.
          </p>
        {/if}
      {/if}

      <p class="muted" style="margin:12px 0 0;font-size:13px">
        Finished {formatTime(job.finished_at_unix_ms)} ·{" "}
        <a href="/patients">View patients</a>
      </p>
    {/if}
  </div>
{/if}

{#if jobIdFromUrl && !job}
  <div class="card"><p class="muted">Loading job {jobIdFromUrl}…</p></div>
{/if}
