/**
 * The shape of the dashboard configuration document, and how it is read and
 * written.
 *
 * One instance-scoped document holds N pages; each page holds panels; each panel
 * carries a type, an optional operator-authored title, its grid geometry, a
 * binding and a time window. The server stores it as opaque bytes and knows none
 * of this — all schema knowledge lives here, deliberately, so the project has
 * one cross-language contract (the metrics wire format) rather than two.
 *
 * **The version ships from day one.** Migration functions are written lazily,
 * because an additive change needs none, but the version field cannot be
 * retrofitted later without sniffing at the document's shape and guessing.
 *
 * Reading is tolerant and never throws: a document that cannot be read at all
 * returns null, and the caller falls back to the default preset with a reason
 * the operator can see. Reading is also **lossy for unknown keys** — anything
 * this build does not recognize is dropped on the next save. That is safe
 * precisely because a build that adds a field bumps the version, and a
 * newer-versioned document is never parsed here.
 */

import { readBinding, type PanelBinding } from './bindings'
import { readGeometry, type PanelGeometry } from './grid'
import { isRecord } from './json'
import { readPageSource, type PageSource } from './pageSource'
import { defaultPanelTitle } from './panels'
import { TIME_WINDOW_SECONDS, type TimeWindow } from '@/types/events'
import { ENGINE_TYPES, type EngineType } from '@/types/metrics'

/**
 * The schema version this build reads and writes.
 *
 * Bump it for **every** shape change, additive ones included, and add the
 * migration that goes with it — an additive migration is a no-op, but the bump
 * is what keeps an older build from parsing the document, dropping the field it
 * has never heard of, and saving the loss. There is no down-migration: a
 * document from a newer version falls back to the preset with a banner, which
 * is what makes rolling the dashboard back recoverable.
 *
 * - v2 added the optional per-page `source` (`lib/dashboard/pageSource`).
 * - v3 added the optional `engines` section: API keys the operator stored for
 *   engine front ends that serve `/metrics` behind a bearer token.
 * - v4 added `export.hec.metrics_mode`.
 * - v5 adds the optional `logging` section: which local sinks are enabled and
 *   how long they keep data (ADR 0007). Additive, so its migration is an
 *   identity — but an older build that parsed a v5 document would drop the
 *   section on its next save and silently stop the operator's logging.
 * - v6 widens an `engines` entry with an optional `engine_type`, which is what
 *   makes a row *monitor* an endpoint rather than only hold a key for one. The
 *   endpoint is still never stored in the document (the server keeps it host-
 *   wide beside the keys); an older build would drop the field on its next save
 *   and silently stop watching a remote engine, so this needs the bump like any
 *   other additive change.
 */
export const DASHBOARD_SCHEMA_VERSION = 6

/** Defaults the exporter uses when the operator has not chosen an index. */
export const DASHBOARD_DEFAULTS = {
  hecMetricsMode: 'metrics' as HecMetricsMode,
  hecIndex: 'metrics',
  hecEventsIndex: 'main',
  /** Matches the server's `DEFAULT_RETENTION_HOURS`. */
  retentionHours: 24,
} as const

/** How long a local sink may keep data, in hours. The ceiling is the server's
 * `MAX_RETENTION_HOURS`; a document that asks for more is clamped, not refused,
 * because refusing would put a saved dashboard into an error banner over a
 * hand-edited number. */
export const RETENTION_HOURS_MIN = 1
export const RETENTION_HOURS_MAX = 168

/** Time window a panel's chart covers when the operator has not chosen one. */
export const DEFAULT_TIME_WINDOW: TimeWindow = '5m'

/** The whole configuration: a versioned list of pages, plus the optional
 * global export section. The export section is global (host-scoped) rather
 * than per page, which is why it lives beside `pages` instead of inside one. */
export interface DashboardDocument {
  version: number
  pages: DashboardPage[]
  /** Absent until the operator configures Splunk HEC export. Presence = enabled. */
  export?: HecExportConfig
  /**
   * Absent until the operator stores a key: no operator-configured keys at all,
   * which is the state a CLI-only deployment stays in.
   */
  engines?: { endpoints: EngineEndpointKey[] }
  /**
   * Absent until the operator enables a local sink (ADR 0007). Presence with
   * both flags false is what a save that turned both off writes; the server
   * stores the section in `sinks.json`, never in the document it keeps.
   */
  logging?: LocalLoggingConfig
}

/**
 * The `logging` section: which local sinks write, and for how long.
 *
 * Retention is the only size an operator may set. The byte caps and the paths
 * are server flags and environment — a dashboard save is unauthenticated, so a
 * disk limit a caller can choose is not a limit.
 */
