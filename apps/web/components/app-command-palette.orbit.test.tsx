import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'
import { SWRConfig } from 'swr'

import { OPEN_PHOENIX_EVENT } from '../lib/command-palette-events'
import { __setBrowserSessionStateForTests } from '../lib/auth/session-store.ts'
import { installTestDom } from '../lib/testing/dom-install.ts'
import type { Gateway } from '../lib/types/gateway'

// The DOM must exist before react-dom, Radix and cmdk load (see
// app-command-palette.authority.test.tsx), so those modules are imported
// inside each test.
installTestDom()
Object.defineProperty(globalThis, 'ResizeObserver', {
  configurable: true,
  value: class { observe() {} unobserve() {} disconnect() {} },
})
// The action form reads its fields with FormData; Node's own cannot read a happy-dom form.
Object.defineProperty(globalThis, 'FormData', { configurable: true, value: window.FormData })
if (typeof window.Element.prototype.scrollIntoView !== 'function') {
  Object.defineProperty(window.Element.prototype, 'scrollIntoView', { configurable: true, value: () => {} })
}

const gateway: Gateway = {
  id: 'gw/http',
  name: 'github-server',
  transport: 'http',
  source: 'custom',
  configured: true,
  enabled: true,
  config: { url: 'https://github.example.test/mcp' },
  status: {
    healthy: true,
    connected: true,
    discovered_tool_count: 12,
    exposed_tool_count: 12,
    discovered_resource_count: 0,
    exposed_resource_count: 0,
    discovered_prompt_count: 0,
    exposed_prompt_count: 0,
  },
  discovery: { tools: [], resources: [], prompts: [] },
  warnings: [],
}

/** `/v1/catalog` after the fetch boundary's `name` → `action` normalisation. */
const catalog = [{
  name: 'gateway',
  description: 'Gateway',
  category: '',
  status: 'available',
  actions: [
    { action: 'gateway.remove', description: 'Remove a gateway and reconcile runtime state', destructive: true, params: [{ name: 'name', ty: 'string', required: true, description: 'Gateway name' }], returns: 'GatewayView' },
    { action: 'gateway.reload', description: 'Reload gateways from config and reconcile runtime state', destructive: false, params: [], returns: 'object' },
  ],
}]

const capabilities = ['scope.read', 'scope.manage', 'scope.operate', 'platform.manage']
const authority = {
  schemaVersion: 1 as const, compatibilityGeneration: 1 as const, principalId: 'principal-1', organizationId: 'org-1',
  activeOwner: { kind: 'team' as const, id: 'team-a' }, activeTeamId: 'team-a', activeProjectId: undefined,
  teams: [{ id: 'team-a', role: 'member', membershipEpoch: 1, policyEpoch: 1 }], projects: [], capabilities, generation: 7,
}

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

async function waitFor(assertion: () => void, timeoutMs = 2_000) {
  const deadline = Date.now() + timeoutMs
  let lastError: unknown
  while (Date.now() < deadline) {
    try { assertion(); return } catch (error) { lastError = error }
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 5)) })
  }
  throw lastError
}

const palette = () => document.querySelector<HTMLElement>('[data-palette="1"]')
const input = () => document.querySelector<HTMLInputElement>('[data-palette="1"] input[name="app-command-palette-search"]')
const headers = () => [...document.querySelectorAll('[data-palette="1"] .pal-section')].map((node) => node.textContent)
const rowsIn = (group: string) => document.querySelectorAll(`[data-palette="1"] [data-palette-group="${group}"]`).length
const row = (id: string) => document.querySelector<HTMLElement>(`[data-palette="1"] [cmdk-item][data-value="${id}"]`)

async function type(element: HTMLInputElement | null, value: string) {
  assert.ok(element)
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(element, value)
    element.dispatchEvent(new window.Event('input', { bubbles: true }))
  })
}

