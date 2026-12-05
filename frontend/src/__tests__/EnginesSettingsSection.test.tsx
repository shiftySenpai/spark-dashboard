import { beforeEach, describe, expect, it, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { EnginesSettingsSection } from '@/components/EnginesSettingsSection'
import type { DashboardDocument } from '@/lib/dashboard/schema'
import type { MetricsSnapshot } from '@/types/metrics'

// The pane reads the live snapshot for its rows; the store behind it needs a
// provider and a socket for no reason this spec cares about.
const snapshot = vi.hoisted(() => ({ current: null as MetricsSnapshot | null }))
vi.mock('@/hooks/useMetricsStore', () => ({
  useLatestSnapshot: () => snapshot.current,
}))

const ENDPOINT = 'http://127.0.0.1:18500'
const FIELD = `API key for ${ENDPOINT}`

const bare: DashboardDocument = { version: 3, pages: [] }

/** A document whose stored key reaches us the way the server sends it: masked. */
const withStored: DashboardDocument = {
  version: 3,
  pages: [],
  engines: { endpoints: [{ endpoint: ENDPOINT, api_key: '…f3a9' }] },
}

/** Running, detected, and reporting nothing — the shape a bad key leaves. */
function starved() {
  snapshot.current = {
    engines: [
      {
        engine_type: 'Strata',
        endpoint: ENDPOINT,
        status: { type: 'Running' },
        model: null,
        metrics: null,
        api_key_source: 'document',
        recent_requests: [],
        deployment_mode: 'Native',
      },
    ],
  } as unknown as MetricsSnapshot
}

/** The last request the dialog put on the wire, for asserting what was sent. */
let sent: { url: string; body: unknown } | null = null

function serve(result: unknown, status = 200) {
  sent = null
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: { body?: BodyInit | null }) => {
      sent = { url, body: init?.body }
      return new Response(JSON.stringify(result), {
        status,
        headers: { 'content-type': 'application/json' },
      })
    }),
  )
}

function sentBody() {
  return JSON.parse(String(sent?.body)) as { endpoint: string; api_key: string }
}

function renderSection(props: Partial<React.ComponentProps<typeof EnginesSettingsSection>> = {}) {
  const save = vi.fn().mockResolvedValue('saved' as const)
  const utils = render(
    <EnginesSettingsSection open document={bare} readOnly={false} save={save} {...props} />,
  )
  return { ...utils, save }
}

beforeEach(() => {
  snapshot.current = null
  sent = null
  vi.unstubAllGlobals()
})

