import { useEffect, useMemo, useRef, useState } from 'react'
import { useLatestSnapshot } from '@/hooks/useMetricsStore'
import { apiKeySourceLabel } from '@/lib/format'
import { keyTestCopy, testEngineKey, type KeyTestResult } from '@/lib/engineKeys'
import { HEC_TOKEN_MASK_PREFIX, type DashboardDocument } from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'
import type { ApiKeySource } from '@/types/metrics'
import { Button } from '@/components/ui/button'

const FIELD_CLASS =
  'w-full rounded-md border border-white/10 bg-black/30 px-2.5 py-1.5 text-sm text-zinc-200 outline-none placeholder:text-zinc-600 focus:border-white/25'

interface EnginesSettingsSectionProps {
  /** Only used to re-seed on the closed→open transition, exactly as the export
   *  section does: this component outlives the popup, so its fields would
   *  otherwise show what was typed last time rather than what is stored. */
  open: boolean
  /** The loaded configuration document; null until the first read resolves. */
  document: DashboardDocument | null
  readOnly: boolean
  save: (document: DashboardDocument) => Promise<SaveOutcome['status']>
}

/** One engine endpoint the dialog can hold a key for: every engine the backend
 *  reports, plus every endpoint the document already has a key for — a key for
 *  an engine that is temporarily down is still a key the operator owns, and
 *  dropping it from the list would make it undeletable. */
interface EngineRow {
  endpoint: string
  engineType: string | null
  /** Where the token the backend polls this engine with came from, or null when
   *  it polls unauthenticated. */
  source: ApiKeySource | null
  /** Running but reporting no metrics — the state a missing key leaves behind,
   *  so the row says so instead of leaving the operator to guess. */
  starved: boolean
}

/** The mask the server answers a stored key with, so the field can say
 *  “a key is stored” without being able to read it. */
function isMasked(value: string): boolean {
  return value.startsWith(HEC_TOKEN_MASK_PREFIX)
}

/**
 * What an operator-typed endpoint has to say to be usable, and the URL that
 * gets stored. The dashboard appends `/metrics` and `/v1/models` to whatever it
 * saves, so a client base URL typed as `…/v1` would probe `/v1/metrics` and
 * report a healthy engine as broken — the shape of mistake this pane exists to
 * prevent, so it is refused here rather than discovered after a save.
 */
function typedEndpoint(input: string): { endpoint?: string; problem?: string } {
  const raw = input.trim()
  if (raw.length === 0) return {}
  const withScheme = /^https?:\/\//i.test(raw) ? raw : `http://${raw}`
  let url: URL
  try {
    url = new URL(withScheme)
  } catch {
    return { problem: 'That is not a URL an engine could be served at.' }
  }
  if (!/^https?:$/.test(url.protocol)) return { problem: 'Use an http:// or https:// URL.' }
  if (url.pathname !== '/' || url.search || url.hash) {
    return { problem: 'Give the base URL only — no /v1 or /metrics; the dashboard adds those.' }
  }
  return { endpoint: url.origin }
}