export interface LocalLoggingConfig {
  /** Append GPU/model/startup events to `<state-dir>/events.jsonl`. */
  events_file: boolean
  /** Store metric samples in `<state-dir>/history.sqlite`. */
  metrics_store: boolean
  /** Both sinks prune at this age. 1–168 hours. */
  retention_hours: number
}

/**
 * One engine endpoint the operator has stored a key for, mirroring the
 * server's view. The key is write-only like the HEC token: the server answers
 * reads with it masked (`…f3a9`), and a save that sends it back masked or
 * empty keeps the stored one.
 */
export interface EngineEndpointKey {
  /**
   * Engine base URL, e.g. `http://127.0.0.1:18500`. Kept exactly as stored —
   * the server matches keys to endpoints by this string, so trimming or
   * normalizing it would silently orphan the key it carries.
   */
  endpoint: string
  /**
   * What the server last returned: the stored key masked (`…f3a9`), or a value
   * the operator typed. Masked or empty means "keep the stored key" on save.
   */
  api_key: string
  /**
   * Set when the operator adopted this endpoint for monitoring: the engine to
   * poll it as. Absent means the row only holds a key, which is every entry
   * written before adoption existed and every entry for an engine detection
   * already finds. The server reads a type as "watch this endpoint" and applies
   * it on its next detection pass, so a remote engine needs no restart.
   */
  engine_type?: EngineType
}

/**
 * The `export.hec` section of the document, mirroring the server's view.
 * The token is write-only: the server answers reads with it masked
 * (`…abcd`), and a save that sends an empty token keeps the stored one.
 */
export interface HecExportConfig {
  url: string
  /**
   * What the server last returned: the stored token masked (`…abcd`), or a
   * value the operator typed. Empty means "keep the stored token" on save.
   */
  token: string
  /** Metrics-type index the metric events land in. Default `metrics`. */
  index: string
  /** Conventional index GPU events land in. Default `main`. */
  events_index: string
  /**
   * How the per-tick samples are encoded, and so which index they land in:
   * `metrics` puts Splunk metric fields in the metrics index, `events` puts
   * one plain JSON event per sample in `events_index`. Default `metrics`.
   */
  metrics_mode: HecMetricsMode
}

/**
 * The two HEC sample formats: Splunk's multi-metric format (`mstats` only), or
 * plain events that search like ordinary log data.
 */
export type HecMetricsMode = 'metrics' | 'events'

/** The mask the server applies to stored tokens on read. */
export const HEC_TOKEN_MASK_PREFIX = '…'

/** One named arrangement of panels, addressable by its own URL. */
export interface DashboardPage {
  /**
   * Stable identifier, used in the page's URL. Independent of the name so a
   * rename does not break a kiosk display's bookmark.
   */
  id: string
  name: string
  /**
   * What the page's following panels show by default. Absent means automatic —
   * the host's own default — which is where every page starts.
   */
  source?: PageSource
  panels: DashboardPanel[]
}

/** One panel on a page. */
export interface DashboardPanel {
  /** Unique within its page. */
  id: string
  /**
   * A `PanelType` when this build implements it. Typed as a plain string
   * because a rolled-back build must still be able to hold a panel it cannot
   * render rather than discard it.
   */
  type: string
  /** Absent when the operator has not renamed the panel. */
  title?: string
  geometry: PanelGeometry
  binding: PanelBinding
  window: TimeWindow
}

/**
 * Reads a document at the current schema version. Null when there is nothing
 * readable here, including when the version is not this build's — deciding what
 * to show instead is the loader's job, because only it knows whether the
 * document came from the future or merely needs migrating.
 */
export function parseDashboardDocument(raw: unknown): DashboardDocument | null {
  if (!isRecord(raw)) return null
  if (raw.version !== DASHBOARD_SCHEMA_VERSION) return null
  if (!Array.isArray(raw.pages)) return null

  const pages = raw.pages.filter(isRecord).map(readPage)
  // A list that held entries and yielded no readable page is corruption. An
  // empty list is not: a configuration can legitimately have no pages, and
  // calling that unreadable would put a "cannot be read" banner in front of an
  // operator who had simply deleted their last one.
  if (pages.length === 0 && raw.pages.length > 0) return null

  const document: DashboardDocument = { version: DASHBOARD_SCHEMA_VERSION, pages: withUniqueIds(pages, 'page') }
  const hecExport = readHecExport(raw.export)
  if (hecExport) document.export = hecExport
  const engines = readEngineKeys(raw.engines)
  if (engines) document.engines = engines
  const logging = readLogging(raw.logging)
  if (logging) document.logging = logging

  return document
}