async function click(element: Element | null) {
  assert.ok(element)
  await act(async () => { element.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
}

/**
 * Render the open palette with the gateway list and action catalog already in
 * SWR's cache. Revalidation is paused, so no request leaves the test except
 * the action dispatch it records.
 */
async function renderPalette({ withShell = false }: { withShell?: boolean } = {}) {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: true, authority })
  const writes: Array<{ url: string; body: unknown }> = []
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input)
    if (url.endsWith('/gateway') && typeof init?.body === 'string') writes.push({ url, body: JSON.parse(init.body) })
    return Response.json({}, { status: init?.method === 'POST' ? 200 : 404 })
  }) as typeof fetch
  const pushes: string[] = []
  const router = { push: (href: string) => { pushes.push(href) }, replace: () => {}, back: () => {}, forward: () => {}, refresh: () => {}, prefetch: () => {} }

  const [{ AppCommandPalette }, { renderClient }, { ConsoleShellProvider, useConsoleShell }, { GATEWAYS_KEY }, { COMMAND_CATALOG_KEY }] = await Promise.all([
    import('./app-command-palette'),
    import('../lib/testing/dom-test-utils.tsx'),
    import('./console/console-shell-context'),
    import('../lib/hooks/use-gateways'),
    import('../lib/hooks/use-command-catalog'),
  ])
  function ShellProbe() {
    const shell = useConsoleShell()
    return <div data-shell-probe data-logs={String(shell.logsOpen)} data-shortcuts={String(shell.shortcutsOpen)} />
  }
  const cache = () => new Map<string, unknown>([
    [GATEWAYS_KEY, { data: [gateway] }],
    [COMMAND_CATALOG_KEY, { data: catalog }],
  ])
  const paletteElement = <AppCommandPalette initialOpen />
  const view = await renderClient(
    <AppRouterContext.Provider value={router as never}>
      <PathnameContext.Provider value="/gateways">
        <SWRConfig value={{ provider: cache as never, isPaused: () => true }}>
          {withShell ? <ConsoleShellProvider><ShellProbe />{paletteElement}</ConsoleShellProvider> : paletteElement}
        </SWRConfig>
      </PathnameContext.Provider>
    </AppRouterContext.Provider>,
  )
  await waitFor(() => assert.ok(row('server:gw/http'), 'the server row renders'))
  return { view, pushes, writes }
}

test('groups follow the prototype order, cap at four rows, and > narrows to Actions and Commands', async () => {
  const { view } = await renderPalette()
  try {
    assert.deepEqual(headers(), ['Servers', 'Actions', 'Commands', 'Go to'])
    assert.equal(rowsIn('Go to'), 4, 'Go to lists every page but shows four without a query')
    assert.equal(document.querySelector('[data-palette-scope]')?.textContent, 'Everything')
    const server = row('server:gw/http')
    assert.match(server?.textContent ?? '', /github-server/)
    assert.match(server?.textContent ?? '', /Gateway · 12 tools/)
    assert.match(row('action:gateway:gateway.remove')?.textContent ?? '', /Destructive/)

    await type(input(), '>')
    await waitFor(() => assert.deepEqual(headers(), ['Actions', 'Commands']))
    assert.equal(document.querySelector('[data-palette-scope]')?.textContent, 'Actions')

    await type(input(), 'servers')
    await waitFor(() => assert.ok(rowsIn('Go to') > 0))
    assert.equal(document.querySelector('[data-palette-scope]')?.textContent, 'Everything')
  } finally {
    await view.unmount()
  }
})

test('a server row opens the Home map inspector, and ⌘↵ inspects it', async () => {
  const { view, pushes } = await renderPalette()
  try {
    await click(row('server:gw/http'))
    assert.deepEqual(pushes, ['/?server=gw%2Fhttp'])
    await waitFor(() => assert.equal(palette() === null, true, 'the palette closes'))
  } finally {
    await view.unmount()
  }

  const second = await renderPalette()
  try {
    await waitFor(() => assert.equal(row('server:gw/http')?.getAttribute('data-selected'), 'true'))
    await act(async () => {
      input()?.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true, cancelable: true }))
    })
    assert.deepEqual(second.pushes, ['/?server=gw%2Fhttp'])
  } finally {
    await second.view.unmount()
  }
})

test('commands ask Phoenix, open the logs drawer, and open the shortcuts dialog', async () => {
  let phoenix = 0
  const onPhoenix = () => { phoenix++ }
  window.addEventListener(OPEN_PHOENIX_EVENT, onPhoenix)
  const probe = () => document.querySelector('[data-shell-probe]')
  try {
    const first = await renderPalette({ withShell: true })
    try {
      assert.deepEqual(
        [...document.querySelectorAll('[data-palette="1"] [data-palette-group="Commands"]')].map((node) => node.getAttribute('data-value')),
        ['command:theme', 'command:phoenix', 'command:logs', 'command:add-server'],
        'four commands show before the cap; the fifth is one query away',
      )
      await click(row('command:phoenix'))
      assert.equal(phoenix, 1)
      await waitFor(() => assert.equal(palette() === null, true))
    } finally { await first.view.unmount() }

    const second = await renderPalette({ withShell: true })
    try {
      assert.equal(probe()?.getAttribute('data-logs'), 'false')
      await click(row('command:logs'))
      await waitFor(() => assert.equal(probe()?.getAttribute('data-logs'), 'true'))
    } finally { await second.view.unmount() }

    const third = await renderPalette({ withShell: true })
    try {
      await type(input(), 'shortcuts')
      await waitFor(() => assert.ok(row('command:shortcuts')))
      await click(row('command:shortcuts'))
      await waitFor(() => assert.equal(probe()?.getAttribute('data-shortcuts'), 'true'))
    } finally { await third.view.unmount() }
  } finally {
    window.removeEventListener(OPEN_PHOENIX_EVENT, onPhoenix)
  }
})

