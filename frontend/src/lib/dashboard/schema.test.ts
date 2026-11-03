import { describe, it, expect } from 'vitest'
import {
  DASHBOARD_DEFAULTS,
  DASHBOARD_SCHEMA_VERSION,
  DEFAULT_TIME_WINDOW,
  panelTitle,
  parseDashboardDocument,
  RETENTION_HOURS_MAX,
  RETENTION_HOURS_MIN,
  serializeDashboardDocument,
} from './schema'
import { FOLLOW } from './bindings'

/** A minimal well-formed raw document, as it would sit on disk. */
function rawDocument(overrides: Record<string, unknown> = {}) {
  return {
    version: DASHBOARD_SCHEMA_VERSION,
    pages: [
      {
        id: 'overview',
        name: 'Overview',
        panels: [
          {
            id: 'util',
            type: 'gpu-utilization',
            geometry: { x: 0, y: 0, w: 3, h: 2 },
            binding: { kind: 'follow' },
            window: '5m',
          },
        ],
      },
    ],
    ...overrides,
  }
}

describe('DASHBOARD_SCHEMA_VERSION', () => {
  it('is the version this build reads and writes', () => {
    // The number is the whole contract between builds: an older one refuses the
    // document rather than saving a lossy copy of it. Pinned as a literal so a
    // bump is a deliberate edit — `migrations.test.ts` fails if no step reaches
    // it, and this fails if it moves without anyone deciding to.
    expect(DASHBOARD_SCHEMA_VERSION).toBe(6)
  })
})

