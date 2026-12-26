import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

const window = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

type Shell = ReturnType<typeof import('./console-shell-context.tsx').useConsoleShell>

async function waitFor(assertion: () => void) {
  const deadline = Date.now() + 2000
  let last: unknown
  while (Date.now() < deadline) {
    try { assertion(); return } catch (error) { last = error }
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
  }
  throw last
}

const click = async (element: Element) => {
  await act(async () => { element.dispatchEvent(new window.MouseEvent('click', { bubbles: true, cancelable: true }) as unknown as Event) })
}

const logLine = (overrides: Record<string, unknown>) => ({
  timestamp: '2026-09-09T19:58:51.096Z', level: 'INFO', service: 'upstream.pool', target: null,
  message: 'tools/call search_code', action: 'upstream.request', kind: null, file: 'labby.jsonl', fields: {}, ...overrides,
})

const logsResponse = {
  kind: 'server_logs',
  entries: [
    logLine({ level: 'WARN', message: 'health probe slow', fields: { upstream: 'youtube', elapsed_ms: 1900 } }),
    logLine({ level: 'INFO', message: 'tools/call array_status', fields: { upstream: 'github', elapsed_ms: 208 } }),
    logLine({ level: 'ERROR', service: 'gateway', message: 'connect refused', fields: {} }),
  ],
  available_sources: ['gateway', 'upstream.pool'], available_sources_complete: true,
  matched: 3, scanned_lines: 3, malformed_lines: 0, scanned_bytes: 100, max_scan_bytes: 1024, truncated: false,
}

const gateways = [
  { id: 'github', name: 'github', display_name: 'GitHub' },
  { id: 'youtube', name: 'youtube' },
]

type Request = { action?: string; params?: Record<string, unknown> }

function installFetch(history: Record<string, unknown> = { receipts: [], next_cursor: null, receipt_status: 'persisted' }, historyStatus = 200) {
  const requests: Request[] = []
  globalThis.fetch = (async (_input: unknown, init?: RequestInit) => {
    let body: Request = {}
    try { body = JSON.parse(String(init?.body)) } catch { /* GET */ }
    requests.push(body)
    if (body.action === 'server_logs.query') return new Response(JSON.stringify(logsResponse), { status: 200 })
    if (body.action === 'snippets.history') return new Response(JSON.stringify(history), { status: historyStatus })
    return new Response(JSON.stringify({ error: 'not_found', message: 'not mocked' }), { status: 404 })
  }) as typeof fetch
  return requests
}

async function mountDrawer() {
  const [{ OrbitLogsDrawer }, { OrbitDock, ORBIT_DOCK_TOOLS }, { ConsoleShellProvider, useConsoleShell }, { renderClient }, { ShellRoute }, { SWRConfig }, { __setBrowserSessionStateForTests }] = await Promise.all([
    import('./orbit-logs-drawer.tsx'),
    import('./orbit-dock.tsx'),
    import('./console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('./orbit-shell.test-helpers.tsx'),
    import('swr'),
    import('@/lib/auth/session-store.ts'),
  ])
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: 100, csrfToken: 'csrf', isAdmin: true })
  let shell: Shell | undefined
  function Probe() {
    shell = useConsoleShell()
    return null
  }
  document.body.replaceChildren()
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), fallback: { '/gateways': gateways }, shouldRetryOnError: false }}>
      <ShellRoute pathname="/gateways">
        <ConsoleShellProvider>
          <Probe />
          <OrbitLogsDrawer />
          <OrbitDock spaces={[]} activeSpace={null} tools={ORBIT_DOCK_TOOLS} />
        </ConsoleShellProvider>
      </ShellRoute>
    </SWRConfig>,
  )
  const drawer = () => view.container.querySelector<HTMLElement>('[data-logs-drawer]')
  const dockLogs = view.container.querySelector<HTMLButtonElement>('[data-dock-tool="logs"]')!
  return { view, shell: () => shell!, drawer, dockLogs }
}

test('drawer time keeps milliseconds', async () => {
  const { drawerTime } = await import('./orbit-logs-drawer.tsx')
  const at = new Date(2026, 8, 9, 19, 58, 51, 96)
  assert.equal(drawerTime(at.getTime()), '19:58:51.096')
  assert.equal(drawerTime(null), '--:--:--.---')
  assert.equal(drawerTime('not a date'), '--:--:--.---')
})

