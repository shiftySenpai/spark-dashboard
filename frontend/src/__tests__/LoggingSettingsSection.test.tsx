import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { LoggingSettingsSection } from '@/components/LoggingSettingsSection'
import type { DashboardDocument } from '@/lib/dashboard/schema'

/** A document that never configured logging: the upstream state, no local files. */
const bareDocument: DashboardDocument = { version: 5, pages: [] }

const localStatus = {
  store_enabled: true,
  events_enabled: false,
  store_rows: 120,
  store_bytes: 1_048_576,
  events_bytes: 2_048,
  retention_hours: 24,
  store_max_bytes: 1_073_741_824,
  store_min_free_bytes: 5_368_709_120,
  error: null,
}

function serveLocal(local: Record<string, unknown> | undefined = localStatus) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async () =>
      new Response(JSON.stringify({ state: 'disabled', reachable: false, local }), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      }),
    ),
  )
}

function renderPane(props: Partial<React.ComponentProps<typeof LoggingSettingsSection>> = {}) {
  const save = vi.fn().mockResolvedValue('saved' as const)
  render(<LoggingSettingsSection open document={bareDocument} readOnly={false} save={save} {...props} />)
  return { save }
}

beforeEach(() => {
  serveLocal()
})

afterEach(() => {
  vi.unstubAllGlobals()
})

it('reads what the sinks are actually doing from the server, not from the document', async () => {
  renderPane()

  expect(await screen.findByText('writing history')).toBeInTheDocument()
  // The figures sit in their own text nodes, so each check reads the rendered
  // sentence rather than one node.
  expect(document.body).toHaveTextContent('1.0 MB of 1.0 GB')
  expect(document.body).toHaveTextContent(/Samples\s*120/)
})

it('surfaces why a sink stopped writing', async () => {
  serveLocal({ ...localStatus, error: 'disk_floor' })
  renderPane()

  expect(await screen.findByText(/disk/i)).toBeInTheDocument()
})

it('falls back to "not reporting" on a server older than the block', async () => {
  serveLocal(undefined)
  renderPane()

  expect(await screen.findByText('not reporting')).toBeInTheDocument()
})

it('saves both switches off as an explicit section, which is how the server turns them off', async () => {
  // Start from a host that has both sinks on: writing the off state is only a
  // change when there is one to make, and Save is inert while the pane still
  // matches the host.
  const { save } = renderPane({
    document: {
      ...bareDocument,
      logging: { events_file: true, metrics_store: true, retention_hours: 48 },
    },
  })

  await userEvent.click(screen.getByLabelText(/Write events to a local file/i))
  await userEvent.click(screen.getByLabelText(/Store metric history/i))
  await userEvent.click(screen.getByRole('button', { name: 'Save' }))

  await waitFor(() => expect(save).toHaveBeenCalledTimes(1))
  const sent = save.mock.calls[0][0]
  // Absent would leave the previous setting on the server; presence with both
  // false is what the operator just clicked.
  expect(sent.logging).toEqual({ events_file: false, metrics_store: false, retention_hours: 48 })
})

it('clamps a hand-typed retention instead of refusing the save', async () => {
  const { save } = renderPane()

  await userEvent.clear(screen.getByLabelText(/Keep data for \(hours\)/))
  await userEvent.type(screen.getByLabelText(/Keep data for \(hours\)/), '9999')
  await userEvent.click(screen.getByRole('button', { name: 'Save' }))

  await waitFor(() => expect(save).toHaveBeenCalledTimes(1))
  expect(save.mock.calls[0][0].logging.retention_hours).toBe(168)
})

it('re-seeds from the document when the dialog reopens', async () => {
  const { rerender } = render(
    <LoggingSettingsSection open={false} document={bareDocument} readOnly={false} save={vi.fn()} />,
  )
  const document: DashboardDocument = {
    ...bareDocument,
    logging: { events_file: true, metrics_store: true, retention_hours: 96 },
  }

  rerender(<LoggingSettingsSection open document={document} readOnly={false} save={vi.fn()} />)

  expect(screen.getByLabelText(/Keep data for \(hours\)/)).toHaveValue(96)
  expect(screen.getAllByRole('checkbox').filter((box) => (box as HTMLInputElement).checked)).toHaveLength(2)
})
