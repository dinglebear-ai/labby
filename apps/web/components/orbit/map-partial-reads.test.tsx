import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
// The Overview's chart measures itself; the test DOM has no layout to report.
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

type Params = Record<string, unknown>
type Respond = (action: string, params: Params) => unknown

const server = (name: string, healthy = true) => ({
  id: name, name, transport: 'http', enabled: true, connected: true, source: 'config',
  config: { url: 'http://127.0.0.1:9/mcp' }, warnings: [],
  status: { connected: true, healthy, discovered_tool_count: 1, exposed_tool_count: 1, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0 },
  discovery: { tools: [], resources: [], prompts: [] },
})

const client = { subject: 'sub:a', client_name: 'Claude Code', client_version: '1.0', network_origin: '100.64.0.7', connected_at: new Date().toISOString(), last_seen_at: new Date().toISOString() }

const usage = {
  window_total_calls: 7, total_calls: 7, error_calls: 0, avg_elapsed_ms: 10, p50_elapsed_ms: 10, p95_elapsed_ms: 20, p99_elapsed_ms: 20,
  distinct_tools: 1, distinct_actors: 1, peak_per_min: 1, top_tools: [], least_tools: [], top_actors: [], slowest_tools: [], errors: [],
  upstreams: [], hourly: [], timeseries: [], facets: { tools: [], actors: [], upstreams: [], outcomes: [] },
}
const edges = { ...usage, client_edges: [{ inbound_actor: 'sub:a', client_name: 'Claude Code', client_version: '1.0', network_origin: '100.64.0.7', upstream: 'github', calls: 7, failed: 0, avg_elapsed_ms: 10 }] }

/** The Activity timeline: two hours, seven calls. */
const timeline = { ...usage, timeseries: [{ ts_unix: 1_800_000_000, calls: 3 }, { ts_unix: 1_800_003_600, calls: 4 }], upstream_timeseries: {} }
const isTimeline = (params: Params) => params.include_upstream_timeseries === true
const isEdges = (params: Params) => params.include_client_edges === true

const mounted: Array<() => Promise<void>> = []
test.afterEach(async () => { for (const close of mounted.splice(0)) await close() })

