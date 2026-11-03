import { describe, it, expect } from 'vitest'
import {
  DASHBOARD_MIGRATION_PATH,
  runMigrations,
  type DashboardMigration,
  type MigrationPath,
} from './migrations'
import { DASHBOARD_SCHEMA_VERSION, parseDashboardDocument } from './schema'

/**
 * One real document in a superseded format, and what it has to become.
 *
 * Every registered migration needs an entry here — the coverage spec below
 * fails otherwise. Adding the first migration means appending a case, not
 * building a harness: paste the document as it was actually written by the
 * older build, and assert the panels the operator should still see.
 */
interface MigrationFixture {
  name: string
  /** The document exactly as the older build persisted it. */
  stored: unknown
  /** The version `stored` declares — the same number as the migration's `from`. */
  from: number
  /** What the migrated document must contain, checked after a full parse. */
  expect: (document: NonNullable<ReturnType<typeof parseDashboardDocument>>) => void
}

const MIGRATION_FIXTURES: MigrationFixture[] = [
  {
    name: 'a v1 document, from before the per-page source',
    // As the v1 build's serializer actually wrote it: full geometry, explicit
    // binding and window, no `source` anywhere.
    stored: {
      version: 1,
      pages: [
        {
          id: 'overview',
          name: 'Overview',
          panels: [
            {
              id: 'decode',
              type: 'engine-decode-throughput',
              geometry: { x: 0, y: 0, w: 6, h: 3 },
              binding: { kind: 'follow' },
              window: '5m',
            },
            {
              id: 'pinned',
              type: 'gpu-utilization',
              title: 'My GPU',
              geometry: { x: 6, y: 0, w: 3, h: 3 },
              binding: { kind: 'gpu', index: 1 },
              window: '15m',
            },
          ],
        },
      ],
    },
    from: 1,
    expect: (document) => {
      // The addition was the optional source, so a v1 page comes through
      // whole and without one — absent is automatic, which is what it was.
      expect(document.pages).toHaveLength(1)
      expect(document.pages[0].source).toBeUndefined()
      expect(document.pages[0].panels.map((panel) => panel.id)).toEqual(['decode', 'pinned'])
      expect(document.pages[0].panels[1].binding).toEqual({ kind: 'gpu', index: 1 })
    },
  },
  {
    name: 'a v2 document, from before operator-stored engine keys',
    // As the v2 build's serializer actually wrote it: a configured export
    // section with the token as the server returns it, and pages whose
    // geometry, bindings and windows are all explicit.
    stored: {
      version: 2,
      pages: [
        {
          id: 'overview',
          name: 'Overview',
          source: { kind: 'all' },
          panels: [
            {
              id: 'decode',
              type: 'engine-decode-throughput',
              geometry: { x: 0, y: 0, w: 6, h: 3 },
              binding: { kind: 'engine', endpoint: 'http://127.0.0.1:18500' },
              window: '15m',
            },
          ],
        },
        { id: 'empty', name: 'Empty', panels: [] },
      ],
      export: {
        hec: {
          url: 'https://splunk.example.com:8088/services/collector',
          token: '…-abc',
          index: 'metrics',
          events_index: 'main',
        },
      },
    },
    from: 2,
    expect: (document) => {
      // Parsing only accepts this build's version, so reaching here at all is
      // the proof the step walked the document to 3; what is asserted below is
      // that it carried the operator's data across untouched.
      expect(document.version).toBe(DASHBOARD_SCHEMA_VERSION)
      expect(document.pages[0].source).toEqual({ kind: 'all' })
      expect(document.pages[0].panels[0]).toEqual({
        id: 'decode',
        type: 'engine-decode-throughput',
        geometry: { x: 0, y: 0, w: 6, h: 3 },
        binding: { kind: 'engine', endpoint: 'http://127.0.0.1:18500' },
        window: '15m',
      })
      expect(document.pages[1].panels).toEqual([])
      expect(document.export).toEqual({
        url: 'https://splunk.example.com:8088/services/collector',
        token: '…-abc',
        index: 'metrics',
        events_index: 'main',
        // The mode arrived in v4; a v2 document had only one format to mean.
        metrics_mode: 'metrics',
      })
      // Nothing to invent: v2 had no engine keys, so a migrated document is
      // exactly what the CLI-only deployment still is.
      expect(document.engines).toBeUndefined()
    },
  },
  {
    name: 'a v3 document, from before the metric-mode toggle',
    // As the v3 build wrote it: both index fields, no `metrics_mode`. The
    // operator's samples were metric events, and must stay metric events.
    stored: {
      version: 3,
      pages: [
        {
          id: 'overview',
          name: 'Overview',
          source: { kind: 'all' },
          panels: [
            {
              id: 'gputemp',
              type: 'gpu-temperature',
              geometry: { x: 0, y: 0, w: 3, h: 3 },
              binding: { kind: 'follow' },
              window: '5m',
            },
          ],
        },
      ],
      export: {
        hec: {
          url: 'https://splunk.example.com:8088/services/collector',
          token: '…-abc',
          index: 'ai-perf',
          events_index: 'main',
        },
      },
    },
    from: 3,
    expect: (document) => {
      expect(document.version).toBe(DASHBOARD_SCHEMA_VERSION)
      expect(document.export).toEqual({
        url: 'https://splunk.example.com:8088/services/collector',
        token: '…-abc',
        index: 'ai-perf',
        events_index: 'main',
        metrics_mode: 'metrics',
      })
    },
  },
  {
    name: 'a v4 document, from before the local sinks existed',
    // As the v4 build wrote it: no `logging` section, because nothing could
    // store anything locally. The migration must not invent one — a document
    // that arrives with a section the operator never asked for would turn on
    // disk writes for someone who upgraded and walked away.
    stored: {
      version: 4,
      pages: [
        {
          id: 'overview',
          name: 'Overview',
          panels: [
            {
              id: 'hist',
              type: 'gpu-utilization',
              geometry: { x: 0, y: 0, w: 3, h: 3 },
              binding: { kind: 'follow' },
              window: '5m',
            },
          ],
        },
      ],
      engines: { endpoints: [{ endpoint: 'http://127.0.0.1:8000', api_key: '…9f3a' }] },
    },
    from: 4,
    expect: (document) => {
      expect(document.version).toBe(DASHBOARD_SCHEMA_VERSION)
      expect(document.logging).toBeUndefined()
      expect(document.engines).toEqual({
        endpoints: [{ endpoint: 'http://127.0.0.1:8000', api_key: '…9f3a' }],
      })
      expect(document.pages[0].panels[0].type).toBe('gpu-utilization')
    },
  },
  {
    name: 'a v5 document, from before an endpoint could be monitored',
    // As the v5 build wrote it: an `engines` entry holding a key and nothing
    // else. The migration must carry it forward unchanged — an absent
    // `engine_type` is the key-only state, and inventing a type here would put
    // the operator's dashboard into polling an engine they never chose.
    stored: {
      version: 5,
      pages: [
        {
          id: 'overview',
          name: 'Overview',
          panels: [
            {
              id: 'eng',
              type: 'engine-status',
              geometry: { x: 0, y: 0, w: 3, h: 3 },
              binding: { kind: 'follow' },
              window: '5m',
            },
          ],
        },
      ],
      engines: {
        endpoints: [
          { endpoint: 'http://127.0.0.1:18500', api_key: '…b7c2' },
          { endpoint: 'http://192.168.1.202:8080', api_key: '' },
        ],
      },
    },
    from: 5,
    expect: (document) => {
      expect(document.version).toBe(DASHBOARD_SCHEMA_VERSION)
      expect(document.engines).toEqual({
        endpoints: [
          { endpoint: 'http://127.0.0.1:18500', api_key: '…b7c2' },
          { endpoint: 'http://192.168.1.202:8080', api_key: '' },
        ],
      })
      expect(document.engines?.endpoints[1].engine_type).toBeUndefined()
    },
  },
]

