import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { DiscoverySettingsSection } from '@/components/DiscoverySettingsSection'
import type { DashboardDocument } from '@/lib/dashboard/schema'
import type { MetricsSnapshot } from '@/types/metrics'

// The pane checks the live snapshot to avoid offering an engine it already has.
const snapshot = vi.hoisted(() => ({ current: null as MetricsSnapshot | null }))
vi.mock('@/hooks/useMetricsStore', () => ({
  useLatestSnapshot: () => snapshot.current,
}))

const bare: DashboardDocument = { version: 6, pages: [] }

const FOUND_VLLM = {
  endpoint: 'http://192.168.1.202:8080',
  engine_type: 'Vllm',
  confident: true,
  evidence: 'GET /metrics reports vllm:* counters',
  needs_key: false,
}

const FOUND_UNKNOWN = {
  endpoint: 'http://10.0.0.7:8000',
  engine_type: null,
  confident: false,
  evidence: 'GET /v1/models answers an OpenAI-compatible model list',
  needs_key: false,
}

function serve(overrides: Record<string, unknown> = {}) {
  const statusBody = {
    enabled: false,
    targets: [],
    findings: [],
    scanning: false,
    last_scan_ms: 0,
    ports: [8000, 30000, 9931, 8080, 11434, 8095],
    max_target_addresses: 1024,
    ...overrides,
  }
  // Rest-args so the URL is named and the init is available to `puts` without
  // an unused parameter.
  const fetchMock = vi.fn(async (...call: [string, RequestInit?]) => {
    const input = call[0]
    if (input.includes('/api/discovery/config')) {
      return new Response(JSON.stringify({ ok: true }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    if (input.includes('/api/discovery/scan')) {
      return new Response(JSON.stringify({ started: statusBody.enabled }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }
    return new Response(JSON.stringify(statusBody), {
      status: 200,
      headers: { 'content-type': 'application/json' },
    })
  })
  vi.stubGlobal('fetch', fetchMock)
  return fetchMock
}

/** The PUT bodies this pane sent, in order. */
function puts(fetchMock: ReturnType<typeof serve>) {
  return fetchMock.mock.calls
    .filter((call) => String(call[0]).includes('/api/discovery/config'))
    .map((call) => JSON.parse(String((call[1] as RequestInit | undefined)?.body)))
}

function renderSection(
  props: Partial<React.ComponentProps<typeof DiscoverySettingsSection>> = {},
) {
  const save = vi.fn().mockResolvedValue('saved' as const)
  const utils = render(
    <DiscoverySettingsSection
      open
      document={bare}
      readOnly={false}
      save={save}
      {...props}
    />,
  )
  return { ...utils, save }
}

beforeEach(() => {
  snapshot.current = null
})

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('the discovery pane before it is switched on', () => {
  it('says plainly that nothing has been looked for', async () => {
    serve()
    renderSection()

    expect(await screen.findByText(/Discovery is off, so nothing has been looked for/)).toBeInTheDocument()
    expect(screen.getByRole('checkbox')).not.toBeChecked()
    expect(screen.getByRole('button', { name: 'Scan now' })).toBeDisabled()
  })

  it('says it is reading the state rather than claiming off before the read lands', () => {
    // No fetch mock resolves synchronously: this is the first paint, when the
    // pane genuinely does not know. "Off" here would be a lie about a scanner.
    vi.stubGlobal(
      'fetch',
      vi.fn(() => new Promise<never>(() => {})),
    )
    renderSection()

    expect(screen.getByText(/Checking what this host is currently set to do/)).toBeInTheDocument()
    expect(screen.queryByText(/Discovery is off/)).not.toBeInTheDocument()
    expect(screen.getByRole('checkbox')).toBeDisabled()
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled()
  })

  it('states the trade before the switch, not after it', () => {
    // The one control in this app that sends traffic to machines the operator
    // did not type one at a time, on a server with no login. The warning has to
    // be here rather than in a doc, and it has to survive a test.
    serve()
    renderSection()

    expect(screen.getByText(/This dashboard has no login/)).toBeInTheDocument()
    expect(screen.getByText(/there is no default range to scan by accident/)).toBeInTheDocument()
    expect(screen.getByText(/Findings are proposals/)).toBeInTheDocument()
  })

  it('shows what a bare target would be dialled on', async () => {
    serve()
    renderSection()

    // Awaited: the ports and the cap are the server's, so they arrive with the
    // first read rather than in the first paint.
    expect(await screen.findByText(/8000, 30000, 9931, 8080, 11434, 8095/)).toBeInTheDocument()
    expect(screen.getByText(/1024/)).toBeInTheDocument()
  })
})

describe('switching it on', () => {
  it('asks once: the first Save says what a sweep does, the second one writes it', async () => {
    const fetchMock = serve()
    renderSection()
    await screen.findByText(/Discovery is off/)

    await userEvent.click(screen.getByRole('checkbox'))
    await userEvent.type(screen.getByLabelText(/^Targets/), '192.168.1.0/24')
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))

    // Armed, not applied: nothing has been written and the copy says what is
    // about to happen.
    expect(puts(fetchMock)).toHaveLength(0)
    expect(screen.getByRole('alert')).toHaveTextContent('read-only GET requests')

    await userEvent.click(screen.getByRole('button', { name: 'Confirm: start scanning' }))

    await waitFor(() => expect(puts(fetchMock)).toHaveLength(1))
    expect(puts(fetchMock)[0]).toEqual({ enabled: true, targets: ['192.168.1.0/24'] })
    expect(await screen.findByText('Saved')).toBeInTheDocument()
  })

  it('saves a switch-off in one click, because turning a scanner off is not dangerous', async () => {
    const fetchMock = serve({ enabled: true, targets: ['llm.internal'] })
    renderSection()
    await screen.findByLabelText(/^Targets/)
    await waitFor(() => expect(screen.getByRole('checkbox')).toBeChecked())

    await userEvent.click(screen.getByRole('checkbox'))
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))

    await waitFor(() => expect(puts(fetchMock)).toHaveLength(1))
    expect(puts(fetchMock)[0]).toEqual({ enabled: false, targets: ['llm.internal'] })
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()
  })

  it('names the targets the server refused instead of reporting an empty network', async () => {
    const fetchMock = vi.fn(async (input: string) =>
      String(input).includes('/api/discovery/config')
        ? new Response(
            JSON.stringify({ errors: [{ target: '10.0.0.0/8', error: 'covers 16777216 addresses' }] }),
            { status: 400, headers: { 'content-type': 'application/json' } },
          )
        : new Response(
            JSON.stringify({
              enabled: false,
              targets: [],
              findings: [],
              scanning: false,
              last_scan_ms: 0,
              ports: [8000],
              max_target_addresses: 1024,
            }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          ),
    )
    vi.stubGlobal('fetch', fetchMock)
    renderSection()
    await screen.findByText(/Discovery is off/)

    await userEvent.click(screen.getByRole('checkbox'))
    await userEvent.type(screen.getByLabelText(/^Targets/), '10.0.0.0/8')
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))
    await userEvent.click(screen.getByRole('button', { name: 'Confirm: start scanning' }))

    expect(await screen.findByText(/covers 16777216 addresses/)).toBeInTheDocument()
    expect(screen.queryByText('Saved')).not.toBeInTheDocument()
  })
})

