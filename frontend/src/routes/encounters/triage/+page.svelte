<script lang="ts">
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { getPatient, displayName, type Patient } from '$lib/api/patient';
  import {
    createResource,
    patientReference,
    encounterReference,
    type Encounter,
    type Observation,
  } from '$lib/api/resources';
  import { onMount } from 'svelte';

  let patient = $state<Patient | null>(null);
  let patientId = $derived(page.url.searchParams.get('patient') ?? '');

  let bpSystolic = $state('');
  let bpDiastolic = $state('');
  let heartRate = $state('');
  let temperature = $state('');
  let weight = $state('');
  let complaint = $state('');
  let triageCategory = $state<'emergency' | 'urgent' | 'standard' | 'low'>('standard');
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

  function categoryLabel(value: string): string {
    return categories.find((c) => c.value === value)?.label ?? value;
  }

  /** Build a vital-sign Observation tied to the encounter. */
  function vitalObservation(
    encounterId: string,
    code: string,
    display: string,
    value: number,
    unit: string,
    when: string,
  ): Omit<Observation, 'id'> {
    return {
      resourceType: 'Observation',
      status: 'final',
      category: [
        {
          coding: [
            {
              system: 'http://terminology.hl7.org/CodeSystem/observation-category',
              code: 'vital-signs',
              display: 'Vital Signs',
            },
          ],
        },
      ],
      code: { coding: [{ system: 'http://loinc.org', code, display }] },
      subject: patientReference(patient!.id),
      encounter: encounterReference(encounterId),
      effectiveDateTime: when,
      valueQuantity: { value, unit },
    };
  }

  async function submit(e: Event) {
    e.preventDefault();
    error = '';
    if (!patient) {
      error = 'No patient selected. Open triage from a patient record.';
      return;
    }

    saving = true;
    try {
      const now = new Date().toISOString();
      const reason = complaint.trim();

      const encounter = await createResource<Encounter>('Encounter', {
        resourceType: 'Encounter',
        status: 'arrived',
        class: {
          system: 'http://terminology.hl7.org/CodeSystem/v3-ActCode',
          code: 'AMB',
          display: 'ambulatory',
        },
        subject: patientReference(patient.id),
        period: { start: now },
        priority: {
          coding: [
            {
              system: 'http://patientspace.org/fhir/CodeSystem/triage-category',
              code: triageCategory,
              display: categoryLabel(triageCategory),
            },
          ],
          text: categoryLabel(triageCategory),
        },
        ...(reason ? { reasonCode: [{ text: reason }] } : {}),
      });

      const observations: Array<Omit<Observation, 'id'>> = [];
      const sys = Number(bpSystolic);
      const dia = Number(bpDiastolic);
      if (bpSystolic !== '' && bpDiastolic !== '' && !Number.isNaN(sys) && !Number.isNaN(dia)) {
        observations.push({
          resourceType: 'Observation',
          status: 'final',
          category: [
            {
              coding: [
                {
                  system: 'http://terminology.hl7.org/CodeSystem/observation-category',
                  code: 'vital-signs',
                  display: 'Vital Signs',
                },
              ],
            },
          ],
          code: {
            coding: [
              {
                system: 'http://loinc.org',
                code: '85354-9',
                display: 'Blood pressure panel with all children optional',
              },
            ],
          },
          subject: patientReference(patient.id),
          encounter: encounterReference(encounter.id),
          effectiveDateTime: now,
          component: [
            {
              code: { coding: [{ system: 'http://loinc.org', code: '8480-6', display: 'Systolic blood pressure' }] },
              valueQuantity: { value: sys, unit: 'mmHg' },
            },
            {
              code: { coding: [{ system: 'http://loinc.org', code: '8462-4', display: 'Diastolic blood pressure' }] },
              valueQuantity: { value: dia, unit: 'mmHg' },
            },
          ],
        });
      }
      const hr = Number(heartRate);
      if (heartRate !== '' && !Number.isNaN(hr)) {
        observations.push(vitalObservation(encounter.id, '8867-4', 'Heart rate', hr, 'beats/min', now));
      }
      const temp = Number(temperature);
      if (temperature !== '' && !Number.isNaN(temp)) {
        observations.push(vitalObservation(encounter.id, '8310-5', 'Body temperature', temp, '°C', now));
      }
      const wt = Number(weight);
      if (weight !== '' && !Number.isNaN(wt)) {
        observations.push(vitalObservation(encounter.id, '29463-7', 'Body weight', wt, 'kg', now));
      }
      if (reason) {
        observations.push({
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
                system: 'http://patientspace.org/fhir/CodeSystem/presenting-complaint',
                code: 'presenting-complaint',
                display: 'Presenting complaint',
              },
            ],
            text: 'Presenting complaint',
          },
          subject: patientReference(patient.id),
          encounter: encounterReference(encounter.id),
          effectiveDateTime: now,
          valueString: reason,
        });
      }

      for (const observation of observations) {
        await createResource<Observation>('Observation', observation);
      }

      saved = true;
      await goto(
        `/encounters/consultation?patient=${encodeURIComponent(patient.id)}&encounter=${encodeURIComponent(encounter.id)}`,
      );
    } catch (err) {
      error = err instanceof Error ? err.message : 'Failed to save triage';
    } finally {
      saving = false;
    }
  }

  const categories = [
    { value: 'emergency', label: 'Emergency', desc: 'Red — immediate', cls: 'emergency' },
    { value: 'urgent', label: 'Urgent', desc: 'Orange — under 10 min', cls: 'urgent' },
    { value: 'standard', label: 'Standard', desc: 'Yellow — under 1 hr', cls: 'standard' },
    { value: 'low', label: 'Low', desc: 'Green — walk-in', cls: 'low' },
  ] as const;
