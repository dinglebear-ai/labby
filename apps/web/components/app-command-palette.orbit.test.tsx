import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'
import { SWRConfig } from 'swr'

import { OPEN_COMMAND_PALETTE_EVENT, OPEN_PHOENIX_EVENT } from '../lib/command-palette-events'
import { __setBrowserSessionStateForTests } from '../lib/auth/session-store.ts'
import { installTestDom } from '../lib/testing/dom-install.ts'
import type { Gateway } from '../lib/types/gateway'

// The DOM must exist before react-dom, Radix and cmdk load (see
// app-command-palette.authority.test.tsx), so those modules are imported
// inside each test.
const testWindow = installTestDom()
for (const key of ["NodeFilter", "HTMLInputElement", "CSS"] as const) Object.defineProperty(globalThis, key, { configurable: true, value: testWindow[key] })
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
async function renderPalette({ withShell = false, services = catalog, servers = [gateway], respond, focusFixture = false }: {
  withShell?: boolean
  focusFixture?: boolean
  servers?: Gateway[]
  services?: typeof catalog
  /** Answers a POST; without one every action returns `{}`. */
  respond?: (body: { action: string; params: Record<string, unknown> }, init: RequestInit) => Response | Promise<Response> | undefined
} = {}) {
  document.body.replaceChildren()
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: true, authority })
  const blockedMethods: string[] = []
  const writes: Array<{ url: string; body: unknown }> = []
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input)
    if (focusFixture) { blockedMethods.push(init?.method ?? "GET"); return Response.json({}, { status: 404 }) }
    if (init?.method === 'POST' && typeof init.body === 'string') {
      const body = JSON.parse(init.body)
      writes.push({ url, body })
      const custom = await respond?.(body, init)
      if (custom) return custom
    }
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
    return <><div data-shell-probe data-logs={String(shell.logsOpen)} data-shortcuts={String(shell.shortcutsOpen)} />{focusFixture && <button data-direct-shortcuts onClick={() => shell.setShortcutsOpen(true)}>Direct shortcuts</button>}</>
  }
  const cache = () => new Map<string, unknown>([
    [GATEWAYS_KEY, { data: servers }],
    [COMMAND_CATALOG_KEY, { data: services }],
  ])
  const { OrbitShortcutsDialog } = await import("./console/orbit-shortcuts-dialog")
  const paletteElement = <AppCommandPalette initialOpen={!focusFixture} />
  const swr = { provider: cache as never, isPaused: () => true }
  const at = (pathname: string) => (
    <AppRouterContext.Provider value={router as never}>
      <PathnameContext.Provider value={pathname}>
        <SWRConfig value={swr}>
          {withShell ? <ConsoleShellProvider><ShellProbe />{focusFixture && <><button data-focus-opener onClick={() => window.dispatchEvent(new Event(OPEN_COMMAND_PALETTE_EVENT))}>Search</button><OrbitShortcutsDialog /></>}{paletteElement}</ConsoleShellProvider> : paletteElement}
        </SWRConfig>
      </PathnameContext.Provider>
    </AppRouterContext.Provider>
  )
  const view = await renderClient(at('/gateways'))
  if (focusFixture) {
    await act(async () => { const opener = document.querySelector<HTMLElement>('[data-focus-opener]')!; opener.focus(); opener.click() })
  }
  await waitFor(() => assert.ok(row('server:gw/http'), 'the server row renders'))
  return { view, pushes, writes, blockedMethods, navigate: (pathname: string) => view.rerender(at(pathname)) }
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
    assert.match(row('action:gateway:gateway.remove')?.textContent ?? '', /Can delete or overwrite/)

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
    for (const extra of [{ isComposing: true }, { keyCode: 229 }]) {
      await act(async () => {
        const event = new window.KeyboardEvent('keydown', { key: 'Enter', metaKey: true, bubbles: true, cancelable: true })
        for (const [name, value] of Object.entries(extra)) Object.defineProperty(event, name, { value })
        input()?.dispatchEvent(event)
      })
      assert.deepEqual(second.pushes, [], 'composition never opens a highlighted row')
      assert.ok(palette(), 'the palette stays open')
    }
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
    assert.ok(row('command:logs') === null)
    assert.ok(row('command:shortcuts') === null)
  } finally {
    await view.unmount()
  }
})