/**
 * Writes the document for the server to store.
 *
 * Only known keys are written, and geometry is written in full rather than
 * relying on the grid library's habit of omitting its own defaults — so the file
 * on disk describes itself, and a future migration reading it does not have to
 * know which values were elided.
 */
export function serializeDashboardDocument(document: DashboardDocument): string {
  return JSON.stringify({
    version: DASHBOARD_SCHEMA_VERSION,
    pages: document.pages.map((page) => ({
      id: page.id,
      name: page.name,
      // Omitted rather than written as a sentinel, so "never configured" stays
      // what absence means everywhere else in the document.
      ...(page.source === undefined
        ? {}
        : {
            source:
              page.source.kind === 'engine'
                ? { kind: 'engine', endpoint: page.source.endpoint }
                : { kind: 'all' },
          }),
      panels: page.panels.map((panel) => ({
        id: panel.id,
        type: panel.type,
        // Omitted rather than written as null, so "never renamed" stays
        // distinguishable from "renamed to nothing".
        ...(panel.title === undefined ? {} : { title: panel.title }),
        geometry: {
          x: panel.geometry.x,
          y: panel.geometry.y,
          w: panel.geometry.w,
          h: panel.geometry.h,
        },
        binding: panel.binding,
        window: panel.window,
      })),
    })),
    // Absence is what disables the export; a save never writes an empty
    // section into existence.
    ...(document.export === undefined
      ? {}
      : {
          export: {
            hec: {
              url: document.export.url,
              token: secretForSave(document.export.token),
              index: document.export.index,
              events_index: document.export.events_index,
              metrics_mode: document.export.metrics_mode,
            },
          },
        }),
    // Same rule as the export: absence is the unconfigured state, so a document
    // with nothing in the section is written as though it had none.
    ...(document.engines === undefined || document.engines.endpoints.length === 0
      ? {}
      : {
          engines: {
            endpoints: document.engines.endpoints.map((entry) => ({
              endpoint: entry.endpoint,
              api_key: secretForSave(entry.api_key),
              // Only an adoption names a type, and only an adoption needs it on
              // the wire. A key-only row sends the field's absence, which is how
              // the server tells the two apart.
              ...(entry.engine_type === undefined ? {} : { engine_type: entry.engine_type }),
            })),
          },
        }),
    // Unlike the two above, a `logging` section *is* written when both sinks are
    // off: the dialog's Save writes both flags false, and the server's write path
    // reads that as "turn both sinks off". Dropping the section instead would
    // leave the previous setting on the server, which is not what the operator
    // just clicked. The server strips it before storing, so nothing lands on disk
    // here twice.
    ...(document.logging === undefined
      ? {}
      : {
          logging: {
            events_file: document.logging.events_file,
            metrics_store: document.logging.metrics_store,
            retention_hours: clampRetentionHours(document.logging.retention_hours),
          },
        }),
  })
}

/** The retention the server will accept, from whatever the form holds. */
export function clampRetentionHours(hours: number): number {
  if (!Number.isFinite(hours)) return DASHBOARD_DEFAULTS.retentionHours
  return Math.min(RETENTION_HOURS_MAX, Math.max(RETENTION_HOURS_MIN, Math.round(hours)))
}

/**
 * The server stores the operator's real secret; a masked value is the server's
 * display copy, not data. On save a masked secret reverts to empty, which is
 * the server's "keep the stored one" encoding — for the HEC token and for an
 * engine API key alike.
 *
 * ponytail: a secret the operator literally typed starting with `…` is lost on
 * save; the server's own mask prefix is not a plausible secret character.
 */
function secretForSave(secret: string): string {
  return secret.startsWith(HEC_TOKEN_MASK_PREFIX) ? '' : secret
}

/**
 * Reads the `export.hec` section tolerantly. Absent (or not a record with a
 * string url) means "not configured" — the exporter's off state, which is a
 * normal configuration, not a fault.
 */
function readHecExport(raw: unknown): HecExportConfig | undefined {
  if (!isRecord(raw) || !isRecord(raw.hec)) return undefined
  const hec = raw.hec
  if (typeof hec.url !== 'string') return undefined

  return {
    url: hec.url,
    token: typeof hec.token === 'string' ? hec.token : '',
    index: typeof hec.index === 'string' && hec.index.length > 0 ? hec.index : 'metrics',
    events_index: typeof hec.events_index === 'string' && hec.events_index.length > 0 ? hec.events_index : 'main',
    // Anything but the literal 'events' is today's format, so a document
    // written before the toggle keeps the operator's existing index.
    metrics_mode: hec.metrics_mode === 'events' ? 'events' : 'metrics',
  }
}