export function EnginesSettingsSection({
  open,
  document,
  readOnly,
  save,
}: EnginesSettingsSectionProps) {
  const snapshot = useLatestSnapshot()
  // Typed keys, by endpoint. A stored key is never in here: the operator cannot
  // read it, so leaving this empty is how they say “keep it”.
  const [drafts, setDrafts] = useState<Record<string, string>>({})
  const [dropped, setDropped] = useState<string[]>([])
  const [saveState, setSaveState] = useState<'idle' | 'saving' | 'saved' | 'failed'>('idle')
  // One verdict per endpoint, or 'testing' while its probe is in flight.
  const [tests, setTests] = useState<Record<string, KeyTestResult | 'testing'>>({})
  // Endpoints the operator typed. Detection finds engines running as this user
  // on this host, which is not every endpoint worth holding a key for: a remote
  // host, an engine that is down right now, or a front whose own config file is
  // mode 0600 in somebody else's home. Those still need a place for a key.
  const [manual, setManual] = useState<string[]>([])
  const [endpointDraft, setEndpointDraft] = useState('')

  const stored = useMemo(() => {
    const map = new Map<string, string>()
    for (const entry of document?.engines?.endpoints ?? []) map.set(entry.endpoint, entry.api_key)
    return map
  }, [document])

  const rows = useMemo<EngineRow[]>(() => {
    const byEndpoint = new Map<string, EngineRow>()
    for (const engine of snapshot?.engines ?? []) {
      byEndpoint.set(engine.endpoint, {
        endpoint: engine.endpoint,
        engineType: engine.engine_type,
        source: engine.api_key_source ?? null,
        starved: engine.status.type === 'Running' && engine.metrics === null,
      })
    }
    for (const endpoint of stored.keys()) {
      if (!byEndpoint.has(endpoint)) {
        byEndpoint.set(endpoint, { endpoint, engineType: null, source: null, starved: false })
      }
    }
    // Last, so an endpoint that detection also found keeps its live status
    // instead of being replaced by the empty row it was before it appeared.
    for (const endpoint of manual) {
      if (!byEndpoint.has(endpoint)) {
        byEndpoint.set(endpoint, { endpoint, engineType: null, source: null, starved: false })
      }
    }
    return [...byEndpoint.values()]
  }, [snapshot, stored, manual])

  const wasOpen = useRef(open)
  useEffect(() => {
    const opened = open && !wasOpen.current
    wasOpen.current = open
    if (!opened) return
    setDrafts({})
    setDropped([])
    setSaveState('idle')
    setTests({})
    // Typed endpoints are re-seeded like the fields: once saved they come back
    // from the document, and a row that was never saved has nothing to show.
    setManual([])
    setEndpointDraft('')
  }, [open])

  /**
   * Probes one row with what the field holds right now, so a key is verified
   * before it is saved. An empty field sends the stored key's mask, which is the
   * server's "test the one you have" encoding — the same message a save sends,
   * because the browser cannot read either way.
   */
  const handleTest = async (endpoint: string) => {
    setTests((prev) => ({ ...prev, [endpoint]: 'testing' }))
    const apiKey = (drafts[endpoint] ?? '').trim() || (stored.get(endpoint) ?? '')
    const result = await testEngineKey(endpoint, apiKey)
    setTests((prev) => ({ ...prev, [endpoint]: result }))
  }

  const handleSave = async () => {
    if (!document) return
    setSaveState('saving')
    const endpoints = rows
      .filter((row) => !dropped.includes(row.endpoint))
      .map((row) => ({
        endpoint: row.endpoint,
        // A typed key replaces the stored one; anything else sends back what
        // the server gave us (its mask), which is the "keep the stored key"
        // encoding. A row with neither is simply absent — that is a revoke.
        api_key: (drafts[row.endpoint] ?? '').trim() || (stored.get(row.endpoint) ?? ''),
      }))
      .filter((entry) => entry.api_key.length > 0)
    const outcome = await save({
      ...document,
      engines: endpoints.length > 0 ? { endpoints } : undefined,
    })
    setSaveState(outcome === 'saved' ? 'saved' : 'failed')
  }

  return (
    <section className="space-y-3">
      <div>
        <h2 className="text-sm font-semibold text-zinc-200">Engine API keys</h2>
        <p className="mt-1 text-xs text-zinc-400">
          Some engines answer <code>/health</code> to anyone and require a bearer token for
          everything else — without one they show as Running with no metrics. Keys are matched by
          endpoint URL and stored on the host, never in the dashboard layout.
        </p>
      </div>

      {rows.length === 0 ? (
        <p className="text-xs text-zinc-500">
          No engine has been detected yet. A key you add here later applies the moment that
          endpoint shows up.
        </p>
      ) : (
        <ul className="space-y-2">
          {rows.map((row) => {
            const storedKey = stored.get(row.endpoint) ?? ''
            const hasStored = isMasked(storedKey)
            const draft = drafts[row.endpoint] ?? ''
            const origin = apiKeySourceLabel(row.source)
            const test = tests[row.endpoint]
            const verdict = test && test !== 'testing' ? keyTestCopy(test, row.endpoint) : null
            return (
              <li
                key={row.endpoint}
                className="space-y-1 rounded-md border border-white/[0.06] bg-white/[0.02] p-2.5"
              >
                <div className="flex items-baseline gap-2">
                  <span className="truncate font-mono text-xs text-zinc-300" title={row.endpoint}>
                    {row.endpoint}
                  </span>
                  {row.engineType && (
                    <span className="shrink-0 text-[11px] uppercase tracking-wide text-zinc-500">
                      {row.engineType}
                    </span>
                  )}
                </div>

                <div className="flex items-center gap-2">
                  <input
                    className={FIELD_CLASS}
                    type="password"
                    value={draft}
                    onChange={(e) => {
                      // A verdict belongs to the key that earned it: leaving a
                      // green line beside an edited field would be a lie.
                      setDrafts((prev) => ({ ...prev, [row.endpoint]: e.target.value }))
                      setTests((prev) => {
                        if (!(row.endpoint in prev)) return prev
                        const next = { ...prev }
                        delete next[row.endpoint]
                        return next
                      })
                    }}
                    placeholder={hasStored ? storedKey : 'paste the API key'}
                    spellCheck={false}
                    aria-label={`API key for ${row.endpoint}`}
                  />
                  {/* Read-only storage still gets a Test: verifying writes
                      nothing, and an operator on a locked instance is exactly
                      the one who cannot afford to find out by saving. */}
                  <Button
                    variant="outline"
                    size="xs"
                    className="shrink-0"
                    disabled={test === 'testing'}
                    onClick={() => void handleTest(row.endpoint)}
                  >
                    {test === 'testing' ? 'Testing…' : 'Test'}
                  </Button>
                  {(origin || (!hasStored && !draft)) && (
                    <span className="shrink-0 text-[11px] text-zinc-500">
                      {origin ?? 'No key set'}
                    </span>
                  )}
                  {(hasStored || draft) && (
                    <button
                      type="button"
                      className="shrink-0 rounded-md px-1.5 py-1 text-[11px] text-zinc-500 hover:bg-white/[0.06] hover:text-zinc-300"
                      onClick={() => {
                        setDropped((prev) => (prev.includes(row.endpoint) ? prev : [...prev, row.endpoint]))
                        setDrafts((prev) => {
                          const next = { ...prev }
                          delete next[row.endpoint]
                          return next
                        })
                        setTests((prev) => {
                          if (!(row.endpoint in prev)) return prev
                          const next = { ...prev }
                          delete next[row.endpoint]
                          return next
                        })
                      }}
                    >
                      Remove
                    </button>
                  )}
                </div>

                {verdict && (
                  <div className="space-y-0.5" role="status">
                    <p className={`text-[11px] ${verdict.ok ? 'text-green-400' : 'text-red-400'}`}>
                      {verdict.auth}
                    </p>
                    {verdict.metrics && (
                      <p className="text-[11px] text-red-400">{verdict.metrics}</p>
                    )}
                  </div>
                )}
                {hasStored && !draft && (
                  <p className="text-[11px] text-zinc-500">A key is stored; leave empty to keep it.</p>
                )}
                {/* Gated on the draft, not on whether a key exists: the stored
                    key being refused is the case that needs saying loudest, and
                    an earlier `!shown` guard hid it precisely then. */}
                {row.starved && !draft && (
                  <p className="text-[11px] text-yellow-400">
                    {hasStored
                      ? 'Running but reporting no metrics — the stored key is not being accepted.'
                      : 'Running but reporting no metrics — this engine is probably the one that needs a key.'}
                  </p>
                )}
              </li>
            )
          })}
        </ul>
      )}

      <div className="flex items-center gap-2">
        <Button size="sm" onClick={handleSave} disabled={saveState === 'saving' || readOnly}>
          {saveState === 'saved' ? 'Saved' : 'Save'}
        </Button>
        {saveState === 'failed' && <span className="text-xs text-red-400">Save failed</span>}
      </div>

      {/* Detection lists engines it could see; this is the other half — an
          endpoint to hold a key for before (or without) it being detected. */}
      <form
        className="space-y-1"
        onSubmit={(e) => {
          e.preventDefault()
          const { endpoint, problem } = typedEndpoint(endpointDraft)
          if (problem || !endpoint) return
          setManual((prev) => (prev.includes(endpoint) ? prev : [...prev, endpoint]))
          setEndpointDraft('')
        }}
      >
        <div className="flex items-center gap-2">
          <input
            className={FIELD_CLASS}
            value={endpointDraft}
            onChange={(e) => setEndpointDraft(e.target.value)}
            placeholder="add another endpoint, e.g. http://192.168.1.20:8000"
            spellCheck={false}
            aria-label="Engine endpoint to add"
          />
          <Button
            variant="outline"
            size="xs"
            className="shrink-0"
            type="submit"
            disabled={readOnly || typedEndpoint(endpointDraft).endpoint === undefined}
          >
            Add
          </Button>
        </div>
        {typedEndpoint(endpointDraft).problem && (
          <p className="text-[11px] text-yellow-400">{typedEndpoint(endpointDraft).problem}</p>
        )}
      </form>
    </section>
  )
}