test('the footer reads the prototype key hints and the live catalog count', async () => {
  const { view } = await renderPalette()
  try {
    assert.equal(
      document.querySelector('[data-palette-foot]')?.textContent,
      '↑↓Move↵Open⌘↵View details>Actions2 actions · 1 service',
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
    assert.match(dialog()?.textContent ?? '', /This deletes github-server for good/)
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
    assert.match(document.querySelector('[data-palette-action-form]')?.textContent ?? '', /It needs nothing./)
    await act(async () => {
      document.querySelector('[data-palette-action-form]')!.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }))
    })
    await waitFor(() => assert.equal(writes.length, 1))
    assert.ok(document.querySelector('[role="alertdialog"]') === null)
    assert.deepEqual(writes[0].body, { action: 'gateway.reload', params: {} })
  } finally {
    await view.unmount()
  }
})

type Param = (typeof catalog)[number]['actions'][number]['params'][number]
const param = (name: string, ty: string, required = false): Param => ({ name, ty, required, description: name })
const service = (name: string, action: string, params: Param[] = [], destructive = false): typeof catalog => [{
  name, description: name, category: '', status: 'available', actions: [{ action, description: action, destructive, params, returns: 'object' }],
}]
const form = () => document.querySelector<HTMLFormElement>('[data-palette-action-form]')
const labelled = (label: string) => document.querySelector<HTMLElement>(`[data-palette="1"] [aria-label="${label}"]`)

async function openAction(id: string) {
  await type(input(), `> ${id.split(':')[2]}`)
  await waitFor(() => assert.ok(row(id)))
  await click(row(id))
  await waitFor(() => assert.ok(form()))
}
async function submit() {
  await act(async () => { form()!.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true })) })
}
/** Returns whether the browser would still perform the key's own action. */
async function key(target: Element | null, name: string, init: KeyboardEventInit = {}) {
  assert.ok(target)
  const event = new window.KeyboardEvent('keydown', { key: name, bubbles: true, cancelable: true, ...init })
  await act(async () => {
    (target as HTMLElement).focus()
    target.dispatchEvent(event)
  })
  return !event.defaultPrevented
}

test('keys act on the focused control, and only the search box drives the list', async () => {
  const { view, pushes } = await renderPalette({ services: service('gateway', 'gateway.test', [param('name', 'string')]) })
  try {
    for (const label of ['Test connection for github-server', 'Reload github-server']) {
      assert.equal(await key(labelled(label), 'Enter'), true, `${label} is pressed`)
    }
    assert.deepEqual(pushes, [], 'the highlighted row does not open')
    assert.equal(await key(input(), 'ArrowDown'), false, 'the search box still moves the highlight')

    await openAction('action:gateway:gateway.test')
    const field = document.querySelector('#param-name')
    for (const name of ['Enter', 'Home', 'End', 'ArrowUp', 'ArrowDown']) assert.equal(await key(field, name), true, name)
    assert.equal(await key(field, 'n', { ctrlKey: true }), true)
    assert.equal(await key(labelled('Back'), 'Enter'), true)
    assert.equal(await key(form()!.querySelector('button[type="submit"]'), 'Enter'), true)

    await click(labelled('Back'))
    await type(input(), 'add server')
    await waitFor(() => assert.ok(row('command:add-server')))
    assert.equal(await key(input(), 'Enter'), false)
    await waitFor(() => assert.ok(labelled('Command or web address')))
    assert.equal(document.activeElement === labelled('Command or web address'), true)
    assert.equal(await key(labelled('Resources'), 'Enter'), true)
    assert.equal(await key(labelled('Back'), 'Enter'), true)
    // The shortcut that toggles the palette keeps working from any field.
    await key(labelled('Server name'), 'k', { ctrlKey: true })
    await waitFor(() => assert.equal(palette() === null, true))
  } finally { await view.unmount() }
})

