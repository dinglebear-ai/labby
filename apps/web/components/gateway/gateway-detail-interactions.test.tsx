import test from 'node:test'
import assert from 'node:assert/strict'
import { installTestDom } from '../../lib/testing/dom-install.ts'

process.env.NEXT_PUBLIC_PROTECTED_MCP_HOST = 'mcp.example.test'

for (const routeFails of [false, true]) {
  test(`renamed detail ${routeFails ? 'preserves identity and private OAuth on atomic route failure' : 'navigates only after the route commits'}`, async () => {
    const window = installTestDom()
    Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
    for (const key of ['NodeFilter', 'HTMLInputElement', 'InputEvent'] as const) {
      Object.defineProperty(globalThis, key, { configurable: true, value: window[key] })
    }
    const React = await import('react')
    const { act } = React
    const { SWRConfig } = await import('swr')
    const { AppRouterContext } = await import('next/dist/shared/lib/app-router-context.shared-runtime')
    const { SearchParamsContext } = await import('next/dist/shared/lib/hooks-client-context.shared-runtime')
    const { SidebarProvider } = await import('../ui/sidebar')
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const { ServerDetailPage: GatewayDetailContent } = await import('../orbit/pages/gateway/server-detail-page')
    const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store')
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    const requests: Array<{ action: string; params: Record<string, unknown> }> = []
    const navigations: string[] = []
    let currentId = 'old-id'
    const originalOAuth = { client_id: 'synthetic-private-client', scopes: ['synthetic.read'] }
    let privateOAuth: typeof originalOAuth | null = originalOAuth
    const backendView = () => ({
      config: { name: currentId, oauth_enabled: Boolean(privateOAuth), display_name: 'Original label', url: 'https://example.test/mcp', args: [], proxy_resources: true, proxy_prompts: true, proxy_apps: true },
      runtime: { name: currentId, connected: true, tool_count: 0, resource_count: 0, prompt_count: 0 },
    })
    const originalFetch = globalThis.fetch
    globalThis.fetch = (async (_input, init) => {
      const request = JSON.parse(String(init?.body ?? '{}'))
      requests.push(request)
      const { action, params } = request
      let result: unknown = []
      if (action === 'gateway.server.get') {
        if (params.id !== currentId) return new Response(JSON.stringify({ message: 'not found' }), { status: 404 })
        result = { id: currentId, name: currentId, source: 'custom_gateway', configured: true, enabled: true }
      } else if (action === 'gateway.get') result = backendView()
      else if (action === 'gateway.update') {
        assert.equal(params.name, currentId, 'writes must address the ID currently accepted by the backend')
        assert.equal(params.protected_route.operation, 'upsert')
        assert.equal(params.protected_route.route.upstream, 'new-id')
        assert.equal(params.patch.oauth, null)
        assert.deepEqual(navigations, [], 'navigation must wait for the atomic save')
        if (routeFails) return new Response(JSON.stringify({ message: 'Route write failed' }), { status: 503 })
        currentId = params.patch.name
        privateOAuth = null
        result = backendView()
      } else if (action === 'gateway.usage.metrics') {
        result = { window_total_calls: 0, total_calls: 0, error_calls: 0,
          avg_elapsed_ms: 0, p50_elapsed_ms: 0, p95_elapsed_ms: 0, p99_elapsed_ms: 0,
          distinct_tools: 0, distinct_actors: 0, peak_per_min: 0,
          top_tools: [], least_tools: [], top_actors: [], slowest_tools: [], errors: [],
          upstreams: [], hourly: [], timeseries: [],
          facets: { tools: [], actors: [], upstreams: [], outcomes: [] } }
      } else if (action === 'gateway.usage.calls') {
        result = { calls: [], total: 0 }
      }
      return new Response(JSON.stringify(result), { status: 200, headers: { 'Content-Type': 'application/json' } })
    }) as typeof fetch
    const router = { bfcacheId: 'test-entry', back() {}, forward() {}, refresh() {}, hmrRefresh() {}, push() {}, prefetch() {}, replace(href: string) { navigations.push(href) } }
    const view = await renderClient(React.createElement(SWRConfig,
      { value: { provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false } },
      React.createElement(AppRouterContext.Provider, { value: router },
        React.createElement(SearchParamsContext.Provider, { value: new URLSearchParams('id=old-id&tab=settings') },
          React.createElement(SidebarProvider, null, React.createElement(GatewayDetailContent, { gatewayId: 'old-id' }))))))
    const wait = async (assertion: () => void) => {
      let last: unknown
      for (let attempt = 0; attempt < 150; attempt++) {
        try { assertion(); return } catch (error) { last = error }
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)) })
      }
      throw last
    }
    const setInput = async (selector: string, value: string) => {
      const input = document.querySelector(selector)
      assert.ok(input)
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(input, value)
        input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
      })
    }
    try {
      await wait(() => assert.ok(document.querySelector('[aria-label="Edit server"]')))
      await act(async () => (document.querySelector('[aria-label="Edit server"]') as HTMLElement).click())
      await wait(() => assert.ok(document.querySelector('#name')))
      const auth = [...document.querySelectorAll<HTMLElement>('[role="combobox"]')].find(item => item.textContent?.includes('Sign in'))!
      await act(async () => auth.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event))
      const noAuth = [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(item => item.textContent?.trim() === 'No sign-in')!
      await act(async () => {
        noAuth.dispatchEvent(new window.PointerEvent('pointerup', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event)
        noAuth.click()
      })
      await setInput('#name', 'new-id')
      await setInput('#protected-public-path', '/named/mcp')
      const save = [...document.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Save changes')
      assert.ok(save)
      await act(async () => save.click())
      if (routeFails) {
        await wait(() => assert.match(document.body.textContent ?? '', /Route write failed/))
        assert.equal(requests.filter(row => row.action === 'gateway.update').length, 1)
        assert.deepEqual(privateOAuth, originalOAuth)
        assert.deepEqual(navigations, [])
        assert.equal(currentId, 'old-id')
      } else {
        await wait(() => assert.equal(navigations.length, 1))
        const url = new URL(navigations[0], 'https://console.example')
        assert.equal(url.pathname, '/gateway/')
        assert.equal(url.searchParams.get('id'), 'new-id')
        assert.equal(url.searchParams.get('tab'), 'settings')
        assert.equal(currentId, 'new-id')
      }
      assert.equal(requests.some(row => row.action === 'gateway.protected_route.add'), false)
      assert.doesNotMatch(view.container.textContent ?? '', /The server could not be loaded/)
    } finally {
      await view.unmount()
      globalThis.fetch = originalFetch
    }
  })
}