test('the dock Logs button opens the drawer, and the chevron closes it', async () => {
  installFetch()
  const { view, shell, drawer, dockLogs } = await mountDrawer()
  try {
    assert.equal(drawer(), null)
    await click(dockLogs)
    assert.ok(drawer())
    assert.equal(drawer()!.getAttribute('aria-label'), 'Logs')
    assert.equal(dockLogs.getAttribute('aria-pressed'), 'true')
    const tabs = [...drawer()!.querySelectorAll('[role="tab"]')]
    assert.deepEqual(tabs.map((tab) => tab.textContent), ['Logs', 'Code Mode'])
    assert.equal(tabs[0].getAttribute('aria-selected'), 'true')
    assert.match(drawer()!.textContent ?? '', /Live/)
    assert.ok(drawer()!.querySelector('.orbit-pulse'))
    assert.equal(drawer()!.querySelector('a[href="/logs"]')?.textContent, 'Open logs')
    assert.match(drawer()!.querySelector('[aria-label="Log server"]')?.textContent ?? '', /All servers/)

    await click(drawer()!.querySelector('[aria-label="Close logs"]')!)
    assert.equal(drawer(), null)
    assert.equal(shell().logsOpen, false)
    assert.equal(dockLogs.getAttribute('aria-pressed'), 'false')
  } finally {
    await view.unmount()
  }
})

test('rows show level, source server, message and the record duration', async () => {
  const requests = installFetch()
  const { view, drawer, dockLogs } = await mountDrawer()
  try {
    await click(dockLogs)
    await waitFor(() => assert.equal(drawer()!.querySelectorAll('[data-drawer-line]').length, 3))
    const rows = [...drawer()!.querySelectorAll('[data-drawer-line]')].map((row) => ({
      level: row.querySelector('[data-level]')?.textContent,
      levelClass: row.querySelector('[data-level]')?.className,
      source: row.querySelector('[data-source]')?.textContent,
      message: row.querySelector('[data-message]')?.textContent,
      duration: row.querySelector('[data-duration]')?.textContent,
    }))
    assert.deepEqual(rows.map(({ level, source, message, duration }) => [level, source, message, duration]), [
      ['WARN', 'youtube', 'health probe slow', '1.9 s'],
      ['INFO', 'github', 'tools/call array_status', '208 ms'],
      ['ERROR', 'gateway', 'connect refused', '—'],
    ])
    assert.match(rows[0].levelClass ?? '', /orbit-logs-drawer-lvl-warn/)
    assert.match(rows[2].levelClass ?? '', /orbit-logs-drawer-lvl-error/)
    const logQuery = requests.find((request) => request.action === 'server_logs.query')
    assert.equal(logQuery?.params?.query, undefined, 'all servers sends no upstream query')
  } finally {
    await view.unmount()
  }
})

test('a refresh adds only the new lines to a full drawer', async () => {
  const response = logsResponse.entries
  const windowEndingAt = (last: number) => Array.from({ length: 60 }, (_, index) => logLine({ message: `line ${last - index}`, fields: { n: last - index } }))
  const previousSetInterval = window.setInterval
  let poll = () => {}
  window.setInterval = ((run: () => void, every: number, ...rest: unknown[]) => {
    if (every === 5_000) poll = run
    return previousSetInterval.call(window, run, every, ...rest)
  }) as never
  logsResponse.entries = windowEndingAt(60)
  installFetch()
  const { view, drawer, dockLogs } = await mountDrawer()
  const lines = () => [...drawer()!.querySelectorAll<HTMLElement>('[data-drawer-line]')]
  try {
    await click(dockLogs)
    await waitFor(() => assert.equal(lines().length, 50))
    const before = lines()
    logsResponse.entries = windowEndingAt(62)
    await act(async () => { poll() })
    await waitFor(() => assert.match(lines()[0].textContent ?? '', /line 62/))
    const after = lines()
    assert.equal(after.length, 50)
    assert.equal(after.filter((row) => !before.includes(row)).length, 2)
    assert.ok(after.slice(2).every((row, index) => row === before[index]))
  } finally {
    logsResponse.entries = response
    window.setInterval = previousSetInterval
    await view.unmount()
  }
})

test('the server filter narrows the rows to one upstream', async () => {
  const requests = installFetch()
  const { view, drawer, dockLogs } = await mountDrawer()
  try {
    await click(dockLogs)
    await waitFor(() => assert.equal(drawer()!.querySelectorAll('[data-drawer-line]').length, 3))
    const trigger = drawer()!.querySelector('[aria-label="Log server"]')!
    await act(async () => { trigger.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event) })
    await waitFor(() => assert.ok([...document.body.querySelectorAll('[role="option"]')].some((option) => option.textContent === 'GitHub')))
    const options = [...document.body.querySelectorAll('[role="option"]')].map((option) => option.textContent)
    assert.deepEqual(options, ['All servers', 'GitHub', 'youtube'])
    const github = [...document.body.querySelectorAll('[role="option"]')].find((option) => option.textContent === 'GitHub')!
    await act(async () => { github.dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, key: 'Enter' }) as unknown as Event) })
    await waitFor(() => assert.equal(drawer()!.querySelectorAll('[data-drawer-line]').length, 1))
    assert.equal(drawer()!.querySelector('[data-drawer-line] [data-source]')?.textContent, 'github')
    assert.equal(requests.filter((request) => request.action === 'server_logs.query').at(-1)?.params?.query, 'github')
  } finally {
    await view.unmount()
  }
})