test('holding the palette shortcut toggles the palette once', async () => {
  const { view } = await renderPalette()
  try {
    const command = { metaKey: true }
    assert.equal(await key(input(), 'k', { ...command, repeat: true }), false, 'the browser does not get the repeats')
    assert.ok(input(), 'repeats of the press that opened the palette leave it open')
    await key(input(), 'k', command)
    await waitFor(() => assert.equal(input() === null, true))
    assert.equal(await key(document.body, 'k', { ...command, repeat: true }), false)
    assert.equal(input() === null, true, 'repeats of the press that closed the palette leave it closed')
    await key(document.body, 'k', command)
    await waitFor(() => assert.ok(input()))
  } finally { await view.unmount() }
})

test('a held Escape closes the confirmation and keeps the action form', async () => {
  const { view } = await renderPalette()
  const dialog = () => document.querySelector<HTMLElement>('[role="alertdialog"]')
  try {
    await openAction('action:gateway:gateway.remove')
    await type(document.querySelector('#param-name'), 'github-server')
    await submit()
    await waitFor(() => assert.ok(dialog()))
    await key(dialog()!.querySelector('input'), 'Escape')
    await waitFor(() => assert.equal(dialog() === null, true))
    for (let i = 0; i < 3; i++) await key(document.activeElement, 'Escape', { repeat: true })
    assert.equal(document.querySelector<HTMLInputElement>('#param-name')?.value, 'github-server')
    await key(document.activeElement, 'Escape')
    await waitFor(() => assert.equal(palette() === null, true))
  } finally { await view.unmount() }
})

test('the search box is a combobox that names the row Enter will run', async () => {
  const { view } = await renderPalette()
  const selected = () => document.querySelector('[data-palette="1"] [cmdk-item][aria-selected="true"]')
  const inStep = () => waitFor(() => {
    assert.ok(selected()?.id)
    assert.equal(input()?.getAttribute('aria-activedescendant'), selected()?.id)
  })
  try {
    assert.equal(input()?.getAttribute('role'), 'combobox')
    assert.equal(input()?.getAttribute('aria-expanded'), 'true')
    assert.equal(document.getElementById(input()!.getAttribute('aria-controls')!)?.getAttribute('role'), 'listbox')
    assert.equal(document.getElementById(input()!.getAttribute('aria-labelledby')!)?.textContent, 'Search command palette')
    await inStep()
    const first = selected()?.id
    await key(input(), 'ArrowDown')
    await inStep()
    assert.notEqual(selected()?.id, first)
    await type(input(), 'theme')
    await inStep()
    await type(input(), '> gateway')
    await inStep()
    assert.equal(selected()?.getAttribute('data-value'), 'action:gateway:gateway.remove')
    await key(input(), 'End')
    await inStep()
    await type(input(), 'nothing matches this')
    await waitFor(() => assert.ok(selected() === null))
    assert.equal(input()?.getAttribute('aria-activedescendant') ?? '', '')
  } finally { await view.unmount() }
})

test('blank optional fields are left out and typed fields are parsed', async () => {
  const services = service('gateway', 'gateway.mcp.disable', [param('name', 'string', true), param('cleanup', 'boolean'), param('clients', 'string[]'), param('spec', 'json')])
  const { view, writes } = await renderPalette({ services })
  try {
    await openAction('action:gateway:gateway.mcp.disable')
    await type(document.querySelector('#param-name'), 'envy')
    await submit()
    await waitFor(() => assert.equal(writes.length, 1))
    assert.deepEqual(writes[0].body, { action: 'gateway.mcp.disable', params: { name: 'envy' } })
  } finally { await view.unmount() }

  const second = await renderPalette({ services })
  try {
    await openAction('action:gateway:gateway.mcp.disable')
    await type(document.querySelector('#param-name'), 'envy')
    await type(document.querySelector('#param-cleanup'), 'false')
    await type(document.querySelector('#param-clients'), 'cursor, vscode')
    await type(document.querySelector('#param-spec'), '{"url":')
    await submit()
    assert.equal(second.writes.length, 0, 'malformed JSON is reported here')
    assert.match(form()?.querySelector('[role="alert"]')?.textContent ?? '', /spec.*JSON/)
    await type(document.querySelector('#param-spec'), '{"url":"https://x.example"}')
    await submit()
    await waitFor(() => assert.equal(second.writes.length, 1))
    assert.deepEqual(second.writes[0].body, { action: 'gateway.mcp.disable', params: { name: 'envy', cleanup: false, clients: ['cursor', 'vscode'], spec: { url: 'https://x.example' } } })
  } finally { await second.view.unmount() }
})

