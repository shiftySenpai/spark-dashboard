/**
 * The page-level selection: the GPU and the engine target a page's `follow`
 * panels point at.
 *
 * This is the other half of the binding model in `bindings.ts`. A pinned panel
 * names its own target; every other panel defers to the selection here, which is
 * what lets the shipped default preset be one static document that is right on a
 * one-GPU laptop and on a four-GPU server. Change the selection and the whole
 * page moves with it, coherently, because every following panel reads the same
 * value.
 *
 * The selection has three layers, strongest first. What the operator **chose in
 * this session** is stored sparsely — an absent key means they have never
 * chosen, not that they chose nothing. Under that sits the page's **configured
 * source** (`pageSource.ts`), which is the choice written into the document:
 * one engine, or every engine combined. The host's own defaults fill what
 * remains. Keeping the layers apart matters on a machine whose engines come and
 * go: an unconfigured page follows whatever is running, while a page configured
 * for engine B keeps pointing at B, and the panels say B is missing rather than
 * quietly showing engine A.
 */

import { reportsMetrics } from '@/lib/engineMetrics'
import { gpuIndexOf, snapshotGpus } from '@/lib/identity'
import type { EngineSnapshot, MetricsSnapshot } from '@/types/metrics'
import type { PageSource } from './pageSource'

/**
 * What a page's following engine panels resolve to: one engine by endpoint, or
 * the aggregate over all of them.
 */
export type PageEngineTarget =
  | { kind: 'engine'; endpoint: string }
  /** Every engine at once — one row each, not any one engine's. */
  | { kind: 'all' }

/**
 * What a page's following GPU panels resolve to: one GPU by index, or the
 * aggregate over every GPU on the host (the divided, one-column-each view).
 */
export type PageGpuTarget =
  | { kind: 'gpu'; index: number }
  /** Every GPU at once — the divided view, not any one GPU. */
  | { kind: 'all' }

/** What a page's `follow` panels resolve against. */
export interface PageSelection {
  /** The GPU target following panels show. Null when the host reports no GPU. */
  gpuTarget: PageGpuTarget | null
  /** The engine target following panels show. Null when no engine is running. */
  engineTarget: PageEngineTarget | null
}

/**
 * What the page was explicitly pointed at, for this session. A key is present
 * only once something chose; absent means "defer to the page's source, then
 * the host", which is where every page starts.
 *
 * The engine half holds a whole target rather than an endpoint, so a session
 * can point a page at all models as well as at one engine — which is what
 * engine rotation steps through, starting from all models on a page whose
 * source names one engine.
 */
export interface SelectedTargets {
  readonly gpuTarget?: PageGpuTarget
  readonly engineTarget?: PageEngineTarget
}

/** Nothing to point at: no snapshot, or a host with neither GPU nor engine. */
export const NO_SELECTION: PageSelection = { gpuTarget: null, engineTarget: null }

/**
 * The selection a page resolves to on this host.
 *
 * An explicit choice — the session's, or the page's configured source — is kept
 * verbatim, including one naming an engine that is no longer here: panels
 * report that as missing, which is the whole point. The operator who changed an
 * engine's port has to see which pages now point at nothing. Only an unchosen
 * target falls back to the host's default.
 */
export function pageSelection(
  snapshot: Pick<MetricsSnapshot, 'gpu' | 'gpus' | 'engines'> | null,
  chosen: SelectedTargets,
  source?: PageSource,
): PageSelection {
  return {
    gpuTarget: chosen.gpuTarget ?? (snapshot ? defaultGpuTarget(snapshot) : null),
    engineTarget: engineTarget(snapshot, chosen, source),
  }
}

/** Point the page at one GPU, "all" GPUs, or back at the host's default with null. */
export function withSelectedGpu(
  chosen: SelectedTargets,
  target: PageGpuTarget | null,
): SelectedTargets {
  return target === null ? without(chosen, 'gpuTarget') : { ...chosen, gpuTarget: target }
}

/**
 * Point the page at one engine or at all models, or with null back at what it
 * follows without a choice: its source, then the host's default.
 */
export function withSelectedEngine(
  chosen: SelectedTargets,
  target: PageEngineTarget | null,
): SelectedTargets {
  return target === null ? without(chosen, 'engineTarget') : { ...chosen, engineTarget: target }
}

/** The three layers, strongest first: session choice, configured source, host. */
function engineTarget(
  snapshot: Pick<MetricsSnapshot, 'engines'> | null,
  chosen: SelectedTargets,
  source: PageSource | undefined,
): PageEngineTarget | null {
  if (chosen.engineTarget !== undefined) return chosen.engineTarget
  if (source !== undefined) {
    return source.kind === 'all' ? { kind: 'all' } : { kind: 'engine', endpoint: source.endpoint }
  }
  const engines = snapshot?.engines ?? []
  // The fork's rule stands (see docs/upstream-sync-2026-10-conflicts.md): a
  // multi-engine host defaults to every engine as its own row, the engine
  // counterpart of the divided multi-GPU default. Upstream's preference for the
  // one engine worth looking at is deferred with the rows-vs-aggregate conflict
  // it belongs to, and still applies where it does not compete — the
  // single-engine host below, and every page configured for one engine.
  if (engines.length > 1) return { kind: 'all' }
  const endpoint = defaultEngineEndpoint(engines)
  return endpoint === null ? null : { kind: 'engine', endpoint }
}

/**
 * Clearing a choice drops the key rather than storing a null, because absent is
 * what "never chose" looks like everywhere else — a null would freeze the page
 * on a host whose GPUs or engines change under it.
 */
function without(chosen: SelectedTargets, key: keyof SelectedTargets): SelectedTargets {
  const next: { gpuTarget?: PageGpuTarget; engineTarget?: PageEngineTarget } = { ...chosen }
  delete next[key]
  return next
}

/**
 * The host's default GPU target: every GPU on a multi-GPU host — the divided,
 * one-column-per-GPU view, which is what an operator wants rather than one
 * device standing in for the rest — or the single GPU on a one-GPU host.
 */
function defaultGpuTarget(snapshot: Pick<MetricsSnapshot, 'gpu' | 'gpus'>): PageGpuTarget {
  const gpus = snapshotGpus(snapshot)
  return gpus.length > 1 ? { kind: 'all' } : { kind: 'gpu', index: gpuIndexOf(gpus[0]) }
}

/**
 * The engine an unconfigured page follows: the first running engine that
 * reports metrics, then the first running one, and only otherwise the first
 * detected. A page that opens on a running engine with nothing to show would
 * read as a host with nothing to show.
 */
function defaultEngineEndpoint(engines: readonly EngineSnapshot[]): string | null {
  const running = engines.filter((engine) => engine.status.type === 'Running')
  const reporting = running.find(reportsMetrics)
  return (reporting ?? running[0] ?? engines[0])?.endpoint ?? null
}