describe('parseDashboardDocument', () => {
  it('yields typed pages and panels', () => {
    const document = parseDashboardDocument(rawDocument())

    expect(document).not.toBeNull()
    expect(document!.version).toBe(DASHBOARD_SCHEMA_VERSION)
    expect(document!.pages).toHaveLength(1)

    const page = document!.pages[0]
    expect(page.id).toBe('overview')
    expect(page.name).toBe('Overview')
    expect(page.panels).toEqual([
      {
        id: 'util',
        type: 'gpu-utilization',
        geometry: { x: 0, y: 0, w: 3, h: 2 },
        binding: FOLLOW,
        window: '5m',
      },
    ])
  })

  it('keeps a pinned binding and a per-panel window', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          {
            id: 'compare',
            name: 'Compare',
            panels: [
              {
                id: 'a',
                type: 'gpu-power',
                geometry: { x: 0, y: 0, w: 6, h: 4 },
                binding: { kind: 'gpu', index: 1 },
                window: '15m',
              },
              {
                id: 'b',
                type: 'engine-latency',
                geometry: { x: 6, y: 0, w: 6, h: 4 },
                binding: { kind: 'engine', endpoint: 'http://localhost:8000' },
                window: '10m',
              },
            ],
          },
        ],
      }),
    )

    expect(document!.pages[0].panels[0].binding).toEqual({ kind: 'gpu', index: 1 })
    expect(document!.pages[0].panels[0].window).toBe('15m')
    expect(document!.pages[0].panels[1].binding).toEqual({
      kind: 'engine',
      endpoint: 'http://localhost:8000',
    })
    expect(document!.pages[0].panels[1].window).toBe('10m')
  })

  it('keeps a panel type this build does not implement', () => {
    // Dropping it would silently reflow an arrangement the operator authored.
    // The panel keeps its slot; rendering it is the placeholder's problem.
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          {
            id: 'p',
            name: 'P',
            panels: [{ id: 'x', type: 'gpu-voltage', geometry: { x: 0, y: 0, w: 1, h: 1 } }],
          },
        ],
      }),
    )

    expect(document!.pages[0].panels[0].type).toBe('gpu-voltage')
  })

  it('resolves a sparse geometry to single cells', () => {
    // The grid serializer omits values equal to its defaults, so a 1x1 panel
    // arrives with no width or height at all.
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          {
            id: 'p',
            name: 'P',
            panels: [{ id: 'x', type: 'memory', geometry: { x: 4, y: 3 } }],
          },
        ],
      }),
    )

    expect(document!.pages[0].panels[0].geometry).toEqual({ x: 4, y: 3, w: 1, h: 1 })
  })

  it('defaults an absent binding and window', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          {
            id: 'p',
            name: 'P',
            panels: [{ id: 'x', type: 'gpu-temperature', geometry: { x: 0, y: 0, w: 2, h: 2 } }],
          },
        ],
      }),
    )

    expect(document!.pages[0].panels[0].binding).toEqual(FOLLOW)
    expect(document!.pages[0].panels[0].window).toBe(DEFAULT_TIME_WINDOW)
  })

  it('falls back to the default window for one it does not recognize', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          {
            id: 'p',
            name: 'P',
            panels: [
              { id: 'x', type: 'memory', geometry: { x: 0, y: 0, w: 1, h: 1 }, window: '4h' },
            ],
          },
        ],
      }),
    )

    expect(document!.pages[0].panels[0].window).toBe(DEFAULT_TIME_WINDOW)
  })

  it('names a page and its panels when the identifiers are missing', () => {
    // Identifiers key the grid and the page URLs, so one has to exist; deriving
    // it from position keeps every panel the operator arranged.
    const document = parseDashboardDocument(
      rawDocument({
        pages: [{ panels: [{ type: 'memory' }, { type: 'disk-io' }] }],
      }),
    )

    expect(document!.pages[0].id).toBe('page-1')
    expect(document!.pages[0].name).toBe('Page 1')
    expect(document!.pages[0].panels.map((panel) => panel.id)).toEqual(['panel-1', 'panel-2'])
  })

  it('makes duplicated identifiers unique instead of losing a panel', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          { id: 'dup', name: 'One', panels: [{ id: 'same', type: 'memory' }] },
          { id: 'dup', name: 'Two', panels: [{ id: 'same', type: 'memory' }, { id: 'same', type: 'disk-io' }] },
        ],
      }),
    )

    expect(document!.pages.map((page) => page.id)).toEqual(['dup', 'dup-2'])
    expect(document!.pages[1].panels.map((panel) => panel.id)).toEqual(['same', 'same-2'])
  })

  it('keeps an operator-authored panel title and drops a blank one', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          {
            id: 'p',
            name: 'P',
            panels: [
              { id: 'a', type: 'memory', title: '  Host RAM  ' },
              { id: 'b', type: 'disk-io', title: '   ' },
            ],
          },
        ],
      }),
    )

    expect(document!.pages[0].panels[0].title).toBe('Host RAM')
    expect(document!.pages[0].panels[1].title).toBeUndefined()
  })

  it('keeps a page source naming an engine or all models', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          { id: 'qwen', name: 'Qwen', source: { kind: 'engine', endpoint: 'http://localhost:8000' }, panels: [] },
          { id: 'global', name: 'Global', source: { kind: 'all' }, panels: [] },
        ],
      }),
    )

    expect(document!.pages[0].source).toEqual({ kind: 'engine', endpoint: 'http://localhost:8000' })
    expect(document!.pages[1].source).toEqual({ kind: 'all' })
  })

  it('reads an absent or unreadable page source as automatic', () => {
    // Automatic is the state every page began in, and no panel label promises
    // the lost target — a following panel names whatever it resolves to.
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          { id: 'a', name: 'A', panels: [] },
          { id: 'b', name: 'B', source: { kind: 'engine' }, panels: [] },
          { id: 'c', name: 'C', source: 'all', panels: [] },
          { id: 'd', name: 'D', source: { kind: 'everything' }, panels: [] },
        ],
      }),
    )

    for (const page of document!.pages) {
      expect(page.source).toBeUndefined()
    }
  })

  it('drops a panel that is not an object at all', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [{ id: 'p', name: 'P', panels: ['gpu-utilization', null, { id: 'a', type: 'memory' }] }],
      }),
    )

    expect(document!.pages[0].panels.map((panel) => panel.type)).toEqual(['memory'])
  })

  it('accepts a page with no panels', () => {
    // An operator can empty a page while rearranging; that is not corruption.
    const document = parseDashboardDocument(
      rawDocument({ pages: [{ id: 'p', name: 'P', panels: [] }] }),
    )

    expect(document!.pages[0].panels).toEqual([])
  })

  it('accepts a document with no pages', () => {
    // Deleting the last page is something an operator can do, so it must not be
    // reported as a configuration that cannot be read.
    expect(parseDashboardDocument(rawDocument({ pages: [] }))?.pages).toEqual([])
  })

  it('rejects a document that is not a document', () => {
    expect(parseDashboardDocument(null)).toBeNull()
    expect(parseDashboardDocument(undefined)).toBeNull()
    expect(parseDashboardDocument('{}')).toBeNull()
    expect(parseDashboardDocument(42)).toBeNull()
    expect(parseDashboardDocument([])).toBeNull()
    expect(parseDashboardDocument({})).toBeNull()
  })

  it('rejects a document whose pages could not be read', () => {
    // Distinct from an empty list: entries were stored here and none of them
    // survived, which is corruption the operator has to be told about rather
    // than a configuration they emptied themselves.
    expect(parseDashboardDocument(rawDocument({ pages: 'overview' }))).toBeNull()
    expect(parseDashboardDocument(rawDocument({ pages: [7, null] }))).toBeNull()
  })

  it('rejects a version other than the one this build reads', () => {
    // Choosing a fallback is the loader's job, which knows whether the document
    // is from the future or merely unmigrated.
    expect(parseDashboardDocument(rawDocument({ version: DASHBOARD_SCHEMA_VERSION + 1 }))).toBeNull()
    expect(parseDashboardDocument(rawDocument({ version: undefined }))).toBeNull()
    expect(parseDashboardDocument(rawDocument({ version: '1' }))).toBeNull()
  })
})