test('access actions go to the access service endpoint', async () => {
  const { view, writes } = await renderPalette({ services: service('access', 'access.whoami') })
  try {
    await openAction('action:access:access.whoami')
    assert.equal(document.querySelector('[data-palette-surface-hint]')?.textContent, 'Same as POST /v1/access/admin')
    await submit()
    await waitFor(() => assert.equal(writes.length, 1))
    assert.equal(writes[0].url, '/v1/access/admin')
  } finally { await view.unmount() }
})

test('an action that answers with data shows it, and one that answers with nothing closes', async () => {
  const { view } = await renderPalette({ services: service('snippets', 'snippets.list'), respond: () => Response.json({ snippets: [{ name: 'pulse' }] }) })
  try {
    await openAction('action:snippets:snippets.list')
    await submit()
    const result = () => document.querySelector<HTMLElement>('[data-palette-result]')
    await waitFor(() => assert.ok(result()))
    assert.match(result()?.textContent ?? '', /"name": "pulse"/)
    assert.equal(result()?.contains(document.activeElement), true, 'focus moves to the result')
    await click(labelled('Back'))
    await waitFor(() => assert.ok(input()))
    assert.ok(result() === null)
  } finally { await view.unmount() }

  for (const empty of [{}, null]) {
    const quiet = await renderPalette({ services: service('snippets', 'snippets.list'), respond: () => Response.json(empty) })
    try {
      await openAction('action:snippets:snippets.list')
      await submit()
      await waitFor(() => assert.equal(palette() === null, true))
    } finally { await quiet.view.unmount() }
  }
})

test('a confirmed destructive action shows its answer once the confirmation closes', async () => {
  const { view } = await renderPalette({ respond: () => Response.json({ removed: 'github-server' }) })
  try {
    await openAction('action:gateway:gateway.remove')
    await type(document.querySelector('#param-name'), 'github-server')
    await submit()
    const dialog = () => document.querySelector<HTMLElement>('[role="alertdialog"]')
    await waitFor(() => assert.ok(dialog()))
    await type(dialog()!.querySelector('input'), 'github-server')
    await click([...dialog()!.querySelectorAll('button')].find((button) => button.textContent === 'Remove server') ?? null)
    await waitFor(() => assert.match(document.querySelector('[data-palette-result]')?.textContent ?? '', /"removed"/))
    assert.ok(dialog() === null)
    assert.equal(document.activeElement?.getAttribute('aria-label'), 'Result of gateway.remove')
  } finally { await view.unmount() }
})

test('closing the palette mid-add keeps the notice but does not navigate or disturb a new session', async () => {
  let finish: (response: Response) => void = () => {}
  const { toast } = await import('sonner')
  const originals = { success: toast.success, info: toast.info, error: toast.error }
  const notices: string[] = []
  toast.success = (message) => { notices.push(String(message)); return 'toast' }
  toast.info = (message) => { notices.push(String(message)); return 'toast' }
  toast.error = (message, options) => { notices.push(`${message}: ${options?.description}`); return 'toast' }
  const added = { config: { name: 'slow', url: 'https://slow.example/mcp', args: [] }, runtime: { name: 'slow', connected: true, tool_count: 0, resource_count: 0, prompt_count: 0 } }
  const { view, pushes, writes } = await renderPalette({
    respond: (body) => body.action === 'gateway.add'
      ? new Promise<Response>((resolve) => { finish = resolve })
      : Response.json(/discovered_/.test(body.action) ? [] : added),
  })
  try {
    await type(input(), 'add server')
    await waitFor(() => assert.ok(row('command:add-server')))
    await click(row('command:add-server'))
    await waitFor(() => assert.ok(labelled('Command or web address')))
    await type(labelled('Command or web address') as HTMLInputElement, 'https://slow.example/mcp')
    await click([...document.querySelectorAll('[data-palette="1"] button')].find((button) => /Add & check/.test(button.textContent ?? '')) ?? null)
    await waitFor(() => assert.ok(writes.some((write) => (write.body as { action: string }).action === 'gateway.add')))
    await key(labelled('Command or web address'), 'Enter')
    assert.equal(writes.filter((write) => (write.body as { action: string }).action === 'gateway.add').length, 1, 'one add at a time')
    await key(labelled('Command or web address'), 'Escape')
    await waitFor(() => assert.equal(palette() === null, true))
    assert.match(notices.join(), /still being added/)

    await act(async () => { window.dispatchEvent(new window.Event('labby:open-command-palette')) })
    await waitFor(() => assert.ok(input()))
    await act(async () => { finish(Response.json(added)) })
    await waitFor(() => assert.match(notices.join(), /slow added/))
    assert.deepEqual(pushes, [])
    assert.ok(palette(), 'the reopened palette stays open')
  } finally {
    Object.assign(toast, originals)
    await view.unmount()
  }
})

