import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

import type { GatewayMapData } from './use-gateway-map-data.ts'

const data = (overrides: Partial<GatewayMapData> = {}): GatewayMapData => ({
  servers: [
    { id: 'gh', name: 'github', connected: true, healthy: true, calls: 41, failed: 0, avgMs: 120 },
    { id: 'px', name: 'plex', connected: false, healthy: false, calls: 0, failed: 0 },
  ],
  clients: [{ key: 'a', name: 'Claude Code' }],
  slowest: [{ upstream: 'github', tool: 'search_code', avgMs: 900 }],
  gateways: [],
  loading: false,
  ...overrides,
})

async function mount(initial: GatewayMapData, withShell = true) {
  const [{ GatewayMap }, { ConsoleShellProvider, useConsoleShell }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('./gateway-map.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  let shell: ReturnType<typeof useConsoleShell> | undefined
  function Probe() {
    shell = useConsoleShell()
    return null
  }
  const tree = (value: GatewayMapData) => (
    <ShellRoute pathname="/">
      {withShell ? (
        <ConsoleShellProvider>
          <Probe />
          <GatewayMap data={value} width={1360} height={900} />
        </ConsoleShellProvider>
      ) : <GatewayMap data={value} width={1360} height={900} />}
    </ShellRoute>
  )
  document.body.replaceChildren()
  const view = await renderClient(tree(initial))
  return { view, rerender: (value: GatewayMapData) => view.rerender(tree(value)), shell: () => shell }
}

test('each server is a labelled node and offline servers say so', async () => {
  const { view } = await mount(data())
  const github = view.container.querySelector('[data-server="gh"]')
  assert.equal(github?.getAttribute('aria-label'), 'github, 41 calls, 120 ms')
  assert.equal(view.container.querySelector('[data-server="px"]')?.getAttribute('aria-label'), 'plex, offline')
  assert.equal(view.container.querySelectorAll('[data-client]').length, 1)
  await view.unmount()
})

test('multi-session fallback client orbs stay bounded while showing the full count', async (t) => {
  const { view } = await mount(data({ clients: [
    { key: 'one', name: 'Sample client one' },
    { key: 'many', name: 'Sample client many', sessions: 60 },
    { key: 'logo', name: 'Claude Code', sessions: 60 },
  ] }))
  t.after(() => view.unmount())
  const one = view.container.querySelector<HTMLElement>('[data-client="one"] .orbit-orb')
  const many = view.container.querySelector<HTMLElement>('[data-client="many"] .orbit-orb')
  assert.equal(one?.style.width, '12px')
  assert.equal(one?.style.height, '12px')
  assert.equal(many?.style.width, '40px')
  assert.equal(many?.style.height, '40px')
  assert.equal(view.container.querySelector('[data-client="many"] small')?.textContent, '60')
  assert.ok(view.container.querySelector('[data-client="logo"] [data-client-logo]'))
  assert.equal(view.container.querySelector('[data-client="logo"] small')?.textContent, '60')
})

test('edges run from each client to the core and from the core to each server', async () => {
  const { view } = await mount(data())
  assert.equal(view.container.querySelectorAll('path.orbit-edge.client').length, 1)
  assert.equal(view.container.querySelectorAll('path.orbit-edge.ok').length, 1)
  assert.equal(view.container.querySelectorAll('path.orbit-edge.off').length, 1)
  await view.unmount()
})

test('servers label their p50 and pulse continuously, as in the prototype', async () => {
  const { view } = await mount(data({ servers: [{ id: 'gh', name: 'github', connected: true, healthy: true, calls: 41, failed: 0, avgMs: 120, p50Ms: 180 }] }))
  const github = view.container.querySelector('[data-server="gh"]')
  assert.equal(github?.getAttribute('aria-label'), 'github, 41 calls, 180 ms')
  assert.equal(github?.querySelector('small')?.textContent, '180 ms')
  assert.ok(github?.querySelector('[data-ripple]'))
  await view.unmount()
})

test('packets travel every live edge, one per client session, and never an offline one', async () => {
  const { view } = await mount(data({ clients: [{ key: 'a', name: 'Claude Code', sessions: 2 }] }))
  assert.equal(view.container.querySelectorAll('[data-particle="server"]').length, 1)
  assert.equal(view.container.querySelectorAll('[data-particle="client"]').length, 2)
  assert.equal(view.container.querySelector('[data-client]')?.querySelector('small')?.textContent, '2')
  await view.unmount()
})

test('the core reads calls per minute and the gateway p50', async () => {
  const { view } = await mount(data({ p50Ms: 142 }))
  assert.equal(view.container.querySelector('[data-core-meta]')?.textContent, '0.7 calls a minute · usually 142 ms')
  assert.equal(view.container.querySelector('.orbit-map-hint')?.textContent, 'Closer = faster · bigger = busier · click any node')
  await view.unmount()
})

test('the home count uses the full measured window independently of visible server nodes', async () => {
  const { view, rerender } = await mount(data({ totalCalls: 120 }))
  try {
    assert.equal(view.container.querySelector('.orbit-hero-num')?.textContent, '120')
    assert.equal(view.container.querySelector('[data-core-meta]')?.textContent, '2 calls a minute')
    assert.match(view.container.querySelector('[data-server="gh"]')?.getAttribute('aria-label') ?? '', /41 calls/)
    await rerender(data({ totalCalls: 0, servers: [] }))
    assert.equal(view.container.querySelector('.orbit-hero-num')?.textContent, '0')
    await rerender(data({ totalCalls: 120, reads: { servers: 'ready', calls: 'failed', clients: 'ready' } }))
    assert.equal(view.container.querySelector('.orbit-hero-num')?.textContent, '—')
  } finally { await view.unmount() }
})

test('the measured hour labels calls from servers outside the current server list', async () => {
  const { view, rerender } = await mount(data({ totalCalls: 120, unlistedServerCalls: 79 }))
  try {
    assert.equal(view.container.querySelector('.orbit-hero-num')?.textContent, '120')
    assert.equal(view.container.querySelector('[data-core-meta]')?.textContent, '2 calls a minute')
    assert.match(view.container.querySelector('.orbit-hero')?.textContent ?? '', /79 calls to servers not in this list/)
    assert.equal(view.container.querySelectorAll('[data-server]').length, 2)
    await rerender(data({ totalCalls: 120, unlistedServerCalls: 0 }))
    assert.doesNotMatch(view.container.querySelector('.orbit-hero')?.textContent ?? '', /not in this list/)
    await rerender(data({ totalCalls: 120, unlistedServerCalls: 79, reads: { servers: 'failed', calls: 'ready', clients: 'ready' } }))
    assert.doesNotMatch(view.container.querySelector('.orbit-hero')?.textContent ?? '', /not in this list/)
  } finally { await view.unmount() }
})

test('attention notes stack on the map and link to their page', async () => {
  const { GatewayMap } = await import('./gateway-map.tsx')
  const { renderClient } = await import('@/lib/testing/dom-test-utils.tsx')
  document.body.replaceChildren()
  const view = await renderClient(<GatewayMap data={data()} width={1360} height={900} notes={[{ id: 'px', title: 'plex is offline', meta: 'disconnected', tone: 'error', href: '/attention' }]} />)
  const note = view.container.querySelector<HTMLAnchorElement>('[data-map-note="px"]')
  assert.equal(note?.getAttribute('href'), '/attention')
  assert.match(note?.textContent ?? '', /plex is offline/)
  await view.unmount()
})

test('clicking a server opens the inspector and clicking again closes it', async () => {
  const { view, shell } = await mount(data())
  const github = view.container.querySelector<HTMLButtonElement>('[data-server="gh"]')!
  await act(async () => { github.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.ok(shell()?.inspector)
  assert.ok(view.container.querySelector('[data-moon-ring="gh"]'), 'a selected server wears the moon ring')
  assert.equal(github.getAttribute('aria-pressed'), 'true')
  await act(async () => { github.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(shell()?.inspector, null)
  await view.unmount()
})

test('a server let go with Escape opens again on the next click', async () => {
  const { view, shell } = await mount(data())
  const github = view.container.querySelector('[data-server="gh"]')
  const click = () => act(async () => { github?.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  await click()
  assert.equal(github?.getAttribute('aria-pressed'), 'true')
  // The shell closes the inspector on Escape without asking the map.
  await act(async () => { shell()?.setInspector(null) })
  assert.equal(github?.getAttribute('aria-pressed'), 'false')
  await click()
  assert.equal(github?.getAttribute('aria-pressed'), 'true')
  assert.ok(shell()?.inspector)
  await view.unmount()
})

test('clicking the core opens the gateway inspector', async () => {
  const { view, shell } = await mount(data())
  const core = view.container.querySelector<HTMLButtonElement>('[data-core]')!
  assert.equal(core.getAttribute('aria-label'), 'Labby gateway')
  await act(async () => { core.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.ok(shell()?.inspector)
  assert.equal(core.getAttribute('aria-pressed'), 'true')
  await act(async () => { core.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(shell()?.inspector, null)
  await view.unmount()
})

test('clicking a client opens its inspector and lights only its edge', async () => {
  const { view, shell } = await mount(data({ clients: [{ key: 'a', name: 'Claude Code', sessions: 2 }, { key: 'b', name: 'Codex', sessions: 1 }] }))
  const claude = view.container.querySelector<HTMLButtonElement>('[data-client="a"]')!
  await act(async () => { claude.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.ok(shell()?.inspector)
  assert.equal(claude.getAttribute('aria-pressed'), 'true')
  const edges = [...view.container.querySelectorAll('path.orbit-edge.client')]
  assert.deepEqual(edges.map((edge) => edge.hasAttribute('data-dim')), [false, true])
  await view.unmount()
})

test('a server note selects that server on the map instead of navigating', async () => {
  const { GatewayMap } = await import('./gateway-map.tsx')
  const [{ ConsoleShellProvider, useConsoleShell }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  let shell: ReturnType<typeof useConsoleShell> | undefined
  function Probe() { shell = useConsoleShell(); return null }
  document.body.replaceChildren()
  const view = await renderClient(
    <ShellRoute pathname="/"><ConsoleShellProvider><Probe />
      <GatewayMap data={data()} width={1360} height={900} notes={[{ id: 'px', title: 'plex is offline', meta: 'disconnected', tone: 'error', href: '/gateway?id=px', serverId: 'px' }]} />
    </ConsoleShellProvider></ShellRoute>,
  )
  const note = view.container.querySelector<HTMLButtonElement>('button[data-map-note="px"]')!
  await act(async () => { note.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.ok(shell?.inspector)
  assert.equal(view.container.querySelector('[data-server="px"]')?.getAttribute('aria-pressed'), 'true')
  await view.unmount()
})

test('a ?server= link opens that server on the map', async () => {
  const [{ GatewayMap }, { ConsoleShellProvider, useConsoleShell }, { renderClient }, { ShellRoute }, { SearchParamsContext }] = await Promise.all([
    import('./gateway-map.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
    import('next/dist/shared/lib/hooks-client-context.shared-runtime'),
  ])
  let shell: ReturnType<typeof useConsoleShell> | undefined
  function Probe() { shell = useConsoleShell(); return null }
  document.body.replaceChildren()
  const view = await renderClient(
    <ShellRoute pathname="/"><SearchParamsContext.Provider value={new URLSearchParams('server=gh') as never}><ConsoleShellProvider><Probe />
      <GatewayMap data={data()} width={1360} height={900} />
    </ConsoleShellProvider></SearchParamsContext.Provider></ShellRoute>,
  )
  await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
  assert.ok(shell?.inspector)
  assert.equal(view.container.querySelector('[data-server="gh"]')?.getAttribute('aria-pressed'), 'true')
  await view.unmount()
})

test('a large gateway shows its busy servers and one pill for the idle rest', async () => {
  const servers = [
    { id: 'gh', name: 'github', connected: true, healthy: true, calls: 41, failed: 0 },
    ...Array.from({ length: 20 }, (_, index) => ({ id: `idle${index}`, name: `idle-${index}`, connected: true, healthy: true, calls: 0, failed: 0 })),
  ]
  const { view } = await mount(data({ servers }))
  assert.equal(view.container.querySelectorAll('[data-server]').length, 1)
  const pill = view.container.querySelector<HTMLAnchorElement>('[data-hidden-servers]')
  assert.equal(pill?.textContent, '+20 idle servers')
  assert.equal(pill?.getAttribute('href'), '/gateways')
  await view.unmount()
})

test('an empty gateway links to the servers page', async () => {
  const { view } = await mount(data({ servers: [], clients: [] }))
  assert.equal(view.container.querySelector('.orbit-map-empty a')?.getAttribute('href'), '/gateways')
  await view.unmount()
})

test('no NaN reaches an attribute when every server is offline', async () => {
  const { view } = await mount(data({ servers: [{ id: 'a', name: 'a', connected: false, healthy: false, calls: 0, failed: 0 }], clients: [] }))
  assert.doesNotMatch(view.container.innerHTML, /NaN/)
  await view.unmount()
})
