import test from 'node:test'
import assert from 'node:assert/strict'
import { installTestDom } from '../../lib/testing/dom-install.ts'

process.env.NEXT_PUBLIC_PROTECTED_MCP_HOST = 'mcp.example.test'

test('detail advice for a server whose command is missing does not come from its name', async () => {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
  const React = await import('react')
  const { act } = React
  const { SWRConfig } = await import('swr')
  const { AppRouterContext } = await import('next/dist/shared/lib/app-router-context.shared-runtime')
  const { SearchParamsContext } = await import('next/dist/shared/lib/hooks-client-context.shared-runtime')
  const { SidebarProvider } = await import('../ui/sidebar')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { ServerDetailPage } = await import('../orbit/pages/gateway/server-detail-page')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store')
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  const name = 'srv-403'
  const failure = `sandboxed stdio executable ${name} was not found on PATH`
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_input, init) => {
    const { action } = JSON.parse(String(init?.body ?? '{}'))
    let result: unknown = []
    if (action === 'gateway.server.get') {
      result = { id: name, name, source: 'custom_gateway', configured: true, enabled: true, connected: false, last_error: failure, warnings: [{ code: 'connection_error', message: failure }] }
    } else if (action === 'gateway.get') {
      result = {
        config: { name, display_name: 'Files', command: name, args: [], proxy_resources: true, proxy_prompts: true, proxy_apps: true },
        runtime: { name, connected: false, last_error: failure, tool_count: 0, resource_count: 0, prompt_count: 0 },
      }
    } else if (action === 'gateway.usage.metrics') {
      result = { window_total_calls: 0, total_calls: 0, error_calls: 0, avg_elapsed_ms: 0, p50_elapsed_ms: 0, p95_elapsed_ms: 0, p99_elapsed_ms: 0, distinct_tools: 0, distinct_actors: 0, peak_per_min: 0, top_tools: [], least_tools: [], top_actors: [], slowest_tools: [], errors: [], upstreams: [], hourly: [], timeseries: [], facets: { tools: [], actors: [], upstreams: [], outcomes: [] } }
    } else if (action === 'gateway.usage.calls') result = { calls: [], total: 0 }
    return new Response(JSON.stringify(result), { status: 200, headers: { 'Content-Type': 'application/json' } })
  }) as typeof fetch
  const router = { bfcacheId: 'test-entry', back() {}, forward() {}, refresh() {}, hmrRefresh() {}, push() {}, prefetch() {}, replace() {} }
  const view = await renderClient(React.createElement(SWRConfig,
    { value: { provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false } },
    React.createElement(AppRouterContext.Provider, { value: router },
      React.createElement(SearchParamsContext.Provider, { value: new URLSearchParams(`id=${name}`) },
        React.createElement(SidebarProvider, null, React.createElement(ServerDetailPage, { gatewayId: name }))))))
  try {
    const text = () => view.container.textContent ?? ''
    for (let attempt = 0; attempt < 150 && !text().includes('Technical diagnostics'); attempt++) {
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
    }
    assert.match(text(), /Disconnected · The server needs attention/)
    assert.doesNotMatch(text(), /access was denied/)
    assert.ok(text().includes(failure), 'diagnostics keep the full message')
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})
