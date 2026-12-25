import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const gatewayRow = {
  id: 'deadhttp', name: 'deadhttp', transport: 'http', enabled: true, source: 'config',
  config: { url: 'http://127.0.0.1:9/mcp' }, warnings: [],
  status: { connected: true, healthy: true, discovered_tool_count: 1, exposed_tool_count: 1, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0 },
  discovery: { tools: [], resources: [], prompts: [] },
}

const mounted: Array<() => Promise<void>> = []
test.afterEach(async () => { for (const close of mounted.splice(0)) await close() })

/** Mount one element with its own SWR cache and a gateway API that answers through `respond`. */
async function mount(element: () => Promise<React.ReactElement>, respond: (action: string, url: string) => unknown) {
  const [{ SWRConfig }, { renderClient }, { ShellRoute }, { __setBrowserSessionStateForTests }] = await Promise.all([
    import('swr'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
    import('@/lib/auth/session-store.ts'),
  ])
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: true })
  const previousFetch = globalThis.fetch
  const actions: string[] = []
  globalThis.fetch = async (input, init) => {
    const action = init?.body ? String(JSON.parse(String(init.body)).action) : 'GET'
    actions.push(action)
    const body = respond(action, String(input))
    return body === undefined
      ? new Response(JSON.stringify({ kind: 'internal_error', message: 'gateway API is failing' }), { status: 500, headers: { 'content-type': 'application/json' } })
      : new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } })
  }
  let open = true
  const close = async () => {
    if (!open) return
    open = false
    await view.unmount()
    globalThis.fetch = previousFetch
  }
  document.body.replaceChildren()
  const child = await element()
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <ShellRoute pathname="/">{child}</ShellRoute>
    </SWRConfig>,
  )
  mounted.push(close)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 30)) })
  await settle()
  return {
    close,
    actions,
    settle,
    text: () => view.container.textContent ?? '',
    query: <T extends Element = Element>(selector: string) => view.container.querySelector<T>(selector),
    button: (label: string) => [...view.container.querySelectorAll('button')].find((button) => button.textContent?.trim() === label),
  }
}

const mapHost = (kind: 'gateway' | 'fleet', activity: boolean) => async () => {
  const { default: MapHost } = await import('./home-map.tsx')
  return <MapHost kind={kind} activity={activity} />
}

const press = (element: Element | undefined) => act(async () => {
  assert.ok(element)
  element.dispatchEvent(new window.MouseEvent('click', { bubbles: true }))
  await new Promise((resolve) => setTimeout(resolve, 30))
})

test('Home says the server list could not be read, never that no servers are configured', async () => {
  const page = await mount(mapHost('gateway', false), () => undefined)
  assert.match(page.query('[role="alert"]')?.textContent ?? '', /server list.*could not be read/i)
  assert.doesNotMatch(page.text(), /No servers configured|Add a server|0 of 0|0 calls/)
  const before = page.actions.filter((action) => action === 'gateway.list').length
  await press(page.button('Retry'))
  assert.ok(page.actions.filter((action) => action === 'gateway.list').length > before, 'Retry reads the list again')
})

test('Home still shows a really empty gateway as empty', async () => {
  const page = await mount(mapHost('gateway', false), (action) => (action === 'gateway.list' ? [] : undefined))
  assert.match(page.text(), /No servers configured/)
  assert.match(page.text(), /0 of 0 servers healthy/)
})

test('Home keeps its servers and shows unknown call counts when only usage fails', async () => {
  const page = await mount(mapHost('gateway', false), (action) => (action === 'gateway.list' ? [gatewayRow] : undefined))
  assert.ok(page.query('[data-server="deadhttp"]'), page.text())
  assert.match(page.query('[role="alert"]')?.textContent ?? '', /call counts/i)
  assert.equal(page.query('.orbit-hero-num')?.textContent, '—')
  assert.doesNotMatch(page.text(), /\b0 calls/)
  assert.doesNotMatch(page.query('[data-server="deadhttp"]')?.getAttribute('aria-label') ?? '', /0 calls/)
})

test('Devices says clients could not be read instead of counting none', async () => {
  const page = await mount(mapHost('fleet', false), () => undefined)
  assert.match(page.query('[role="alert"]')?.textContent ?? '', /could not be read/)
  assert.doesNotMatch(page.text(), /No clients in the last hour|reaching 0 servers|0 agents/)
  assert.ok(page.button('Retry'))
})