test('the Code Mode tab lists real snippet runs or says there are none', async () => {
  installFetch({
    receipts: [{
      execution_id: 'exec-1', snippet_name: 'weekly-pr-digest', snippet_digest: 'd', input_digest: 'i', effective_scope_fingerprint: 'f',
      runtime_version: 'r', surface: 'mcp', created_at_ms: Date.now(), elapsed_ms: 1100, status: 'ok', error_kind: null,
      result_digest: null, result_bytes: null, calls: [], tool_calls: 3, omitted_calls: 0, artifacts: [],
    }],
    next_cursor: null,
    receipt_status: 'persisted',
  })
  const { view, drawer, dockLogs } = await mountDrawer()
  try {
    await click(dockLogs)
    await click([...drawer()!.querySelectorAll('[role="tab"]')][1])
    assert.equal(drawer()!.querySelector('[aria-label="Log server"]'), null)
    assert.doesNotMatch(drawer()!.textContent ?? '', /Live/, 'the run list is read once, not polled')
    assert.equal(drawer()!.querySelector('a[href="/code-mode"]')?.textContent, 'Open Code Mode')
    await waitFor(() => assert.ok(drawer()!.querySelector('[data-drawer-run]')))
    assert.match(drawer()!.querySelector('[data-drawer-run]')!.textContent ?? '', /OKweekly-pr-digest3 tool calls · mcp1\.1 s/)
  } finally {
    await view.unmount()
  }

  installFetch()
  const empty = await mountDrawer()
  try {
    await click(empty.dockLogs)
    await click([...empty.drawer()!.querySelectorAll('[role="tab"]')][1])
    await waitFor(() => assert.match(empty.drawer()!.textContent ?? '', /No Code Mode snippet runs yet/))
    assert.equal(empty.drawer()!.querySelector('[data-drawer-run]'), null)
  } finally {
    await empty.view.unmount()
  }

  installFetch({ message: 'snippets are not enabled' }, 503)
  const failed = await mountDrawer()
  try {
    await click(failed.dockLogs)
    await click([...failed.drawer()!.querySelectorAll('[role="tab"]')][1])
    await waitFor(() => assert.match(failed.drawer()!.querySelector('[role="alert"]')?.textContent ?? '', /Code Mode run history is unavailable/))
    assert.ok(failed.drawer()!.querySelector('[role="alert"] a[href="/code-mode"]'))
  } finally {
    await failed.view.unmount()
  }
})

test('Ctrl+` toggles the drawer and Escape closes it through the shell shortcut resolver', async () => {
  installFetch()
  const { resolveShortcut, isEditableTarget, isInsideOverlay } = await import('./orbit-shortcuts.ts')
  const { useConsoleShell } = await import('./console-shell-context.tsx')
  // The same keydown wiring ConsoleShellFrame applies for the two drawer actions.
  function DrawerKeys() {
    const { logsOpen, setLogsOpen, sheetOpen, mapAvailable } = useConsoleShell()
    React.useEffect(() => {
      const onKeyDown = (event: KeyboardEvent) => {
        const action = resolveShortcut(event, { spaces: [], editable: isEditableTarget(event.target), overlay: isInsideOverlay(event.target), sheetOpen, mapAvailable, logsOpen, inspectorOpen: false, phoenixOpen: false })
        if (action?.kind === 'toggleLogs') setLogsOpen((open) => !open)
        if (action?.kind === 'closeLogs') setLogsOpen(false)
      }
      globalThis.window.addEventListener('keydown', onKeyDown)
      return () => globalThis.window.removeEventListener('keydown', onKeyDown)
    }, [logsOpen, setLogsOpen, sheetOpen, mapAvailable])
    return null
  }
  const [{ OrbitLogsDrawer }, { ConsoleShellProvider }, { renderClient }, { ShellRoute }, { SWRConfig }] = await Promise.all([
    import('./orbit-logs-drawer.tsx'),
    import('./console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('./orbit-shell.test-helpers.tsx'),
    import('swr'),
  ])
  document.body.replaceChildren()
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), fallback: { '/gateways': gateways }, shouldRetryOnError: false }}>
      <ShellRoute pathname="/gateways">
        <ConsoleShellProvider><DrawerKeys /><OrbitLogsDrawer /></ConsoleShellProvider>
      </ShellRoute>
    </SWRConfig>,
  )
  const drawer = () => view.container.querySelector('[data-logs-drawer]')
  const press = async (init: KeyboardEventInit) => {
    await act(async () => { globalThis.window.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })) })
  }
  try {
    assert.equal(drawer(), null)
    await press({ key: '`', ctrlKey: true })
    assert.ok(drawer())
    await press({ key: 'Escape' })
    assert.equal(drawer(), null)
    await press({ key: '`', ctrlKey: true })
    await press({ key: '`', ctrlKey: true })
    assert.equal(drawer(), null)
  } finally {
    await view.unmount()
  }
})
