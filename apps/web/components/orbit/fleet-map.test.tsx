import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

import { buildFleetModel, type FleetServer } from '../../lib/fleet/fleet-model.ts'
import type { FleetMapData } from './use-fleet-map-data.ts'

const servers: FleetServer[] = [
  { id: 'gh', name: 'github', connected: true, healthy: true, calls: 5, failed: 0, avgMs: 90 },
  { id: 'ln', name: 'linear', connected: true, healthy: true, calls: 2, failed: 0, avgMs: 40 },
]

function fleet(origin = '100.64.0.7'): FleetMapData {
  return {
    model: buildFleetModel({
      clients: [],
      edges: [
        { inboundActor: 'sub:a', clientName: 'Claude Code', networkOrigin: origin, upstream: 'github', calls: 5, failed: 0, avgMs: 90 },
        { inboundActor: 'sub:b', clientName: 'Codex', networkOrigin: '100.64.0.8', upstream: 'linear', calls: 2, failed: 0, avgMs: 40 },
      ],
      servers,
    }),
    truncated: false,
    loading: false,
  }
}

async function mount(initial: FleetMapData) {
  const [{ FleetMap }, { ConsoleShellProvider, useConsoleShell }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('./fleet-map.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  let shell: ReturnType<typeof useConsoleShell> | undefined
  function Probe() {
    shell = useConsoleShell()
    return null
  }
  const tree = (value: FleetMapData) => (
    <ShellRoute pathname="/">
      <ConsoleShellProvider>
        <Probe />
        <FleetMap data={value} width={1360} height={900} />
      </ConsoleShellProvider>
    </ShellRoute>
  )
  document.body.replaceChildren()
  const view = await renderClient(tree(initial))
  return { view, rerender: (value: FleetMapData) => view.rerender(tree(value)), shell: () => shell }
}

const click = async (element: Element | null) => {
  assert.ok(element)
  await act(async () => { element.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
}

test('one node per device, agent and server', async () => {
  const { view } = await mount(fleet())
  assert.equal(view.container.querySelectorAll('[data-device]').length, 2)
  assert.equal(view.container.querySelectorAll('[data-agent]').length, 2)
  assert.equal(view.container.querySelectorAll('[data-server]').length, 2)
  await view.unmount()
})

test('the fleet core and edges are drawn as the gateway map draws them', async () => {
  const { view } = await mount(fleet())
  assert.ok(view.container.querySelector('.orbit-core-disc'))
  assert.equal(view.container.querySelectorAll('.orbit-spin').length, 3)
  assert.equal(view.container.querySelectorAll('.orbit-edge.flow').length, 0)
  assert.ok(view.container.querySelectorAll('[data-particle]').length > 0)
  assert.equal(view.container.querySelector('.orbit-core-label')?.textContent, 'labby-gateway')
  await view.unmount()
})

test('selecting a device dims what it does not reach and shows its agents', async () => {
  const { view } = await mount(fleet())
  await click(view.container.querySelector('[data-device="100.64.0.7"]'))
  assert.equal(view.container.querySelector('[data-device="100.64.0.8"]')?.getAttribute('data-dim'), '1')
  assert.equal(view.container.querySelector('[data-server="ln"]')?.getAttribute('data-dim'), '1')
  assert.equal(view.container.querySelector('[data-server="gh"]')?.hasAttribute('data-dim'), false)
  assert.match(view.container.querySelector('[data-callout]')?.textContent ?? '', /AGENTS ON THIS DEVICE[\s\S]*Claude Code/)
  await view.unmount()
})

test('a device let go with Escape opens again on the next click', async () => {
  const { view, shell } = await mount(fleet())
  const device = view.container.querySelector('[data-device="100.64.0.7"]')
  await click(device)
  // The shell closes the inspector on Escape without asking the map.
  await act(async () => { shell()?.setInspector(null) })
  assert.equal(device?.getAttribute('aria-pressed'), 'false')
  await click(device)
  assert.equal(device?.getAttribute('aria-pressed'), 'true')
  assert.ok(shell()?.inspector)
  await view.unmount()
})

test('layer chips toggle aria-pressed and remove a column', async () => {
  const { view } = await mount(fleet())
  const agents = view.container.querySelector('[data-layer="agents"]')
  assert.equal(agents?.getAttribute('aria-pressed'), 'true')
  await click(agents)
  assert.equal(agents?.getAttribute('aria-pressed'), 'false')
  assert.equal(view.container.querySelectorAll('[data-agent]').length, 0)
  await view.unmount()
})

test('a new workspace\'s rows replace every old node', async () => {
  const { view, rerender } = await mount(fleet('100.64.0.7'))
  await rerender({ model: buildFleetModel({ clients: [], edges: [], servers: [] }), truncated: false, loading: false })
  assert.equal(view.container.querySelectorAll('[data-device], [data-agent], [data-server]').length, 0)
  await view.unmount()
})