test('leaving a running action says what happens to it, and a new action is unaffected', async () => {
  const { toast } = await import('sonner')
  const originals = { success: toast.success, info: toast.info, error: toast.error }
  const notices: string[] = []
  toast.success = toast.info = toast.error = (message) => { notices.push(String(message)); return 'toast' }
  const pending: Array<(response: Response) => void> = []
  const signals: Array<AbortSignal | null | undefined> = []
  const { view } = await renderPalette({
    services: service('snippets', 'snippets.list'),
    respond: (_body, init) => new Promise<Response>((resolve, reject) => {
      pending.push(resolve)
      signals.push(init.signal)
      init.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
    }),
  })
  const run = () => form()?.querySelector<HTMLButtonElement>('button[type="submit"]')
  try {
    await openAction('action:snippets:snippets.list')
    await submit()
    await waitFor(() => assert.equal(pending.length, 1))
    await key(run() ?? null, 'Escape')
    await act(async () => { window.dispatchEvent(new window.Event('labby:open-command-palette')) })
    await waitFor(() => assert.ok(input()))
    await openAction('action:snippets:snippets.list')
    await submit()
    await waitFor(() => assert.equal(pending.length, 2))
    assert.deepEqual(notices.splice(0), ['The action may still finish.'])
    assert.equal(run()?.disabled, true, 'the first action ending does not release the second')
    await act(async () => { pending[1](Response.json(['pulse'])) })
    await waitFor(() => assert.match(document.querySelector('[data-palette-result]')?.textContent ?? '', /pulse/))

    await click(labelled('Back'))
    await openAction('action:snippets:snippets.list')
    await submit()
    await waitFor(() => assert.equal(pending.length, 3))
    await click(labelled('Back'))
    assert.deepEqual(notices.splice(0), ['The action is still running.'])
    assert.equal(signals[2]?.aborted, false, 'Back does not cancel the request')
    await openAction('action:snippets:snippets.list')
    assert.equal(run()?.disabled, false)
    await act(async () => { pending[2](Response.json(['late'])) })
    await waitFor(() => assert.deepEqual(notices, ['snippets snippets.list']))
    assert.ok(form(), 'the late answer does not replace the form in use')
  } finally {
    Object.assign(toast, originals)
    await view.unmount()
  }
})

test('the inspect shortcut works from a server row button too', async () => {
  const { view, pushes } = await renderPalette()
  try {
    assert.equal(await key(labelled('Reload github-server'), 'Enter', { ctrlKey: true }), false)
    assert.deepEqual(pushes, ['/?server=gw%2Fhttp'])
  } finally { await view.unmount() }
})

test('neither the inspect shortcut nor Escape acts while an input method composes the search', async () => {
  const { view, pushes } = await renderPalette()
  const composing = [{ isComposing: true, keyCode: 229 }, { isComposing: true }, { keyCode: 229 }]
  try {
    for (const init of composing) for (const modifier of [{ metaKey: true }, { ctrlKey: true }]) await key(input(), 'Enter', { ...init, ...modifier })
    assert.deepEqual(pushes, [])
    for (const init of composing) await key(input(), 'Escape', init)
    assert.ok(input(), 'the palette stays open')
    await key(input(), 'Escape')
    await waitFor(() => assert.equal(palette() === null, true))
  } finally { await view.unmount() }
})

