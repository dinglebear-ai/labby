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
async function mount(element: () => Promise<React.ReactElement>, respond: (action: string, url: string) => unknown, isAdmin = true) {
  const [{ SWRConfig }, { renderClient }, { ShellRoute }, { __setBrowserSessionStateForTests }] = await Promise.all([
    import('swr'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
    import('@/lib/auth/session-store.ts'),
  ])
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin })
  const previousFetch = globalThis.fetch
  const actions: string[] = []
  globalThis.fetch = async (input, init) => {
    const action = init?.body ? String(JSON.parse(String(init.body)).action) : 'GET'
    actions.push(action)
    const body = await respond(action, String(input))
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
  assert.doesNotMatch(page.text(), /No servers yet|Add a server|0 of 0|0 calls/)
  const before = page.actions.filter((action) => action === 'gateway.list').length
  await press(page.button('Retry'))
  assert.ok(page.actions.filter((action) => action === 'gateway.list').length > before, 'Retry reads the list again')
})

test('Home still shows a really empty gateway as empty', async () => {
  const page = await mount(mapHost('gateway', false), (action) => (action === 'gateway.list' ? [] : undefined))
  assert.match(page.text(), /No servers yet/)
  assert.match(page.text(), /0 of 0 servers connected/)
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
  assert.doesNotMatch(page.text(), /No apps in the last hour|reaching 0 servers|0 agents/)
  assert.ok(page.button('Retry'))
})

test('the Devices sheet does not claim an unread registry is empty', async () => {
  const page = await mount(async () => {
    const { FleetSheet } = await import('./fleet-sheet.tsx')
    return <FleetSheet />
  }, () => undefined)
  assert.doesNotMatch(page.text(), /No clients have called this Labby/)
  assert.match(page.text(), /could not be read/)
})

test('Activity shows an unknown total and asks for each source only once when reads fail', { timeout: 20_000 }, async () => {
  const page = await mount(mapHost('gateway', true), () => undefined)
  assert.equal(page.query('.orbit-timeline-total')?.textContent, '—')
  assert.doesNotMatch(page.text(), /No servers yet|Add a server/)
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
  assert.doesNotMatch(page.text(), /no servers|0 of 0|0\/0 connected/)
  assert.equal(page.query('[data-overview-quantity="Connected"]')?.textContent, '—')
  assert.match(page.text(), /server list could not be read/i)
})

test('Sessions does not claim no agent called while its sources are unreadable', async () => {
  const page = await mount(async () => {
    const { SessionsPage } = await import('./pages/workspace/sessions-page.tsx')
    return <SessionsPage />
  }, () => undefined)
  assert.match(page.text(), /Sessions can’t be shown/)
  assert.doesNotMatch(page.text(), /No agent has called|0 live|All0|Live0/)
})

const attention = async () => {
  const { AttentionPage } = await import('./pages/home/attention-page.tsx')
  return <AttentionPage />
}
/** Every source of Needs attention answers with nothing to report, except those in `other`. */
const calm = (other: Record<string, () => unknown> = {}) => (action: string, url: string) => {
  const source = /notifications/.test(url) ? 'notifications' : /doctor/.test(url) ? 'doctor' : action
  if (other[source]) return other[source]()
  if (source === 'notifications') return { notifications: [] }
  if (source === 'doctor') return { findings: [] }
  return []
}
const never = () => new Promise(() => {})

test('Needs attention is only all clear once every source has been read', async () => {
  const failing = await mount(attention, () => undefined)
  assert.match(failing.text(), /The server list is unavailable/)
  assert.doesNotMatch(failing.text(), /Nothing needs attention|All0|Offline0|Needs attention0|Review0/)
  await failing.close()

  const partly = await mount(attention, (action) => (action === 'gateway.list' ? [] : undefined))
  assert.doesNotMatch(partly.text(), /Nothing needs attention|Needs attention0|Review0/)
  assert.match(partly.text(), /Offline0/)
  await press(partly.button('Offline0'))
  assert.doesNotMatch(partly.text(), /Nothing needs attention/, 'a filter that was read says nothing about the sources that were not')
  await partly.close()

  const clear = await mount(attention, calm())
  assert.match(clear.text(), /Nothing needs attention/)
  assert.match(clear.text(), /All0Offline0Needs attention0Review0/)
})