test('outside the console shell the palette leaves out the shell-owned commands', async () => {
  const { view } = await renderPalette()
  try {
    await type(input(), '>')
    await waitFor(() => assert.ok(row('command:theme')))
    assert.equal(row('command:logs'), null)
    assert.equal(row('command:shortcuts'), null)
  } finally {
    await view.unmount()
  }
})

test('the footer reads the prototype key hints and the live catalog count', async () => {
  const { view } = await renderPalette()
  try {
    assert.equal(
      document.querySelector('[data-palette-foot]')?.textContent,
      '↑↓Move↵Open⌘↵Inspect>Actions2 actions · 1 service',
    )
  } finally {
    await view.unmount()
  }
})

test('gateway.remove waits for the typed server name before it dispatches', async () => {
  const { view, writes } = await renderPalette()
  try {
    await type(input(), '> gateway.remove')
    await waitFor(() => assert.ok(row('action:gateway:gateway.remove')))
    await click(row('action:gateway:gateway.remove'))
    const form = await (async () => {
      await waitFor(() => assert.ok(document.querySelector('[data-palette-action-form]')))
      return document.querySelector<HTMLFormElement>('[data-palette-action-form]')!
    })()
    assert.equal(document.querySelector('[data-palette-surface-hint]')?.textContent, 'Same as POST /v1/gateway')
    assert.match(form.textContent ?? '', /Review and run/)

    await type(document.querySelector<HTMLInputElement>('#param-name'), 'github-server')
    await act(async () => { form.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true })) })

    const dialog = () => document.querySelector<HTMLElement>('[role="alertdialog"]')
    await waitFor(() => assert.ok(dialog(), 'a destructive action opens the typed confirmation'))
    assert.match(dialog()?.textContent ?? '', /Remove github-server\?/)
    assert.match(dialog()?.textContent ?? '', /This permanently deletes github-server from the gateway configuration/)
    const confirm = () => [...(dialog()?.querySelectorAll('button') ?? [])].find((button) => button.textContent === 'Remove server') as HTMLButtonElement | undefined
    assert.equal(confirm()?.disabled, true, 'the action stays locked until the name is typed')
    assert.equal(writes.length, 0, 'nothing dispatches before confirmation')

    await type(dialog()!.querySelector('input'), 'github')
    assert.equal(confirm()?.disabled, true, 'a partial name keeps it locked')
    await click(confirm()!)
    assert.equal(writes.length, 0, 'a locked confirmation does not dispatch')

    await type(dialog()!.querySelector('input'), 'github-server')
    await waitFor(() => assert.equal(confirm()?.disabled, false))
    await click(confirm()!)
    await waitFor(() => assert.equal(writes.length, 1))
    assert.equal(writes[0].url, '/v1/gateway')
    assert.deepEqual(writes[0].body, { action: 'gateway.remove', params: { name: 'github-server', confirm: true } })
  } finally {
    await view.unmount()
  }
})

test('a non-destructive action runs from its form without a confirmation', async () => {
  const { view, writes } = await renderPalette()
  try {
    await type(input(), '> reload')
    await waitFor(() => assert.ok(row('action:gateway:gateway.reload')))
    await click(row('action:gateway:gateway.reload'))
    await waitFor(() => assert.ok(document.querySelector('[data-palette-action-form]')))
    assert.match(document.querySelector('[data-palette-action-form]')?.textContent ?? '', /No parameters\./)
    await act(async () => {
      document.querySelector('[data-palette-action-form]')!.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }))
    })
    await waitFor(() => assert.equal(writes.length, 1))
    assert.equal(document.querySelector('[role="alertdialog"]'), null)
    assert.deepEqual(writes[0].body, { action: 'gateway.reload', params: {} })
  } finally {
    await view.unmount()
  }
})
