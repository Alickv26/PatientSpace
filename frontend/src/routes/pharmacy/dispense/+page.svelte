<script lang="ts">
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { getPatient, displayName, type Patient } from '$lib/api/patient';
  import {
    createResource,
    getResource,
    updateResource,
    patientReference,
    encounterReference,
    codeText,
    type MedicationDispense,
    type MedicationRequest,
  } from '$lib/api/resources';
  import { onMount } from 'svelte';

  let patient = $state<Patient | null>(null);
  let request = $state<MedicationRequest | null>(null);
  let patientId = $derived(page.url.searchParams.get('patient') ?? '');
  let encounterId = $derived(page.url.searchParams.get('encounter') ?? '');
  let requestId = $derived(page.url.searchParams.get('request') ?? '');

  let quantity = $state('');
  let batchNo = $state('');
  let confirmed = $state(false);
  let dispensed = $state(false);
  let saving = $state(false);
  let error = $state('');

  onMount(async () => {
    const tasks: Promise<void>[] = [];
    if (patientId) {
      tasks.push(
        getPatient(patientId)
          .then((p) => {
            patient = p;
          })
          .catch(() => {
            patient = null;
          }),
      );
    }
    if (requestId) {
      tasks.push(
        getResource<MedicationRequest>('MedicationRequest', requestId)
          .then((r) => {
            request = r;
          })
          .catch(() => {
            request = null;
          }),
      );
    }
    await Promise.all(tasks);
  });

  async function submit(e: Event) {
    e.preventDefault();
    if (!confirmed) return;
    error = '';
    if (!patient) {
      error = 'No patient selected. Open dispensing from a prescription.';
      return;
    }
    if (!requestId) {
      error = 'No prescription selected. Open dispensing from a prescription.';
      return;
    }

    saving = true;
    try {
      const now = new Date().toISOString();
      const qty = Number(quantity);
      const batch = batchNo.trim();

      await createResource<MedicationDispense>('MedicationDispense', {
        resourceType: 'MedicationDispense',
        status: 'completed',
        medicationCodeableConcept:
          request?.medicationCodeableConcept ?? { text: 'Prescribed medication' },
        subject: patientReference(patient.id),
        ...(encounterId ? { context: encounterReference(encounterId) } : {}),
        authorizingPrescription: [
          { reference: `MedicationRequest/${requestId}` },
        ],
        ...(quantity !== '' && !Number.isNaN(qty)
          ? { quantity: { value: qty, unit: 'unit' } }
          : {}),
        whenHandedOver: now,
        ...(batch ? { note: [{ text: `Batch: ${batch}` }] } : {}),
      });

      // Mark the authorizing request completed so it no longer shows as active.
      if (request) {
        await updateResource<MedicationRequest>('MedicationRequest', requestId, {
          ...request,
          status: 'completed',
        });
      }

      dispensed = true;
      await goto(`/patients/${encodeURIComponent(patient.id)}`);
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to record dispense';
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex items-center mb-4 gap-2">
  <a href="/patients"><button>← Back</button></a>
  <h1 style="font-size:20px;font-weight:700;margin:0;flex:1">Pharmacy dispense</h1>
</div>

{#if patient}
  <div class="card" style="background:var(--ps-bg)">
    <strong>{displayName(patient)}</strong>
    <span class="muted"> · {patient.gender ?? '—'} · {patient.birthDate ?? 'DOB unknown'}</span>
  </div>
{/if}

{#if request}
  <div class="card">
    <h2>Prescription</h2>
    <div style="font-size:15px">{codeText(request.medicationCodeableConcept)}</div>
    {#if request.dosageInstruction?.[0]?.text}
      <div class="muted" style="font-size:13px">{request.dosageInstruction[0].text}</div>
    {/if}
  </div>
{/if}

<form onsubmit={submit} style="display:grid;gap:16px">
  <div class="card">
    <h2>Dispense details</h2>
    <div class="form-group">
      <label>Quantity dispensed</label>
      <input type="number" bind:value={quantity} placeholder="30" />
    </div>
    <div class="form-group">
      <label>Batch number</label>
      <input bind:value={batchNo} placeholder="e.g., BN-2026-001" style="font-family:monospace" />
    </div>
  </div>

  <div class="card">
    <label class="triage-radio" class:selected.low={confirmed}>
      <input
        type="checkbox"
        bind:checked={confirmed}
        style="width:auto;min-height:auto"
      />
      <span>I confirm the medication and quantity are correct.</span>
    </label>
  </div>

  {#if error}
    <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">
      {error}
    </div>
  {/if}

  <button
    class="primary w-full"
    type="submit"
    disabled={!confirmed || saving || !patient || !requestId}
    style="min-height:48px"
  >
    {saving ? 'Dispensing…' : 'Confirm dispense'}
  </button>
  {#if dispensed}
    <p class="muted text-center">Dispense recorded. Returning to patient record…</p>
  {/if}
</form>