test('Needs attention lists and counts what it could read when another source fails', async () => {
  const offline = { ...gatewayRow, connected: false }
  const finding = { severity: 'warn', check: 'browser', message: 'Browser is degraded.' }
  const event = { id: 'e1', createdAtUnixMs: 1, level: 'error', title: 'Disk is full', body: '', source: 'host', dedupeKey: 'e1' }
  const all = await mount(attention, calm({ 'gateway.list': () => [offline], doctor: () => ({ findings: [finding, { severity: 'ok', message: 'fine' }] }), notifications: () => ({ notifications: [event] }) }))
  assert.match(all.text(), /All3Offline1Needs attention1Review1/)
  assert.match(all.text(), /is offline/)
  assert.match(all.text(), /browser is degraded/)
  assert.match(all.text(), /Disk is full/)
  await all.close()

  const partly = await mount(attention, calm({ 'gateway.list': () => [offline], doctor: () => undefined, notifications: () => ({ notifications: [event] }) }))
  assert.match(partly.text(), /is offline/)
  assert.match(partly.text(), /Offline1/)
  assert.match(partly.text(), /Review1/)
  assert.doesNotMatch(partly.text(), /All\d|Needs attention\d/)
})

test('Needs attention stays open while server processes are unread, since stale ones come from there', async () => {
  const page = await mount(attention, calm({ 'gateway.list': () => [gatewayRow], 'gateway.mcp.list': () => undefined }))
  assert.match(page.text(), /Server processes: /)
  assert.match(page.text(), /Offline\d/)
  assert.doesNotMatch(page.text(), /Nothing needs attention|Needs attention\d|All\d/)
  await page.close()

  const waiting = await mount(attention, calm({ 'gateway.list': () => [gatewayRow], 'gateway.mcp.list': never }))
  assert.doesNotMatch(waiting.text(), /Nothing needs attention|Needs attention\d|All\d|could not be read/)
})

test('Needs attention reports each source on its own, without waiting for the others', async () => {
  const page = await mount(attention, calm({ doctor: () => undefined, notifications: never }))
  assert.match(page.text(), /Servers and features: /)
  assert.doesNotMatch(page.text(), /Review0|Nothing needs attention/)
  await page.close()

  const other = await mount(attention, calm({ doctor: never, notifications: () => undefined }))
  assert.match(other.text(), /Notifications: /)
  assert.doesNotMatch(other.text(), /Needs attention0|Nothing needs attention/)
})

test('Needs attention treats an answer it cannot use as unread, not as still loading', async () => {
  const page = await mount(attention, calm({ doctor: () => ({ unexpected: true }) }))
  assert.match(page.text(), /Servers and features: /)
  assert.match(page.text(), /Not everything could be read/)
  assert.doesNotMatch(page.text(), /Loading…|Nothing needs attention/)
})

test('Needs attention says a kept server list could not be refreshed, not that it cannot list incidents', async () => {
  let lists = 0
  const page = await mount(attention, calm({ 'gateway.list': () => (lists++ ? undefined : []) }))
  for (let attempt = 0; attempt < 20 && !/could not be refreshed/.test(page.text()); attempt += 1) await page.settle()
  assert.ok(lists > 1, 'the list is read again once the catalog is warm')
  assert.match(page.text(), /The server list could not be refreshed/)
  assert.doesNotMatch(page.text(), /cannot be listed until it loads/)
})

test('Needs attention does not wait for notifications that only an admin can read', async () => {
  const page = await mount(attention, calm({ notifications: () => assert.fail('not an admin') }), false)
  assert.match(page.text(), /Nothing needs attention/)
  assert.ok(!page.actions.includes('GET'))
})

test('Protected routes says it could not read the routes, not that none are configured', async () => {
  const page = await mount(async () => {
    const { RoutesPage } = await import('./pages/gateway/routes-page.tsx')
    return <RoutesPage />
  }, () => undefined)
  assert.match(page.text(), /could not be loaded/)
  assert.doesNotMatch(page.text(), /No protected addresses yet|All0/)
  await page.close()

  const waiting = await mount(async () => {
    const { RoutesPage } = await import('./pages/gateway/routes-page.tsx')
    return <RoutesPage />
  }, () => new Promise(() => {}))
  assert.match(waiting.text(), /Loading protected addresses/)
  assert.doesNotMatch(waiting.text(), /All0/)
})

test('the protected routes panel in Settings does not call unread routes unconfigured', async () => {
  const panel = async () => {
    const { ProtectedMcpRoutesPanel } = await import('../gateway/protected-mcp-routes-panel.tsx')
    return <ProtectedMcpRoutesPanel />
  }
  const page = await mount(panel, () => undefined)
  assert.match(page.text(), /Protected addresses could not be read/)
  assert.doesNotMatch(page.text(), /No protected addresses yet/)
  await page.close()

  const empty = await mount(panel, () => [])
  assert.match(empty.text(), /No protected addresses yet/)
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
  assert.doesNotMatch(page.text(), /Your files remain usable/)
})
