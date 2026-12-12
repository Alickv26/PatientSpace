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
    type Condition,
    type Encounter,
    type Observation,
  } from '$lib/api/resources';
  import { onMount } from 'svelte';

  let patient = $state<Patient | null>(null);
  let patientId = $derived(page.url.searchParams.get('patient') ?? '');
  let encounterId = $derived(page.url.searchParams.get('encounter') ?? '');

  let diagnosisText = $state('');
  let icd10Code = $state('');
  let notes = $state('');
  let plan = $state('');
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

  async function submit(e: Event) {
    e.preventDefault();
    error = '';
    if (!patient) {
      error = 'No patient selected. Open consultation from a patient record.';
      return;
    }
    if (!encounterId) {
      error = 'No encounter selected. Start triage first so the consultation links to an encounter.';
      return;
    }
    if (!diagnosisText.trim() && !icd10Code.trim()) {
      error = 'Enter a diagnosis (text or ICD-10 code) before saving.';
      return;
    }

    saving = true;
    try {
      const now = new Date().toISOString();
      const diagnosis = diagnosisText.trim();
      const icd = icd10Code.trim();
      const combinedNotes = [notes.trim(), plan.trim()]
        .filter(Boolean)
        .join('\n\n');

      await createResource<Condition>('Condition', {
        resourceType: 'Condition',
        clinicalStatus: {
          coding: [
            {
              system: 'http://terminology.hl7.org/CodeSystem/condition-clinical',
              code: 'active',
              display: 'Active',
            },
          ],
        },
        verificationStatus: {
          coding: [
            {
              system: 'http://terminology.hl7.org/CodeSystem/condition-ver-status',
              code: 'confirmed',
              display: 'Confirmed',
            },
          ],
        },
        category: [
          {
            coding: [
              {
                system: 'http://terminology.hl7.org/CodeSystem/condition-category',
                code: 'encounter-diagnosis',
                display: 'Encounter Diagnosis',
              },
            ],
          },
        ],
        code: {
          coding: icd
            ? [
                {
                  system: 'http://hl7.org/fhir/sid/icd-10',
                  code: icd,
                  display: diagnosis || icd,
                },
              ]
            : [],
          text: diagnosis || icd,
        },
        subject: patientReference(patient.id),
        encounter: encounterReference(encounterId),
        recordedDate: now,
        ...(combinedNotes ? { note: [{ text: combinedNotes }] } : {}),
      });

      if (combinedNotes) {
        await createResource<Observation>('Observation', {
          resourceType: 'Observation',
          status: 'final',
          category: [
            {
              coding: [
                {
                  system: 'http://terminology.hl7.org/CodeSystem/observation-category',
                  code: 'survey',
                  display: 'Survey',
                },
              ],
            },
          ],
          code: {
            coding: [
              {
                system: 'http://patientspace.org/fhir/CodeSystem/clinical-note',
                code: 'consultation-note',
                display: 'Consultation note',
              },
            ],
            text: 'Consultation note',
          },
          subject: patientReference(patient.id),
          encounter: encounterReference(encounterId),
          effectiveDateTime: now,
          valueString: combinedNotes,
        });
      }

      // Move the encounter from triage (`arrived`) to consultation.
      try {
        const encounter = await getResource<Encounter>('Encounter', encounterId);
        if (encounter.status === 'arrived') {
          await updateResource<Encounter>('Encounter', encounterId, {
            ...encounter,
            status: 'in-progress',
          });
        }
      } catch {
        // The diagnosis is already saved; a failed status change should not
        // block the workflow. Surface it only via the console.
        console.warn('Could not update encounter status');
      }

      saved = true;
      await goto(
        `/encounters/prescribe?patient=${encodeURIComponent(patient.id)}&encounter=${encodeURIComponent(encounterId)}`,
      );
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to save consultation';
    } finally {
      saving = false;
    }
  }
</script>

<div class="flex items-center mb-4 gap-2">
  <a href="/patients"><button>← Back</button></a>
  <h1 style="font-size:20px;font-weight:700;margin:0;flex:1">Consultation</h1>
</div>

{#if patient}
  <div class="card" style="background:var(--ps-bg)">
    <strong>{displayName(patient)}</strong>
    <span class="muted"> · {patient.gender ?? '—'} · {patient.birthDate ?? 'DOB unknown'}</span>
  </div>
{/if}

<form onsubmit={submit} style="display:grid;gap:16px">
  <div class="card">
    <h2>Diagnosis</h2>
    <div class="form-group">
      <label>Diagnosis (text)</label>
      <input bind:value={diagnosisText} placeholder="e.g., Essential hypertension" />
    </div>
    <div class="form-group">
      <label>ICD-10 code</label>
      <input bind:value={icd10Code} placeholder="e.g., I10" style="font-family:monospace" />
    </div>
  </div>

  <div class="card">
    <h2>Notes</h2>
    <div class="form-group">
      <label>Clinical notes</label>
      <textarea bind:value={notes} rows="4" placeholder="Examination findings, history..."></textarea>
    </div>
    <div class="form-group">
      <label>Plan</label>
      <textarea bind:value={plan} rows="3" placeholder="Treatment plan, follow-up..."></textarea>
    </div>
  </div>

  {#if error}
    <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">
      {error}
    </div>
  {/if}

  <button class="primary w-full" type="submit" style="min-height:48px" disabled={saving || !patient}>
    {saving ? 'Saving…' : 'Save consultation'}
  </button>
  {#if saved}
    <p class="muted text-center">Consultation saved. Opening prescription…</p>
  {/if}
</form>
