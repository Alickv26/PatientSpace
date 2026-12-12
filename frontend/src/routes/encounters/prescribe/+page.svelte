<script lang="ts">
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { getPatient, displayName, type Patient } from '$lib/api/patient';
  import {
    createResource,
    patientReference,
    encounterReference,
    type MedicationRequest,
  } from '$lib/api/resources';
  import { onMount } from 'svelte';

  let patient = $state<Patient | null>(null);
  let patientId = $derived(page.url.searchParams.get('patient') ?? '');
  let encounterId = $derived(page.url.searchParams.get('encounter') ?? '');

  let medication = $state('');
  let atcCode = $state('');
  let dose = $state('');
  let frequency = $state('');
  let duration = $state('');
  let saved = $state(false);
  let saving = $state(false);
  let error = $state('');

  onMount(async () => {
    if (patientId) {
      try {
        patient = await getPatient(patientId);
      } catch {
        patient = null;
      }
    }
  });

  function durationDays(value: string): number | undefined {
    const match = value.match(/\d+/);
    return match ? Number(match[0]) : undefined;
  }

  async function submit(e: Event) {
    e.preventDefault();
    error = '';
    if (!patient) {
      error = 'No patient selected. Open prescribing from a consultation.';
      return;
    }
    if (!encounterId) {
      error = 'No encounter selected. Start triage and consultation first.';
      return;
    }
    if (!medication.trim()) {
      error = 'Enter a medication name before prescribing.';
      return;
    }

    saving = true;
    try {
      const now = new Date().toISOString();
      const atc = atcCode.trim();
      const dosageText = [dose.trim(), frequency.trim(), duration.trim() && `for ${duration.trim()}`]
        .filter(Boolean)
        .join(' ');
      const days = durationDays(duration.trim());

      const request = await createResource<MedicationRequest>('MedicationRequest', {
        resourceType: 'MedicationRequest',
        status: 'active',
        intent: 'order',
        medicationCodeableConcept: {
          coding: atc
            ? [
                {
                  system: 'http://www.whocc.no/atc',
                  code: atc,
                  display: medication.trim(),
                },
              ]
            : [],
          text: medication.trim(),
        },
        subject: patientReference(patient.id),
        encounter: encounterReference(encounterId),
        authoredOn: now,
        ...(dosageText
          ? {
              dosageInstruction: [
                {
                  text: dosageText,
                  ...(frequency
                    ? {
                        timing: {
                          repeat: { frequency: 1, period: 1, periodUnit: 'd' },
                        },
                      }
                    : {}),
                },
              ],
            }
          : {}),
        ...(days
          ? {
              dispenseRequest: {
                expectedSupplyDuration: { value: days, unit: 'd' },
              },
            }
          : {}),
      });

      saved = true;
      await goto(
        `/pharmacy/dispense?patient=${encodeURIComponent(patient.id)}&encounter=${encodeURIComponent(encounterId)}&request=${encodeURIComponent(request.id)}`,
      );
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to save prescription';
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex items-center mb-4 gap-2">
  <a href="/patients"><button>← Back</button></a>
  <h1 style="font-size:20px;font-weight:700;margin:0;flex:1">Prescribe</h1>
</div>

{#if patient}
  <div class="card" style="background:var(--ps-bg)">
    <strong>{displayName(patient)}</strong>
    <span class="muted"> · {patient.gender ?? '—'} · {patient.birthDate ?? 'DOB unknown'}</span>
  </div>
{/if}

<form onsubmit={submit} style="display:grid;gap:16px">
  <div class="card">
    <h2>Medication</h2>
    <div class="form-group">
      <label>Medication (name)</label>
      <input bind:value={medication} placeholder="e.g., Amlodipine 5mg" />
    </div>
    <div class="form-group">
      <label>ATC code (WHO Anatomical Therapeutic Chemical)</label>
      <input bind:value={atcCode} placeholder="e.g., C08CA01" style="font-family:monospace" />
    </div>
  </div>

  <div class="card">
    <h2>Dosage</h2>
    <div class="form-grid cols-3">
      <div class="form-group">
        <label>Dose</label>
        <input bind:value={dose} placeholder="1 tablet" />
      </div>
      <div class="form-group">
        <label>Frequency</label>
        <select bind:value={frequency}>
          <option value="">—</option>
          <option value="OD">Once daily (OD)</option>
          <option value="BD">Twice daily (BD)</option>
          <option value="TDS">Three times daily (TDS)</option>
          <option value="QDS">Four times daily (QDS)</option>
          <option value="PRN">As needed (PRN)</option>
        </select>
      </div>
      <div class="form-group">
        <label>Duration</label>
        <input bind:value={duration} placeholder="30 days" />
      </div>
    </div>
  </div>

  {#if error}
    <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">
      {error}
    </div>
  {/if}

  <button class="primary w-full" type="submit" style="min-height:48px" disabled={saving || !patient}>
    {saving ? 'Saving…' : 'Prescribe'}
  </button>
  {#if saved}
    <p class="muted text-center">Prescription saved. Opening dispense…</p>
  {/if}
</form>