describe('serializeDashboardDocument', () => {
  it('round-trips a document unchanged', () => {
    const document = parseDashboardDocument(rawDocument())!
    expect(parseDashboardDocument(JSON.parse(serializeDashboardDocument(document)))).toEqual(document)
  })

  it('round-trips a document that arrived sparse', () => {
    const sparse = rawDocument({
      pages: [{ id: 'p', name: 'P', panels: [{ id: 'x', type: 'memory', geometry: { x: 2, y: 1 } }] }],
    })
    const once = parseDashboardDocument(sparse)!
    const twice = parseDashboardDocument(JSON.parse(serializeDashboardDocument(once)))!

    expect(twice).toEqual(once)
    expect(twice.pages[0].panels[0].geometry).toEqual({ x: 2, y: 1, w: 1, h: 1 })
  })

  it('writes geometry in full so what lands on disk is never sparse', () => {
    // Reading tolerates sparse geometry because the grid library hands it to us
    // that way; writing is dense so a future migration reading the file has
    // every value in front of it rather than having to know the defaults.
    const document = parseDashboardDocument(
      rawDocument({
        pages: [{ id: 'p', name: 'P', panels: [{ id: 'x', type: 'memory', geometry: { x: 2, y: 1 } }] }],
      }),
    )!
    const written = JSON.parse(serializeDashboardDocument(document))

    expect(written.pages[0].panels[0].geometry).toEqual({ x: 2, y: 1, w: 1, h: 1 })
  })

  it('stamps the schema version it wrote', () => {
    const document = parseDashboardDocument(rawDocument())!
    expect(JSON.parse(serializeDashboardDocument(document)).version).toBe(DASHBOARD_SCHEMA_VERSION)
  })

  it('omits a title the operator never set', () => {
    const document = parseDashboardDocument(rawDocument())!
    expect(JSON.parse(serializeDashboardDocument(document)).pages[0].panels[0]).not.toHaveProperty(
      'title',
    )
  })

  it('round-trips a page source and omits one that was never set', () => {
    const document = parseDashboardDocument(
      rawDocument({
        pages: [
          { id: 'auto', name: 'Auto', panels: [] },
          { id: 'global', name: 'Global', source: { kind: 'all' }, panels: [] },
          { id: 'qwen', name: 'Qwen', source: { kind: 'engine', endpoint: 'http://localhost:8000' }, panels: [] },
        ],
      }),
    )!
    const written = JSON.parse(serializeDashboardDocument(document))

    expect(written.pages[0]).not.toHaveProperty('source')
    expect(written.pages[1].source).toEqual({ kind: 'all' })
    expect(written.pages[2].source).toEqual({ kind: 'engine', endpoint: 'http://localhost:8000' })
    expect(parseDashboardDocument(written)).toEqual(document)
  })
})

describe('panelTitle', () => {
  it('prefers the operator-authored title', () => {
    expect(panelTitle({ type: 'gpu-utilization', title: 'Trainer GPU' })).toBe('Trainer GPU')
  })

  it('falls back to the panel type default', () => {
    expect(panelTitle({ type: 'gpu-utilization' })).toBe('GPU Utilization')
  })
})