/** A stand-in migration, so the runner's chaining is covered before there is a real one. */
function stub(from: number, mark: string): DashboardMigration {
  return {
    from,
    migrate: (document) => ({ ...document, marks: [...asMarks(document.marks), mark] }),
  }
}

function asMarks(value: unknown): string[] {
  return Array.isArray(value) ? (value as string[]) : []
}

function path(migrations: DashboardMigration[], target: number): MigrationPath {
  return { migrations, target }
}

describe('runMigrations against the real migration path', () => {
  it('runs nothing against a document already at the current version', () => {
    const stored = { version: DASHBOARD_SCHEMA_VERSION, pages: [] }
    const outcome = runMigrations(stored, DASHBOARD_SCHEMA_VERSION)

    expect(outcome).toEqual({ status: 'current', document: stored })
  })

  it('has a fixture for every registered migration', () => {
    // Kept in step deliberately: a migration without a real document to prove
    // it against is a migration nobody has run.
    expect(MIGRATION_FIXTURES.map((fixture) => fixture.from).sort()).toEqual(
      DASHBOARD_MIGRATION_PATH.migrations.map((migration) => migration.from).sort(),
    )
  })

  it('targets the version this build reads', () => {
    expect(DASHBOARD_MIGRATION_PATH.target).toBe(DASHBOARD_SCHEMA_VERSION)
  })

  it('leaves no gap in the chain of registered migrations', () => {
    const froms = DASHBOARD_MIGRATION_PATH.migrations.map((migration) => migration.from)
    expect(froms).toEqual([...froms].sort((a, b) => a - b))
    froms.forEach((from, position) => {
      if (position > 0) expect(from).toBe(froms[position - 1] + 1)
    })
  })

  for (const fixture of MIGRATION_FIXTURES) {
    it(`migrates ${fixture.name} into a document that still parses`, () => {
      const outcome = runMigrations(fixture.stored, fixture.from)
      expect(outcome.status).toBe('migrated')

      const document = parseDashboardDocument(
        outcome.status === 'migrated' ? outcome.document : null,
      )
      expect(document).not.toBeNull()
      fixture.expect(document!)
    })
  }
})

