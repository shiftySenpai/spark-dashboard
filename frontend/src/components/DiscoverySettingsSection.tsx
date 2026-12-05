import { useEffect, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { SettingsSaveBar } from '@/components/SettingsSaveBar'
import { useSettingsPaneReport, type SettingsPaneReporter } from '@/components/settingsPane'
import { useDiscovery } from '@/hooks/useDiscovery'
import { useLatestSnapshot } from '@/hooks/useMetricsStore'
import { requestScan, saveDiscoveryConfig, type TargetError } from '@/lib/discovery'
import { engineDisplayName } from '@/lib/format'
import type { DashboardDocument, EngineEndpointKey } from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'
import { ENGINE_TYPES, type EngineType } from '@/types/metrics'

const FIELD_CLASS =
  'w-full rounded-md border border-white/10 bg-black/30 px-2.5 py-1.5 text-sm text-zinc-200 outline-none placeholder:text-zinc-600 focus:border-white/25'

interface DiscoverySettingsSectionProps {
  /** Only used to re-seed on the closed→open transition (see below). */
  open: boolean
  document: DashboardDocument | null
  readOnly: boolean
  save: (document: DashboardDocument) => Promise<SaveOutcome['status']>
  /** The dialog's close guard reads this pane's pending changes through it. */
  onReport?: SettingsPaneReporter
}

/** What one finding will be monitored as. A confident finding arrives with its
 *  type; an unnamed one has to be chosen, which is the whole point — guessing an
 *  adapter for an OpenAI-compatible server produces a running engine with no
 *  metrics, which is the failure this pane would be introducing. */
function typeFor(finding: { engine_type: EngineType | null; confident: boolean }): EngineType | null {
  return finding.confident ? finding.engine_type : null
}

/**
 * The LAN discovery pane: opt-in probing of networks the operator names.
 *
 * The order of the copy is the order of the decisions. First: this dashboard has
 * no login, so this control is reachable by whoever can reach the page — said
 * out loud rather than implied by a checkbox. Second: nothing is scanned until a
 * target is named, and there is no default range, because an agent that guesses
 * a subnet is scanning machines nobody told it about. Third: what a sweep will
 * actually do, shown before it happens.
 *
 * A finding is a proposal. `Monitor` writes the same `engines.endpoints` entry
 * the Engines pane writes for a hand-typed URL, so there is exactly one path by
 * which an endpoint becomes monitored, and the scanner is not it.
 */
export function DiscoverySettingsSection({
  open,
  document,
  readOnly,
  save,
  onReport,
}: DiscoverySettingsSectionProps) {
  const status = useDiscovery(2000, open)
  const snapshot = useLatestSnapshot()

  const [enabled, setEnabled] = useState(false)
  const [targets, setTargets] = useState('')
  const [errors, setErrors] = useState<TargetError[]>([])
  const [saveState, setSaveState] = useState<'idle' | 'saving' | 'saved' | 'failed'>('idle')
  /** The armed state of the switch: enabling is a two-click action, because the
   *  first click is the one that says what is about to happen. */
  const [confirming, setConfirming] = useState(false)
  const [types, setTypes] = useState<Record<string, EngineType | null>>({})
  /** Hidden for this dialog session. Session-only on purpose: the sweep is
   *  recomputed each time and a dismissed printer reappears after a restart,
   *  which is honest — the alternative is a fourth state file nobody reads. */
  const [dismissed, setDismissed] = useState<string[]>([])
  /** Adopted since the pane last re-seeded, so the button can say "monitoring"
   *  before the next snapshot proves it. */
  const [adopted, setAdopted] = useState<string[]>([])
  /** Whether this open has been seeded from the server yet. */
  const seeded = useRef(false)

  // Every edit here is session state, re-seeded on each open like the other
  // panes' fields — a stale "Saved" or an armed switch from the last visit is
  // how a scanner gets turned on by a click meant for something else.
  const wasOpen = useRef(open)
  useEffect(() => {
    const opened = open && !wasOpen.current
    wasOpen.current = open
    if (!opened) return
    seeded.current = false
    setSaveState('idle')
    setConfirming(false)
    setErrors([])
    setAdopted([])
    setDismissed([])
    setTypes({})
  }, [open])

  // Seeded once per open from the server, not on every poll — otherwise the
  // target field rewrites itself under the operator mid-edit.
  useEffect(() => {
    if (!open || seeded.current || !status) return
    seeded.current = true
    setEnabled(status.enabled)
    setTargets(status.targets.join('\n'))
  }, [open, status])

  const targetList = targets
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.length > 0)

  const known = new Set<string>([
    ...(snapshot?.engines ?? []).map((engine) => engine.endpoint),
    ...(document?.engines?.endpoints ?? []).map((entry) => entry.endpoint),
  ])
  const findings = (status?.findings ?? []).filter(
    (finding) => !dismissed.includes(finding.endpoint),
  )

  const handleSaveConfig = async (): Promise<'saved' | 'failed' | 'confirm'> => {
    // The switch is the dangerous half, so it is the one that asks. A first
    // click arms it and shows what a sweep means in endpoints and ports; the
    // second click writes it.
    if (enabled && !status?.enabled && !confirming) {
      setConfirming(true)
      setSaveState('idle')
      return 'confirm'
    }
    setSaveState('saving')
    const outcome = await saveDiscoveryConfig(enabled, targetList)
    setConfirming(false)
    if (outcome.status === 'invalid') {
      setErrors(outcome.errors)
      setSaveState('failed')
      return 'failed'
    }
    setErrors([])
    setSaveState(outcome.status === 'saved' ? 'saved' : 'failed')
    if (outcome.status === 'saved' && enabled) void requestScan()
    return outcome.status === 'saved' ? 'saved' : 'failed'
  }

  /** Adopt one finding: the same document write the Engines pane performs. */
  const handleAdopt = async (endpoint: string, engineType: EngineType) => {
    if (!document) return
    const existing: EngineEndpointKey[] = document.engines?.endpoints ?? []
    if (existing.some((entry) => entry.endpoint === endpoint)) return
    const outcome = await save({
      ...document,
      engines: {
        endpoints: [...existing, { endpoint, api_key: '', engine_type: engineType }],
      },
    })
    if (outcome === 'saved') setAdopted((prev) => [...prev, endpoint])
  }

  const ports = status?.ports ?? []
  // Before the first read lands the pane knows nothing, and "Discovery is off"
  // would be a lie that outlives the poll on a slow server: an operator who read
  // it and stopped looking would believe a scanner was off when it was on.
  const loaded = status !== null

  // This pane writes its own route rather than the document, so it hands the
  // dialog a `save` instead of a `patch`. Not-loaded counts as clean: until the
  // first read there is nothing to be dirty about, and Save is blocked anyway.
  const serverTargets = (status?.targets ?? []).join('\n')
  const dirty = loaded && (enabled !== (status?.enabled ?? false) || targets !== serverTargets)
  useSettingsPaneReport(
    'discovery',
    {
      dirty,
      changes: dirty
        ? [
            ...(enabled !== (status?.enabled ?? false)
              ? [`LAN discovery turned ${enabled ? 'on' : 'off'}`]
              : []),
            ...(targets !== serverTargets
              ? [`LAN discovery targets: ${targetList.length || 'none'}`]
              : []),
          ]
        : [],
      save: async () => ((await handleSaveConfig()) === 'saved' ? 'saved' : 'failed'),
    },
    onReport,
  )

  return (
    <section className="space-y-3">
      <div>
        <h2 className="text-sm font-semibold text-zinc-200">LAN discovery</h2>
        <p className="mt-1 text-xs text-zinc-400">
          Ask this dashboard to look for inference engines on networks you name, and offer what it
          finds for monitoring. Nothing is scanned while this is off, and there is no default range
          to scan by accident.
        </p>
      </div>

      {/* The trade, stated before the switch. This server is unauthenticated and
          CORS-permissive (`src/server.rs`), so "opt-in" here means opt-in by
          whoever can reach the page — a control that pretended otherwise would be
          the one thing worse than no control. */}
      <p className="rounded-md border border-amber-400/25 bg-amber-400/10 px-3 py-2 text-xs leading-snug text-amber-200">
        This dashboard has no login. Anyone who can reach this page can turn scanning on and choose
        what it probes, so run it that way only on a network where reaching it means being allowed
        to use it. Findings are proposals: nothing is added to your dashboards until you press
        Monitor.
      </p>

      <label className="flex items-start gap-2 text-xs text-zinc-300">
        <input
          type="checkbox"
          className="mt-0.5 h-3.5 w-3.5 shrink-0 accent-[#76B900]"
          checked={enabled}
          disabled={readOnly || !loaded}
          onChange={(event) => {
            setEnabled(event.target.checked)
            setConfirming(false)
            setSaveState('idle')
          }}
        />
        <span>
          <span className="font-medium text-zinc-200">Scan for engines on this network</span>
          <br />
          <span className="text-zinc-500">
            {!loaded
              ? 'Checking what this host is currently set to do…'
              : status?.enabled
                ? 'On — sweeping about every minute, and whenever you press Scan now.'
                : 'Off — no requests are sent to any host that is not already an engine you added.'}
          </span>
        </span>
      </label>

      <label className="block text-xs text-zinc-400">
        Targets
        <textarea
          className={`${FIELD_CLASS} mt-1 font-mono text-xs`}
          rows={4}
          spellCheck={false}
          value={targets}
          disabled={readOnly || !loaded}
          placeholder={'192.168.1.0/24\nllm.internal:8080\nhttp://10.0.0.7:11434'}
          onChange={(event) => {
            setTargets(event.target.value)
            setSaveState('idle')
          }}
        />
        <span className="mt-1 block text-[11px] leading-snug text-zinc-500">
          One per line: a host (dialled on {ports.length ? ports.join(', ') : 'the known ports'}), a
          host with a port (that port only), or an IPv4 range. A range covers at most{' '}
          {status?.max_target_addresses ?? 1024} addresses; anything wider is refused rather than
          quietly cut short.
        </span>
      </label>

      {confirming && (
        <p role="alert" className="text-xs text-amber-200">
          Saving turns scanning on: this machine will send read-only GET requests to every target
          above — a bare host is one probe per port listed above. Confirm, or switch it back off.
        </p>
      )}

      {errors.length > 0 && (
        <ul role="alert" className="space-y-1 text-xs text-red-300">
          {errors.map((error) => (
            <li key={error.target} className="font-mono">
              {error.target.length > 0 ? error.target : '(blank)'} — {error.error}
            </li>
          ))}
        </ul>
      )}

      <SettingsSaveBar
        dirty={dirty}
        state={saveState}
        readOnly={readOnly}
        label={confirming ? 'Confirm: start scanning' : undefined}
        blocked={loaded ? undefined : 'Checking what this host is set to do…'}
        onSave={() => void handleSaveConfig()}
      >
        <Button
          size="sm"
          variant="outline"
          disabled={readOnly || !status?.enabled || status.scanning}
          onClick={() => void requestScan()}
        >
          {status?.scanning ? 'Scanning…' : 'Scan now'}
        </Button>
      </SettingsSaveBar>

      <div className="space-y-2 border-t border-white/[0.06] pt-3">
        <h3 className="text-xs font-semibold text-zinc-300">
          What it found
          {findings.length > 0 ? ` (${findings.length})` : ''}
        </h3>
        {findings.length === 0 ? (
          <p className="text-xs text-zinc-500">
            {!loaded
              ? 'Reading the last sweep…'
              : status?.enabled
                ? status.scanning
                ? 'Sweeping now. A range takes a while — an address that is not there costs a timeout.'
                : status.last_scan_ms > 0
                  ? 'Nothing answered on the last sweep. A host on a port that is not listed above is invisible to this by design.'
                  : 'No sweep has run yet. Press Scan now, or wait for the next one.'
                : 'Discovery is off, so nothing has been looked for.'}
          </p>
        ) : (
          <ul className="space-y-2">
            {findings.map((finding) => {
              const chosen = types[finding.endpoint] ?? typeFor(finding)
              const knownAlready = known.has(finding.endpoint) || adopted.includes(finding.endpoint)
              return (
                <li
                  key={finding.endpoint}
                  className="rounded-md border border-white/[0.07] bg-black/20 px-3 py-2"
                >
                  <div className="flex flex-wrap items-baseline gap-2">
                    <span className="font-mono text-xs text-zinc-200">{finding.endpoint}</span>
                    {finding.engine_type && (
                      <span className="text-[11px] text-zinc-400">
                        {engineDisplayName(finding.engine_type)}
                      </span>
                    )}
                    {finding.needs_key && (
                      <span className="text-[11px] text-amber-300">needs an API key</span>
                    )}
                    <span className="ml-auto text-[11px] text-zinc-600">
                      {finding.confident ? 'identified' : 'not identified'}
                    </span>
                  </div>
                  {/* The evidence, because "we think this is vLLM" without the
                      route that proved it is not a claim an operator can act on. */}
                  <p className="mt-0.5 text-[11px] text-zinc-500">{finding.evidence}</p>
                  <div className="mt-2 flex flex-wrap items-center gap-2">
                    <select
                      className={`${FIELD_CLASS} w-auto py-1 text-xs`}
                      aria-label={`Monitor ${finding.endpoint} as`}
                      value={chosen ?? ''}
                      disabled={readOnly || knownAlready}
                      onChange={(event) =>
                        setTypes((prev) => ({
                          ...prev,
                          [finding.endpoint]:
                            (event.target.value as EngineType) || (null as EngineType | null),
                        }))
                      }
                    >
                      <option value="">choose a type…</option>
                      {ENGINE_TYPES.map((type) => (
                        <option key={type} value={type}>
                          {engineDisplayName(type)}
                        </option>
                      ))}
                    </select>
                    <Button
                      size="sm"
                      disabled={
                        readOnly || knownAlready || !chosen || saveState === 'saving'
                      }
                      onClick={() => chosen && void handleAdopt(finding.endpoint, chosen)}
                    >
                      {knownAlready ? 'Monitored' : 'Monitor'}
                    </Button>
                    <Button
                      size="sm"
                      variant="outline"
                      onClick={() => setDismissed((prev) => [...prev, finding.endpoint])}
                    >
                      Hide
                    </Button>
                  </div>
                </li>
              )
            })}
          </ul>
        )}
        <p className="text-[11px] leading-snug text-zinc-600">
          Monitor adds the endpoint to this host’s monitored engines — the same write as typing the
          URL in the Engines pane. Engines found here report inference stats only; their host’s GPUs
          need the dashboard running there.
        </p>
      </div>
    </section>
  )
}
