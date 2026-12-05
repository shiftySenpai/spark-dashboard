import { useEffect, useMemo, useRef, useState } from 'react'
import { useLatestSnapshot } from '@/hooks/useMetricsStore'
import { apiKeySourceLabel, engineDisplayName } from '@/lib/format'
import {
  endpointHost,
  endpointIsLoopback,
  engineProvenance,
  engineRowState,
  ROW_STATE_CLASS,
  ROW_STATE_WORD,
  sortHosts,
} from '@/lib/engineEndpoints'
import { keyTestCopy, testEngineKey, type KeyTestResult } from '@/lib/engineKeys'
import { HEC_TOKEN_MASK_PREFIX, type DashboardDocument } from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'
import {
  ENGINE_TYPES,
  type ApiKeySource,
  type EngineSnapshot,
  type EngineType,
} from '@/types/metrics'
import { Button } from '@/components/ui/button'
import { SettingsSaveBar } from '@/components/SettingsSaveBar'
import { useSettingsPaneReport, type SettingsPaneReporter } from '@/components/settingsPane'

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
  /** The dialog's close guard reads this pane's pending changes through it. */
  onReport?: SettingsPaneReporter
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
  /** The wire's own status, or null when the dashboard reports nothing for this
   *  endpoint — which is the difference between "stopped" and "never seen". */
  status: EngineSnapshot['status'] | null
}

/** One host's rows, which is how an operator scanning a multi-machine pane
 *  reads it: the question is "is mcraft up", not "is port 8080 up". */
interface HostGroup {
  host: string
  rows: EngineRow[]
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
  onReport,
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
  /**
   * This session's changes to *which* endpoints are monitored: an engine type
   * adopts the endpoint, `null` un-adopts it, absence means "leave what is
   * stored alone". Monitored-as is a second fact about the same row as the key,
   * so it rides in the same entry — and unlike the key it is never secret, so
   * there is no keep-the-stored-value dance to do.
   */
  const [adoptionEdits, setAdoptionEdits] = useState<Record<string, EngineType | null>>({})

  /** Which endpoints the stored document already has adopted, by endpoint. */
  const adoptedFromDocument = useMemo(() => {
    const map = new Map<string, EngineType>()
    for (const entry of document?.engines?.endpoints ?? []) {
      if (entry.engine_type) map.set(entry.endpoint, entry.engine_type)
    }
    return map
  }, [document])