describe('what it found', () => {
  async function renderWithFindings(findings: unknown[]) {
    serve({ enabled: true, targets: ['192.168.1.0/24'], findings, last_scan_ms: 1 })
    const view = renderSection()
    await waitFor(() => expect(screen.getByRole('checkbox')).toBeChecked())
    return view
  }

  it('shows the evidence next to the type, because a claim without a route is not actionable', async () => {
    await renderWithFindings([FOUND_VLLM])

    expect(await screen.findByText('http://192.168.1.202:8080')).toBeInTheDocument()
    expect(screen.getByText('GET /metrics reports vllm:* counters')).toBeInTheDocument()
    expect(screen.getByText('identified')).toBeInTheDocument()
    // A confident finding arrives pre-filled; an unnamed one cannot (next test).
    expect(screen.getByLabelText('Monitor http://192.168.1.202:8080 as')).toHaveValue('Vllm')
  })

  it('adopts an identified finding through the same document write as a hand-typed URL', async () => {
    const { save } = await renderWithFindings([FOUND_VLLM])
    await userEvent.click(await screen.findByRole('button', { name: 'Monitor' }))

    expect(save).toHaveBeenCalledTimes(1)
    expect(save.mock.calls[0][0].engines.endpoints).toEqual([
      { endpoint: 'http://192.168.1.202:8080', api_key: '', engine_type: 'Vllm' },
    ])
  })

  it('keeps an unidentified server unadoptable until the operator names its type', async () => {
    // The trap this closes: guessing vLLM for an OpenAI-compatible server adopts
    // the wrong adapter, which reads as a running engine with no metrics.
    const { save } = await renderWithFindings([FOUND_UNKNOWN])

    expect(await screen.findByText('not identified')).toBeInTheDocument()
    const monitor = screen.getByRole('button', { name: 'Monitor' })
    expect(monitor).toBeDisabled()

    await userEvent.selectOptions(
      screen.getByLabelText('Monitor http://10.0.0.7:8000 as'),
      'LlamaCpp',
    )
    await userEvent.click(screen.getByRole('button', { name: 'Monitor' }))

    expect(save.mock.calls[0][0].engines.endpoints).toEqual([
      { endpoint: 'http://10.0.0.7:8000', api_key: '', engine_type: 'LlamaCpp' },
    ])
  })

  it('says a key is needed when every route was guarded', async () => {
    await renderWithFindings([{ ...FOUND_UNKNOWN, needs_key: true }])
    expect(await screen.findByText('needs an API key')).toBeInTheDocument()
  })

  it('does not offer an engine the dashboard already watches', async () => {
    // Set before the render: the pane reads the snapshot to decide whether a
    // finding is news, and offering to adopt an engine that is already on the
    // panel is how a duplicate endpoint gets into a config.
    snapshot.current = {
      engines: [
        {
          engine_type: 'Vllm',
          endpoint: FOUND_VLLM.endpoint,
          status: { type: 'Running' },
          model: null,
          metrics: { requests_running: 1 },
          recent_requests: [],
          deployment_mode: 'Native',
        },
      ],
    } as unknown as MetricsSnapshot
    const { save } = await renderWithFindings([FOUND_VLLM])

    expect(await screen.findByRole('button', { name: 'Monitored' })).toBeDisabled()
    expect(save).not.toHaveBeenCalled()
  })

  it('hides a proposal for this session without writing anything anywhere', async () => {
    // Session-only by design: the sweep is recomputed each run, so a hidden
    // printer comes back after a restart rather than needing a fourth state file.
    const mock = serve({ enabled: true, findings: [FOUND_VLLM], last_scan_ms: 1 })
    renderSection()
    await waitFor(() => expect(screen.getByRole('checkbox')).toBeChecked())

    await userEvent.click(await screen.findByRole('button', { name: 'Hide' }))
    expect(screen.queryByText('http://192.168.1.202:8080')).not.toBeInTheDocument()
    expect(puts(mock)).toHaveLength(0)
  })

  it('tells the operator that a remote engine brings inference stats and no GPU data', async () => {
    await renderWithFindings([FOUND_VLLM])
    expect(
      await screen.findByText(/need the dashboard running there/),
    ).toBeInTheDocument()
  })
})