/**
 * Reads the `engines` section tolerantly: bad entries are skipped, and the
 * section is dropped when nothing readable remains. Absent is a normal
 * configuration, not a fault — it is the CLI-only deployment, where the
 * operator has keys in flags rather than in the shared document.
 *
 * A masked `api_key` is kept as received rather than being treated as a real
 * key: the UI shows it, and the save path turns it back into the empty
 * keep-the-stored-key encoding. Rewriting it here would put the mask itself in
 * front of the engine as a credential.
 */
function readEngineKeys(raw: unknown): DashboardDocument['engines'] {
  if (!isRecord(raw) || !Array.isArray(raw.endpoints)) return undefined

  const endpoints: EngineEndpointKey[] = []
  for (const entry of raw.endpoints) {
    if (
      !isRecord(entry) ||
      typeof entry.endpoint !== 'string' ||
      typeof entry.api_key !== 'string'
    ) {
      continue
    }
    // Rebuilt field by field rather than passed through, so a stray key from a
    // hand-edited document cannot survive a parse and then vanish on save.
    // An unreadable `engine_type` drops itself rather than the entry: a row that
    // only holds a key is a normal state, and losing the key would be the worse
    // half of the mistake.
    const engine_type = ENGINE_TYPES.includes(entry.engine_type as EngineType)
      ? (entry.engine_type as EngineType)
      : undefined
    endpoints.push({
      endpoint: entry.endpoint,
      api_key: entry.api_key,
      ...(engine_type === undefined ? {} : { engine_type }),
    })
  }

  return endpoints.length > 0 ? { endpoints } : undefined
}

/**
 * Reads the `logging` section tolerantly: a bad or missing flag is `false`, a
 * bad retention is the default. Absent means "never configured", which is
 * upstream's behaviour — no local logging, no new files.
 */
function readLogging(raw: unknown): DashboardDocument['logging'] {
  if (!isRecord(raw)) return undefined
  return {
    events_file: raw.events_file === true,
    metrics_store: raw.metrics_store === true,
    retention_hours: clampRetentionHours(
      typeof raw.retention_hours === 'number' ? raw.retention_hours : DASHBOARD_DEFAULTS.retentionHours,
    ),
  }
}

/** What the panel's header reads: the operator's title, or the type's default. */
export function panelTitle(panel: Pick<DashboardPanel, 'type' | 'title'>): string {
  return panel.title ?? defaultPanelTitle(panel.type)
}

function readPage(raw: Record<string, unknown>): DashboardPage {
  const panels = Array.isArray(raw.panels) ? raw.panels.filter(isRecord).map(readPanel) : []
  const source = readPageSource(raw.source)

  return {
    id: readId(raw.id),
    name: readText(raw.name) ?? '',
    ...(source === undefined ? {} : { source }),
    panels: withUniqueIds(panels, 'panel'),
  }
}

function readPanel(raw: Record<string, unknown>): DashboardPanel {
  const title = readText(raw.title)

  return {
    id: readId(raw.id),
    type: readText(raw.type) ?? '',
    ...(title === undefined ? {} : { title }),
    geometry: readGeometry(raw.geometry),
    binding: readBinding(raw.binding),
    window: readWindow(raw.window),
  }
}

/**
 * A trimmed, non-empty string, or undefined. Whitespace-only is treated as
 * absent so a title cleared in the UI reverts to the panel type's default
 * rather than rendering as a blank header.
 */
function readText(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined
  const trimmed = value.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

/** Empty marks "no usable id"; `withUniqueIds` fills it from the position. */
function readId(value: unknown): string {
  return readText(value) ?? ''
}

function readWindow(value: unknown): TimeWindow {
  return typeof value === 'string' && Object.hasOwn(TIME_WINDOW_SECONDS, value)
    ? (value as TimeWindow)
    : DEFAULT_TIME_WINDOW
}

/**
 * Gives everything a unique, non-empty id, derived from its position when the
 * document had none or repeated one.
 *
 * Repairing rather than rejecting is the point: an id collision would break the
 * grid's keys and a page's URL, but discarding the offender loses an
 * arrangement the operator built by hand. Pages get a display name here too,
 * for the same reason.
 */
function withUniqueIds<T extends { id: string }>(items: T[], kind: 'page' | 'panel'): T[] {
  const taken = new Set<string>()

  return items.map((item, position) => {
    let id = item.id || `${kind}-${position + 1}`
    for (let suffix = 2; taken.has(id); suffix++) {
      id = `${item.id || `${kind}-${position + 1}`}-${suffix}`
    }
    taken.add(id)

    const named =
      kind === 'page' && 'name' in item && !item.name
        ? { ...item, name: `Page ${position + 1}` }
        : item

    return { ...named, id }
  })
}
