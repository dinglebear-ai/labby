import assert from 'node:assert/strict'
import test from 'node:test'

import { installTestDom } from '@/lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '@/lib/auth/session-store'

import type { GatewayMapData } from './use-gateway-map-data'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
function signIn(capabilities: string[]) {
  __setBrowserSessionStateForTests({
    status: 'authenticated', user: { sub: `route-${capabilities.length}` }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: false, projectId: 'project-1',
    authority: {
      schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
      activeOwner: { kind: 'project', id: 'project-1' }, activeProjectId: 'project-1', teams: [], projects: [{ id: 'project-1', role: 'viewer' }],
      capabilities, generation: 1,
    },
  })
}
test.beforeEach(() => signIn(['scope.read', 'scope.use', 'scope.operate', 'scope.create', 'scope.manage', 'platform.manage']))

const server = (name: string, calls: number, connected = true, healthy = true) => ({ id: name, name, calls, failed: 0, connected, healthy, p50Ms: 120 })

async function show(data: Partial<GatewayMapData>) {
  const [{ GatewayRoute }, { renderClient }] = await Promise.all([import('./gateway-route.tsx'), import('@/lib/testing/dom-test-utils.tsx')])
  return renderClient(<GatewayRoute data={{ servers: [], clients: [], slowest: [], gateways: [], loading: false, ...data } as GatewayMapData} />)
}

test('the phone map lists what needs a look first, then the busiest, and links to each server', async () => {
  const view = await show({
    clients: [{ key: 'a', name: 'Claude Code', sessions: 1 }] as GatewayMapData['clients'],
    servers: [server('quiet', 1), server('busy', 90), server('sick', 4, true, false), server('gone', 0, false)] as GatewayMapData['servers'],
  })
  try {
    const rows = [...view.container.querySelectorAll('.orbit-route-servers li')]
    assert.deepEqual(rows.map((row) => row.querySelector('b')?.textContent), ['gone', 'sick', 'busy', 'quiet'])
    // The state is a word, not only the color of the dot.
    assert.equal(rows[0].querySelector('small')?.textContent, 'Offline')
    assert.match(rows[1].querySelector('small')?.textContent ?? '', /^Needs attention · 4 calls/)
    assert.equal(rows[3].querySelector('small')?.textContent, '1 call · 120 ms')
    assert.match(rows[2].querySelector('a')?.getAttribute('href') ?? '', /^\/gateway\/?\?id=busy$/)
    assert.match(view.container.querySelector('.orbit-route-clients')?.textContent ?? '', /Claude Code/)
  } finally { await view.unmount() }
})

test('the phone map folds a long list into one link and says when there is nothing', async () => {
  const many = await show({ servers: Array.from({ length: 11 }, (_, index) => server(`s${index}`, index)) as GatewayMapData['servers'] })
  try {
    assert.equal(many.container.querySelectorAll('.orbit-route-servers li').length, 8)
    assert.equal(many.container.querySelector('.orbit-route-rest')?.textContent, 'All 11 servers')
  } finally { await many.unmount() }
  const none = await show({})
  try {
    assert.match(none.container.textContent ?? '', /No app is connected/)
    assert.match(none.container.textContent ?? '', /No servers yet\. Add a server/)
  } finally { await none.unmount() }
})

test('the phone map does not show a missing read as zero', async () => {
  const view = await show({ servers: [server('one', 0)] as GatewayMapData['servers'], reads: { servers: 'ready', calls: 'failed', clients: 'failed' } })
  try {
    assert.equal(view.container.querySelector('.orbit-route-servers small')?.textContent, 'Connected')
    assert.match(view.container.querySelector('.orbit-route-core')?.textContent ?? '', /— calls a minute/)
    assert.doesNotMatch(view.container.textContent ?? '', /No app is connected/)
    assert.ok(view.container.querySelector('[role="alert"]'))
  } finally { await view.unmount() }
})

test('the phone map names servers without linking to pages this person may not open', async () => {
  signIn([])
  const view = await show({ servers: [server('one', 2)] as GatewayMapData['servers'] })
  try {
    assert.equal(view.container.querySelector('.orbit-route-servers b')?.textContent, 'one')
    assert.equal(view.container.querySelectorAll('a').length, 0)
  } finally { await view.unmount() }
})