</script>

<div class="flex items-center mb-4 gap-2">
  <a href="/patients"><button>← Back</button></a>
  <h1 style="font-size:20px;font-weight:700;margin:0;flex:1">Triage</h1>
</div>

{#if patient}
  <div class="card" style="background:var(--ps-bg)">
    <strong>{displayName(patient)}</strong>
    <span class="muted"> · {patient.gender ?? '—'} · {patient.birthDate ?? 'DOB unknown'}</span>
  </div>
{/if}

<form onsubmit={submit} style="display:grid;gap:16px">
  <!-- Vitals -->
  <div class="card">
    <h2>Vitals</h2>
    <div class="form-grid cols-4">
      <div class="form-group">
        <label>BP Systolic (mmHg)</label>
        <input type="number" bind:value={bpSystolic} placeholder="120" />
      </div>
      <div class="form-group">
        <label>BP Diastolic (mmHg)</label>
        <input type="number" bind:value={bpDiastolic} placeholder="80" />
      </div>
      <div class="form-group">
        <label>Heart rate (bpm)</label>
        <input type="number" bind:value={heartRate} placeholder="72" />
      </div>
      <div class="form-group">
        <label>Temperature (°C)</label>
        <input type="number" step="0.1" bind:value={temperature} placeholder="36.8" />
      </div>
    </div>
    <div class="form-group">
      <label>Weight (kg)</label>
      <input type="number" step="0.1" bind:value={weight} placeholder="65" />
    </div>
  </div>

  <!-- Complaint -->
  <div class="card">
    <h2>Presenting complaint</h2>
    <div class="form-group">
      <textarea bind:value={complaint} rows="3" placeholder="Patient's main complaint..."></textarea>
    </div>
  </div>

  <!-- Triage category -->
  <div class="card">
    <h2>Triage category</h2>
    <div class="triage-radios">
      {#each categories as cat}
        <label
          class="triage-radio {triageCategory === cat.value ? 'selected ' + cat.cls : ''}"
        >
          <input
            type="radio"
            name="triage"
            value={cat.value}
            bind:group={triageCategory}
            style="width:auto;min-height:auto"
          />
          <div>
            <div style="font-weight:600">{cat.label}</div>
            <div class="muted" style="font-size:13px">{cat.desc}</div>
          </div>
        </label>
      {/each}
    </div>
  </div>

  {#if error}
    <div class="card" style="border-color:var(--ps-danger);color:var(--ps-danger)">
      {error}
    </div>
  {/if}

  <button class="primary w-full" type="submit" style="min-height:48px" disabled={saving || !patient}>
    {saving ? 'Saving…' : 'Save triage'}
  </button>
  {#if saved}
    <p class="muted text-center">Triage saved. Opening consultation…</p>
  {/if}
</form>
