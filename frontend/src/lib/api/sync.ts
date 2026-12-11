// Typed client for the core sync-status endpoint.

export interface SyncStatus {
  facility_id: string;
  enabled: boolean;
  hub_url: string | null;
  running: boolean;
  total_envelopes: number;
  pending_push: number;
  last_push_watermark_unix_ms: number | null;
  last_attempt_unix_ms: number | null;
  last_success_unix_ms: number | null;
  last_error: string | null;
  last_envelopes_pushed: number;
  last_envelopes_pulled: number;
  last_envelopes_rejected: number;
}

export async function getSyncStatus(): Promise<SyncStatus> {
  const r = await fetch('/api/sync/status');
  if (!r.ok) {
    throw new Error(`sync status failed: ${r.status}`);
  }
  return r.json();
}
