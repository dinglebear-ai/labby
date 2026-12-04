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

test('edges run from each client to the core and from the core to each server', async () => {
  const { view } = await mount(data())
  assert.equal(view.container.querySelectorAll('path.orbit-edge.client').length, 1)
  assert.equal(view.container.querySelectorAll('path.orbit-edge.ok').length, 1)
  assert.equal(view.container.querySelectorAll('path.orbit-edge.off').length, 1)
  await view.unmount()
})

test('a ripple appears when a server receives new calls', async () => {
  const first = data()
  const { view, rerender } = await mount(first)
  assert.equal(view.container.querySelector('[data-ripple]'), null)
  await rerender(data({ servers: [{ ...first.servers[0], calls: 44 }, first.servers[1]] }))
  assert.ok(view.container.querySelector('[data-server="gh"] [data-ripple]'))
  await view.unmount()
})

test('clicking a server opens the inspector and clicking again closes it', async () => {
  const { view, shell } = await mount(data())
  const github = view.container.querySelector<HTMLButtonElement>('[data-server="gh"]')!
  await act(async () => { github.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.ok(shell()?.inspector)
  assert.equal(github.getAttribute('aria-pressed'), 'true')
  await act(async () => { github.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(shell()?.inspector, null)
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