describe('runMigrations chaining', () => {
  it('applies every step in order and stamps the version it reached', () => {
    const outcome = runMigrations({ version: 1 }, 1, path([stub(1, 'a'), stub(2, 'b')], 3))

    expect(outcome).toEqual({
      status: 'migrated',
      ran: 2,
      document: { version: 3, marks: ['a', 'b'] },
    })
  })

  it("starts from the document's own version rather than the beginning", () => {
    const outcome = runMigrations({ version: 2 }, 2, path([stub(1, 'a'), stub(2, 'b')], 3))

    expect(outcome).toEqual({
      status: 'migrated',
      ran: 1,
      document: { version: 3, marks: ['b'] },
    })
  })

  it('leaves the stored document untouched', () => {
    // A read path that mutated its input would be a step towards writing back
    // on load, which is exactly what must not happen to a shared document.
    const stored = { version: 1, marks: ['original'] }
    runMigrations(stored, 1, path([stub(1, 'a')], 2))

    expect(stored).toEqual({ version: 1, marks: ['original'] })
  })

  it('refuses a version with no migration to run', () => {
    // A document older than the oldest migration cannot be brought forward.
    expect(runMigrations({ version: 0 }, 0, path([stub(1, 'a')], 2))).toEqual({
      status: 'unmigratable',
      from: 0,
    })
  })

  it('refuses a version from the future rather than looping', () => {
    expect(runMigrations({ version: 9 }, 9, path([stub(1, 'a')], 2))).toEqual({
      status: 'unmigratable',
      from: 9,
    })
  })

  it('refuses a chain that stops short of the target', () => {
    // Registering 1→2 while the build reads version 3 is a programming error,
    // and silently handing back a half-migrated document would hide it.
    expect(runMigrations({ version: 1 }, 1, path([stub(1, 'a')], 3))).toEqual({
      status: 'unmigratable',
      from: 1,
    })
  })
})
