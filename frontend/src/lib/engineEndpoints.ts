/**
 * Reading an engine endpoint as *where* it is and *whether it is answering*.
 *
 * `MetricsSnapshot` carries no host field — the wire has `engines[]` with an
 * `endpoint` URL and `gpus[]` with no owner at all, because GPU metrics come
 * from NVML in this process (`src/metrics/mod.rs`) and cannot come from
 * anywhere else. So the endpoint URL is the only place a host can be read from,
 * and it is read here rather than re-derived in three components that would
 * then disagree about whether `127.0.0.1` and `localhost` are the same machine.
 *
 * Two honesty rules this module exists to keep:
 *
 * - **Loopback is the only host this file can prove is local.** An engine
 *   served on this machine's LAN address is indistinguishable, from here, from
 *   one served on another machine. So the label is `this machine` for loopback
 *   and a bare hostname for everything else — never a claim that a hostname is
 *   remote.
 * - **An endpoint missing from the snapshot is not a stopped engine.** It is
 *   either an endpoint the dashboard is polling and getting nothing from, or an
 *   endpoint it only holds a key for and has never seen. Those read the same in
 *   the absence of data and mean different things to the operator.
 */

import type { EngineSnapshot } from '@/types/metrics'

/** The machine an endpoint is on, no port, no brackets. */
export function endpointHost(endpoint: string): string {
  try {
    // `hostname` not `host`: `host` carries the port, and the grouping this is
    // for is by machine — two engines on `:8000` and `:8080` are one host.
    // The brackets come off too: the URL spec keeps them in `hostname`, and
    // `[fe80::1]` and `fe80::1` are one machine, not two groups.
    const host = new URL(endpoint).hostname
    return (host.startsWith('[') && host.endsWith(']') ? host.slice(1, -1) : host) || endpoint
  } catch {
    // A hand-edited document can hold anything in this field. Group it under
    // itself rather than dropping the row: an entry the parser accepted has a
    // key or an adoption in it, and both are worth showing.
    return endpoint
  }
}

/** The port an endpoint is dialled on, or null when the scheme's default is in use. */
export function endpointPort(endpoint: string): string | null {
  try {
    const url = new URL(endpoint)
    if (url.port) return url.port
    return url.protocol === 'https:' ? '443' : '80'
  } catch {
    return null
  }
}

/** Whether this endpoint is on the machine serving the dashboard, as far as an
 *  endpoint URL can prove. Loopback only — see the module comment. */
export function endpointIsLoopback(endpoint: string): boolean {
  const host = endpointHost(endpoint)
  return host === 'localhost' || host === '127.0.0.1' || host === '::1' || host.startsWith('127.')
}

/**
 * What one row can honestly say about an endpoint.
 *
 * The first four mirror the wire's `EngineStatus`, so the words here match the
 * header's chips (`EngineStatusStrip`) instead of inventing a second vocabulary
 * for the same engine. The last two are the states the wire cannot express,
 * because the wire says nothing at all about an endpoint it is not reporting.
 */
export type EngineRowState =
  | 'running'
  | 'loading'
  | 'stopped'
  | 'error'
  /** Monitored on purpose, and nothing has ever answered there. */
  | 'no-answer'
  /** A key is stored for it, but the dashboard has never seen this endpoint. */
  | 'unseen'

export const ROW_STATE_WORD: Record<EngineRowState, string> = {
  running: 'serving',
  loading: 'loading',
  stopped: 'stopped',
  error: 'error',
  'no-answer': 'no answer',
  unseen: 'not seen yet',
}

export const ROW_STATE_CLASS: Record<EngineRowState, string> = {
  running: 'bg-green-500',
  loading: 'bg-amber-500',
  stopped: 'bg-zinc-600',
  error: 'bg-red-500',
  // Amber, not grey: an adopted endpoint that has never answered is the single
  // most common result of typing a remote URL, and grey reads as "nothing to
  // see here".
  'no-answer': 'bg-amber-500',
  unseen: 'bg-zinc-700',
}

/**
 * The state of one endpoint, given the wire's own status for it — or `null`
 * when the dashboard reports nothing for that endpoint.
 */
export function engineRowState(
  status: EngineSnapshot['status'] | null | undefined,
  monitored: boolean,
): EngineRowState {
  if (status) {
    switch (status.type) {
      case 'Running':
        return 'running'
      case 'Loading':
        return 'loading'
      case 'Stopped':
        return 'stopped'
      case 'Error':
        return 'error'
    }
  }
  return monitored ? 'no-answer' : 'unseen'
}

/**
 * What this dashboard knows about an endpoint, in one phrase.
 *
 * Detection finds engines running as this user on this host; monitoring is what
 * the operator named. An endpoint can be both, and saying so matters — a row
 * that only says "monitored" hides the fact that the engine is already being
 * found on its own, which is the difference between adopting it and merely
 * holding a key for it.
 */
export function engineProvenance(detected: boolean, monitored: boolean, hasKey: boolean): string {
  if (detected && monitored) return 'detected + monitored'
  if (detected && hasKey) return 'detected, key stored'
  if (detected) return 'detected here'
  if (monitored) return 'monitored'
  return 'key only'
}

/**
 * Sort hosts the way an operator reads a list: this machine first, then names
 * alphabetically. Loopback first because it is the one the operator is standing
 * in front of, and a pane that starts with a remote host buries it.
 */
export function sortHosts(hosts: string[]): string[] {
  return [...hosts].sort((a, b) => {
    const aLocal = endpointIsLoopback(`http://${a}`) ? 0 : 1
    const bLocal = endpointIsLoopback(`http://${b}`) ? 0 : 1
    return aLocal - bLocal || a.localeCompare(b)
  })
}

/**
 * Whether the engines on screen live on more than one machine.
 *
 * This is the guard every host label hangs on. Naming the machine on a panel of
 * engines that are all local is noise the operator has to read past every day;
 * the moment one engine is elsewhere, the same label becomes the most important
 * word on the panel.
 */
export function enginesSpanMultipleHosts(endpoints: Iterable<string>): boolean {
  const hosts = new Set<string>()
  for (const endpoint of endpoints) {
    hosts.add(endpointHost(endpoint))
    if (hosts.size > 1) return true
  }
  return false
}
