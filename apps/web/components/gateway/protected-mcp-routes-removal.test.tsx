import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { installTestDom } from '../../lib/testing/dom-install.ts'

// Radix resolves its DOM shims at module load, so the window comes first.
const testWindow = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: testWindow })
for (const key of ['NodeFilter', 'HTMLInputElement', 'InputEvent'] as const) {
  Object.defineProperty(globalThis, key, { configurable: true, value: testWindow[key] })
}

const route = {
  name: 'r1', enabled: true, public_host: 'mcp.example.test', public_path: '/alpha', upstream: 'alpha',
  backend_url: '', scopes: ['mcp:read'], health_path: null,
}
const subset = { ...route, name: 'r2', public_path: '/beta', upstream: null, target: { kind: 'gateway_subset', loadout: 'daily' } }

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
const find = (label: string, within: ParentNode = document) => [...within.querySelectorAll<HTMLElement>('button,[role="menuitem"]')]
  .find((node) => node.getAttribute('aria-label') === label || node.textContent?.trim() === label)
const dialog = () => document.querySelector<HTMLElement>('[role="alertdialog"]')

async function click(label: string, within?: ParentNode) {
  const target = find(label, within)
  assert.ok(target, `missing ${label}`)
  await act(async () => {
    if (target.hasAttribute('aria-haspopup')) target.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }))
    else target.click()
  })
  await settle()
}

async function mount(page: 'routes' | 'panel' | 'server', routes: unknown[], respond: (action: string) => Response | undefined = () => undefined) {
  document.body.replaceChildren()
  const [{ SWRConfig }, { renderClient }, { SidebarProvider }, { RoutesPage }, { ProtectedMcpRoutesPanel }] = await Promise.all([
    import('swr'), import('../../lib/testing/dom-test-utils.tsx'), import('../ui/sidebar'),
    import('../orbit/pages/gateway/routes-page'), import('./protected-mcp-routes-panel'),
  ])
  const writes: Array<{ action: string; params: Record<string, unknown> }> = []
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_input, init) => {
    const body = JSON.parse(String(init?.body ?? '{}'))
    if (/remove/.test(body.action)) writes.push(body)
    const custom = respond(body.action)
    if (custom) return custom
    if (body.action === 'gateway.protected_route.list_state') return Response.json(routes)
    if (body.action === 'gateway.protected_route.stage_remove') return Response.json({ route: subset, restart_required: true, pending_operation: 'remove', restart_note: '' })
    return Response.json([])
  }) as typeof fetch
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <SidebarProvider>{page === 'routes' ? <RoutesPage /> : <ProtectedMcpRoutesPanel upstreamNames={page === 'server' ? ['alpha'] : undefined} />}</SidebarProvider>
    </SWRConfig>,
  )
  await settle()
  return { writes, cleanup: async () => { await view.unmount(); globalThis.fetch = originalFetch } }
}

for (const [page, open] of [
  ['routes', async () => { await click('Actions for r1'); await click('Remove protected route') }],
  ['panel', async () => { await click('Remove protected route r1') }],
  ['server', async () => { await click('Remove') }],
] as const) {
  test(`removing a protected route asks first on the ${page} view`, async () => {
    const { writes, cleanup } = await mount(page, [route])
    try {
      await open()
      assert.equal(writes.length, 0, 'nothing is removed before confirmation')
      assert.match(dialog()?.textContent ?? '', /configuration of r1\b/)
      assert.match(dialog()?.textContent ?? '', /https:\/\/mcp\.example\.test\/alpha/)
      await click('Cancel', dialog()!)
      assert.equal(dialog(), null)
      assert.equal(writes.length, 0)

      await open()
      await click('Remove route', dialog()!)
      assert.deepEqual(writes, [{ action: 'gateway.protected_route.remove', params: { name: 'r1', confirm: true } }])
      assert.equal(dialog(), null)
    } finally { await cleanup() }
  })
}

test('a loadout route says the removal waits for a restart, and a failed removal keeps the dialog', async () => {
  let fail = true
  const { writes, cleanup } = await mount('routes', [subset], (action) => (
    fail && action === 'gateway.protected_route.stage_remove' ? Response.json({ kind: 'internal_error', message: 'config is locked' }, { status: 500 }) : undefined
  ))
  try {
    await click('Actions for r2')
    await click('Remove protected route')
    assert.match(dialog()?.textContent ?? '', /restart/i)
    await click('Remove route', dialog()!)
    assert.match(dialog()?.querySelector('[role="alert"]')?.textContent ?? '', /config is locked/)
    fail = false
    await click('Remove route', dialog()!)
    assert.equal(dialog(), null)
    assert.deepEqual(writes.map((write) => write.action), ['gateway.protected_route.stage_remove', 'gateway.protected_route.stage_remove'])
  } finally { await cleanup() }
})

test('removing the route that was last edited does not reopen the editor', async () => {
  const { writes, cleanup } = await mount('routes', [route])
  try {
    await click('Actions for r1')
    await click('Edit')
    assert.match(document.querySelector('[role="dialog"]')?.textContent ?? '', /Edit route/)
    await click('Close')
    await click('Actions for r1')
    await click('Remove protected route')
    await click('Remove route', dialog()!)
    assert.equal(writes.length, 1)
    assert.equal(document.querySelector('[role="dialog"]'), null)
  } finally { await cleanup() }
})