  /** Whether this row is monitored, and as what, after this session's edits. */
  const monitoredAs = (endpoint: string): EngineType | null => {
    const edit = adoptionEdits[endpoint]
    if (edit !== undefined) return edit
    return adoptedFromDocument.get(endpoint) ?? null
  }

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
        status: engine.status,
      })
    }
    for (const endpoint of stored.keys()) {
      if (!byEndpoint.has(endpoint)) {
        byEndpoint.set(endpoint, {
          endpoint,
          engineType: null,
          source: null,
          starved: false,
          status: null,
        })
      }
    }
    // Last, so an endpoint that detection also found keeps its live status
    // instead of being replaced by the empty row it was before it appeared.
    for (const endpoint of manual) {
      if (!byEndpoint.has(endpoint)) {
        byEndpoint.set(endpoint, {
          endpoint,
          engineType: null,
          source: null,
          starved: false,
          status: null,
        })
      }
    }
    return [...byEndpoint.values()].sort((a, b) => a.endpoint.localeCompare(b.endpoint))
  }, [snapshot, stored, manual])

  /** The pane read by machine. One host with four engines and one engine on
   *  four hosts are the same flat list and different questions. */
  const groups = useMemo<HostGroup[]>(() => {
    const byHost = new Map<string, EngineRow[]>()
    for (const row of rows) {
      const host = endpointHost(row.endpoint)
      const list = byHost.get(host)
      if (list) list.push(row)
      else byHost.set(host, [row])
    }
    return sortHosts([...byHost.keys()]).map((host) => ({ host, rows: byHost.get(host)! }))
  }, [rows])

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
    setAdoptionEdits({})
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

  /** What this pane's edits turn the document into: what the pane's own Save
   *  sends, and what the dialog merges when several panes are dirty at once. */
  const collect = (base: DashboardDocument): DashboardDocument => {
    const endpoints = rows
      .filter((row) => !dropped.includes(row.endpoint))
      .map((row) => {
        const engineType = monitoredAs(row.endpoint)
        return {
          endpoint: row.endpoint,
          // A typed key replaces the stored one; anything else sends back what
          // the server gave us (its mask), which is the "keep the stored key"
          // encoding. A row with neither is simply absent — that is a revoke.
          api_key: (drafts[row.endpoint] ?? '').trim() || (stored.get(row.endpoint) ?? ''),
          ...(engineType ? { engine_type: engineType } : {}),
        }
      })
      // A row earns its place by holding either half. An adoption with no key is
      // the common remote case — an engine on the LAN that needs no credential —
      // and a filter on the key alone would drop it, leaving a save that
      // reported success having adopted nothing.
      .filter((entry) => entry.api_key.length > 0 || entry.engine_type !== undefined)
    return { ...base, engines: endpoints.length > 0 ? { endpoints } : undefined }
  }

  /** Adoption edits that actually differ from what is stored: re-choosing the
   *  type that is already there is not a change, and lighting Save for it lies. */
  const adoptionChanged = useMemo(
    () =>
      Object.entries(adoptionEdits).filter(
        ([endpoint, value]) => value !== (adoptedFromDocument.get(endpoint) ?? null),
      ),
    [adoptionEdits, adoptedFromDocument],
  )
  const typedKeys = useMemo(
    () =>
      Object.entries(drafts)
        .filter(([, value]) => value.trim().length > 0)
        .map(([endpoint]) => endpoint),
    [drafts],
  )
  const dirty =
    typedKeys.length > 0 ||
    dropped.length > 0 ||
    manual.length > 0 ||
    adoptionChanged.length > 0

  useSettingsPaneReport(
    'engines',
    {
      dirty,
      changes: [
        ...dropped.map((endpoint) => `Key removed for ${endpoint}`),
        ...adoptionChanged.map(([endpoint, value]) =>
          value ? `${endpoint} watched as ${value}` : `${endpoint} no longer watched`,
        ),
        ...typedKeys.map((endpoint) => `Key set for ${endpoint}`),
        // An endpoint typed but given neither half still has to be named, or the
        // guard would close on a list the operator added and never saved.
        ...manual
          .filter(
            (endpoint) =>
              !dropped.includes(endpoint) &&
              !typedKeys.includes(endpoint) &&
              !(endpoint in adoptionEdits),
          )
          .map((endpoint) => `${endpoint} added to the list`),
      ],
      patch: collect,
    },
    onReport,
  )

  const handleSave = async () => {
    if (!document) return
    setSaveState('saving')
    const outcome = await save(collect(document))
    setSaveState(outcome === 'saved' ? 'saved' : 'failed')
    // The stored document now holds what was just written, so the session's
    // edits are the baseline again. Leaving them in place would keep Save lit
    // on a pane with nothing left to save.
    if (outcome === 'saved') {
      setDrafts({})
      setDropped([])
      setManual([])
      setAdoptionEdits({})
    }
  }

  return (
    <section className="space-y-3">
      <div>
        <h2 className="text-sm font-semibold text-zinc-200">Engines</h2>
        <p className="mt-1 text-xs text-zinc-400">
          Every engine this dashboard watches, grouped by the machine it is on. Monitoring an
          endpoint asks the dashboard to poll it as that engine — which is how an engine on another
          host gets panels without a restart. Endpoints, types and keys are stored on the host, not
          in the dashboard layout.
        </p>
        <p className="mt-1 text-xs text-zinc-400">
          Some engines answer <code>/health</code> to anyone and require a bearer token for
          everything else; without a key they read as running with no metrics. Use Test before
          saving — it probes the engine with what the field holds right now.
        </p>
        <p className="mt-1 text-xs text-zinc-500">
          GPU, CPU and host panels are this machine only: they come from NVML and <code>/proc</code>
          in this process, so a remote engine contributes inference stats and nothing else. Install
          the dashboard on a host to see its GPUs.
        </p>
      </div>

      {rows.length === 0 ? (
        <p className="text-xs text-zinc-500">
          No engine has been detected yet. A key you add here later applies the moment that
          endpoint shows up.
        </p>
      ) : (
        <div className="space-y-4">
          {groups.map((group) => (
            <section key={group.host} className="space-y-2">
              {/* Grouped by machine because an operator reading a six-row list
                  is asking "is mcraft up", not "is 8080 up" — and a remote host
                  that is entirely down has to be legible as one host, not as
                  four unrelated failures. */}
              <h3 className="flex items-baseline gap-2 border-b border-white/[0.06] pb-1">
                <span className="font-mono text-xs text-zinc-300">{group.host}</span>
                <span className="text-[11px] text-zinc-600">
                  {endpointIsLoopback(group.rows[0]!.endpoint)
                    ? 'this machine'
                    : `${group.rows.length} ${group.rows.length === 1 ? 'endpoint' : 'endpoints'}`}
                </span>
              </h3>
              <ul className="space-y-2">{group.rows.map((row) => {
            const storedKey = stored.get(row.endpoint) ?? ''
            const hasStored = isMasked(storedKey)
            const draft = drafts[row.endpoint] ?? ''
            const origin = apiKeySourceLabel(row.source)
            const test = tests[row.endpoint]
            const verdict = test && test !== 'testing' ? keyTestCopy(test, row.endpoint) : null
            const adopted = monitoredAs(row.endpoint)
            const state = engineRowState(row.status, adopted !== null)
            const typeLabel = (row.engineType ?? adopted) ?? null
            const provenance = engineProvenance(
              row.engineType !== null,
              adopted !== null,
              hasStored || draft.length > 0,
            )
            // Monitored, but nothing has ever answered there: the adoption is
            // doing its job and the endpoint is not, which the operator needs to
            // hear in those words rather than by counting panels.
            const adrift = state === 'no-answer' && !dropped.includes(row.endpoint)
            return (
              <li
                key={row.endpoint}
                className="space-y-1 rounded-md border border-white/[0.06] bg-white/[0.02] p-2.5"
              >
                <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
                  <span
                    aria-hidden="true"
                    className={`h-2 w-2 shrink-0 self-center rounded-full ${ROW_STATE_CLASS[state]}`}
                  />
                  <span className="truncate font-mono text-xs text-zinc-300" title={row.endpoint}>
                    {row.endpoint}
                  </span>
                  {/* The word next to the dot: a colour alone is not a status,
                      and "no answer" versus "stopped" is the distinction an
                      operator acting on this row needs. */}
                  <span className="shrink-0 text-[11px] text-zinc-500">{ROW_STATE_WORD[state]}</span>
                  {typeLabel && (
                    <span className="shrink-0 text-[11px] text-zinc-500">
                      {engineDisplayName(typeLabel as EngineType) ?? typeLabel}
                    </span>
                  )}
                  <span className="ml-auto shrink-0 text-[11px] text-zinc-600">{provenance}</span>
                </div>

                <div className="flex items-center gap-2">
                  <input
                    className={FIELD_CLASS}
                    type="password"
                    value={draft}
                    onChange={(e) => {
                      // A verdict belongs to the key that earned it: leaving a
                      // green line beside an edited field would be a lie. And an
                      // edit makes the last "Saved" stale, so it goes too.
                      setDrafts((prev) => ({ ...prev, [row.endpoint]: e.target.value }))
                      setSaveState('idle')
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
                        setSaveState('idle')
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

                <label className="grid gap-1 text-xs text-zinc-400">
                  Monitor this endpoint as
                  <select
                    className={FIELD_CLASS}
                    // The caption alone is not a name once a pane holds four
                    // rows: a screen reader needs to hear which endpoint this
                    // select is about, not just what kind of control it is.
                    aria-label={`Monitor ${row.endpoint} as`}
                    value={adopted ?? ''}
                    disabled={readOnly}
                    onChange={(e) => {
                      const next = e.target.value
                      // Applied on change, not only at Save: the choice is a fact
                      // about the endpoint, and a select that looked set while the
                      // save wrote nothing would misreport what is monitored.
                      setAdoptionEdits((prev) => ({
                        ...prev,
                        [row.endpoint]: next === '' ? null : (next as EngineType),
                      }))
                      setSaveState('idle')
                    }}
                  >
                    <option value="">not monitored — key only</option>
                    {ENGINE_TYPES.map((engineType) => (
                      <option key={engineType} value={engineType}>
                        {engineType}
                      </option>
                    ))}
                  </select>
                  <span className="text-[11px] text-zinc-500">
                    {adopted
                      ? `The dashboard polls ${row.endpoint} as a ${adopted} engine and keeps watching it between detection passes.`
                      : 'Choose this when the engine runs on another host and detection cannot see it. Leave it alone for engines this dashboard already finds.'}
                  </span>
                </label>

                {adrift && (
                  <p className="text-[11px] text-yellow-400">
                    Monitoring this endpoint as {adopted}. Nothing has answered there yet — it may
                    be down, the URL may be wrong, or it needs a key.
                  </p>
                )}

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
            </section>
          ))}
        </div>
      )}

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
          setSaveState('idle')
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

      <SettingsSaveBar
        dirty={dirty}
        state={saveState}
        readOnly={readOnly}
        onSave={() => void handleSave()}
      />
    </section>
  )
}
