<script lang="ts">
  import { onMount } from 'svelte';
  import { page } from '$app/state';
  import {
    getPatient,
    smartcardNo,
    nrc,
    displayName,
    phone,
    hasConflict,
    type Patient,
  } from '$lib/api/patient';
  import {
    listResources,
    codeText,
    type Encounter,
    type Observation,
    type MedicationRequest,
  } from '$lib/api/resources';

  let patient = $state<Patient | null>(null);
  let loading = $state(true);
  let error = $state('');
  let activeTab = $state<'encounters' | 'observations' | 'medications'>('encounters');

  let encounters = $state<Encounter[]>([]);
  let observations = $state<Observation[]>([]);
  let medications = $state<MedicationRequest[]>([]);

  let id = $derived(page.params.id);

  async function load() {
    loading = true;
    error = '';
    try {
      patient = await getPatient(id);

      // Scope every clinical query to this patient. Passing the patient id
      // (rather than fetching everything) is the privacy boundary: another
      // patient's resources must never appear here.
      const [enc, obs, med] = await Promise.all([
        listResources<Encounter>('Encounter', { patient: patient.id, count: 100 }).catch(() => null),
        listResources<Observation>('Observation', { patient: patient.id, count: 100 }).catch(() => null),
        listResources<MedicationRequest>('MedicationRequest', { patient: patient.id, count: 100 }).catch(() => null),
      ]);

      encounters = enc?.resources ?? [];
      observations = obs?.resources ?? [];
      medications = med?.resources ?? [];
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to load patient';
    } finally {
      loading = false;
    }
  }

  onMount(load);

  function encounterReason(e: Encounter): string {
    return e.reasonCode?.[0]?.text ?? codeText(e.reasonCode?.[0]);
  }

  function encounterDate(e: Encounter): string {
    return e.period?.start ? new Date(e.period.start).toLocaleDateString() : '—';
  }

  function observationDisplay(o: Observation): string {
    const code = codeText(o.code);
    const value = o.valueQuantity?.value ?? o.valueString ?? '—';
    const unit = o.valueQuantity?.unit ?? '';
    return `${code}: ${value} ${unit}`.trim();
  }

  function observationDate(o: Observation): string {
    return o.effectiveDateTime ? new Date(o.effectiveDateTime).toLocaleDateString() : '—';
  }

  function medicationDisplay(m: MedicationRequest): string {
    return codeText(m.medicationCodeableConcept);
  }
</script>

<div class="flex items-center mb-4 gap-2">
  <a href="/patients"><button>← Back</button></a>
</div>

{#if loading}
  <div class="card"><p class="muted">Loading...</p></div>
{:else if error}
  <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">
    {error}
  </div>
{:else if patient}
  <div class="card">
    <h1 style="font-size:22px;font-weight:700;margin:0 0 4px">{displayName(patient)}</h1>
    <p class="muted" style="margin:0">
      {patient.gender ?? '—'} · {patient.birthDate ?? 'DOB unknown'}
    </p>
  </div>

  {#if hasConflict(patient)}
    <div class="card" style="border-color:var(--ps-accent);background:var(--ps-accent-bg)">
      <strong>⚠️ Conflict detected</strong> — this patient record has concurrent
      edits from multiple facilities. Review in the
      <a href="/conflicts">conflict queue</a>.
    </div>
  {/if}

  <div class="card">
    <h2>Demographics</h2>
    <div class="form-grid cols-2">
      <div>
        <div class="muted" style="font-size:11px;text-transform:uppercase">Smartcard</div>
        <div style="font-size:15px">{smartcardNo(patient) ?? '—'}</div>
      </div>
      <div>
        <div class="muted" style="font-size:11px;text-transform:uppercase">NRC</div>
        <div style="font-size:15px">{nrc(patient) ?? '—'}</div>
      </div>
      <div>
        <div class="muted" style="font-size:11px;text-transform:uppercase">Phone</div>
        <div style="font-size:15px">{phone(patient) ?? '—'}</div>
      </div>
      <div>
        <div class="muted" style="font-size:11px;text-transform:uppercase">Date of birth</div>
        <div style="font-size:15px">{patient.birthDate ?? '—'}</div>
      </div>
      <div>
        <div class="muted" style="font-size:11px;text-transform:uppercase">Gender</div>
        <div style="font-size:15px">{patient.gender ?? '—'}</div>
      </div>
      <div>
        <div class="muted" style="font-size:11px;text-transform:uppercase">Patient ID</div>
        <div style="font-family:monospace;font-size:12px;word-break:break-all">{patient.id}</div>
      </div>
    </div>
  </div>

  <div class="card">
    <div class="tabs">
      <button class="tab" class:active={activeTab === 'encounters'} onclick={() => (activeTab = 'encounters')}>
        Encounters ({encounters.length})
      </button>
      <button class="tab" class:active={activeTab === 'observations'} onclick={() => (activeTab = 'observations')}>
        Observations ({observations.length})
      </button>
      <button class="tab" class:active={activeTab === 'medications'} onclick={() => (activeTab = 'medications')}>
        Medications ({medications.length})
      </button>
    </div>

    {#if activeTab === 'encounters'}
      {#if encounters.length > 0}
        <div class="table-wrap">
          <table class="data">
            <thead>
              <tr><th>Date</th><th>Reason</th><th>Status</th><th></th></tr>
            </thead>
            <tbody>
              {#each encounters as e (e.id)}
                <tr>
                  <td>{encounterDate(e)}</td>
                  <td>{encounterReason(e)}</td>
                  <td>{e.status ?? '—'}</td>
                  <td>
                    <a href={`/encounters/consultation?patient=${encodeURIComponent(patient.id)}&encounter=${encodeURIComponent(e.id)}`}>
                      <button>Consult</button>
                    </a>
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <p class="muted">No encounters recorded yet.</p>
      {/if}
      <a href="/encounters/triage?patient={patient.id}">
        <button class="primary mt-2">Start triage encounter</button>
      </a>
    {:else if activeTab === 'observations'}
      {#if observations.length > 0}
        <div class="table-wrap">
          <table class="data">
            <thead>
              <tr><th>Date</th><th>Observation</th></tr>
            </thead>
            <tbody>
              {#each observations as o (o.id)}
                <tr>
                  <td>{observationDate(o)}</td>
                  <td>{observationDisplay(o)}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <p class="muted">No observations recorded yet.</p>
      {/if}
    {:else if activeTab === 'medications'}
      {#if medications.length > 0}
        <div class="table-wrap">
          <table class="data">
            <thead>
              <tr><th>Medication</th><th>Status</th><th></th></tr>
            </thead>
            <tbody>
              {#each medications as m (m.id)}
                <tr>
                  <td>{medicationDisplay(m)}</td>
                  <td>{m.status ?? '—'}</td>
                  <td>
                    {#if m.status !== 'completed' && m.status !== 'cancelled'}
                      <a href={`/pharmacy/dispense?patient=${encodeURIComponent(patient.id)}&encounter=${encodeURIComponent(m.encounter?.reference?.split('/').pop() ?? '')}&request=${encodeURIComponent(m.id)}`}>
                        <button>Dispense</button>
                      </a>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {:else}
        <p class="muted">No medications prescribed yet.</p>
      {/if}
      <p class="muted" style="margin-top:12px">
        Prescriptions are created during a consultation. Start triage to begin the workflow.
      </p>
    {/if}
  </div>
{/if}