test('a page change during an action says that the action may still finish', async () => {
  const { toast } = await import('sonner')
  const info = toast.info
  const notices: string[] = []
  toast.info = (message) => { notices.push(String(message)); return 'toast' }
  const { view, writes, navigate } = await renderPalette({
    services: service('snippets', 'snippets.list'),
    respond: (_body, init) => new Promise<Response>((_resolve, reject) => {
      init.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')))
    }),
  })
  try {
    await openAction('action:snippets:snippets.list')
    await submit()
    await waitFor(() => assert.equal(writes.length, 1))
    await navigate('/snippets')
    await waitFor(() => assert.equal(palette() === null, true))
    assert.deepEqual(notices, ['The action may still finish.'])
  } finally {
    toast.info = info
    await view.unmount()
  }
})

test('a value over the length limit is reported and never sent cut', async () => {
  const { view, writes } = await renderPalette({ services: service('stash', 'stash.save_text', [param('content', 'string', true)]) })
  try {
    await openAction('action:stash:stash.save_text')
    const field = document.querySelector<HTMLInputElement>('#param-content')
    assert.equal(field?.hasAttribute('maxlength'), false, 'the browser does not cut a pasted value')
    await type(field, 'x'.repeat(2001))
    await submit()
    assert.equal(writes.length, 0)
    assert.match(form()?.querySelector('[role="alert"]')?.textContent ?? '', /content.*2000 characters.*2001/)
    await type(field, 'x'.repeat(2000))
    await submit()
    await waitFor(() => assert.equal(writes.length, 1))
  } finally { await view.unmount() }
})

test('a server keeps its buttons off until its own operation ends', async () => {
  const other: Gateway = { ...gateway, id: 'gw/other', name: 'other-server' }
  const finish = new Map<string, () => void>()
  const { view } = await renderPalette({
    servers: [gateway, other],
    respond: (body) => new Promise<Response>((resolve) => {
      finish.set(String(body.params.name ?? body.params.id), () => resolve(Response.json({ kind: 'internal', message: 'no' }, { status: 500 })))
    }),
  })
  const button = (name: string) => labelled(`Test connection for ${name}`) as HTMLButtonElement
  try {
    await click(button('github-server'))
    await click(button('other-server'))
    await waitFor(() => assert.equal(finish.size, 2))
    await act(async () => { [...finish.values()][1]() })
    await waitFor(() => assert.equal(button('other-server').disabled, false))
    assert.equal(button('github-server').disabled, true)
    await act(async () => { [...finish.values()][0]() })
    await waitFor(() => assert.equal(button('github-server').disabled, false))
  } finally { await view.unmount() }
})

test('clearing the search returns to the search box', async () => {
  const { view } = await renderPalette()
  try {
    await type(input(), 'theme')
    labelled('Clear search')?.focus()
    await click(labelled('Clear search'))
    assert.equal(input()?.value, '')
    assert.equal(document.activeElement === input(), true)
  } finally { await view.unmount() }
})

test('a long result is cut on screen only, Copy takes all of it, and Done closes', async () => {
  const { toast } = await import('sonner')
  const originalError = toast.error
  const notices: string[] = []
  toast.error = (message) => { notices.push(String(message)); return 'toast' }
  const clipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard')
  const copies: string[] = []
  let refuse = true
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async (text: string) => { if (refuse) throw new Error('denied'); copies.push(text) } } })
  const long = `${'x'.repeat(100_000)}<b>end</b>`
  const { view } = await renderPalette({ services: service('snippets', 'snippets.list'), respond: () => Response.json(long) })
  const button = (label: string) => [...document.querySelectorAll('[data-palette-result] button')].find((candidate) => candidate.textContent === label) ?? null
  try {
    await openAction('action:snippets:snippets.list')
    await submit()
    await waitFor(() => assert.ok(button('Copy')))
    assert.equal(document.querySelector('[data-palette-result] pre')?.textContent?.length, 100_000)
    assert.match(document.querySelector('[data-palette-result] [role="status"]')?.textContent ?? '', /cut here/)
    await click(button('Copy'))
    await waitFor(() => assert.deepEqual(notices, ['Could not copy the result']))
    refuse = false
    await click(button('Copy'))
    await waitFor(() => assert.ok(button('Copied')))
    assert.equal(copies.length === 1 && copies[0] === long, true)
    await click(button('Done'))
    await waitFor(() => assert.equal(palette() === null, true))
  } finally {
    toast.error = originalError
    if (clipboard) Object.defineProperty(navigator, 'clipboard', clipboard)
    else Reflect.deleteProperty(navigator, 'clipboard')
    await view.unmount()
  }
})

