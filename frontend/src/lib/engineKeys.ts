/**
 * Verifying an engine API key — the control plane of the document's `engines`
 * section (`lib/dashboard/schema`).
 *
 * The browser cannot ask the engine itself. An engine front answers on its own
 * origin and none of them send `Access-Control-Allow-Origin`, so a cross-origin
 * probe fails identically for a working key and a wrong one — the one thing a
 * verdict must not do. And a stored key is masked, so there is nothing to send
 * in its place. The server probes instead, the way the HEC connectivity test
 * does (`lib/export`), and answers in short machine codes that become operator
 * copy here and nowhere else.
 *
 * The reply carries **two verdicts**, because they are two facts: a key can be
 * accepted by an engine's model route while `/metrics` stays shut, and the
 * panels need the second one. `metrics: 'skipped'` is the server saying it never
 * got that far, so the dialog says one true thing rather than the same 401
 * twice.
 */

/** One probe's outcome, as `POST /api/engine-key/test` reports it. */
export type KeyProbe =
  /** The engine took this key. */
  | 'ok'
  /** It answered and refused the key (401/403). */
  | 'rejected'
  /** The route needed to test a key isn't there — this endpoint is not that engine. */
  | 'not-found'
  /** Nothing answered: the engine is down, or the URL is not an engine. */
  | 'unreachable'
  /** Nothing to test: no key typed and none stored for this endpoint. */
  | 'no-key'
  /** This build's server has no verify route, so nothing was probed. */
  | 'unsupported'

/** What one verify round trip found. */
export interface KeyTestResult {
  /** The credential, against an authenticated engine route. */
  auth: KeyProbe
  /** Whether the same key gets the metrics the panels read. */
  metrics: KeyProbe | 'skipped'
}

const TEST_URL = '/api/engine-key/test'

/**
 * Probes `endpoint` with `apiKey` — the dialog's current field value, so
 * verifying a key never has to be saved first. An empty or still-masked value
 * means "test what is stored", the same rule a save follows. Never throws: a
 * failed round trip is a verdict like any other.
 */
export async function testEngineKey(endpoint: string, apiKey: string): Promise<KeyTestResult> {
  try {
    const response = await fetch(TEST_URL, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ endpoint, api_key: apiKey }),
    })
    // An older server without the route. Reporting that as a bad key would send
    // the operator off to retype a credential that is fine.
    if (response.status === 404 || response.status === 405) {
      return { auth: 'unsupported', metrics: 'skipped' }
    }
    if (!response.ok) return { auth: 'unreachable', metrics: 'skipped' }
    const body = (await response.json()) as Partial<KeyTestResult>
    return { auth: body.auth ?? 'unreachable', metrics: body.metrics ?? 'skipped' }
  } catch {
    return { auth: 'unreachable', metrics: 'skipped' }
  }
}

/** The three lines a result can produce, and whether it is the green case. */
export interface KeyTestCopy {
  /** The credential verdict — the metrics half folded in when both passed. */
  auth: string
  /** The metrics verdict, or null when there is nothing to add to the first. */
  metrics: string | null
  /** Both verdicts clean. */
  ok: boolean
}

/** What the row says about a result (ADR 0001 owns operator-facing wording). */
export function keyTestCopy(result: KeyTestResult, endpoint: string): KeyTestCopy {
  if (result.auth === 'ok') {
    if (result.metrics === 'ok') {
      return { auth: 'Key accepted — /metrics answered', metrics: null, ok: true }
    }
    // The credential works and the data is still shut: both halves have to be
    // said, or the green half reads as "everything is fine".
    return { auth: 'Key accepted', metrics: metricsCopy(result.metrics), ok: false }
  }
  return { auth: authCopy(result.auth, endpoint), metrics: null, ok: false }
}

function authCopy(probe: Exclude<KeyProbe, 'ok'>, endpoint: string): string {
  switch (probe) {
    case 'rejected':
      return 'Error: the engine refused this key (401). Keys are per endpoint — this one may belong to another engine or instance.'
    case 'not-found':
      return 'Error: this endpoint has no route to test a key against.'
    case 'unreachable':
      return `Error: nothing answered at ${endpoint}. Is the engine running?`
    case 'no-key':
      return 'Nothing to test yet — paste a key first.'
    case 'unsupported':
      return 'This server cannot verify keys, so nothing was tested. Save the key and watch the row instead.'
  }
}

function metricsCopy(probe: KeyTestResult['metrics']): string | null {
  switch (probe) {
    case 'rejected':
      return 'but /metrics refused it — the panels will still show nothing'
    case 'not-found':
      return 'but this engine serves no /metrics route, so no key will make it report'
    case 'unreachable':
      return 'but the engine stopped answering before its metrics could be read'
    // 'skipped' means the credential already failed, which is the line above.
    default:
      return null
  }
}