describe('verifying an engine key', () => {
  it('probes the typed key before it is saved and turns both verdicts green', async () => {
    starved()
    serve({ auth: 'ok', metrics: 'ok' })
    renderSection()

    await userEvent.type(screen.getByLabelText(FIELD), '  real-key  ')
    await userEvent.click(screen.getByRole('button', { name: 'Test' }))

    await waitFor(() => expect(screen.getByText(/Key accepted — \/metrics answered/)).toBeInTheDocument())
    expect(screen.getByText(/Key accepted/).className).toContain('text-green-400')
    expect(sent?.url).toBe('/api/engine-key/test')
    expect(sentBody()).toEqual({ endpoint: ENDPOINT, api_key: 'real-key' })
  })

  it('says the engine refused the key, in red, and does not repeat it per route', async () => {
    starved()
    serve({ auth: 'rejected', metrics: 'skipped' })
    renderSection()

    await userEvent.type(screen.getByLabelText(FIELD), 'wrong-key')
    await userEvent.click(screen.getByRole('button', { name: 'Test' }))

    const line = await screen.findByText(/^Error: the engine refused this key/)
    expect(line.className).toContain('text-red-400')
    expect(line.textContent).toMatch(/another engine or instance/)
  })

  it('splits the verdicts when the credential passes but /metrics stays shut', async () => {
    starved()
    serve({ auth: 'ok', metrics: 'rejected' })
    renderSection()

    await userEvent.type(screen.getByLabelText(FIELD), 'models-only-key')
    await userEvent.click(screen.getByRole('button', { name: 'Test' }))

    expect(await screen.findByText('Key accepted')).toBeInTheDocument()
    expect(screen.getByText(/but \/metrics refused it/)).toBeInTheDocument()
  })

  it('tests the stored key when the field was left empty', async () => {
    starved()
    serve({ auth: 'ok', metrics: 'ok' })
    renderSection({ document: withStored })

    await userEvent.click(screen.getByRole('button', { name: 'Test' }))

    await waitFor(() => expect(screen.getByText(/Key accepted/)).toBeInTheDocument())
    // The mask is what the server reads as "keep/test the stored one"; the
    // browser has no other way to point at a credential it cannot see.
    expect(sentBody()).toEqual({ endpoint: ENDPOINT, api_key: '…f3a9' })
  })

  it('names a server without the route instead of blaming the key', async () => {
    starved()
    serve({ error: 'not found' }, 404)
    renderSection()

    await userEvent.type(screen.getByLabelText(FIELD), 'fine-key')
    await userEvent.click(screen.getByRole('button', { name: 'Test' }))

    expect(await screen.findByText(/cannot verify keys/)).toBeInTheDocument()
    expect(screen.queryByText(/refused this key/)).not.toBeInTheDocument()
  })

  it('drops a verdict the moment the field changes', async () => {
    starved()
    serve({ auth: 'ok', metrics: 'ok' })
    renderSection()

    const field = screen.getByLabelText(FIELD)
    await userEvent.type(field, 'good-key')
    await userEvent.click(screen.getByRole('button', { name: 'Test' }))
    await waitFor(() => expect(screen.getByText(/Key accepted/)).toBeInTheDocument())

    // A green line beside a key nobody tested would be the worst kind of lie.
    await userEvent.type(field, '!')
    expect(screen.queryByText(/Key accepted/)).not.toBeInTheDocument()
  })

  it('warns that a stored key is not being accepted while the row reports no metrics', () => {
    starved()
    renderSection({ document: withStored })

    expect(screen.getByText(/the stored key is not being accepted/)).toBeInTheDocument()
  })
})

