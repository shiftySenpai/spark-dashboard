import { beforeEach, describe, expect, it, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { SettingsDialog } from '@/components/SettingsDialog'
import type { DashboardDocument } from '@/lib/dashboard/schema'
import type { MetricsSnapshot } from '@/types/metrics'

// The engines pane reads the live snapshot; the history store behind it needs a
// provider and a socket for no reason this test cares about.
const snapshot = vi.hoisted(() => ({ current: null as MetricsSnapshot | null }))
vi.mock('@/hooks/useMetricsStore', () => ({
  useLatestSnapshot: () => snapshot.current,
}))
vi.mock('@/hooks/useExportStatus', () => ({
  useExportStatus: () => null,
}))

const bare: DashboardDocument = { version: 3, pages: [] }

function engine(overrides: Record<string, unknown> = {}) {
  return {
    engine_type: 'Strata',
    endpoint: 'http://127.0.0.1:18500',
    status: { type: 'Running' },
    model: null,
    metrics: null,
    recent_requests: [],
    deployment_mode: 'Native',
    ...overrides,
  } as MetricsSnapshot['engines'][number]
}

function renderDialog(
  props: Partial<React.ComponentProps<typeof SettingsDialog>> = {},
) {
  const save = vi.fn().mockResolvedValue('saved' as const)
  const utils = render(
    <SettingsDialog
      open
      onOpenChange={vi.fn()}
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
  vi.restoreAllMocks()
})

describe('SettingsDialog', () => {
  it('shows the engines pane by default and switches to export on demand', async () => {
    renderDialog()
    expect(screen.getByRole('heading', { name: 'Engines', level: 2 })).toBeInTheDocument()
    expect(screen.queryByText(/HEC token/i)).not.toBeInTheDocument()

    // The nav item's accessible name now carries the live status beside the
    // label ("Splunk HEC on"), which is what the nav is for — so match the label
    // rather than the whole name.
    await userEvent.click(screen.getByRole('button', { name: /^Splunk HEC/ }))
    expect(screen.getByLabelText(/HEC URL/i)).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Engines', level: 2 })).not.toBeInTheDocument()
  })

  it('labels the key it found on its own, so it is not read as operator config', async () => {
    snapshot.current = {
      engines: [engine({ api_key_source: 'discovered' })],
    } as unknown as MetricsSnapshot

    renderDialog()
    await userEvent.click(screen.getByRole('button', { name: /^Engines/ }))
    expect(screen.getByText('Read from the engine’s own configuration')).toBeInTheDocument()
  })

  it('saves a typed key into the document’s engines section', async () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    const { save } = renderDialog()

    await userEvent.type(screen.getByLabelText(/API key for http:\/\/127.0.0.1:18500/i), 'k-123456')
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))

    expect(save).toHaveBeenCalledWith(
      expect.objectContaining({
        engines: { endpoints: [{ endpoint: 'http://127.0.0.1:18500', api_key: 'k-123456' }] },
      }),
    )
  })

  it('sends the mask back for a stored key it cannot read, so the save keeps it', async () => {
    snapshot.current = { engines: [engine({ api_key_source: 'document' })] } as unknown as MetricsSnapshot
    const { save } = renderDialog({
      document: {
        ...bare,
        engines: { endpoints: [{ endpoint: 'http://127.0.0.1:18500', api_key: '…-abc' }] },
      },
    })

    expect(screen.getByPlaceholderText('…-abc')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))
    expect(save).toHaveBeenCalledWith(
      expect.objectContaining({
        engines: { endpoints: [{ endpoint: 'http://127.0.0.1:18500', api_key: '…-abc' }] },
      }),
    )
  })

  it('revokes a key by dropping its endpoint from the document', async () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    const { save } = renderDialog({
      document: {
        ...bare,
        engines: { endpoints: [{ endpoint: 'http://127.0.0.1:18500', api_key: '…-abc' }] },
      },
    })

    await userEvent.click(screen.getByRole('button', { name: 'Remove' }))
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))
    expect(save).toHaveBeenLastCalledWith(expect.objectContaining({ engines: undefined }))
  })

  it('says which running engine is starved of the key it is missing', () => {
    snapshot.current = {
      engines: [engine(), engine({ endpoint: 'http://127.0.0.1:8000', metrics: {} })],
    } as unknown as MetricsSnapshot

    renderDialog()
    const rows = screen.getAllByText(/Running but reporting no metrics/)
    expect(rows).toHaveLength(1)
  })

  it('will not save from a read-only instance', () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    renderDialog({ readOnly: true })
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled()
  })

  it('shows a stored key for an endpoint that is not currently detected', async () => {
    const { save } = renderDialog({
      document: {
        ...bare,
        engines: { endpoints: [{ endpoint: 'http://10.0.0.9:8000', api_key: '…-777' }] },
      },
    })

    expect(screen.getByText('http://10.0.0.9:8000')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))
    await waitFor(() => expect(save).toHaveBeenCalled())
  })

  it('closes from the X in the corner, not only from Escape or the overlay', async () => {
    // The complaint this answers: a dialog with no visible way out. Escape and an
    // outside click are both invisible affordances on a panel this tall.
    const onOpenChange = vi.fn()
    renderDialog({ onOpenChange })

    await userEvent.click(screen.getByRole('button', { name: 'Close' }))
    // base-ui hands the root the reason as extra arguments; the first is the
    // state it wants, which is the only half this dialog owns.
    expect(onOpenChange.mock.calls[0]?.[0]).toBe(false)
  })

  it('says on the nav which section is unhappy before it is opened', () => {
    // One running engine starved of a key: the amber has to be readable in the
    // nav, or the operator opens every pane to find the one broken thing.
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    renderDialog()

    expect(screen.getByText('1/1 running, 1 needs a key')).toBeInTheDocument()
    // Two sections report their status from the server (HEC and discovery), so
    // both read "checking…" until the first poll lands; only local logging is
    // answerable from the document and says "off" on the first paint.
    expect(screen.getAllByText('checking…')).toHaveLength(2)
    expect(screen.getAllByText('off')).toHaveLength(1)
    expect(screen.getByRole('button', { name: /^Engines/ })).toHaveAttribute('aria-current', 'true')
  })

  it('counts a monitored endpoint that has never answered, rather than showing none detected', () => {
    renderDialog({
      document: {
        ...bare,
        engines: {
          endpoints: [{ endpoint: 'http://192.168.1.202:8080', api_key: '', engine_type: 'Vllm' }],
        },
      },
    })

    expect(screen.getByText('1 monitored, none answering')).toBeInTheDocument()
  })
})