test('the Devices sheet does not claim an unread registry is empty', async () => {
  const page = await mount(async () => {
    const { FleetSheet } = await import('./fleet-sheet.tsx')
    return <FleetSheet />
  }, () => undefined)
  assert.doesNotMatch(page.text(), /No clients have called this gateway/)
  assert.match(page.text(), /could not be read/)
})

test('Activity shows an unknown total and asks for each source only once when reads fail', { timeout: 20_000 }, async () => {
  const page = await mount(mapHost('gateway', true), () => undefined)
  assert.equal(page.query('.orbit-timeline-total')?.textContent, '—')
  assert.doesNotMatch(page.text(), /No servers configured|Add a server/)
  // Without hours there is nothing to scrub to, and no hour may stay selected.
  const slider = page.query('[role="slider"]')!
  await act(async () => { slider.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }) as unknown as Event) })
  assert.equal(slider.getAttribute('aria-valuenow'), '0')
  const settled = page.actions.length
  await page.settle()
  await page.settle()
  assert.equal(page.actions.length, settled, `no request storm while the API fails: ${page.actions.join(', ')}`)
})

test('Host reports an unread server list instead of zero processes', async () => {
  const page = await mount(async () => {
    const { HostPage } = await import('./pages/observe/host-page.tsx')
    return <HostPage />
  }, () => undefined)
  assert.match(page.text(), /server list could not be read/i)
  assert.doesNotMatch(page.text(), /0 stale|0 degraded/)
  assert.ok(page.button('Retry'))
})

test('the Overview sheet does not count servers it could not read', async () => {
  const page = await mount(async () => {
    const { OverviewSheetPage } = await import('./pages/home/overview-page.tsx')
    return <OverviewSheetPage />
  }, () => undefined)
  assert.doesNotMatch(page.text(), /no servers|0 of 0|0\/0 healthy/)
  assert.equal(page.query('[data-overview-quantity="Connected"]')?.textContent, '—')
  assert.match(page.text(), /server list could not be read/i)
})

test('Sessions does not claim no agent called while its sources are unreadable', async () => {
  const page = await mount(async () => {
    const { SessionsPage } = await import('./pages/workspace/sessions-page.tsx')
    return <SessionsPage />
  }, () => undefined)
  assert.match(page.text(), /Sessions unavailable/)
  assert.doesNotMatch(page.text(), /No agent has called|0 live|All0|Live0/)
})

test('Needs attention is only all clear once every source has been read', async () => {
  const attention = async () => {
    const { AttentionPage } = await import('./pages/home/attention-page.tsx')
    return <AttentionPage />
  }
  const failing = await mount(attention, () => undefined)
  assert.match(failing.text(), /The server list is unavailable/)
  assert.doesNotMatch(failing.text(), /Nothing needs attention|All0|Offline0|Degraded0|Review0/)
  await failing.close()

  const partly = await mount(attention, (action) => (action === 'gateway.list' ? [] : undefined))
  assert.doesNotMatch(partly.text(), /Nothing needs attention|Degraded0|Review0/)
  assert.match(partly.text(), /Offline0/)
})

test('Protected routes says it could not read the routes, not that none are configured', async () => {
  const page = await mount(async () => {
    const { RoutesPage } = await import('./pages/gateway/routes-page.tsx')
    return <RoutesPage />
  }, () => undefined)
  assert.match(page.text(), /could not be loaded/)
  assert.doesNotMatch(page.text(), /No protected routes configured|All0/)
})

test('Stash says it could not read the files, not that it is empty', async () => {
  const page = await mount(async () => {
    const { StashPage } = await import('./pages/workspace/stash-page.tsx')
    return <StashPage />
  }, () => undefined)
  // The page waits a quarter second for typing to stop before it reads.
  for (let attempt = 0; attempt < 40 && !page.query('[role="alert"]'); attempt += 1) await page.settle()
  assert.ok(page.query('[role="alert"]'))
  assert.doesNotMatch(page.text(), /Your Stash is empty|Upload a file to make/)
  assert.match(page.text(), /files could not be read/i)
})