describe('holding a key for an endpoint detection did not find', () => {
  it('adds a typed endpoint, verifies it, and saves the key against it', async () => {
    serve({ auth: 'ok', metrics: 'ok' })
    const { save } = renderSection()

    await userEvent.type(screen.getByLabelText('Engine endpoint to add'), 'http://192.168.1.20:8000')
    await userEvent.click(screen.getByRole('button', { name: 'Add' }))

    const field = await screen.findByLabelText('API key for http://192.168.1.20:8000')
    await userEvent.type(field, 'remote-key')
    await userEvent.click(screen.getByRole('button', { name: 'Test' }))
    await waitFor(() => expect(sent?.url).toBe('/api/engine-key/test'))
    expect(sentBody()).toEqual({ endpoint: 'http://192.168.1.20:8000', api_key: 'remote-key' })

    await userEvent.click(screen.getByRole('button', { name: 'Save' }))
    expect(save).toHaveBeenCalledWith(
      expect.objectContaining({
        engines: { endpoints: [{ endpoint: 'http://192.168.1.20:8000', api_key: 'remote-key' }] },
      }),
    )
  })

  it('refuses a client base URL — the dashboard appends /metrics itself', async () => {
    const { save } = renderSection()

    await userEvent.type(screen.getByLabelText('Engine endpoint to add'), 'http://192.168.1.224:47832/v1')
    expect(screen.getByText(/no \/v1 or \/metrics/)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Add' })).toBeDisabled()

    // The one mistake this pane should never allow: a key filed under a URL the
    // poller will never use, so the engine looks healthy and reports nothing.
    expect(screen.queryByLabelText(/47832/)).not.toBeInTheDocument()
    expect(save).not.toHaveBeenCalled()
  })

  it('normalizes a bare host:port and a trailing slash to one stored form', async () => {
    renderSection()
    const input = screen.getByLabelText('Engine endpoint to add')

    await userEvent.type(input, '192.168.1.20:8000/')
    await userEvent.click(screen.getByRole('button', { name: 'Add' }))

    expect(await screen.findByLabelText('API key for http://192.168.1.20:8000')).toBeInTheDocument()
  })

  it('does not double a row for an endpoint detection already reports', async () => {
    starved()
    renderSection()

    await userEvent.type(screen.getByLabelText('Engine endpoint to add'), ENDPOINT)
    await userEvent.click(screen.getByRole('button', { name: 'Add' }))

    expect(screen.getAllByLabelText(FIELD)).toHaveLength(1)
    // The live row keeps its status, so the warning about its key survives.
    expect(screen.getByText(/stored key is not being accepted|needs a key/)).toBeInTheDocument()
  })
})

describe('monitoring an endpoint the dashboard cannot detect', () => {
  /** A stored document that already watches a remote engine, key-less. */
  const adoptedRemote: DashboardDocument = {
    version: 6,
    pages: [],
    engines: {
      endpoints: [{ endpoint: 'http://192.168.1.202:8080', api_key: '', engine_type: 'Vllm' }],
    },
  }
  const SELECT = (endpoint: string) => `Monitor ${endpoint} as`
  const REMOTE = 'http://192.168.1.202:8080'

  it('saves an adoption that holds no key, which is the LAN case', async () => {
    // The trap this exists to avoid: an engine on another host with no credential
    // is the common finding, and a save path that filed rows by key alone would
    // report success while adopting nothing.
    const { save } = renderSection()

    await userEvent.type(screen.getByLabelText('Engine endpoint to add'), '192.168.1.202:8080')
    await userEvent.click(screen.getByRole('button', { name: 'Add' }))
    await userEvent.selectOptions(
      await screen.findByLabelText(SELECT(REMOTE)),
      screen.getByRole('option', { name: 'Vllm' }),
    )
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(save).toHaveBeenCalled())
    expect(save.mock.calls[0][0].engines).toEqual({
      endpoints: [
        { endpoint: 'http://192.168.1.202:8080', api_key: '', engine_type: 'Vllm' },
      ],
    })
  })

  it('shows a stored adoption in the picker and sends it back untouched', async () => {
    renderSection({ document: adoptedRemote })

    expect(screen.getByLabelText('API key for http://192.168.1.202:8080')).toBeInTheDocument()
    expect(screen.getByLabelText(SELECT(REMOTE))).toHaveValue('Vllm')
    // The row says what it is doing, because an endpoint with no key and no
    // answer looks exactly like a row nobody has adopted.
    expect(screen.getByText(/polls http:\/\/192\.168\.1\.202:8080 as a Vllm engine/)).toBeInTheDocument()
  })

  it('un-adopts without touching the key that row also carries', async () => {
    const { save } = renderSection({ document: adoptedRemote })

    await userEvent.selectOptions(
      screen.getByLabelText(SELECT(REMOTE)),
      screen.getByRole('option', { name: 'not monitored — key only' }),
    )
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(save).toHaveBeenCalled())
    expect(save.mock.calls[0][0].engines).toBeUndefined()
  })

  it('warns when a monitored endpoint has never answered, and only then', async () => {
    // Nothing in the snapshot: the adoption is working and the endpoint is not.
    const { rerender } = renderSection({ document: adoptedRemote })
    expect(
      screen.getByText(/Monitoring this endpoint as Vllm\. Nothing has answered there yet/),
    ).toBeInTheDocument()

    // The same endpoint, now answering: the warning was about silence, so it has
    // to go away rather than sit there as a permanent caption on a healthy row.
    snapshot.current = {
      engines: [
        {
          engine_type: 'Vllm',
          endpoint: 'http://192.168.1.202:8080',
          status: { type: 'Running' },
          model: 'qwen3',
          metrics: {},
          api_key_source: null,
          recent_requests: [],
          deployment_mode: 'Native',
        },
      ],
    } as unknown as MetricsSnapshot
    rerender(
      <EnginesSettingsSection open document={adoptedRemote} readOnly={false} save={vi.fn()} />,
    )
    expect(screen.queryByText(/Nothing has answered there yet/)).toBeNull()
  })

  it('does not adopt an engine this dashboard already detects just because its row exists', async () => {
    // Detection owns these rows. Silently writing an adoption for each would turn
    // every Save into a host-wide claim that the operator named every engine.
    starved()
    const { save } = renderSection()

    // Save needs a change to save, so give the detected row a key: what is on
    // trial here is that the adoption column stays empty beside it.
    await userEvent.type(screen.getByLabelText(FIELD), 'k-1')
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(save).toHaveBeenCalled())
    const sent = save.mock.calls[0][0]
    expect(sent.engines).toEqual({
      endpoints: [{ endpoint: ENDPOINT, api_key: 'k-1' }],
    })
    expect(screen.getByLabelText(SELECT(ENDPOINT))).toHaveValue('')
  })