test('a failed request keeps its form open for another try, and after Back only shows its notice', async () => {
  const { toast } = await import('sonner')
  const originals = { info: toast.info, error: toast.error }
  const notices: string[] = []
  toast.info = toast.error = (message) => { notices.push(String(message)); return 'toast' }
  const failure = () => Response.json({ kind: 'internal', message: 'no' }, { status: 500 })
  let finish: (response: Response) => void = () => {}
  let hold = false
  const { view, writes } = await renderPalette({
    services: service('snippets', 'snippets.list', [param('q', 'string')]),
    respond: () => hold ? new Promise<Response>((resolve) => { finish = resolve }) : failure(),
  })
  const addButton = () => [...document.querySelectorAll<HTMLButtonElement>('[data-palette="1"] button')].find((candidate) => /Add & check/.test(candidate.textContent ?? ''))
  try {
    await openAction('action:snippets:snippets.list')
    await type(document.querySelector('#param-q'), 'kept')
    await submit()
    await waitFor(() => assert.deepEqual(notices.splice(0), ['snippets snippets.list failed']))
    assert.equal(document.querySelector<HTMLInputElement>('#param-q')?.value, 'kept')
    hold = true
    await submit()
    await waitFor(() => assert.equal(writes.length, 2))
    await submit()
    assert.equal(writes.length, 2, 'one run at a time')
    await click(labelled('Back'))
    await act(async () => { finish(failure()) })
    await waitFor(() => assert.deepEqual(notices.splice(0), ['The action is still running.', 'snippets snippets.list failed']))
    assert.ok(input(), 'the list stays open')
    assert.ok(form() === null)

    hold = false
    await type(input(), 'add server')
    await waitFor(() => assert.ok(row('command:add-server')))
    await click(row('command:add-server'))
    await waitFor(() => assert.ok(labelled('Command or web address')))
    await type(labelled('Command or web address') as HTMLInputElement, 'https://slow.example/mcp')
    await click(addButton() ?? null)
    await waitFor(() => assert.deepEqual(notices, ['Could not add server']))
    assert.equal(addButton()?.disabled, false)
  } finally {
    Object.assign(toast, originals)
    await view.unmount()
  }
})

test('keyboard shortcuts returns focus to the original command palette opener', async () => {
  const { view, writes, pushes, blockedMethods } = await renderPalette({ withShell: true, focusFixture: true, services: [], servers: [gateway] })
  try {
    await type(input(), 'shortcuts')
    await waitFor(() => assert.ok(row('command:shortcuts')))
    await click(row('command:shortcuts'))
    await waitFor(() => assert.equal(palette() === null, true))
    await waitFor(() => assert.ok(document.querySelector('[role="dialog"]')))
    await act(async () => {
      document.activeElement?.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    })
    await waitFor(() => assert.equal(document.querySelector('[role="dialog"]') === null, true))
    await waitFor(() => assert.equal(document.activeElement === document.querySelector('[data-focus-opener]'), true))
    const direct = document.querySelector<HTMLElement>('[data-direct-shortcuts]')!
    await act(async () => { direct.focus(); direct.click() })
    await waitFor(() => assert.ok(document.querySelector('[role="dialog"]')))
    await act(async () => {
      document.activeElement?.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
    })
    await waitFor(() => assert.equal(document.querySelector('[role="dialog"]') === null, true))
    await waitFor(() => assert.equal(document.activeElement === direct, true))
    assert.deepEqual(writes, [])
    assert.deepEqual(pushes, [])
    assert.ok(blockedMethods.every(method => method === "GET"))
  } finally { await view.unmount() }
})
