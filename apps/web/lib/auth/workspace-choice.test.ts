import assert from 'node:assert/strict'
import test from 'node:test'

import { installTestDom } from '../testing/dom-install.ts'
import { __setBrowserSessionStateForTests, getBrowserSessionContextIdentity, getBrowserSessionEpoch, getBrowserSessionState, getSessionAuthority, getSessionProjectId, loadBrowserSession, logoutBrowserSession, selectSessionWorkspace } from './session-store.ts'

installTestDom()
const KEY = 'labby:workspace-choice:v1'
const originalFetch = globalThis.fetch
const sessionStorageProperty = Object.getOwnPropertyDescriptor(window, 'sessionStorage')

function payload(overrides: Record<string, unknown> = {}) {
  return {
    authenticated: true, authority_state: 'ready', user: { sub: 'ada' }, expires_at: 999, csrf_token: 'csrf', project_id: null,
    owner: { kind: 'personal', id: 'principal-ada' }, organization_id: 'org-1',
    teams: [{ id: 'team-a', role: 'member', membership_epoch: 1, policy_epoch: 1 }],
    projects: [{ id: 'project-1', role: 'member', name: 'Project One' }, { id: 'project-2', role: 'member' }],
    capabilities: ['scope.read'], authority_generation: 5,
    ...overrides,
  }
}
function serve(overrides: Record<string, unknown> = {}, status = 200) {
  globalThis.fetch = async () => Response.json(payload(overrides), { status })
}
/** A reloaded page has new module state and the tab's own `sessionStorage`. */
async function reload() {
  __setBrowserSessionStateForTests({ status: 'loading' })
  return loadBrowserSession()
}
const unavailable = () => {
  const state = getBrowserSessionState()
  return state.status === 'authenticated' ? state.unavailableWorkspace : undefined
}

