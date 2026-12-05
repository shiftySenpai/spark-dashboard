import { beforeEach, describe, expect, it, vi } from 'vitest'
import { render, screen, waitFor, within } from '@testing-library/react'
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
    // Every pane stays mounted — that is what keeps a draft alive across a tab
    // switch — so "not here" has to be asked of the accessible tree: the hidden
    // ones are marked as such, while a plain text query still finds them.
    expect(
      screen.queryByRole('heading', { name: 'Export to Splunk', level: 2 }),
    ).not.toBeInTheDocument()

    // The tab's accessible name now carries the status dot's label beside the
    // section name ("Splunk HEC"), which is what the strip is for — so match the
    // label rather than the whole name.
    await userEvent.click(screen.getByRole('tab', { name: /^Splunk HEC/ }))
    expect(screen.getByRole('textbox', { name: /HEC URL/i })).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: 'Engines', level: 2 })).not.toBeInTheDocument()
  })

  it('labels the key it found on its own, so it is not read as operator config', async () => {
    snapshot.current = {
      engines: [engine({ api_key_source: 'discovered' })],
    } as unknown as MetricsSnapshot

    renderDialog()
    await userEvent.click(screen.getByRole('tab', { name: /^Engines/ }))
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
    // The pane is clean on open, so the save is earned by adopting the endpoint;
    // what is on trial is that the untouched key travels back as its mask.
    await userEvent.selectOptions(
      screen.getByLabelText(/Monitor http:\/\/127.0.0.1:18500 as/),
      screen.getByRole('option', { name: 'Strata' }),
    )
    await userEvent.click(screen.getByRole('button', { name: 'Save' }))
    expect(save).toHaveBeenCalledWith(
      expect.objectContaining({
        engines: {
          endpoints: [
            { endpoint: 'http://127.0.0.1:18500', api_key: '…-abc', engine_type: 'Strata' },
          ],
        },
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
    await userEvent.type(
      screen.getByLabelText(/API key for http:\/\/10.0.0.9:8000/i),
      'k-replacement',
    )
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

  it('says on the tab strip which section is unhappy before it is opened', () => {
    // One running engine starved of a key: the amber has to be readable in the
    // strip, or the operator opens every pane to find the one broken thing.
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    renderDialog()

    expect(screen.getByText('1/1 running, 1 needs a key')).toBeInTheDocument()
    // The strip shows the active tab's detail rather than all four, so the line
    // under it is the Engines one; the other sections report through their dot
    // until their own tab is opened.
    expect(screen.getByRole('tab', { name: /^Engines/ })).toHaveAttribute(
      'aria-selected',
      'true',
    )
    expect(screen.getByRole('tab', { name: /LAN discovery/ })).toHaveAttribute(
      'aria-selected',
      'false',
    )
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

describe('saving one pane at a time', () => {
  it('keeps Save inert until the pane holds a change, then confirms the write', async () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    const { save } = renderDialog()

    // Scoped to the visible panel: the hidden panes are mounted too, and a bare
    // text query reads through them.
    const pane = () => within(screen.getByRole('tabpanel'))
    const saveButton = screen.getByRole('button', { name: 'Save' })
    expect(saveButton).toBeDisabled()
    expect(pane().getByText('Nothing to save')).toBeInTheDocument()

    await userEvent.type(screen.getByLabelText(/API key for http:\/\/127.0.0.1:18500/i), 'k-123456')
    expect(saveButton).toBeEnabled()
    expect(pane().queryByText('Nothing to save')).not.toBeInTheDocument()

    await userEvent.click(saveButton)
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1))
    expect(await pane().findByText('Saved')).toBeInTheDocument()
    // The pane now matches the host, so the reason to press Save is gone again —
    // while the confirmation stays until the next edit, which is the last thing
    // the operator needs to see go stale.
    expect(saveButton).toBeDisabled()

    await userEvent.type(screen.getByLabelText(/API key for http:\/\/127.0.0.1:18500/i), 'x')
    expect(pane().queryByText('Saved')).not.toBeInTheDocument()
    expect(saveButton).toBeEnabled()
  })

  it('marks the tab unsaved while its pane holds a change the host does not have', async () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    renderDialog()

    expect(screen.queryByText('unsaved')).not.toBeInTheDocument()
    await userEvent.type(screen.getByLabelText(/API key for http:\/\/127.0.0.1:18500/i), 'k-123456')
    expect(screen.getByRole('tab', { name: /Engines/ })).toHaveTextContent('unsaved')
  })
})

describe('closing with unsaved changes', () => {
  it('stops, names the change, and offers both ways out', async () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    const onOpenChange = vi.fn()
    renderDialog({ onOpenChange })

    await userEvent.type(screen.getByLabelText(/API key for http:\/\/127.0.0.1:18500/i), 'k-123456')
    await userEvent.click(screen.getByRole('button', { name: 'Close' }))

    const guard = screen.getByRole('alertdialog')
    expect(guard).toHaveTextContent('Discard changes and close?')
    expect(guard).toHaveTextContent('Engines')
    expect(guard).toHaveTextContent('Key set for http://127.0.0.1:18500')
    expect(screen.getByRole('button', { name: 'Save and close' })).toBeInTheDocument()
    // The X's own request never reached the parent: the guard is the only way out.
    expect(onOpenChange).not.toHaveBeenCalled()
  })

  it('discards when the operator says so', async () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    const onOpenChange = vi.fn()
    renderDialog({ onOpenChange })

    await userEvent.type(screen.getByLabelText(/API key for http:\/\/127.0.0.1:18500/i), 'k-123456')
    await userEvent.click(screen.getByRole('button', { name: 'Close' }))
    await userEvent.click(screen.getByRole('button', { name: 'Discard changes and close' }))

    expect(onOpenChange).toHaveBeenCalledWith(false)
  })

  it('writes every dirty pane in one document and then closes', async () => {
    snapshot.current = { engines: [engine()] } as unknown as MetricsSnapshot
    const onOpenChange = vi.fn()
    const { save } = renderDialog({ onOpenChange })

    await userEvent.type(screen.getByLabelText(/API key for http:\/\/127.0.0.1:18500/i), 'k-123456')
    await userEvent.click(screen.getByRole('tab', { name: /^Splunk HEC/ }))
    await userEvent.type(screen.getByLabelText(/HEC URL/i), 'http://splunk:8088')
    await userEvent.click(screen.getByRole('button', { name: 'Close' }))

    expect(screen.getByRole('tab', { name: /Engines/ })).toHaveTextContent('unsaved')
    expect(screen.getByRole('tab', { name: /Splunk HEC/ })).toHaveTextContent('unsaved')

    await userEvent.click(screen.getByRole('button', { name: 'Save and close' }))

    // One write for both panes: two saves would each send the document they were
    // rendered with, and the second would revoke the first.
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1))
    expect(save.mock.calls[0]?.[0]).toEqual(
      expect.objectContaining({
        engines: { endpoints: [{ endpoint: 'http://127.0.0.1:18500', api_key: 'k-123456' }] },
        export: expect.objectContaining({ url: 'http://splunk:8088' }),
      }),
    )
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false))
  })
})
