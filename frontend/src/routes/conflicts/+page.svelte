<script lang="ts">
  import { onMount } from 'svelte';
  import {
    listPatients,
    displayName,
    smartcardNo,
    hasConflict,
    type Patient,
  } from '$lib/api/patient';

  let conflicts = $state<Patient[]>([]);
  let loading = $state(true);
  let error = $state('');

  async function load() {
    loading = true;
    error = '';
    try {
      const { patients } = await listPatients({ count: 200 });
      conflicts = patients.filter(hasConflict);
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to load conflicts';
    } finally {
      loading = false;
    }
  }

  onMount(load);
</script>

<div class="flex items-center mb-4 gap-2">
  <h1 style="font-size:22px;font-weight:700;margin:0;flex:1">Conflict queue</h1>
  <button onclick={load} disabled={loading}>{loading ? 'Loading…' : 'Refresh'}</button>
</div>

<div class="card">
  <p class="muted" style="margin:0">
    These patient records have concurrent edits from multiple facilities. Review is
    read-only in this release — resolution tooling is planned for a later phase.
  </p>
</div>

{#if error}
  <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">{error}</div>
{:else if loading}
  <div class="card"><p class="muted">Loading conflicts…</p></div>
{:else if conflicts.length === 0}
  <div class="card"><p class="muted">No unresolved patient conflicts. 🎉</p></div>
{:else}
  <div class="card">
    <div class="table-wrap">
      <table class="data">
        <thead>
          <tr><th>Patient</th><th>Smartcard</th><th>Conflict</th><th></th></tr>
        </thead>
        <tbody>
          {#each conflicts as p (p.id)}
            <tr>
              <td>{displayName(p)}</td>
              <td>{smartcardNo(p) ?? '—'}</td>
              <td>
                {p.extension?.find(
                  (e) => e.url === 'http://patientspace.org/fhir/StructureDefinition/conflict',
                )?.valueString ?? 'Concurrent versions'}
              </td>
              <td><a href={`/patients/${encodeURIComponent(p.id)}`}><button>Open</button></a></td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  </div>
{/if}