describe('the export.hec section', () => {
  it('parses a document with the section, keeping the masked token as received', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      export: {
        hec: {
          url: 'https://splunk.example.com:8088/services/collector',
          token: '…-abc',
          index: 'metrics',
          events_index: 'main',
        },
      },
    })

    expect(document).not.toBeNull()
    expect(document?.export).toEqual({
      url: 'https://splunk.example.com:8088/services/collector',
      token: '…-abc',
      index: 'metrics',
      events_index: 'main',
      metrics_mode: 'metrics',
    })
  })

  it('fills the index and mode defaults when the section omits them', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      export: { hec: { url: 'https://splunk.example.com', token: 't' } },
    })

    // A section written before the toggle existed keeps sending metric events.
    // Defaulting to `events` here would move an upgrading operator's data.
    expect(document?.export).toEqual({
      url: 'https://splunk.example.com',
      token: 't',
      index: 'metrics',
      events_index: 'main',
      metrics_mode: 'metrics',
    })
  })

  it('keeps an explicitly chosen plain-event mode', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      export: { hec: { url: 'https://splunk.example.com', token: 't', metrics_mode: 'events' } },
    })
    expect(document?.export?.metrics_mode).toBe('events')

    const written = JSON.parse(serializeDashboardDocument(document!))
    expect(written.export.hec.metrics_mode).toBe('events')

    // A value neither stack means falls back rather than being stored, so the
    // dialog shows the mode the server will actually use.
    const nonsense = parseDashboardDocument({
      ...rawDocument(),
      export: { hec: { url: 'https://splunk.example.com', token: 't', metrics_mode: 'both' } },
    })
    expect(nonsense?.export?.metrics_mode).toBe('metrics')
  })

  it('leaves the section absent on legacy documents, which is the disabled state', () => {
    const document = parseDashboardDocument(rawDocument())
    expect(document?.export).toBeUndefined()
  })

  it('ignores a section that is not a record or has no string url', () => {
    expect(parseDashboardDocument({ ...rawDocument(), export: 'nope' })?.export).toBeUndefined()
    expect(parseDashboardDocument({ ...rawDocument(), export: { hec: 'nope' } })?.export).toBeUndefined()
    expect(parseDashboardDocument({ ...rawDocument(), export: { hec: { token: 't' } } })?.export).toBeUndefined()
  })

  it('writes the section back when present, and omits it when absent', () => {
    const withSection = parseDashboardDocument({
      ...rawDocument(),
      export: { hec: { url: 'https://splunk.example.com', token: 'fresh-token', index: 'm2', events_index: 'ev2' } },
    })
    expect(withSection).not.toBeNull()
    const written = JSON.parse(serializeDashboardDocument(withSection!))
    expect(written.export).toEqual({
      hec: {
        url: 'https://splunk.example.com',
        token: 'fresh-token',
        index: 'm2',
        events_index: 'ev2',
        metrics_mode: 'metrics',
      },
    })

    const without = parseDashboardDocument(rawDocument())
    expect(without).not.toBeNull()
    expect(JSON.parse(serializeDashboardDocument(without!)).export).toBeUndefined()
  })

  it('reverts a masked token to the empty keep-the-stored-token encoding on save', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      export: { hec: { url: 'https://splunk.example.com', token: '…-abc' } },
    })
    expect(document).not.toBeNull()

    const written = JSON.parse(serializeDashboardDocument(document!))
    expect(written.export.hec.token).toBe('')
  })

  it('round-trips: parse then serialize then parse is stable for a fresh token', () => {
    const first = parseDashboardDocument({
      ...rawDocument(),
      export: { hec: { url: 'https://splunk.example.com', token: 'fresh-token', index: 'm', events_index: 'e' } },
    })
    expect(first).not.toBeNull()
    const second = parseDashboardDocument(JSON.parse(serializeDashboardDocument(first!)))
    expect(second).toEqual(first)
  })
})

