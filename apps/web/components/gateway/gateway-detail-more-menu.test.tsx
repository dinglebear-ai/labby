import test, { after, afterEach, before, beforeEach } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'

process.env.NEXT_PUBLIC_PROTECTED_MCP_HOST = 'mcp.example.test'

// Radix resolves its DOM shims at module load, so the window comes first.
const testWindow = installTestDom()
for (const key of ['NodeFilter', 'HTMLInputElement', 'CSS'] as const) {
  Object.defineProperty(globalThis, key, { configurable: true, value: testWindow[key] })
}
Object.defineProperty(globalThis, 'self', { configurable: true, value: testWindow })

const originalFetch = globalThis.fetch
const name = 'files & more'
const ITEMS = ['View in Logs', 'Generate skill', 'Server settings', 'Copy settings for your app']
let pushed: string[] = []
let copied: string[] = []
let view: { container: HTMLElement; unmount: () => Promise<void> }

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)) })
const trigger = () => document.querySelector<HTMLElement>('[aria-label="More server actions"]')!
const item = (text: string) => [...document.querySelectorAll<HTMLElement>('button,[role="menuitem"]')].find((node) => node.textContent?.trim() === text)
const shown = () => ITEMS.filter((text) => item(text))
const activeTab = () => view.container.querySelector('[role="tab"][aria-selected="true"]')?.textContent ?? ''

/** A mouse click as a browser sends it: pointer down, then click. */
async function click(target: HTMLElement) {
  await act(async () => {
    target.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, pointerType: 'mouse' }))
    target.dispatchEvent(new window.PointerEvent('pointerup', { bubbles: true, cancelable: true, button: 0, pointerType: 'mouse' }))
    target.click()
  })
  await settle()
}

/** Presses a key and says whether the page took it, so the shell leaves it alone. */
async function key(value: string) {
  let taken = false
  await act(async () => {
    taken = !document.activeElement?.dispatchEvent(new window.KeyboardEvent('keydown', { key: value, bubbles: true, cancelable: true }))
  })
  await settle()
  return taken
}

async function openMenu() {
  trigger().focus()
  await click(trigger())
  assert.deepEqual(shown(), ITEMS)
  assert.equal(trigger().getAttribute('aria-expanded'), 'true')
}

function assertClosed() {
  assert.deepEqual(shown(), [])
  assert.equal(trigger().getAttribute('aria-expanded'), 'false')
}

before(async () => {
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store')
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  Object.defineProperty(globalThis.navigator, 'clipboard', { configurable: true, value: { writeText: async (text: string) => { copied.push(text) } } })
  globalThis.fetch = (async (_input, init) => {
    const { action } = JSON.parse(String(init?.body ?? '{}'))
    let result: unknown = []
    if (action === 'gateway.server.get') {
      result = { id: name, name, source: 'custom_gateway', configured: true, enabled: true, connected: true }
    } else if (action === 'gateway.get') {
      result = {
        config: { name, display_name: 'Files', command: 'files', args: [], proxy_resources: true, proxy_prompts: true, proxy_apps: true },
        runtime: { name, connected: true, tool_count: 0, resource_count: 0, prompt_count: 0 },
      }
    } else if (action === 'gateway.mcp.list') {
      result = [{ name, enabled: true, connected: true, likely_stale_count: 0 }]
    } else if (action === 'gateway.usage.metrics') {
      result = { window_total_calls: 0, total_calls: 0, error_calls: 0, avg_elapsed_ms: 0, p50_elapsed_ms: 0, p95_elapsed_ms: 0, p99_elapsed_ms: 0, distinct_tools: 0, distinct_actors: 0, peak_per_min: 0, top_tools: [], least_tools: [], top_actors: [], slowest_tools: [], errors: [], upstreams: [], hourly: [], timeseries: [], facets: { tools: [], actors: [], upstreams: [], outcomes: [] } }
    } else if (action === 'gateway.usage.calls') result = { calls: [], total: 0 }
    return new Response(JSON.stringify(result), { status: 200, headers: { 'Content-Type': 'application/json' } })
  }) as typeof fetch
})

after(() => { globalThis.fetch = originalFetch })

beforeEach(async () => {
  pushed = []
  copied = []
  document.body.replaceChildren()
  const { SWRConfig } = await import('swr')
  const { AppRouterContext } = await import('next/dist/shared/lib/app-router-context.shared-runtime')
  const { SearchParamsContext } = await import('next/dist/shared/lib/hooks-client-context.shared-runtime')
  const { SidebarProvider } = await import('../ui/sidebar')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { ServerDetailPage } = await import('../orbit/pages/gateway/server-detail-page')
  const router = { bfcacheId: 'test-entry', back() {}, forward() {}, refresh() {}, hmrRefresh() {}, push(href: string) { pushed.push(href) }, prefetch() {}, replace() {} }
  view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <AppRouterContext.Provider value={router}>
        <SearchParamsContext.Provider value={new URLSearchParams({ id: name })}>
          <SidebarProvider><ServerDetailPage gatewayId={name} /></SidebarProvider>
        </SearchParamsContext.Provider>
      </AppRouterContext.Provider>
    </SWRConfig>,
  )
  for (let attempt = 0; attempt < 50 && !trigger(); attempt++) await settle()
  assert.ok(trigger(), 'the page loads')
})

afterEach(async () => { await view.unmount() })

test('Escape closes the More menu and puts focus back on its button', async () => {
  for (let round = 0; round < 2; round++) {
    await openMenu()
    assert.equal(await key('Escape'), true, 'the shell must not also act on that Escape')
    assertClosed()
    assert.equal(document.activeElement === trigger(), true)
  }
})

test('a click outside the More menu closes it', async () => {
  await openMenu()
  await click(view.container.querySelector<HTMLElement>('h1')!)
  assertClosed()
})

test('the More menu is worked from the keyboard', async () => {
  trigger().focus()
  await key('ArrowDown')
  assert.deepEqual(shown(), ITEMS)
  assert.equal(document.activeElement?.textContent?.trim(), 'View in Logs')
  await key('End')
  assert.equal(document.activeElement?.textContent?.trim(), 'Copy settings for your app')
  await key('ArrowUp')
  await key('Enter')
  assertClosed()
  assert.match(activeTab(), /^Settings/)
})

test('each More item is announced by the words it shows', async () => {
  await openMenu()
  for (const text of ITEMS) assert.ok((item(text)!.getAttribute('aria-label') ?? text).includes(text), text)
})

test('each More action still does its job and closes the menu', async () => {
  await openMenu()
  await click(item('View in Logs')!)
  assertClosed()
  assert.match(activeTab(), /^Logs/)

  await openMenu()
  await click(item('Generate skill')!)
  assertClosed()
  assert.deepEqual(pushed, ['/create?gateway=files%20%26%20more&intent=generate-skill'])

  await openMenu()
  await click(item('Copy settings for your app')!)
  assertClosed()
  assert.equal(copied.length, 1)
  assert.ok(JSON.parse(copied[0]))
})
