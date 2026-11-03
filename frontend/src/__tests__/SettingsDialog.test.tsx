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
    expect(screen.getByText('Engine API keys')).toBeInTheDocument()
    expect(screen.queryByText(/HEC token/i)).not.toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: /^Splunk HEC/ }))
    expect(screen.getByLabelText(/HEC URL/i)).toBeInTheDocument()
    expect(screen.queryByText('Engine API keys')).not.toBeInTheDocument()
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
})
