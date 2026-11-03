/**
 * Opt-in LAN discovery — the client of `GET/PUT /api/discovery*`.
 *
 * The server (`src/engines/lanscan.rs`) owns the whole safety story: nothing is
 * probed until an operator enables it and names a target, every probe is a GET
 * of a route that answers without side effects, and a sweep is bounded by an
 * address cap, a probe cap and a per-request timeout. What lives here is the
 * operator's side of that contract: the copy that says what turning it on does,
 * and the fact that a finding is a **proposal** — adopting one goes through the
 * same document save as typing a URL by hand, so there is exactly one path by
 * which an endpoint becomes monitored.
 */

import type { EngineType } from '@/types/metrics'

/** One thing that answered, and what proved it. */
export interface DiscoveryFinding {
  /** What the dashboard would dial: `http://host:port`. */
  endpoint: string
  /** The family the routes proved, or null when something answers like an
   *  OpenAI-compatible server without saying which engine sits behind it. */
  engine_type: EngineType | null
  /** Whether `engine_type` rests on a route specific to one family. */
  confident: boolean
  /** The read-only evidence, in words: `GET /metrics reports vllm:* counters`. */
  evidence: string
  /** The endpoint refuses without a credential, so monitoring it needs a key too. */
  needs_key: boolean
}

/** Everything `GET /api/discovery` says. */
export interface DiscoveryStatus {
  enabled: boolean
  targets: string[]
  findings: DiscoveryFinding[]
  scanning: boolean
  /** When the last sweep finished, unix ms; 0 when none has run. */
  last_scan_ms: number
  /** Ports a bare host is dialled on, so the pane can say what a target means. */
  ports: number[]
  /** The widest range one target may cover. */
  max_target_addresses: number
}

/** A target the server refused, with the reason it gave. */
export interface TargetError {
  target: string
  error: string
}

const STATUS_URL = '/api/discovery'
const CONFIG_URL = '/api/discovery/config'
const SCAN_URL = '/api/discovery/scan'

export const EMPTY_DISCOVERY: DiscoveryStatus = {
  enabled: false,
  targets: [],
  findings: [],
  scanning: false,
  last_scan_ms: 0,
  ports: [],
  max_target_addresses: 1024,
}

function parseStatus(body: unknown): DiscoveryStatus {
  const value = body as Partial<DiscoveryStatus>
  return {
    enabled: value.enabled === true,
    targets: Array.isArray(value.targets) ? value.targets : [],
    findings: Array.isArray(value.findings) ? (value.findings as DiscoveryFinding[]) : [],
    scanning: value.scanning === true,
    last_scan_ms: typeof value.last_scan_ms === 'number' ? value.last_scan_ms : 0,
    ports: Array.isArray(value.ports) ? value.ports : [],
    max_target_addresses:
      typeof value.max_target_addresses === 'number'
        ? value.max_target_addresses
        : EMPTY_DISCOVERY.max_target_addresses,
  }
}

/** Read the current config and the last sweep. `null` on any failure — the pane
 *  then shows what it last knew rather than an error state that implies the
 *  dashboard is broken. */
export async function fetchDiscovery(): Promise<DiscoveryStatus | null> {
  try {
    const response = await fetch(STATUS_URL)
    if (!response.ok) return null
    return parseStatus(await response.json())
  } catch {
    return null
  }
}

/**
 * Save the switch and the target list.
 *
 * `invalid` is a real outcome, not a failure: a target that cannot be read is
 * refused by name so it does not look like a network with nothing on it. Nothing
 * is written in that case — the previous config stays, because half a validated
 * target list is worse than the old one.
 */
export async function saveDiscoveryConfig(
  enabled: boolean,
  targets: string[],
): Promise<{ status: 'saved' | 'invalid' | 'failed'; errors: TargetError[] }> {
  try {
    const response = await fetch(CONFIG_URL, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ enabled, targets }),
    })
    if (response.status === 400) {
      const body = (await response.json().catch(() => null)) as { errors?: TargetError[] } | null
      return { status: 'invalid', errors: Array.isArray(body?.errors) ? body!.errors! : [] }
    }
    if (!response.ok) return { status: 'failed', errors: [] }
    return { status: 'saved', errors: [] }
  } catch {
    return { status: 'failed', errors: [] }
  }
}

/** Ask for a sweep now. False when the server declined — discovery off, or an
 *  instance that cannot be written at all. */
export async function requestScan(): Promise<boolean> {
  try {
    const response = await fetch(SCAN_URL, { method: 'POST' })
    if (!response.ok) return false
    return (await response.json())?.started === true
  } catch {
    return false
  }
}