describe('the engines section', () => {
  it('parses stored endpoints and keeps a masked key as received', () => {
    // The mask is the server's display copy. Kept verbatim, the dialog can show
    // which endpoints already hold a key; rewritten here it would be sent to
    // the engine as a credential.
    const document = parseDashboardDocument({
      ...rawDocument(),
      engines: {
        endpoints: [
          { endpoint: 'http://127.0.0.1:18500', api_key: '…f3a9' },
          { endpoint: 'http://127.0.0.1:18501', api_key: '' },
        ],
      },
    })

    expect(document?.engines).toEqual({
      endpoints: [
        { endpoint: 'http://127.0.0.1:18500', api_key: '…f3a9' },
        { endpoint: 'http://127.0.0.1:18501', api_key: '' },
      ],
    })
  })

  it('leaves the section absent on documents with no stored keys, which is the CLI-only state', () => {
    expect(parseDashboardDocument(rawDocument())?.engines).toBeUndefined()
  })

  it('carries the engine type that turns an entry into a monitored endpoint', () => {
    // An entry with a type is the server's instruction to poll that endpoint, so
    // a parse that dropped it would quietly un-adopt a remote engine the moment
    // the dialog saved anything else.
    const document = parseDashboardDocument({
      ...rawDocument(),
      engines: {
        endpoints: [
          { endpoint: 'http://192.168.1.202:8080', api_key: '', engine_type: 'Vllm' },
          { endpoint: 'http://127.0.0.1:18500', api_key: '…f3a9' },
        ],
      },
    })

    expect(document?.engines).toEqual({
      endpoints: [
        { endpoint: 'http://192.168.1.202:8080', api_key: '', engine_type: 'Vllm' },
        { endpoint: 'http://127.0.0.1:18500', api_key: '…f3a9' },
      ],
    })

    // And it survives the trip back out, which is the half that reaches the host
    // file the collector reads.
    const written = JSON.parse(serializeDashboardDocument(document!))
    expect(written.engines.endpoints).toEqual([
      { endpoint: 'http://192.168.1.202:8080', api_key: '', engine_type: 'Vllm' },
      { endpoint: 'http://127.0.0.1:18500', api_key: '', engine_type: undefined },
    ])
  })

  it('keeps the key and drops an engine type no engine answers to', () => {
    // Lowercase is how the wire form of an engine type looks in a hand-edited
    // document and in half of these engines' own docs. Losing the key over it
    // would be the worse half of the mistake, so the type goes and the row stays.
    const document = parseDashboardDocument({
      ...rawDocument(),
      engines: {
        endpoints: [{ endpoint: 'http://192.168.1.202:8080', api_key: '…ab12', engine_type: 'vllm' }],
      },
    })

    expect(document?.engines).toEqual({
      endpoints: [{ endpoint: 'http://192.168.1.202:8080', api_key: '…ab12' }],
    })
  })

  it('skips entries that are not endpoint/key pairs', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      engines: {
        endpoints: [
          'http://127.0.0.1:18500',
          null,
          { endpoint: 18500, api_key: 'x' },
          { endpoint: 'http://127.0.0.1:18501' },
          { endpoint: 'http://127.0.0.1:18502', api_key: 7 },
          { endpoint: 'http://127.0.0.1:18503', api_key: '…9' },
        ],
      },
    })

    // One unreadable entry is not a reason to lose the keys next to it.
    expect(document?.engines).toEqual({
      endpoints: [{ endpoint: 'http://127.0.0.1:18503', api_key: '…9' }],
    })
  })

  it('drops the section when nothing valid survives or it is not shaped like one', () => {
    // An empty list is dropped rather than carried, because absence already
    // means "no operator-configured keys" and two spellings of that state
    // would disagree on the next save.
    expect(parseDashboardDocument({ ...rawDocument(), engines: { endpoints: [] } })?.engines).toBeUndefined()
    expect(parseDashboardDocument({ ...rawDocument(), engines: { endpoints: [{ api_key: 'x' }] } })?.engines).toBeUndefined()
    expect(parseDashboardDocument({ ...rawDocument(), engines: { endpoints: ['nope'] } })?.engines).toBeUndefined()
    expect(parseDashboardDocument({ ...rawDocument(), engines: 'nope' })?.engines).toBeUndefined()
    expect(parseDashboardDocument({ ...rawDocument(), engines: {} })?.engines).toBeUndefined()
  })

  it('writes the section back when present and omits it when absent or empty', () => {
    const withKeys = parseDashboardDocument({
      ...rawDocument(),
      engines: { endpoints: [{ endpoint: 'http://127.0.0.1:18500', api_key: 'typed-key' }] },
    })
    expect(withKeys).not.toBeNull()
    expect(JSON.parse(serializeDashboardDocument(withKeys!)).engines).toEqual({
      endpoints: [{ endpoint: 'http://127.0.0.1:18500', api_key: 'typed-key' }],
    })

    const without = parseDashboardDocument(rawDocument())
    expect(without).not.toBeNull()
    expect(JSON.parse(serializeDashboardDocument(without!)).engines).toBeUndefined()

    // An operator who deleted every key gets no `"engines": {}` noise on disk,
    // so "never configured" and "cleared" stay one state.
    const cleared = { ...without!, engines: { endpoints: [] } }
    expect(JSON.parse(serializeDashboardDocument(cleared)).engines).toBeUndefined()
  })

  it('reverts a masked key to the empty keep-the-stored-key encoding on save', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      engines: {
        endpoints: [
          { endpoint: 'http://127.0.0.1:18500', api_key: '…f3a9' },
          { endpoint: 'http://127.0.0.1:18501', api_key: 'typed-key' },
        ],
      },
    })
    expect(document).not.toBeNull()

    const written = JSON.parse(serializeDashboardDocument(document!))
    expect(written.engines.endpoints[0].api_key).toBe('')
    expect(written.engines.endpoints[1].api_key).toBe('typed-key')
  })

  it('round-trips the section and keeps the order the operator listed', () => {
    const first = parseDashboardDocument({
      ...rawDocument(),
      engines: {
        endpoints: [
          { endpoint: 'http://127.0.0.1:18500', api_key: 'one' },
          { endpoint: 'http://127.0.0.1:18501', api_key: 'two' },
        ],
      },
    })
    expect(first).not.toBeNull()

    const written = JSON.parse(serializeDashboardDocument(first!))
    expect(written.engines.endpoints.map((entry: { endpoint: string }) => entry.endpoint)).toEqual([
      'http://127.0.0.1:18500',
      'http://127.0.0.1:18501',
    ])
    expect(parseDashboardDocument(written)).toEqual(first)
  })
})

