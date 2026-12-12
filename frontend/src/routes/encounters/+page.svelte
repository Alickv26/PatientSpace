<script lang="ts">
  import { onMount } from 'svelte';
  import { listPatients, displayName, type Patient } from '$lib/api/patient';
  import {
    listResources,
    referenceId,
    codeText,
    type Encounter,
  } from '$lib/api/resources';

  let encounters = $state<Encounter[]>([]);
  let patientNames = $state<Record<string, string>>({});
  let loading = $state(true);
  let error = $state('');

  async function load() {
    loading = true;
    error = '';
    try {
      const [enc, patients] = await Promise.all([
        listResources<Encounter>('Encounter', { count: 200 }),
        listPatients({ count: 200 }).catch(() => ({ patients: [] as Patient[], total: 0 })),
      ]);
      encounters = [...enc.resources].sort((a, b) =>
        (b.period?.start ?? '').localeCompare(a.period?.start ?? ''),
      );

      const names: Record<string, string> = {};
      for (const p of patients.patients) {
        names[p.id] = displayName(p);
      }
      patientNames = names;
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to load encounters';
    } finally {
      loading = false;
    }
  }

  onMount(load);

  function patientId(e: Encounter): string | undefined {
    return referenceId(e.subject);
  }

  function patientName(e: Encounter): string {
    const id = patientId(e);
    return (id && patientNames[id]) || id || 'Unknown patient';
  }

  function encounterDate(e: Encounter): string {
    return e.period?.start ? new Date(e.period.start).toLocaleString() : '—';
  }

  function encounterType(e: Encounter): string {
    const reason = e.reasonCode?.[0];
    if (reason) return codeText(reason);
    if (e.priority) return codeText(e.priority);
    return e.class?.display ?? e.class?.code ?? '—';
  }
</script>

<div class="flex items-center mb-4 gap-2">
  <h1 style="font-size:22px;font-weight:700;margin:0;flex:1">Encounters</h1>
  <button onclick={load} disabled={loading}>{loading ? 'Loading…' : 'Refresh'}</button>
</div>

{#if error}
  <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">{error}</div>
{:else if loading}
  <div class="card"><p class="muted">Loading encounters…</p></div>
{:else if encounters.length === 0}
  <div class="card">
    <p class="muted">
      No encounters yet. Start one from a patient record (Triage → Consultation → Prescribe).
    </p>
    <a href="/patients"><button class="primary mt-2">Go to patients</button></a>
  </div>
{:else}
  <div class="card">
    <div class="table-wrap">
      <table class="data">
        <thead>
          <tr>
            <th>Date</th>
            <th>Patient</th>
            <th>Reason / type</th>
            <th>Status</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {#each encounters as e (e.id)}
            <tr>
              <td>{encounterDate(e)}</td>
              <td>
                {#if patientId(e)}
                  <a href={`/patients/${encodeURIComponent(patientId(e)!)}`}>{patientName(e)}</a>
                {:else}
                  {patientName(e)}
                {/if}
              </td>
              <td>{encounterType(e)}</td>
              <td>{e.status ?? '—'}</td>
              <td>
                {#if patientId(e)}
                  <a href={`/encounters/consultation?patient=${encodeURIComponent(patientId(e)!)}&encounter=${encodeURIComponent(e.id)}`}>
                    <button>Open</button>
                  </a>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  </div>
{/if}