/** Mount one element with its own SWR cache and a gateway API that answers through `respond`, which may change later. */
async function mount(element: () => Promise<React.ReactElement>, first: Respond) {
  const [{ SWRConfig, useSWRConfig }, { renderClient }, { ShellRoute }, { __setBrowserSessionStateForTests }] = await Promise.all([
    import('swr'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
    import('@/lib/auth/session-store.ts'),
  ])
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: true })
  const previousFetch = globalThis.fetch
  let respond = first
  globalThis.fetch = async (_input, init) => {
    const request = init?.body ? JSON.parse(String(init.body)) as { action: string; params?: Params } : { action: 'GET' }
    const body = await respond(request.action, request.params ?? {})
    return body === undefined || body instanceof Error
      ? new Response(JSON.stringify({ kind: 'internal_error', message: body?.message ?? 'gateway API is failing' }), { status: 500, headers: { 'content-type': 'application/json' } })
      : new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } })
  }
  let readAgain: () => Promise<unknown> = async () => {}
  function Reader() {
    const { mutate } = useSWRConfig()
    readAgain = () => mutate(() => true)
    return null
  }
  document.body.replaceChildren()
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <Reader />
      <ShellRoute pathname="/">{await element()}</ShellRoute>
    </SWRConfig>,
  )
  mounted.push(async () => { await view.unmount(); globalThis.fetch = previousFetch })
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 40)) })
  await settle()
  return {
    text: () => view.container.textContent ?? '',
    query: (selector: string) => view.container.querySelector(selector),
    /** Press Retry after the gateway started to answer through `next`. */
    retry: async (next: Respond) => {
      respond = next
      const button = [...view.container.querySelectorAll('button')].find((candidate) => candidate.textContent?.trim() === 'Retry')
      assert.ok(button)
      await act(async () => { button.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
      await settle()
    },
    /** Every source is read again, as a poll or a refocus does; one that never answers is not waited for. */
    refresh: async (next: Respond) => { respond = next; await act(async () => { void readAgain().catch(() => {}); await new Promise((resolve) => setTimeout(resolve, 40)) }); await settle() },
  }
}

const devicesMap = async () => {
  const { default: MapHost } = await import('./home-map.tsx')
  return <MapHost kind="fleet" activity={false} />
}
const homeMap = async () => {
  const { default: MapHost } = await import('./home-map.tsx')
  return <MapHost kind="gateway" activity={false} />
}
const activityMap = async () => {
  const { default: MapHost } = await import('./home-map.tsx')
  return <MapHost kind="gateway" activity />
}
const sessions = async () => {
  const { SessionsPage } = await import('./pages/workspace/sessions-page.tsx')
  return <SessionsPage />
}
const inspector = (name: 'ServerInspector' | 'DeviceInspector' | 'AgentInspector', id: string) => async () => {
  const Inspector = (await import('./map-inspector.tsx'))[name]
  return <Inspector id={id} onClose={() => {}} />
}
const AGENT_ID = 'sub:a|Claude Code|1.0||100.64.0.7'

/** Everything answers except the per-server metrics. */
const metricsDown: Respond = (action, params) => action === 'gateway.list' ? [server('github')]
  : action === 'gateway.clients.list' ? [client]
    : action === 'gateway.usage.metrics' && isEdges(params) ? edges : undefined
/** The registry and servers answer; usage does not. */
const usageDown: Respond = (action) => action === 'gateway.list' ? [server('github')] : action === 'gateway.clients.list' ? [client] : undefined

/** Everything answers. */
const allUp: Respond = (action, params) => action === 'gateway.usage.metrics' ? (isTimeline(params) ? timeline : isEdges(params) ? edges : usage)
  : action === 'gateway.usage.calls' ? { calls: [], total: 0, filtered: 0, next_cursor: null, facets: usage.facets }
    : metricsDown(action, params)

test('Devices keeps the agents and calls it read when only server metrics fail', async () => {
  const page = await mount(devicesMap, metricsDown)
  assert.match(page.query('.orbit-hero')?.textContent ?? '', /^1 agenton 1 device · reaching 1 servers · 7 calls/)
  assert.match(page.query('[data-agent]')?.textContent ?? '', /7 calls/)
  assert.equal(page.query('[data-server="github"]')?.getAttribute('aria-label'), 'github, call count unknown')
  assert.match(page.query('[role="alert"]')?.textContent ?? '', /call counts could not be read/)
})

test('Sessions does not depend on server metrics it does not show', async () => {
  const page = await mount(sessions, metricsDown)
  assert.ok(!page.query('[role="alert"]'), page.text())
  assert.match(page.text(), /1 live/)
})

test('Sessions says when the rows it shows could not be refreshed', async () => {
  const page = await mount(sessions, metricsDown)
  await page.refresh(() => undefined)
  assert.match(page.text(), /Claude Code/)
  assert.match(page.query('[role="alert"]')?.textContent ?? '', /could not be refreshed.*gateway API is failing/)
})

test('Devices without clients shows the unread server list beside its empty state, not on top of it', async () => {
  const page = await mount(devicesMap, (action, params) => action === 'gateway.clients.list' ? [] : action === 'gateway.usage.metrics' && isEdges(params) ? usage : undefined)
  assert.match(page.text(), /No apps in the last hour/)
  assert.ok(page.query('.orbit-map-unread.corner'), page.text())
})

test('the map notice gives the reason of a source it names', async () => {
  const page = await mount(devicesMap, metricsDown)
  await page.refresh((action, params) => action === 'gateway.list' ? new Error('list refresh failed') : metricsDown(action, params))
  assert.doesNotMatch(page.query('[role="alert"]')?.textContent ?? '', /list refresh failed/)
})

test('servers left off the Devices map are not called idle while their calls are unknown', async () => {
  const page = await mount(devicesMap, (action, params) => action === 'gateway.list' ? Array.from({ length: 60 }, (_, index) => server(`server-${index}`)) : usageDown(action, params))
  assert.match(page.query('[data-hidden-servers]')?.textContent ?? '', /^\+\d+ more servers$/)
})

test('Activity shows unknown calls beside its clients when the hour could not be read', async () => {
  const page = await mount(activityMap, usageDown)
  assert.equal(page.query('[data-client] small')?.textContent, '—')
  // The timeline answers, the hour it names does not: the total is known, the hour's calls are not.
  const partial = await mount(activityMap, (action, params) => action !== 'gateway.usage.metrics' ? usageDown(action, params)
    : isTimeline(params) ? timeline : new Error(isEdges(params) ? 'the hour is not readable' : 'totals are not readable'))
  assert.equal(partial.query('.orbit-timeline-total')?.textContent, '7')
  assert.equal(partial.query('[data-client] small')?.textContent, '—')
  assert.match(partial.query('[role="alert"]')?.textContent ?? '', /call counts could not be read.*the hour is not readable/)
  await partial.retry(allUp)
  assert.equal(partial.query('[role="alert"]')?.textContent, undefined)
  assert.equal(partial.query('[data-client] small')?.textContent, '7')
})

test('a server whose usage could not be read is not said to have no calls', async () => {
  const page = await mount(inspector('ServerInspector', 'github'), usageDown)
  assert.match(page.text(), /github/)
  assert.doesNotMatch(page.text(), /No calls in 24 h|loading/i)
  assert.match(page.text(), /could not be read/)
})

test('a device and an agent show unknown calls when usage could not be read', async () => {
  for (const [name, id] of [['DeviceInspector', '100.64.0.7'], ['AgentInspector', AGENT_ID]] as const) {
    const page = await mount(inspector(name, id), usageDown)
    assert.match(page.text(), /Claude Code/)
    assert.equal(page.query('.orbit-insp-big span')?.textContent, '—', page.text())
    assert.doesNotMatch(page.text(), /No calls/)
  }
})

test('an inspector does not say its subject is gone when the list could not be read', async () => {
  for (const [name, id] of [['ServerInspector', 'github'], ['DeviceInspector', '100.64.0.7'], ['AgentInspector', AGENT_ID]] as const) {
    const page = await mount(inspector(name, id), () => undefined)
    assert.doesNotMatch(page.text(), /no longer/i)
    assert.match(page.text(), /could not be read/)
  }
})

test('an hour that could not be read is not called steady or empty', async () => {
  const page = await mount(async () => {
    const { HourInspector } = await import('./map-inspector.tsx')
    return <HourInspector since={Date.now() - 3_600_000} onClose={() => {}} />
  }, () => undefined)
  assert.doesNotMatch(page.text(), /Steady|No calls this hour/)
  assert.match(page.text(), /Usage for this hour is unavailable/)
})

test('Retry on each map brings back what the gateway then answers', async () => {
  for (const map of [homeMap, devicesMap, activityMap]) {
    const page = await mount(map, () => undefined)
    assert.match(page.query('[role="alert"]')?.textContent ?? '', /server list.*gateway API is failing/)
    await page.retry(allUp)
    assert.equal(page.query('[role="alert"]')?.textContent, undefined)
    assert.ok(page.query('[data-server="github"]'))
    assert.ok(page.query('[data-client], [data-agent]'))
  }
})

test('a gateway that has not answered yet is unknown, neither empty nor failed', async () => {
  for (const map of [homeMap, devicesMap, activityMap]) {
    const page = await mount(map, () => new Promise(() => {}))
    assert.equal(page.query('[role="alert"]')?.textContent, undefined)
    assert.doesNotMatch(page.text(), /No servers yet|No apps in the last hour|\b0 (of|servers|agents|calls)/)
  }
})

test('an inspector and Host wait for a server list that is still being read', async () => {
  const pending: Respond = () => new Promise(() => {})
  const waiting = await mount(inspector('ServerInspector', 'github'), pending)
  assert.match(waiting.text(), /Loading.*Reading/)
  assert.doesNotMatch(waiting.text(), /no longer|could not be read/)
  const host = await mount(async () => {
    const { HostPage } = await import('./pages/observe/host-page.tsx')
    return <HostPage />
  }, pending)
  assert.match(host.text(), /Processes—Loading servers…/)
  assert.doesNotMatch(host.text(), /could not be read|0 stale/)
})

test('a server that is gone from a list that was read is said to be gone', async () => {
  const page = await mount(inspector('ServerInspector', 'removed'), allUp)
  assert.match(page.text(), /This server is no longer configured/)
})

test('Activity scrubs between the hours its timeline names', async () => {
  const page = await mount(activityMap, allUp)
  const slider = page.query('[role="slider"]')!
  const key = (name: string) => act(async () => { slider.dispatchEvent(new window.KeyboardEvent('keydown', { key: name, bubbles: true }) as unknown as Event) })
  assert.equal(slider.getAttribute('aria-valuenow'), '1')
  await key('ArrowLeft')
  assert.equal(slider.getAttribute('aria-valuenow'), '0')
  await key('ArrowLeft')
  assert.equal(slider.getAttribute('aria-valuenow'), '0')
  await key('ArrowRight')
  assert.equal(slider.getAttribute('aria-valuenow'), '1')
})

test('the Overview sheet gives the reason the server list could not be read', async () => {
  const page = await mount(async () => {
    const { OverviewSheetPage } = await import('./pages/home/overview-page.tsx')
    return <OverviewSheetPage />
  }, () => undefined)
  assert.match(page.text(), /The server list could not be read\. gateway API is failing/)
})

test('the Activity sheet does not count calls it could not read', async () => {
  const page = await mount(async () => {
    const { ActivityPage } = await import('./pages/observe/activity-page.tsx')
    const { SearchParamsContext } = await import('next/dist/shared/lib/hooks-client-context.shared-runtime')
    return <SearchParamsContext.Provider value={new URLSearchParams()}><ActivityPage /></SearchParamsContext.Provider>
  }, () => undefined)
  assert.match(page.text(), /Calls could not be read/)
  assert.doesNotMatch(page.text(), /\b0 matching calls/)
})

test('a dropped connection is unknown too', async () => {
  for (const map of [homeMap, devicesMap, activityMap]) {
    const page = await mount(map, () => { throw new TypeError('fetch failed') })
    assert.match(page.query('[role="alert"]')?.textContent ?? '', /server list.*could not be read/)
    assert.doesNotMatch(page.text(), /No servers yet|No apps in the last hour|\b0 (of|servers|agents|calls)/)
  }
})

test('client counts show their last-read status on both maps after a failed refresh', async () => {
  const stale: Respond = (action, params) => action === 'gateway.clients.list' ? new Error('made-up clients refresh failed') : allUp(action, params)
  const gateway = await mount(homeMap, allUp)
  await gateway.refresh(stale)
  assert.match(gateway.query('.orbit-map-unread')?.textContent ?? '', /Connected apps are from the last successful read/)
  assert.match(gateway.query('[data-client] small')?.textContent ?? '', /last read/)
  await gateway.refresh(allUp)
  assert.doesNotMatch(gateway.text(), /last successful read|last read/i)
  const fleet = await mount(devicesMap, allUp)
  await fleet.refresh(stale)
  assert.match(fleet.query('.orbit-map-unread')?.textContent ?? '', /Connected apps are from the last successful read/)
  assert.match(fleet.query('.orbit-hero')?.textContent ?? '', /1 agent.*last read/)
  await fleet.refresh(allUp)
  assert.doesNotMatch(fleet.text(), /last successful read|last read/i)
})

test('call counts from an earlier read are named as old, with a retry, on every map that shows them', async () => {
  const stale: Respond = (action, params) => action === 'gateway.usage.metrics' ? new Error('made-up usage refresh failed') : allUp(action, params)
  for (const map of [devicesMap, activityMap]) {
    const page = await mount(map, allUp)
    assert.equal(page.query('.orbit-map-unread'), null)
    await page.refresh(stale)
    assert.match(page.query('.orbit-map-unread')?.textContent ?? '', /^Call counts are from the last successful read\.made-up usage refresh failed/)
    await page.retry(allUp)
    assert.equal(page.query('.orbit-map-unread'), null)
  }
})

test('the Clients page does not call old sessions live or unknown sessions disconnected', async () => {
  const clientsPage = async () => { const { ClientsPage } = await import('./pages/gateway/clients-page.tsx'); return <ClientsPage /> }
  const page = await mount(clientsPage, allUp)
  assert.match(page.text(), /1 live/)
  const down: Respond = (action, params) => action === 'gateway.clients.list' ? new Error('made-up clients refresh failed') : allUp(action, params)
  await page.refresh(down)
  assert.match(page.text(), /1 last read/)
  assert.match(page.text(), /1 session at last read/)
  assert.doesNotMatch(page.text(), /1 live/)
  await page.refresh(allUp)
  assert.match(page.text(), /1 live/)
  const unknown = await mount(clientsPage, down)
  assert.match(unknown.text(), /Number of apps not known/)
  assert.doesNotMatch(unknown.text(), /Not connected/)
})

test('the Clients page retries a failed observation without presenting stale clients as live', async () => {
  const clientsPage = async () => { const { ClientsPage } = await import('./pages/gateway/clients-page.tsx'); return <ClientsPage /> }
  const page = await mount(clientsPage, allUp)
  assert.match(page.text(), /1 live/)
  const down: Respond = (action, params) => action === 'gateway.clients.list' ? new Error('made-up clients refresh failed') : allUp(action, params)
  await page.refresh(down)
  assert.match(page.text(), /1 last read/)
  assert.match(page.text(), /1 session at last read/)
  assert.doesNotMatch(page.text(), /1 live/)
  await page.retry(allUp)
  assert.match(page.text(), /1 live/)
  assert.doesNotMatch(page.text(), /last read/i)
  const unknown = await mount(clientsPage, down)
  assert.match(unknown.text(), /Number of apps not known/)
  assert.doesNotMatch(unknown.text(), /Not connected/)
  await unknown.retry(down)
  assert.match(unknown.text(), /Number of apps not known/)
  await unknown.retry(allUp)
  assert.match(unknown.text(), /1 live/)
  assert.doesNotMatch(unknown.text(), /Number of apps not known/)
})

test('a long skill-source list stays in a focusable scroll region', async () => {
  for (const name of ['NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: window[name] })
  const source = { name: 'made-up-catalog', url: 'https://example.invalid/skills.git', commit: 'made-up', interval_secs: 300, syncing: false,
    skills: Array.from({ length: 70 }, (_, i) => ({ name: 'made-up-skill-'+i, uri: 'skill://labby/made-up-skill-'+i+'/SKILL.md', status: 'served' })) }
  const page = await mount(async () => {
    const { SkillSourcesPage } = await import('./pages/gateway/skill-sources-page.tsx')
    return <SkillSourcesPage />
  }, (action, params) => action === 'skill_sources.list' ? { sources: [source] } : allUp(action, params))
  const row = page.query('[aria-label="made-up-catalog, Synced"]')
  assert.ok(row)
  await act(async () => { row.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  const body = document.querySelector<HTMLElement>('[role="region"][aria-label="Repository details"]')
  assert.ok(body)
  assert.equal(body.tabIndex, 0)
  assert.match(body.className, /min-h-0/)
  assert.match(body.className, /overflow-y-auto/)
  assert.match(body.textContent ?? '', /made-up-skill-0.*made-up-skill-69/)
})

test('a connected-client inspector labels retained session numbers as last read', async () => {
  const page = await mount(async () => {
    const { ClientInspector } = await import('./map-inspector.tsx')
    return <ClientInspector clientKey="name:Claude Code" onClose={() => {}} />
  }, allUp)
  assert.match(page.text(), /Connected/)
  await page.refresh((action, params) => action === 'gateway.clients.list' ? new Error('made-up clients refresh failed') : allUp(action, params))
  assert.match(page.text(), /1 session at last read/)
  assert.match(page.text(), /Last read/)
  assert.doesNotMatch(page.text(), /Connected/)
  await page.refresh(allUp)
  assert.doesNotMatch(page.text(), /at last read/)
})

/** One call in the window, to a server that has since been removed; `github` was not called. */
const calledThenRemoved = (calls: number): Respond => (action, params) => {
  if (action !== 'gateway.usage.metrics' || isTimeline(params) || isEdges(params)) return allUp(action, params)
  return { ...usage, window_total_calls: calls, total_calls: calls, upstreams: calls ? [{ upstream: 'removed', calls, error_calls: 0, avg_elapsed_ms: 10, p50_elapsed_ms: 10 }] : [] }
}
const homeWithOverview = async () => {
  const [map, { OverviewSheetPage }] = await Promise.all([homeMap(), import('./pages/home/overview-page.tsx')])
  return <>{map}<OverviewSheetPage /></>
}

test('Home and its Overview give the same total for the last hour, calls to removed servers included', async () => {
  for (const [calls, said] of [[0, '0 calls'], [1, '1 call'], [1200, '1,200 calls']] as const) {
    const page = await mount(homeWithOverview, calledThenRemoved(calls))
    const hero = page.query('.orbit-hero')?.textContent?.replace(/^([\d,]+)/, '$1 ') ?? ''
    assert.ok(hero.startsWith(`${said} in the last hour · 1 of 1 server connected`), hero)
    const head = page.query('[data-orbit-page-head]')?.textContent ?? ''
    assert.ok(head.includes(`${said} · last hour · 1 of 1 server connected`), head)
    // The server itself was not called, and the map keeps saying so.
    assert.match(page.query('[data-server="github"]')?.getAttribute('aria-label') ?? '', /^github, 0 calls/)
  }
})

test('Activity counts every call of the hour it shows, not the last hour of Home', async () => {
  const page = await mount(activityMap, (action, params) => {
    if (action !== 'gateway.usage.metrics' || isTimeline(params)) return allUp(action, params)
    const calls = params.until_unix === 1_800_007_200 ? 120 : 6000
    return { ...usage, window_total_calls: calls, total_calls: calls }
  })
  assert.match(page.query('[data-core-meta]')?.textContent ?? '', /^2 calls a minute/)
})

test('the call total does not wait for a server list that could not be read', async () => {
  const page = await mount(homeMap, (action, params) => action === 'gateway.list' ? undefined : calledThenRemoved(1)(action, params))
  assert.match(page.query('.orbit-hero')?.textContent ?? '', /^1call in the last hour · servers not checked · 0\/min/)
  assert.match(page.query('[role="alert"]')?.textContent ?? '', /^The server list could not be read/)
})

test('Activity gives the latency of the hour it shows, not of the last hour', async () => {
  const slice = (params: Params) => params.since_unix === 1_800_003_600
    ? { ...usage, p50_elapsed_ms: 640, upstreams: [{ upstream: 'github', calls: 7, failed: 0, avg_elapsed_ms: 900, p50_elapsed_ms: 640 }] }
    : params.since_unix === 1_800_000_000 ? { ...usage, window_total_calls: 0, total_calls: 0, p50_elapsed_ms: 0 }
      : { ...usage, upstreams: [{ upstream: 'github', calls: 7, failed: 0, avg_elapsed_ms: 10, p50_elapsed_ms: 10 }] }
  const page = await mount(activityMap, (action, params) => action !== 'gateway.usage.metrics' || isTimeline(params) ? allUp(action, params) : slice(params))
  const said = () => [page.query('[data-core-meta]')?.textContent, page.query('[data-server="github"]')?.getAttribute('aria-label')]
  assert.deepEqual(said(), ['0.1 calls a minute · usually 640 ms', 'github, 7 calls, 640 ms'])
  // An hour without calls has no latency to give.
  await act(async () => { page.query('[role="slider"]')!.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }) as unknown as Event) })
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 40)) })
  assert.deepEqual(said(), ['0 calls a minute', 'github, 0 calls'])
})

test('Activity keeps the hour it shows while the sliding timeline moves it, and only that hour', async () => {
  let moved = 0
  let held = false
  const answer: Respond = (action, params) => {
    if (action !== 'gateway.usage.metrics') return allUp(action, params)
    if (isTimeline(params)) return { ...timeline, timeseries: timeline.timeseries.map((bucket) => ({ ...bucket, ts_unix: bucket.ts_unix + moved })) }
    return held && isEdges(params) ? new Promise(() => {}) : { ...edges, window_total_calls: 120, total_calls: 120 }
  }
  const page = await mount(activityMap, answer)
  const rate = () => page.query('[data-core-meta]')?.textContent ?? ''
  assert.match(rate(), /^2 calls a minute/)
  moved = 60
  held = true
  await page.refresh(answer)
  assert.match(rate(), /^2 calls a minute/)
  assert.equal(page.query('[data-client] small')?.textContent, '7')
  await act(async () => { page.query('[role="slider"]')!.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }) as unknown as Event) })
  assert.match(rate(), /^— calls a minute/)
  assert.equal(page.query('[data-client] small')?.textContent, '—')
})