describe('the logging section', () => {
  it('is absent until an operator enables a sink', () => {
    const document = parseDashboardDocument(rawDocument())
    expect(document).not.toBeNull()
    expect(document!.logging).toBeUndefined()

    // And serializing such a document writes no section: "never configured" is
    // what absence means here too, and it is what upstream's build expects.
    expect(JSON.parse(serializeDashboardDocument(document!)).logging).toBeUndefined()
  })

  it('keeps both switches and the retention age across a round trip', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      logging: { events_file: true, metrics_store: false, retention_hours: 6 },
    })
    expect(document).not.toBeNull()
    expect(document!.logging).toEqual({
      events_file: true,
      metrics_store: false,
      retention_hours: 6,
    })

    const written = JSON.parse(serializeDashboardDocument(document!))
    expect(written.logging).toEqual({
      events_file: true,
      metrics_store: false,
      retention_hours: 6,
    })
    expect(parseDashboardDocument(written)).toEqual(document)
  })

  it('writes both switches off rather than dropping the section', () => {
    // The difference from `export` and `engines` is deliberate: the dialog's
    // "turn both off" Save must reach the server as an answer, not as silence,
    // or the sinks stay on with the settings the operator just rejected.
    const document = parseDashboardDocument({
      ...rawDocument(),
      logging: { events_file: true, metrics_store: true, retention_hours: 24 },
    })
    document!.logging = { events_file: false, metrics_store: false, retention_hours: 24 }

    const written = JSON.parse(serializeDashboardDocument(document!))
    expect(written.logging).toEqual({
      events_file: false,
      metrics_store: false,
      retention_hours: 24,
    })
  })

  it('clamps retention to the range the server enforces', () => {
    // A hand-edited 9999 must not become a store that outlives the disk, and a
    // 0 must not prune every sample the moment it is written.
    const high = parseDashboardDocument({
      ...rawDocument(),
      logging: { events_file: false, metrics_store: true, retention_hours: 9999 },
    })
    expect(high!.logging!.retention_hours).toBe(RETENTION_HOURS_MAX)

    const low = parseDashboardDocument({
      ...rawDocument(),
      logging: { events_file: false, metrics_store: true, retention_hours: 0 },
    })
    expect(low!.logging!.retention_hours).toBe(RETENTION_HOURS_MIN)

    // A retention that is not a number at all is the default, not NaN.
    const junk = parseDashboardDocument({
      ...rawDocument(),
      logging: { events_file: false, metrics_store: true, retention_hours: 'yesterday' },
    })
    expect(junk!.logging!.retention_hours).toBe(DASHBOARD_DEFAULTS.retentionHours)
  })

  it('reads a missing or wrong-typed switch as off', () => {
    const document = parseDashboardDocument({
      ...rawDocument(),
      logging: { events_file: 'yes', retention_hours: 12 },
    })
    expect(document!.logging).toEqual({
      events_file: false,
      metrics_store: false,
      retention_hours: 12,
    })
  })

  it('is dropped when the section is not an object', () => {
    const document = parseDashboardDocument({ ...rawDocument(), logging: 'stdout' })
    expect(document).not.toBeNull()
    expect(document!.logging).toBeUndefined()
  })
})
