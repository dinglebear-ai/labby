import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { capabilityForPath } from '@/components/console/nav-model'
import type { AuthoritySnapshot } from '@/lib/auth/authority'
import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement'] as const) {
  Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name] })
}

Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

/** The capability sets the server projects for these roles. */
const VIEWER = ['scope.read']
const MEMBER = ['scope.read', 'scope.use', 'scope.operate', 'scope.create']
const TEAM_ADMIN = [...MEMBER, 'scope.manage', 'membership.manage', 'policy.explain', 'audit.read']
const PLATFORM_ADMIN = [...TEAM_ADMIN, 'platform.manage']

const server = (name: string, connected = true) => ({
  id: name, name, source: 'custom_gateway', configured: true, enabled: true, connected,
  discovered_tool_count: 1, exposed_tool_count: 1, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0,
  surfaces: { mcp: { enabled: true, connected } },
  warnings: connected ? [] : [{ code: 'upstream_error', message: 'connection refused' }],
  config_summary: { transport: 'http', target: `http://127.0.0.1:9/${name}` },
})
const usage = {
  window_total_calls: 7, total_calls: 7, error_calls: 2, avg_elapsed_ms: 10, p50_elapsed_ms: 10, p95_elapsed_ms: 20, p99_elapsed_ms: 20,
  distinct_tools: 1, distinct_actors: 1, peak_per_min: 1, top_tools: [], least_tools: [], top_actors: [], slowest_tools: [], errors: [{ error_kind: 'timeout', calls: 2 }],
  upstreams: [{ upstream: 'alpha', calls: 7, failed: 2, avg_elapsed_ms: 10 }], hourly: [], timeseries: [], facets: { tools: [], actors: [], upstreams: [], outcomes: [] },
}

const mounted: Array<() => Promise<void>> = []
test.afterEach(async () => { for (const close of mounted.splice(0)) await close() })

async function signIn(capabilities: readonly string[]) {
  const { __setBrowserSessionStateForTests } = await import('@/lib/auth/session-store.ts')
  const authority: AuthoritySnapshot = {
    schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
    activeOwner: { kind: 'project', id: 'project-1' }, activeProjectId: 'project-1', teams: [], projects: [{ id: 'project-1', role: 'viewer' }],
    capabilities, generation: 1,
  }
  const platform = capabilities.includes('platform.manage')
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: `user-${capabilities.length}` }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: platform, projectId: 'project-1', authority })
}

async function mount(element: React.ReactElement, capabilities: readonly string[], servers: ReturnType<typeof server>[]) {
  const [{ SWRConfig }, { renderClient }, { ShellRoute, pushed }] = await Promise.all([
    import('swr'), import('@/lib/testing/dom-test-utils.tsx'), import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  await signIn(capabilities)
  pushed.length = 0
  const previousFetch = globalThis.fetch
  globalThis.fetch = async (_input, init) => {
    const action = init?.body ? (JSON.parse(String(init.body)) as { action?: string }).action : undefined
    if (action === 'gateway.list') return Response.json(servers)
    if (action === 'gateway.mcp.list') return Response.json([])
    if (action === 'gateway.import_pending.list') return Response.json([{ name: 'found' }])
    if (action === 'gateway.usage.metrics') return Response.json(usage)
    if (action === 'gateway.usage.calls') return Response.json({ calls: [], total: 0, facets: usage.facets })
    if (action === 'browser.pairing.list') return Response.json({ pairings: [{ id: 'pair-1', display_name: 'Laptop', extension_id: 'ext', status: 'pending', expires_at: 4_000_000_000 }] })
    if (action === 'gateway.skills.list') return Response.json([{ upstream: 'alpha', enabled: true, supports_skills: true, trusted: true, skills: [], rejected: [], excluded_count: 0, truncated: false, error: null }])
    if (action?.startsWith('gateway.loadout') || action?.includes('protected')) return Response.json([])
    return Response.json({ kind: 'internal_error', message: 'not part of this test' }, { status: 500 })
  }
  document.body.replaceChildren()
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <ShellRoute pathname="/">{element}</ShellRoute>
    </SWRConfig>,
  )
  mounted.push(async () => { await view.unmount(); globalThis.fetch = previousFetch })
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 60)) })
  return { container: view.container, pushed }
}