describe('the pane read by machine', () => {
  const REMOTE = 'http://192.168.1.202:8080'
  const REMOTE_2 = 'http://192.168.1.202:8000'

  function engineAt(endpoint: string, overrides: Record<string, unknown> = {}) {
    return {
      engine_type: 'Vllm',
      endpoint,
      status: { type: 'Running' },
      model: null,
      metrics: { requests_running: 0 },
      recent_requests: [],
      deployment_mode: 'Native',
      ...overrides,
    }
  }

  it('groups two engines on one host under that host, and keeps another host apart', async () => {
    // The flat list made "is mcraft up" a question you had to answer yourself by
    // reading ports; the grouped one answers it per machine.
    snapshot.current = {
      engines: [engineAt(ENDPOINT), engineAt(REMOTE), engineAt(REMOTE_2)],
    } as unknown as MetricsSnapshot
    renderSection()

    // The host name is the header's first span; the label beside it is the
    // machine's story, not its name.
    const hosts = screen
      .getAllByRole('heading', { level: 3 })
      .map((h) => h.querySelector('span')!.textContent)
    expect(hosts).toEqual(['127.0.0.1', '192.168.1.202'])
    // Loopback says which machine it is in words, because an address alone does not.
    expect(screen.getByText('this machine')).toBeInTheDocument()
    expect(screen.getByText('2 endpoints')).toBeInTheDocument()
  })

  it('says serving, stopped, no answer and not seen yet as four different things', () => {
    snapshot.current = {
      engines: [
        engineAt(ENDPOINT),
        engineAt(REMOTE_2, { status: { type: 'Stopped' }, metrics: null }),
      ],
    } as unknown as MetricsSnapshot
    renderSection({
      document: {
        ...bare,
        engines: {
          endpoints: [
            // Monitored and never answered: the shape of a mistyped remote URL.
            { endpoint: REMOTE, api_key: '', engine_type: 'Vllm' },
            // Only a key parked for an engine that is not up yet.
            { endpoint: 'http://10.0.0.9:11434', api_key: '…9f3a' },
          ],
        },
      },
    })

    expect(screen.getByText('serving')).toBeInTheDocument()
    expect(screen.getAllByText('stopped').length).toBeGreaterThan(0)
    expect(screen.getByText('no answer')).toBeInTheDocument()
    expect(screen.getByText('not seen yet')).toBeInTheDocument()
  })

  it('says whether the dashboard found an engine or the operator named it', () => {
    snapshot.current = { engines: [engineAt(ENDPOINT)] } as unknown as MetricsSnapshot
    renderSection({
      document: {
        ...bare,
        engines: { endpoints: [{ endpoint: REMOTE, api_key: '', engine_type: 'Vllm' }] },
      },
    })

    expect(screen.getByText('detected here')).toBeInTheDocument()
    expect(screen.getByText('monitored')).toBeInTheDocument()
  })

  it('tells the operator that remote engines bring inference stats and no GPU data', () => {
    // The decision the pane has to state, because a monitored remote engine looks
    // exactly like a local one in every other row of this dialog.
    renderSection()
    expect(screen.getByText(/GPU, CPU and host panels are this machine only/)).toBeInTheDocument()
    expect(screen.getByText(/Install the dashboard on a host/)).toBeInTheDocument()
  })
})
})
