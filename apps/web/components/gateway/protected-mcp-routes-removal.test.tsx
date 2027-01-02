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

async function mount(page: 'routes' | 'panel' | 'server', routes: unknown[], respond: (action: string) => Response | Promise<Response> | undefined = () => undefined) {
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
  ['routes', async () => { await click('Actions for r1'); await click('Remove protected address') }],
  ['panel', async () => { await click('Remove protected address r1') }],
  ['server', async () => { await click('Remove protected address r1') }],
] as const) {
  test(`removing a protected route asks first on the ${page} view`, async () => {
    const { writes, cleanup } = await mount(page, [route])
    try {
      await open()
      assert.equal(writes.length, 0, 'nothing is removed before confirmation')
      assert.match(dialog()?.textContent ?? '', /settings of r1\b/)
      assert.match(dialog()?.textContent ?? '', /https:\/\/mcp\.example\.test\/alpha/)
      await click('Cancel', dialog()!)
      assert.ok(dialog() === null)
      assert.equal(writes.length, 0)

      await open()
      await click('Remove address', dialog()!)
      assert.deepEqual(writes, [{ action: 'gateway.protected_route.remove', params: { name: 'r1', confirm: true } }])
      assert.ok(dialog() === null)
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
    await click('Remove protected address')
    assert.match(dialog()?.textContent ?? '', /restart/i)
    await click('Remove address', dialog()!)
    assert.match(dialog()?.querySelector('[role="alert"]')?.textContent ?? '', /config is locked/)
    fail = false
    await click('Remove address', dialog()!)
    assert.ok(dialog() === null)
    assert.deepEqual(writes.map((write) => write.action), ['gateway.protected_route.stage_remove', 'gateway.protected_route.stage_remove'])
  } finally { await cleanup() }
})

test('removing the route that was last edited does not reopen the editor', async () => {
  const { writes, cleanup } = await mount('routes', [route])
  try {
    await click('Actions for r1')
    await click('Edit')
    assert.match(document.querySelector('[role="dialog"]')?.textContent ?? '', /Edit address/)
    await click('Close')
    await click('Actions for r1')
    await click('Remove protected address')
    await click('Remove address', dialog()!)
    assert.equal(writes.length, 1)
    assert.ok(document.querySelector('[role="dialog"]') === null)
  } finally { await cleanup() }
})

const change = (base: typeof route | typeof subset, operation: 'add' | 'update' | 'remove') => ({ ...base, restart_required: true, pending_operation: operation })

for (const [name, target, others, expected, denied] of [
  ['a mounted direct route', route, [], /stops working right away/, /restart/],
  ['a disabled route', { ...route, enabled: false }, [], /is off, so no app loses anything/, /right away/],
  ['a mounted loadout route', subset, [], /stops working after the next Labby restart/, /right away/],
  ['a direct route while another change waits', route, [change(subset, 'update')], /stops working after the next Labby restart/, /right away/],
  ['an added route that never mounted', change({ ...subset, name: 'r1' }, 'add'), [], /was not in use yet, so no app needs it/, /lose it/],
  // A staged rename shows the new name as added while the old one still answers.
  ['an added route among other changes', change({ ...subset, name: 'r1' }, 'add'), [change(subset, 'remove')], /the other changes work right away/, /no app needs it/],
  // A direct route staged to a loadout goes offline at once when it is removed.
  ['a route with its own change', change({ ...subset, name: 'r1' }, 'update'), [], /lose it right away, or after the next restart if/, /stops working/],
] as const) {
  test(`the confirmation says when clients lose ${name}`, async () => {
    const { cleanup } = await mount('panel', [target, ...others])
    try {
      await click(`Remove protected address ${target.name}`)
      const text = dialog()?.textContent ?? ''
      assert.match(text, expected)
      assert.doesNotMatch(text, denied)
    } finally { await cleanup() }
  })
}

test('the result of a staged removal says what happened to the route', async () => {
  const { toast } = await import('sonner')
  const said = () => {
    const last = toast.getHistory().at(-1)
    return last && 'title' in last ? String(last.title) : ''
  }
  for (const [operation, restart, expected] of [
    ['add', false, /^The saved change was taken back; no restart is needed\.$/],
    ['add', true, /^The saved change was taken back\. Other address changes still wait/],
    ['update', false, /^Protected address removed; no restart is needed\.$/],
    ['update', true, /^Protected address removal saved\. Restart Labby/],
  ] as const) {
    const { cleanup } = await mount('panel', [change(subset, operation)], (action) => action === 'gateway.protected_route.stage_remove'
      ? Response.json({ route: subset, restart_required: restart, pending_operation: null, restart_note: '' }) : undefined)
    try {
      await click('Remove protected address r2')
      await click('Remove address', dialog()!)
      assert.match(said(), expected)
    } finally { await cleanup() }
  }
})

test('a removal refused because routes changed elsewhere can be confirmed again without a reload', async () => {
  const routes: unknown[] = [route]
  const { writes, cleanup } = await mount('routes', routes, (action) => {
    if (action !== 'gateway.protected_route.remove') return undefined
    routes.push(change(subset, 'add'))
    return Response.json({ kind: 'restart_required', message: 'changes are already staged for restart' }, { status: 409 })
  })
  try {
    await click('Actions for r1')
    await click('Remove protected address')
    assert.match(dialog()?.textContent ?? '', /right away/)
    await click('Remove address', dialog()!)
    assert.match(dialog()?.querySelector('[role="alert"]')?.textContent ?? '', /already staged/)
    assert.match(dialog()?.textContent ?? '', /after the next Labby restart/)
    await click('Remove address', dialog()!)
    assert.deepEqual(writes.map((write) => write.action), ['gateway.protected_route.remove', 'gateway.protected_route.stage_remove'])
    assert.ok(dialog() === null)
  } finally { await cleanup() }
})

test('a save refused because routes changed elsewhere can be saved again without a reload', async () => {
  const routes: unknown[] = [route]
  const saves: string[] = []
  const { cleanup } = await mount('panel', routes, (action) => {
    if (/update/.test(action)) saves.push(action)
    if (action !== 'gateway.protected_route.update') return undefined
    routes.push(change(subset, 'add'))
    return Response.json({ kind: 'restart_required', message: 'changes are already staged for restart' }, { status: 409 })
  })
  try {
    await click('Edit protected address r1')
    await click('Save address')
    assert.match(document.body.textContent ?? '', /already staged/)
    await click('Save address')
    assert.deepEqual(saves, ['gateway.protected_route.update', 'gateway.protected_route.stage_update'])
  } finally { await cleanup() }
})

test('another action that ends does not unlock a removal in progress', async () => {
  const held = new Map<string, (response: Response) => void>()
  const hold = (action: string) => new Promise<Response>((resolve) => { held.set(action, resolve) })
  const { writes, cleanup } = await mount('panel', [route], (action) => /protected_route\.(test|remove)$/.test(action) ? hold(action) : undefined)
  try {
    await click('Edit protected address r1')
    await click('Test')
    await click('Remove protected address r1')
    await click('Remove address', dialog()!)
    await act(async () => { held.get('gateway.protected_route.test')!(Response.json({ ok: true, route, resource: 'r', metadata_url: 'm' })) })
    await settle()
    const confirm = find('Working...', dialog()!) as HTMLButtonElement | undefined
    assert.equal(confirm?.disabled, true)
    assert.equal((find('Cancel', dialog()!) as HTMLButtonElement).disabled, true)
    await act(async () => { held.get('gateway.protected_route.remove')!(Response.json(route)) })
    await settle()
    assert.equal(writes.length, 1)
    assert.ok(dialog() === null)
    assert.equal((find('Remove protected address r1') as HTMLButtonElement).disabled, false)
  } finally { await cleanup() }
})

test('a route already staged for removal offers neither edit nor remove', async () => {
  for (const page of ['server', 'panel'] as const) {
    const { cleanup } = await mount(page, [change(route, 'remove')])
    try {
      for (const label of ['Edit protected address r1', 'Remove protected address r1']) {
        assert.equal((find(label) as HTMLButtonElement | undefined)?.disabled, true, `${label} on ${page}`)
      }
    } finally { await cleanup() }
  }
})

test('a finished smoke check frees the editor controls again', async () => {
  const { cleanup } = await mount('panel', [route], (action) => action === 'proxy.check'
    ? Response.json({ findings: [{ service: 'proxy', check: 'proxy', severity: 'ok', message: 'public endpoint answers' }] }) : undefined)
  try {
    await click('Edit protected address r1')
    await click('Live test')
    assert.match(document.body.textContent ?? '', /public endpoint answers/)
    for (const label of ['Test', 'Live test', 'Save address']) assert.equal((find(label) as HTMLButtonElement).disabled, false, label)
  } finally { await cleanup() }
})