const path = (href: string) => new URL(href, 'http://labby.invalid').pathname
const refused = (hrefs: readonly string[], capabilities: readonly string[]) => hrefs.filter((href) => {
  const required = capabilityForPath(path(href))
  return required !== null && (required === undefined || !capabilities.includes(required))
})
const links = () => [...document.body.querySelectorAll('a[href]')].map((link) => link.getAttribute('href')!)
const text = () => document.body.textContent ?? ''

type Surface = { name: string; element: () => Promise<React.ReactElement>; servers?: ReturnType<typeof server>[]; shows: RegExp; adminOpens: string[] }

const many = Array.from({ length: 40 }, (_, index) => server(`server-${String(index).padStart(2, '0')}`))

const SURFACES: Surface[] = [
  { name: 'Home overview', shows: /Fleet health[\s\S]*alpha/, adminOpens: ['/gateways', '/usage/', '/tools', '/attention', '/gateway'],
    element: async () => { const { OverviewSheetPage } = await import('@/components/orbit/pages/home/overview-page'); return <OverviewSheetPage /> } },
  { name: 'Home overview without servers', servers: [], shows: /No servers configured/, adminOpens: ['/gateways'],
    element: async () => { const { OverviewSheetPage } = await import('@/components/orbit/pages/home/overview-page'); return <OverviewSheetPage /> } },
  { name: 'Home map', shows: /waiting to import/, adminOpens: ['/imports'],
    element: async () => { const { default: MapHost } = await import('@/components/orbit/home-map'); return <MapHost kind="gateway" activity={false} /> } },
  { name: 'Home map with more servers than it draws', servers: many, shows: /\+\d+ (idle|more) servers/, adminOpens: ['/gateways'],
    element: async () => { const { default: MapHost } = await import('@/components/orbit/home-map'); return <MapHost kind="gateway" activity={false} /> } },
  { name: 'Home map without servers', servers: [], shows: /No servers configured/, adminOpens: ['/gateways'],
    element: async () => { const { default: MapHost } = await import('@/components/orbit/home-map'); return <MapHost kind="gateway" activity={false} /> } },
  { name: 'gateway inspector', shows: /calls in 24 h/, adminOpens: ['/host', '/settings/doctor'],
    element: async () => { const { CoreInspector } = await import('@/components/orbit/map-inspector'); return <CoreInspector onClose={() => {}} /> } },
  { name: 'server inspector', shows: /Test connection/, adminOpens: ['/gateway'],
    element: async () => { const { ServerInspector } = await import('@/components/orbit/map-inspector'); return <ServerInspector id="alpha" onClose={() => {}} /> } },
  { name: 'Loadouts', shows: /Publishing and hosted routes/, adminOpens: ['/create', '/routes'],
    element: async () => { const { LoadoutsPage } = await import('@/components/orbit/pages/gateway/loadouts-page'); return <LoadoutsPage /> } },
]

for (const surface of SURFACES) {
  for (const [role, capabilities] of Object.entries({ viewer: VIEWER, member: MEMBER, 'team admin': TEAM_ADMIN })) {
    test(`${surface.name} links a ${role} only to pages that session may open`, async () => {
      await mount(await surface.element(), capabilities, surface.servers ?? [server('alpha'), server('beta', false)])
      assert.match(text(), surface.shows)
      assert.deepEqual(refused(links(), capabilities), [])
    })
  }
  test(`${surface.name} keeps every link for a platform admin`, async () => {
    await mount(await surface.element(), PLATFORM_ADMIN, surface.servers ?? [server('alpha'), server('beta', false)])
    assert.match(text(), surface.shows)
    const shown = links().map(path)
    for (const expected of surface.adminOpens) assert.ok(shown.some((href) => href.replace(/\/$/, '') === expected.replace(/\/$/, '')), `${expected} in ${shown.join(' ')}`)
  })
}

const press = (element: Element) => act(async () => { element.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })

test('Home overview shows Manage servers only to a session that may open Servers, and follows a workspace change', async () => {
  const { OverviewSheetPage } = await import('@/components/orbit/pages/home/overview-page')
  await mount(<OverviewSheetPage />, VIEWER, [server('alpha')])
  assert.doesNotMatch(text(), /Manage servers/)
  const { selectSessionWorkspace } = await import('@/lib/auth/session-store.ts')
  // Choosing the workspace again publishes the new access to the open page.
  const change = (capabilities: readonly string[]) => act(async () => { await signIn(capabilities); selectSessionWorkspace({ projectId: 'project-1' }) })
  await change(TEAM_ADMIN)
  assert.match(text(), /Manage servers/)
  await change(VIEWER)
  assert.doesNotMatch(text(), /Manage servers/)
})