test.beforeEach(async () => {
  window.sessionStorage.clear()
  serve()
  await reload()
})
test.afterEach(() => {
  if (sessionStorageProperty) Object.defineProperty(window, 'sessionStorage', sessionStorageProperty)
  else Reflect.deleteProperty(window, 'sessionStorage')
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

test('team, project and combined choices come back with the authority the server just sent', async () => {
  for (const selection of [{ teamId: 'team-a' }, { projectId: 'project-1' }, { teamId: 'team-a', projectId: 'project-2' }]) {
    const chosen = selectSessionWorkspace(selection)
    serve({ capabilities: ['scope.read', 'platform.manage'], authority_generation: 6 })
    await reload()
    const restored = getSessionAuthority()
    assert.deepEqual(restored?.activeOwner, chosen.activeOwner)
    assert.equal(restored?.activeTeamId, chosen.activeTeamId)
    assert.equal(getSessionProjectId(), chosen.activeProjectId)
    assert.equal(restored?.generation, 6, 'only the selection is kept, never the authority around it')
    assert.deepEqual(restored?.capabilities, ['platform.manage', 'scope.read'])
  }
})

test('a session refresh keeps the workspace and leaves requests bound to it running', async () => {
  selectSessionWorkspace({ projectId: 'project-1' })
  const [identity, epoch] = [getBrowserSessionContextIdentity(), getBrowserSessionEpoch()]
  serve({ csrf_token: 'rotated' })
  await loadBrowserSession()
  assert.equal(getBrowserSessionContextIdentity(), identity)
  assert.equal(getBrowserSessionEpoch(), epoch)
})

test('a workspace chosen while the session is being read wins over that read', async () => {
  selectSessionWorkspace({ projectId: 'project-1' })
  const read = loadBrowserSession()
  selectSessionWorkspace({ projectId: 'project-2' })
  await read
  assert.equal(getSessionProjectId(), 'project-2')
  await reload()
  assert.equal(getSessionProjectId(), 'project-2')
})

test('Personal is a choice too when the server starts the session elsewhere', async () => {
  serve({ principal_id: 'principal-ada', owner: { kind: 'team', id: 'team-a' }, active_team_id: 'team-a' })
  await reload()
  selectSessionWorkspace({})
  await reload()
  assert.deepEqual(getSessionAuthority()?.activeOwner, { kind: 'personal', id: 'principal-ada' })
})

test('a withdrawn workspace is reported by the name it was chosen by and then forgotten', async () => {
  selectSessionWorkspace({ teamId: 'team-a', projectId: 'project-1' })
  serve({ projects: [] })
  await reload()
  assert.equal(unavailable(), 'Project One')
  assert.deepEqual(getSessionAuthority()?.activeOwner, { kind: 'personal', id: 'principal-ada' })
  assert.equal(getSessionAuthority()?.activeTeamId, undefined, 'half of a choice is not applied')
  assert.equal(window.sessionStorage.getItem(KEY), null)
  serve()
  await reload()
  assert.equal(unavailable(), undefined)
  assert.equal(getSessionProjectId(), undefined, 'access that returns later does not move the tab by itself')
})

test('the choice belongs to one identity', async () => {
  for (const [who, other] of [
    ['another account', { user: { sub: 'bea' } }],
    ['another principal', { owner: { kind: 'personal', id: 'principal-bea' } }],
    ['another organization', { organization_id: 'org-2' }],
    ['a session the server bound to a project', { project_id: 'project-2' }],
  ] as const) {
    serve()
    await reload()
    selectSessionWorkspace({ projectId: 'project-1' })
    serve(other)
    // Without a reload first: the account can change in another tab.
    await loadBrowserSession()
    assert.notEqual(getSessionProjectId(), 'project-1', who)
    assert.equal(unavailable(), undefined, who)
    assert.equal(window.sessionStorage.getItem(KEY), null, who)
  }
})

test('signing out forgets the choice, even when the server does not confirm it', async () => {
  selectSessionWorkspace({ projectId: 'project-1' })
  globalThis.fetch = async () => { throw new TypeError('offline') }
  await assert.rejects(logoutBrowserSession())
  assert.equal(window.sessionStorage.getItem(KEY), null)
  serve()
  await loadBrowserSession()
  assert.equal(getSessionProjectId(), undefined)
})

test('an expired session, an outage and a setup state leave the choice for the next good read', async () => {
  selectSessionWorkspace({ projectId: 'project-1' })
  for (const failure of [
    () => serve({}, 401),
    () => serve({}, 503),
    () => { globalThis.fetch = async () => { throw new TypeError('offline') } },
    () => serve({ authority_state: 'transport', owner: null, organization_id: null, authority_generation: null, teams: [], projects: [], capabilities: [] }),
  ]) {
    failure()
    await reload()
    assert.equal(getSessionProjectId(), undefined)
    assert.equal(unavailable(), undefined)
  }
  serve()
  await reload()
  assert.equal(getSessionProjectId(), 'project-1')
})

test('stored text that is not a choice is ignored and removed', async () => {
  selectSessionWorkspace({ projectId: 'project-1' })
  const stored = JSON.parse(window.sessionStorage.getItem(KEY)!)
  for (const text of ['', '{', 'null', '7', '[]', '{}', JSON.stringify({ ...stored, projectId: 7 }), JSON.stringify({ ...stored, teamId: ' ' }), JSON.stringify({ ...stored, name: undefined }), 'x'.repeat(100_000)]) {
    window.sessionStorage.setItem(KEY, text)
    const state = await reload()
    assert.equal(state.status, 'authenticated')
    assert.equal(getSessionProjectId(), undefined)
    assert.equal(unavailable(), undefined)
    assert.equal(window.sessionStorage.getItem(KEY), null)
  }
})

test('a choice the full storage cannot take is not replaced by the older one after the reload', async () => {
  selectSessionWorkspace({ projectId: 'project-1' })
  const stored = new Map([[KEY, window.sessionStorage.getItem(KEY)!]])
  Object.defineProperty(window, 'sessionStorage', { configurable: true, value: {
    getItem: (key: string) => stored.get(key) ?? null,
    removeItem: (key: string) => { stored.delete(key) },
    setItem: () => { throw new DOMException('Storage is full', 'QuotaExceededError') },
  } })
  selectSessionWorkspace({ projectId: 'project-2' })
  assert.equal(getSessionProjectId(), 'project-2')
  await reload()
  assert.equal(getSessionProjectId(), undefined)
})

test('a browser that refuses storage still switches and keeps the workspace until the reload', async () => {
  Object.defineProperty(window, 'sessionStorage', { configurable: true, get() { throw new Error('Storage denied') } })
  selectSessionWorkspace({ projectId: 'project-1' })
  await loadBrowserSession()
  assert.equal(getSessionProjectId(), 'project-1')
  await reload()
  assert.equal(getSessionProjectId(), undefined)
  await assert.doesNotReject(logoutBrowserSession())
})
