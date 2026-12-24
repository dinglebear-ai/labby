import assert from 'node:assert/strict'
import test from 'node:test'

import { assertGatewayAuthorityCurrent, captureGatewayAuthority, gatewayRequestInit } from './api/gateway-request.ts'
import { __resetAuthorityContextForTests } from './auth/authority-context.ts'
import { __setBrowserSessionStateForTests, loadBrowserSession, selectSessionWorkspace } from './auth/session-store.ts'

const authority = {
  schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
  activeOwner: { kind: 'team' as const, id: 'team-owner' }, activeTeamId: 'team-owner',
  teams: [
    { id: 'team-owner', role: 'owner', membershipEpoch: 1, policyEpoch: 1 },
    { id: 'team-admin', role: 'admin', membershipEpoch: 1, policyEpoch: 1 },
    { id: 'team-member', role: 'member', membershipEpoch: 1, policyEpoch: 1 },
  ], projects: [], capabilities: ['scope.read'], generation: 7,
} as const

function authenticate() {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'principal-1' }, expiresAt: Date.now() + 10_000, csrfToken: 'csrf', authority })
}

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __resetAuthorityContextForTests()
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

function pendingUntilAborted() {
  globalThis.fetch = async (_input, init) => new Promise<Response>((_resolve, reject) => {
    const signal = init?.signal
    signal?.addEventListener('abort', () => reject(signal.reason), { once: true })
  })
}

/** One request bound to the active workspace, as the metrics client makes them. */
async function workspaceRequest(): Promise<unknown> {
  const authority = captureGatewayAuthority()
  try {
    const response = await fetch('/v1/gateway', gatewayRequestInit('gateway.usage.metrics', {}, undefined, authority.signal))
    const value: unknown = await response.json()
    assertGatewayAuthorityCurrent(authority.generation)
    return value
  } finally {
    authority.finish()
  }
}

test('workspace requests carry the active workspace and are bound to the session authority', async () => {
  authenticate()
  const requests: Request[] = []
  globalThis.fetch = async (input, init) => {
    requests.push(new Request(new URL(String(input), 'http://labby.test'), init))
    return Response.json({})
  }
  await workspaceRequest()
  assert.equal(requests.length, 1)
  const [request] = requests
  assert.equal(request.credentials, 'include')
  assert.equal(request.headers.get('x-labby-team-id'), 'team-owner')
  assert.equal(new URL(request.url).search, '', 'workspace selection must not be carried in the URL')
  assert.equal(request.signal.aborted, false)
})

test('workspace switching aborts stale requests', async () => {
  authenticate()
  pendingUntilAborted()
  const pending = workspaceRequest()
  selectSessionWorkspace({ teamId: 'team-admin' })
  await assert.rejects(pending, error => error instanceof DOMException && error.name === 'AbortError')
})

test('a server-side authority change observed on session refresh aborts stale requests', async () => {
  authenticate()
  pendingUntilAborted()
  const pending = workspaceRequest()
  globalThis.fetch = async () => Response.json({
    authenticated: true, user: { sub: 'principal-1' }, expires_at: 999, csrf_token: 'csrf-2',
    principal_id: 'principal-1', organization_id: 'org-1',
    active_owner: { kind: 'team', id: 'team-owner' }, active_team_id: 'team-owner',
    teams: [{ id: 'team-owner', role: 'member', membership_epoch: 2, policy_epoch: 1 }], projects: [],
    capabilities: ['scope.read'], authority_generation: 8,
  })
  await loadBrowserSession()
  await assert.rejects(pending, error => error instanceof DOMException && error.name === 'AbortError')
})

test('a transport-only session refresh does not abort in-flight workspace requests', async () => {
  authenticate()
  let release: ((response: Response) => void) | undefined
  globalThis.fetch = async (input, init) => {
    if (input === '/auth/session') {
      return Response.json({
        authenticated: true, user: { sub: 'principal-1' }, expires_at: 999, csrf_token: 'csrf-rotated',
        principal_id: 'principal-1', organization_id: 'org-1',
        active_owner: { kind: 'team', id: 'team-owner' }, active_team_id: 'team-owner',
        teams: authority.teams.map(team => ({ id: team.id, role: team.role, membership_epoch: team.membershipEpoch, policy_epoch: team.policyEpoch })), projects: [],
        capabilities: ['scope.read'], authority_generation: 7,
      })
    }
    return new Promise<Response>((resolve, reject) => {
      release = resolve
      init?.signal?.addEventListener('abort', () => reject(init.signal?.reason), { once: true })
    })
  }
  const pending = workspaceRequest()
  await loadBrowserSession()
  release?.(Response.json({ calls: 1 }))
  assert.deepEqual(await pending, { calls: 1 })
})