test('Home overview figures open Activity only for a session with audit access', async () => {
  const { OverviewSheetPage } = await import('@/components/orbit/pages/home/overview-page')
  const pressAll = async (capabilities: readonly string[]) => {
    const { container, pushed } = await mount(<OverviewSheetPage />, capabilities, [server('alpha')])
    assert.match(text(), /Most active servers/)
    // Every control but the window tabs, which reload the figures they stand beside.
    for (const button of container.querySelectorAll('[data-overview-page] button:not([role="tab"])')) await press(button)
    return [...pushed]
  }
  assert.deepEqual(refused(await pressAll(VIEWER), VIEWER), [])
  await mounted.pop()!()
  assert.ok((await pressAll(TEAM_ADMIN)).some((href) => href.startsWith('/usage/')))
})

test('Needs attention rows open only for a session that may open their page, by click and by keyboard', async () => {
  const { AttentionPage } = await import('@/components/orbit/pages/home/attention-page')
  const open = async (capabilities: readonly string[]) => {
    const { container, pushed } = await mount(<AttentionPage />, capabilities, [server('beta', false)])
    const row = container.querySelector<HTMLElement>('[data-orbit-row="gateway:beta"]')
    assert.ok(row, 'the incident is listed')
    await press(row)
    await act(async () => { row.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Enter', bubbles: true })) })
    return { pushed: [...pushed], focusable: row.tabIndex === 0 }
  }
  assert.deepEqual(await open(VIEWER), { pushed: [], focusable: false })
  await mounted.pop()!()
  assert.deepEqual(await open(PLATFORM_ADMIN), { pushed: ['/gateway?id=beta', '/gateway?id=beta'], focusable: true })
})

test('Agent requests rows open Browsers only for a session that may open it', async () => {
  const { RequestsPage } = await import('@/components/orbit/pages/home/requests-page')
  for (const [capabilities, opened] of [[MEMBER, []], [PLATFORM_ADMIN, ['/browsers']]] as const) {
    const { container, pushed } = await mount(<RequestsPage />, capabilities, [])
    const row = container.querySelector('[data-orbit-row="pair-1"]')
    assert.ok(row, 'the request is listed')
    await press(row)
    assert.deepEqual([...pushed], opened)
    await mounted.pop()!()
  }
})

test('the skills of one server offer Server settings only to a session that may open the server', async () => {
  const { SkillsPageContent } = await import('@/components/skills/skills-page-content')
  for (const [capabilities, offered] of [[VIEWER, false], [PLATFORM_ADMIN, true]] as const) {
    await mount(<SkillsPageContent upstream="alpha" />, capabilities, [server('alpha')])
    assert.match(text(), /Upstream status/)
    assert.equal(/Server settings/.test(text()), offered)
    await mounted.pop()!()
  }
})

test('the usage drawers and an address row link to Activity only for a session with audit access', async () => {
  const [{ ToolDetailDrawer }, { AgentDetailDrawer }, { MostActivePanel }] = await Promise.all([
    import('@/components/dashboard/tool-detail-drawer'), import('@/components/dashboard/agent-detail-drawer'), import('@/components/dashboard/activity-insight-panels'),
  ])
  const actors = { agent: { active: 0, top: [] }, unknown: undefined, ip: { active: 1, top: [] }, device: { active: 0, top: [] } }
  const address = { ...actors, agent: { active: 1, top: [{ id: '100.64.0.7', label: '100.64.0.7', kind: 'ip', calls: 7, failed: 0, last_seen: 1 }] } }
  const target = { type: 'agent', id: 'sub:a', label: 'Claude Code', filter: { inbound_actor: 'sub:a' } }
  const surfaces = {
    tool: <ToolDetailDrawer tool="alpha::search" window="1h" onClose={() => {}} onDrill={() => {}} />,
    agent: <AgentDetailDrawer target={target as never} window="1h" onClose={() => {}} onDrill={() => {}} />,
    address: <MostActivePanel actors={address as never} window="1h" onSelectActor={() => {}} />,
  }
  for (const [name, element] of Object.entries(surfaces)) for (const [capabilities, linked] of [[VIEWER, false], [TEAM_ADMIN, true]] as const) {
    await mount(element, capabilities, [])
    assert.match(text(), name === 'address' ? /100\.64\.0\.7/ : /Recent calls/, name)
    assert.equal(links().some((href) => path(href).startsWith('/usage')), linked, name)
    await mounted.pop()!()
  }
})

test('server volume bars are disabled when they open nothing', async () => {
  const { ServerVolumeChart } = await import('@/components/dashboard/server-volume-chart')
  const data = { names: ['alpha'], buckets: [{ ts: 1000, total: 3, values: [3] }] }
  const { container } = await mount(<><ServerVolumeChart data={data} /><ServerVolumeChart data={data} onSelectBucket={() => {}} /></>, VIEWER, [])
  assert.deepEqual([...container.querySelectorAll('button')].map((bar) => bar.disabled), [true, false])
})

test('the gateway inspector offers the Import queue only to a session that may open it', async () => {
  const { CoreInspector } = await import('@/components/orbit/map-inspector')
  await mount(<CoreInspector onClose={() => {}} />, VIEWER, [])
  assert.doesNotMatch(text(), /Find local MCP configs/)
  await mounted.pop()!()
  await mount(<CoreInspector onClose={() => {}} />, PLATFORM_ADMIN, [])
  assert.match(text(), /Find local MCP configs/)
})

test('the bell offers Open Gateway only to a session that may open Servers', async () => {
  const { ConsoleNotifications } = await import('@/components/console/console-notifications')
  const bell = <ConsoleNotifications state={{ kind: 'unauthorized' }} />
  for (const [capabilities, offered] of [[VIEWER, false], [TEAM_ADMIN, true]] as const) {
    const { container } = await mount(bell, capabilities, [])
    await press(container.querySelector('[aria-label="Notifications"]')!)
    assert.match(text(), /Gateway status requires administrator access/)
    assert.equal(/Open Gateway/.test(text()), offered)
    await mounted.pop()!()
  }
})

test('the capability banner offers Open Doctor only to a session that may open Settings', async () => {
  const { CapabilityHealthBanner } = await import('@/components/console/capability-health-banner')
  for (const [capabilities, offered] of [[VIEWER, false], [PLATFORM_ADMIN, true]] as const) {
    await mount(<CapabilityHealthBanner />, capabilities, [])
    assert.match(text(), /Capability health is unavailable/)
    assert.equal(/Open Doctor/.test(text()), offered)
    await mounted.pop()!()
  }
})

test('a session bound to a project without a workspace projection is linked to Skills only', async () => {
  const { mayOpenPage } = await import('./page-access')
  const bound = { status: 'authenticated', user: { sub: 'bound' }, expiresAt: 100, csrfToken: 'csrf', projectId: 'project-1' } as const
  assert.equal(mayOpenPage(bound, '/skills?upstream=alpha'), true)
  assert.equal(mayOpenPage(bound, '/gateways'), false)
  assert.equal(mayOpenPage({ ...bound, projectId: undefined }, '/skills'), false)
  assert.equal(mayOpenPage(bound, '/no-such-page'), false)
  assert.equal(mayOpenPage({ status: 'loading' } as never, '/gateways'), true, 'nothing is refused before the session is known')
})

test('in the console, a session that may not open them can still inspect Needs attention and Agent requests rows', async () => {
  const [{ AttentionPage }, { RequestsPage }, { ConsoleShellProvider, useConsoleShell }] = await Promise.all([
    import('@/components/orbit/pages/home/attention-page'), import('@/components/orbit/pages/home/requests-page'), import('@/components/console/console-shell-context.tsx'),
  ])
  function Inspector() { return <aside>{useConsoleShell().inspector}</aside> }
  for (const [page, key] of [[<AttentionPage key="attention" />, 'gateway:beta'], [<RequestsPage key="requests" />, 'pair-1']] as const) {
    for (const [capabilities, offered] of [[MEMBER, false], [PLATFORM_ADMIN, true]] as const) {
      const { container, pushed } = await mount(<ConsoleShellProvider>{page}<Inspector /></ConsoleShellProvider>, capabilities, [server('beta', false)])
      await press(container.querySelector(`[data-orbit-row="${key}"]`)!)
      const inspector = container.querySelector('aside [data-inspector]')
      assert.ok(inspector, `${key} is inspected`)
      const open = [...inspector.querySelectorAll('button')].find((button) => button.textContent === 'Open')
      assert.equal(Boolean(open), offered, key)
      if (open) await press(open)
      assert.equal(pushed.length, offered ? 1 : 0)
      await mounted.pop()!()
    }
  }
})
