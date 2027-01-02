import test from 'node:test'
import assert from 'node:assert/strict'
import { installTestDom } from '../../lib/testing/dom-install.ts'

process.env.NEXT_PUBLIC_PROTECTED_MCP_HOST = 'mcp.example.test'

test('detail page falls back to Overview when the last warning clears, and dates and ages are exact', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
  const React = await import('react')
  const { act } = React
  const { SWRConfig, useSWRConfig } = await import('swr')
  const { AppRouterContext } = await import('next/dist/shared/lib/app-router-context.shared-runtime')
  const { SearchParamsContext } = await import('next/dist/shared/lib/hooks-client-context.shared-runtime')
  const { SidebarProvider } = await import('../ui/sidebar')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { ServerDetailPage } = await import('../orbit/pages/gateway/server-detail-page')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store')
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  const name = 'files'
  let promptsFail = true
  let refresh: (() => Promise<unknown>) | undefined
  function RevalidationControl() {
    const { mutate } = useSWRConfig()
    refresh = () => mutate(`/gateways/${name}`)
    return null
  }
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_input, init) => {
    const { action } = JSON.parse(String(init?.body ?? '{}'))
    let result: unknown = []
    if (action === 'gateway.server.get') {
      result = { id: name, name, source: 'custom_gateway', configured: true, enabled: true, connected: true }
    } else if (action === 'gateway.get') {
      result = {
        config: { name, display_name: 'Files', command: name, args: [], proxy_resources: true, proxy_prompts: true, proxy_apps: true },
        runtime: { name, connected: true, tool_count: 0, resource_count: 0, prompt_count: 0 },
      }
    } else if (action === 'gateway.mcp.list') {
      result = [{ name, enabled: true, connected: true, likely_stale_count: 0, age_seconds: 0, reconciled_at: '2026-12-25T17:05:00Z' }]
    } else if (action === 'gateway.discovered_prompts' && promptsFail) {
      return new Response(JSON.stringify({ message: 'no answer' }), { status: 503 })
    } else if (action === 'gateway.usage.metrics') {
      result = { window_total_calls: 0, total_calls: 0, error_calls: 0, avg_elapsed_ms: 0, p50_elapsed_ms: 0, p95_elapsed_ms: 0, p99_elapsed_ms: 0, distinct_tools: 0, distinct_actors: 0, peak_per_min: 0, top_tools: [], least_tools: [], top_actors: [], slowest_tools: [], errors: [], upstreams: [], hourly: [], timeseries: [], facets: { tools: [], actors: [], upstreams: [], outcomes: [] } }
    } else if (action === 'gateway.usage.calls') result = { calls: [], total: 0 }
    return new Response(JSON.stringify(result), { status: 200, headers: { 'Content-Type': 'application/json' } })
  }) as typeof fetch
  const router = { bfcacheId: 'test-entry', back() {}, forward() {}, refresh() {}, hmrRefresh() {}, push() {}, prefetch() {}, replace() {} }
  const view = await renderClient(React.createElement(SWRConfig,
    { value: { provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false } },
    React.createElement(React.Fragment, null, React.createElement(RevalidationControl), React.createElement(AppRouterContext.Provider, { value: router },
      React.createElement(SearchParamsContext.Provider, { value: new URLSearchParams(`id=${name}`) },
        React.createElement(SidebarProvider, null, React.createElement(ServerDetailPage, { gatewayId: name })))))))
  try {
    const tab = (label: string) => [...view.container.querySelectorAll<HTMLElement>('[role="tab"]')].find((item) => item.textContent?.startsWith(label))
    const wait = async (done: () => boolean, what: string) => {
      for (let attempt = 0; attempt < 150 && !done(); attempt++) {
        await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
      }
      assert.ok(done(), what)
    }
    const open = async (label: string) => act(async () => { tab(label)!.dispatchEvent(new window.MouseEvent('mousedown', { bubbles: true, button: 0 }) as unknown as Event) })
    const panel = () => view.container.querySelector('[role="tabpanel"][data-state="active"]')?.textContent ?? ''

    await wait(() => Boolean(tab('Process')), 'the page loads')
    await open('Process')
    assert.match(panel(), /Process age0s/)
    assert.match(panel(), /Dec 25, 2026, 5:05\sPM UTC/)

    await open('Warnings')
    assert.match(panel(), /Prompts of files could not be read/)
    promptsFail = false
    await act(async () => { await refresh?.() })
    await wait(() => !tab('Warnings'), 'the warning clears')
    assert.equal(tab('Overview')?.getAttribute('aria-selected'), 'true')
    assert.match(panel(), /Calls · 24 h/)
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})
