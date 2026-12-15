import { useLatestSnapshot } from '@/hooks/useMetricsStore'
import {
  endpointHost,
  engineRowState,
  enginesSpanMultipleHosts,
  ROW_STATE_CLASS,
  ROW_STATE_WORD,
} from '@/lib/engineEndpoints'
import { engineDisplayName, engineIconSrc } from '@/lib/format'

/**
 * One chip per detected inference engine, in the app header beside the HEC
 * status dot. Each reads `<status colour> <engine logo> <engine name>` — the
 * at-a-glance answer to "which engines are up on this host", shown for *every*
 * engine rather than the one a panel happens to be bound to (a multi-engine
 * host running vLLM and llama.cpp must not read as vLLM-only).
 *
 * Re-renders on each snapshot because an engine's status is the thing it
 * exists to report; when none are detected yet there is nothing to name, so it
 * disappears rather than render an empty row.
 *
 * The machine's name joins the chip when the engines are not all on one host.
 * Two `vLLM` chips with no host are not two facts — they are one fact twice, and
 * the operator cannot tell a second engine from a second machine.
 */
export function EngineStatusStrip() {
  const snapshot = useLatestSnapshot()
  const engines = snapshot?.engines ?? []
  if (engines.length === 0) return null

  const showHost = enginesSpanMultipleHosts(engines.map((engine) => engine.endpoint))

  return (
    <div className="flex items-center gap-1.5">
      {engines.map((engine) => {
        const state = engineRowState(engine.status, false)
        const tooltip =
          engine.status.type === 'Error'
            ? `${engineDisplayName(engine.engine_type)} — ${engine.status.message}`
            : `${engineDisplayName(engine.engine_type)} — ${ROW_STATE_WORD[state]} (${engine.endpoint})`
        return (
          <div
            // Type as well as endpoint: two engine types can answer one
            // server (`:8080` serving both an Infernix and a stale Basalt
            // row), and two chips keyed by the same URL are a React
            // duplicate-key collision, not a list of two facts.
            key={`${engine.engine_type}:${engine.endpoint}`}
            title={tooltip}
            className="flex items-center gap-1.5 border border-white/[0.06] rounded-md px-2 py-1"
          >
            <span
              aria-label={tooltip}
              className={`inline-block h-2 w-2 rounded-full ${ROW_STATE_CLASS[state]}`}
            />
            <img src={engineIconSrc(engine.engine_type)} alt="" className="h-[21px] w-[21px]" />
            <span className="text-sm text-zinc-400 font-normal">
              {engineDisplayName(engine.engine_type)}
            </span>
            {showHost && (
              <span className="text-[11px] text-zinc-500" aria-hidden="true">
                {endpointHost(engine.endpoint)}
              </span>
            )}
          </div>
        )
      })}
    </div>
  )
}
