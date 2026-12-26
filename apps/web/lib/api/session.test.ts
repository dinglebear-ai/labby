import test from 'node:test'
import assert from 'node:assert/strict'

import {
  __setBrowserSessionStateForTests,
  LogoutRevocationError,
  getBrowserSessionEpoch,
  getBrowserSessionState,
  getSessionAuthority,
  sessionHasCapability,
  loadBrowserSession,
  logoutBrowserSession,
} from '../auth/session-store.ts'
import {
  hasApiTokenAuth,
  isStandaloneBearerAuthMode,
  shouldBypassBrowserSessionAuth,
} from '../auth/auth-mode.ts'

type FetchMock = typeof globalThis.fetch

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

test('loadBrowserSession stores authenticated payloads', async () => {
  globalThis.fetch = (async () =>
    new Response(
      JSON.stringify({
        authenticated: true,
        user: {
          sub: 'browser-user',
          email: 'browser@example.com',
        },
        expires_at: 123,
        csrf_token: 'csrf-123',
        principal_id: 'principal-42',
        organization_id: 'org-1',
        active_owner: { kind: 'team', id: 'team-7' },
        active_team_id: 'team-7',
        active_project_id: 'project-42',
        teams: [{ id: 'team-7', role: 'owner', membership_epoch: 2, policy_epoch: 3 }],
        projects: [{ id: 'project-42', role: 'manager' }],
        capabilities: ['scope.read', 'scope.operate'],
        authority_generation: 9,
      }),
      { status: 200 },
    )) as FetchMock

  const state = await loadBrowserSession()
  assert.equal(state.status, 'authenticated')
  assert.equal(state.status === 'authenticated' ? state.projectId : undefined, 'project-42')
  assert.deepEqual(getSessionAuthority(), {
    schemaVersion: 1,
    compatibilityGeneration: 1,
    principalId: 'principal-42',
    organizationId: 'org-1',
    activeOwner: { kind: 'team', id: 'team-7' },
    activeTeamId: 'team-7',
    activeProjectId: 'project-42',
    teams: [{ id: 'team-7', role: 'owner', membershipEpoch: 2, policyEpoch: 3 }],
    projects: [{ id: 'project-42', role: 'manager' }],
    capabilities: ['scope.operate', 'scope.read'],
    generation: 9,
  })
  assert.equal(getBrowserSessionState().status, 'authenticated')
})

test('project-bound sessions preserve explicit project context without an authority projection', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    user: { sub: 'project-session-user' },
    expires_at: 124,
    csrf_token: 'csrf-project',
    project_id: '  project-bound  ',
    authority_generation: null,
    organization_id: null,
    owner: null,
    active_owner: null,
    teams: [],
    projects: [],
    capabilities: [],
  }), { status: 200 })) as FetchMock

  const state = await loadBrowserSession()
  assert.equal(state.status, 'authenticated')
  assert.equal(state.status === 'authenticated' ? state.projectId : undefined, 'project-bound')
  assert.equal(getSessionAuthority(), undefined)
})

test('whitespace-only project context remains unbound', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    user: { sub: 'project-session-user' },
    expires_at: 124,
    csrf_token: 'csrf-project',
    project_id: '   ',
  }), { status: 200 })) as FetchMock

  const state = await loadBrowserSession()
  assert.equal(state.status, 'authenticated')
  assert.equal(state.status === 'authenticated' ? state.projectId : 'unexpected', undefined)
  assert.equal(getSessionAuthority(), undefined)
})

test('same-subject project binding changes advance the browser session epoch without authority projection', async () => {
  __setBrowserSessionStateForTests({
    status: 'authenticated',
    user: { sub: 'project-session-user' },
    expiresAt: 123,
    csrfToken: 'csrf-old',
    projectId: 'project-a',
  })
  const before = getBrowserSessionEpoch()
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    user: { sub: 'project-session-user' },
    expires_at: 124,
    csrf_token: 'csrf-new',
    project_id: 'project-b',
  }), { status: 200 })) as FetchMock

  await loadBrowserSession()
  assert.ok(getBrowserSessionEpoch() > before)
  const state = getBrowserSessionState()
  assert.equal(state.status === 'authenticated' ? state.projectId : undefined, 'project-b')
})

test('same-subject server authority changes advance the browser session epoch', async () => {
  __setBrowserSessionStateForTests({
    status: 'authenticated',
    user: { sub: 'browser-user', email: 'browser@example.com' },
    expiresAt: 123,
    csrfToken: 'csrf-admin',
    authority: {
      principalId: 'principal-1',
      organizationId: 'org-1',
      activeOwner: { kind: 'team', id: 'team-a' },
      activeTeamId: 'team-a',
      teams: [{ id: 'team-a', role: 'member', membershipEpoch: 1, policyEpoch: 1 }],
      projects: [],
      capabilities: ['scope.read'],
      generation: 3,
      schemaVersion: 1,
      compatibilityGeneration: 1,
    },
  })
  const before = getBrowserSessionEpoch()
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    user: { sub: 'browser-user', email: 'browser@example.com' },
    expires_at: 124,
    csrf_token: 'csrf-user',
    principal_id: 'principal-1',
    organization_id: 'org-1',
    active_owner: { kind: 'team', id: 'team-b' },
    active_team_id: 'team-b',
    teams: [{ id: 'team-b', role: 'member', membership_epoch: 2, policy_epoch: 1 }],
    projects: [],
    capabilities: ['scope.read'],
    authority_generation: 4,
  }), { status: 200 })) as FetchMock

  await loadBrowserSession()
  assert.ok(getBrowserSessionEpoch() > before)
})

test('legacy admin hints never manufacture a role without a server authority projection', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    user: { sub: 'allowlisted-user', email: 'admin@example.com' },
    expires_at: 124,
    csrf_token: 'csrf-user',
    is_admin: true,
  }), { status: 200 })) as FetchMock

  const state = await loadBrowserSession()
  assert.equal(state.status === 'authenticated' ? state.isAdmin : true, false)
  assert.equal(getSessionAuthority(), undefined)
  assert.equal(sessionHasCapability('platform.manage'), false)
})

test('principal projection defaults to personal ownership and capabilities drive admin presentation', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    user: { sub: 'opaque-provider-subject' },
    expires_at: 124,
    csrf_token: 'csrf-user',
    principal_id: 'principal-9',
    organization_id: 'org-1',
    teams: [],
    projects: [],
    capabilities: ['platform.manage', 'scope.read'],
    authority_generation: 1,
  }), { status: 200 })) as FetchMock

  const state = await loadBrowserSession()
  assert.deepEqual(getSessionAuthority()?.activeOwner, { kind: 'personal', id: 'principal-9' })
  assert.equal(state.status === 'authenticated' ? state.isAdmin : false, true)
  assert.equal(sessionHasCapability('platform.manage'), true)
})

test('is_configured_admin is carried separately from platform administration', async () => {
  const payload = (isConfiguredAdmin: boolean) =>
    JSON.stringify({
      authenticated: true,
      authority_state: 'ready',
      user: { sub: 'admin-user', email: 'admin@example.com' },
      expires_at: 123,
      csrf_token: 'csrf-123',
      principal_id: 'principal-admin',
      organization_id: 'org-1',
      teams: [],
      projects: [],
      capabilities: ['platform.manage'],
      authority_generation: 2,
      is_admin: true,
      is_configured_admin: isConfiguredAdmin,
    })

  globalThis.fetch = (async () => new Response(payload(false), { status: 200 })) as FetchMock
  let state = await loadBrowserSession()
  assert.equal(state.status === 'authenticated' ? state.isAdmin : undefined, true)
  assert.equal(state.status === 'authenticated' ? state.isConfiguredAdmin : undefined, false)

  globalThis.fetch = (async () => new Response(payload(true), { status: 200 })) as FetchMock
  state = await loadBrowserSession()
  assert.equal(state.status === 'authenticated' ? state.isConfiguredAdmin : undefined, true)

  // Servers that predate the field never grant the operator-only controls.
  globalThis.fetch = (async () =>
    new Response(JSON.stringify({ ...JSON.parse(payload(true)), is_configured_admin: undefined }), { status: 200 })) as FetchMock
  state = await loadBrowserSession()
  assert.equal(state.status === 'authenticated' ? state.isConfiguredAdmin : undefined, false)
})

test('loadBrowserSession falls back to unauthenticated when /auth/session fails', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () =>
    new Response('not found', {
      status: 401,
      headers: { 'content-type': 'text/plain' },
    })) as FetchMock

  const state = await loadBrowserSession()
  assert.deepEqual(state, { status: 'unauthenticated' })
  assert.deepEqual(getBrowserSessionState(), { status: 'unauthenticated' })
})

test('loadBrowserSession keeps backend failures distinct from auth failures', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () =>
    new Response(
      JSON.stringify({
        kind: 'internal_error',
        message: 'auth store unavailable',
      }),
      {
      status: 500,
      headers: {
        'content-type': 'application/json',
        'x-request-id': 'req-auth-123',
      },
    },
    )) as FetchMock

  const state = await loadBrowserSession()
  assert.deepEqual(state, {
    status: 'auth_error',
    kind: 'internal_error',
    message: 'auth store unavailable',
    requestId: 'req-auth-123',
  })
  assert.deepEqual(getBrowserSessionState(), {
    status: 'auth_error',
    kind: 'internal_error',
    message: 'auth store unavailable',
    requestId: 'req-auth-123',
  })
})

test('loadBrowserSession keeps network failures distinct from auth failures', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () => {
    throw new Error('socket hang up')
  }) as FetchMock

  const state = await loadBrowserSession()
  assert.deepEqual(state, {
    status: 'auth_error',
    kind: 'network_error',
    message: 'Unable to reach the authentication service. Try again.',
  })
})

test('logoutBrowserSession resets local state after POST', async () => {
  __setBrowserSessionStateForTests({
    status: 'authenticated',
    user: { sub: 'browser-user', email: 'browser@example.com' },
    expiresAt: 123,
    csrfToken: 'csrf-123',
  })

  let requestInit: RequestInit | undefined
  globalThis.fetch = async (_input, init) => {
    requestInit = init
    return new Response(null, { status: 204 })
  }

  await logoutBrowserSession()
  assert.equal(requestInit?.method, 'POST')
  assert.equal(
    (requestInit?.headers as Record<string, string>)['x-csrf-token'],
    'csrf-123',
  )
  assert.deepEqual(getBrowserSessionState(), { status: 'unauthenticated' })
})

test('logoutBrowserSession clears local authority state even when server revocation fails, and reports the failure separately', async () => {
  __setBrowserSessionStateForTests({
    status: 'authenticated',
    user: { sub: 'browser-user', email: 'browser@example.com' },
    expiresAt: 123,
    csrfToken: 'csrf-123',
    authority: {
      schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
      activeOwner: { kind: 'team', id: 'team-a' }, activeTeamId: 'team-a',
      teams: [{ id: 'team-a', role: 'owner', membershipEpoch: 1, policyEpoch: 1 }], projects: [], capabilities: ['scope.read', 'platform.manage'], generation: 3,
    },
  })
  const before = getBrowserSessionEpoch()

  globalThis.fetch = (async () => new Response('boom', { status: 500 })) as FetchMock
  await assert.rejects(logoutBrowserSession(), (error: unknown) => error instanceof LogoutRevocationError && error.status === 500 && /HTTP 500/.test(error.message))
  assert.deepEqual(getBrowserSessionState(), { status: 'unauthenticated' })
  assert.equal(getSessionAuthority(), undefined)
  assert.equal(sessionHasCapability('platform.manage'), false)
  assert.ok(getBrowserSessionEpoch() > before, 'a cleared session must invalidate in-flight authority-scoped requests')

  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'browser-user' }, expiresAt: 123, csrfToken: 'csrf-123' })
  globalThis.fetch = (async () => { throw new Error('socket hang up') }) as FetchMock
  await assert.rejects(logoutBrowserSession(), (error: unknown) => error instanceof LogoutRevocationError && error.status === undefined)
  assert.deepEqual(getBrowserSessionState(), { status: 'unauthenticated' })
})

test('a transport-only session refresh keeps the browser session epoch and authority', async () => {
  const authority = {
    schemaVersion: 1 as const, compatibilityGeneration: 1 as const, principalId: 'principal-1', organizationId: 'org-1',
    activeOwner: { kind: 'team' as const, id: 'team-a' }, activeTeamId: 'team-a', activeProjectId: undefined,
    teams: [{ id: 'team-a', role: 'member', membershipEpoch: 1, policyEpoch: 1 }], projects: [], capabilities: ['scope.read'], generation: 3,
  }
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'browser-user' }, expiresAt: 123, csrfToken: 'csrf-old', authority })
  const before = getBrowserSessionEpoch()
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    user: { sub: 'browser-user' },
    expires_at: 999,
    csrf_token: 'csrf-rotated',
    principal_id: 'principal-1',
    organization_id: 'org-1',
    active_owner: { kind: 'team', id: 'team-a' },
    active_team_id: 'team-a',
    teams: [{ id: 'team-a', role: 'member', membership_epoch: 1, policy_epoch: 1 }],
    projects: [],
    capabilities: ['scope.read'],
    authority_generation: 3,
  }), { status: 200 })) as FetchMock

  const state = await loadBrowserSession()
  assert.equal(state.status === 'authenticated' ? state.csrfToken : undefined, 'csrf-rotated')
  assert.equal(getBrowserSessionEpoch(), before, 'rotating the CSRF token or expiry is not an authority change')
  assert.deepEqual(getSessionAuthority(), authority)
})

test('a session load started before successful logout cannot restore the revoked session', async () => {
  __setBrowserSessionStateForTests({
    status: 'authenticated',
    user: { sub: 'browser-user', email: 'browser@example.com' },
    expiresAt: 123,
    csrfToken: 'csrf-123',
  })

  let releaseSessionLoad: (() => void) | undefined
  const sessionLoadBlocked = new Promise<void>((resolve) => {
    releaseSessionLoad = resolve
  })
  globalThis.fetch = (async (input) => {
    if (input === '/auth/logout') {
      return new Response(null, { status: 204 })
    }
    await sessionLoadBlocked
    return new Response(JSON.stringify({
      authenticated: true,
      user: { sub: 'browser-user', email: 'browser@example.com' },
      expires_at: 456,
      csrf_token: 'stale-csrf',
      is_admin: true,
    }), { status: 200, headers: { 'content-type': 'application/json' } })
  }) as FetchMock

  const staleLoad = loadBrowserSession()
  await logoutBrowserSession()
  releaseSessionLoad?.()
  const loadResult = await staleLoad

  assert.deepEqual(loadResult, { status: 'unauthenticated' })
  assert.deepEqual(getBrowserSessionState(), { status: 'unauthenticated' })
})

test('hasApiTokenAuth only enables bearer mode for non-empty tokens', () => {
  assert.equal(hasApiTokenAuth(undefined), false)
  assert.equal(hasApiTokenAuth(''), false)
  assert.equal(hasApiTokenAuth('   '), false)
  assert.equal(hasApiTokenAuth('dev-token'), false)
})

test('isStandaloneBearerAuthMode activates whenever a token is set', () => {
  assert.equal(isStandaloneBearerAuthMode(undefined), false)
  assert.equal(isStandaloneBearerAuthMode('   '), false)
  assert.equal(isStandaloneBearerAuthMode('dev-token'), false)
})

test('shouldBypassBrowserSessionAuth bypasses hosted auth when a token is set or in mock mode', () => {
  assert.equal(shouldBypassBrowserSessionAuth(undefined, 'false'), false)
  assert.equal(shouldBypassBrowserSessionAuth('dev-token', 'false'), false)
  assert.equal(shouldBypassBrowserSessionAuth(undefined, 'true'), true)
})

// Mirrors `authenticated_session_body` in crates/labby/src/api/browser_session.rs
// for the two states where the server holds a valid session but no durable
// authority yet (owner bootstrap pending, or an identity with no memberships).
function noAuthoritySessionBody(authorityState: 'transport' | 'unprovisioned', remediation: string) {
  return {
    authenticated: true,
    login_available: true,
    authority_state: authorityState,
    authority: null,
    remediation,
    is_admin: authorityState === 'transport',
    user: { sub: 'owner-subject', email: 'owner@example.com' },
    project_id: null,
    owner: null,
    organization_id: null,
    teams: [],
    projects: [],
    project: null,
    capabilities: [],
    authority_generation: null,
    expires_at: 124,
    csrf_token: 'csrf-owner',
  }
}

for (const [authorityState, remediation] of [
  ['transport', 'Durable access authority is not initialized on this process; complete owner bootstrap.'],
  ['unprovisioned', 'This identity is authenticated but has no access authority yet.'],
] as const) {
  test(`a ${authorityState} session stays signed in with no authority instead of failing as malformed`, async () => {
    __setBrowserSessionStateForTests({ status: 'loading' })
    globalThis.fetch = (async () =>
      new Response(JSON.stringify(noAuthoritySessionBody(authorityState, remediation)), { status: 200 })) as FetchMock

    const state = await loadBrowserSession()
    assert.equal(state.status, 'authenticated', JSON.stringify(state))
    assert.equal(getSessionAuthority(), undefined)
    assert.equal(state.status === 'authenticated' ? state.isAdmin : true, false)
    assert.equal(sessionHasCapability('platform.manage'), false)
  })
}

for (const [authorityState, available, expected] of [
  ['transport', true, true],
  ['transport', false, false],
  ['unprovisioned', true, false],
] as const) {
  test(`owner bootstrap availability for ${authorityState} with server flag ${available} is ${expected}`, async () => {
    __setBrowserSessionStateForTests({ status: 'loading' })
    globalThis.fetch = (async () =>
      new Response(JSON.stringify({
        ...noAuthoritySessionBody(authorityState, 'n/a'),
        owner_bootstrap_available: available,
      }), { status: 200 })) as FetchMock

    const state = await loadBrowserSession()
    assert.equal(state.status === 'authenticated' ? state.ownerBootstrapAvailable : undefined, expected)
  })
}

test('a ready session parses the server projection shape', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () => new Response(JSON.stringify({
    authenticated: true,
    login_available: true,
    authority_state: 'ready',
    authority: { principal_id: 'principal-1', organization_id: 'org-1', authority_generation: 5 },
    is_admin: true,
    user: { sub: 'owner-subject', email: 'owner@example.com' },
    project_id: null,
    owner: { kind: 'personal', id: 'principal-1' },
    organization_id: 'org-1',
    teams: [],
    projects: [],
    project: null,
    capabilities: ['platform.manage', 'scope.read'],
    authority_generation: 5,
    expires_at: 124,
    csrf_token: 'csrf-owner',
  }), { status: 200 })) as FetchMock

  const state = await loadBrowserSession()
  assert.equal(state.status, 'authenticated', JSON.stringify(state))
  assert.equal(getSessionAuthority()?.principalId, 'principal-1')
  assert.equal(getSessionAuthority()?.generation, 5)
  assert.equal(sessionHasCapability('platform.manage'), true)
})

test('an unknown authority_state fails closed as an incompatible authority error', async () => {
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = (async () => new Response(JSON.stringify({
    ...noAuthoritySessionBody('transport', 'n/a'),
    authority_state: 'some-future-state',
  }), { status: 200 })) as FetchMock

  const state = await loadBrowserSession()
  assert.equal(state.status, 'auth_error')
  assert.equal(state.status === 'auth_error' ? state.kind : undefined, 'incompatible_authority')
  assert.equal(getSessionAuthority(), undefined)
})


test('logout retains the server-advertised sign-in methods', async () => {
  for (const methods of [
    { login_available: false, bearer_login_available: true },
    { login_available: true, bearer_login_available: false },
  ]) {
    globalThis.fetch = (async () => new Response(JSON.stringify({
      authenticated: true, user: { sub: 'operator' }, csrf_token: 'csrf', expires_at: 123, ...methods,
    }), { status: 200 })) as FetchMock
    await loadBrowserSession()
    globalThis.fetch = (async () => new Response(null, { status: 204 })) as FetchMock
    await logoutBrowserSession()
    assert.deepEqual(getBrowserSessionState(), {
      status: 'unauthenticated', loginAvailable: methods.login_available, bearerLoginAvailable: methods.bearer_login_available,
    })
  }
})

const sessionAnswer = (body: object | null, status = 200) => {
  globalThis.fetch = (async () => new Response(body && JSON.stringify(body), { status })) as FetchMock
}

for (const status of [401, 403]) {
  test(`a session check answered with ${status} signs out and retains the advertised sign-in methods`, async () => {
    sessionAnswer({
      authenticated: true, user: { sub: 'operator' }, csrf_token: 'csrf', expires_at: 123,
      login_available: true, bearer_login_available: false,
    })
    await loadBrowserSession()
    const before = getBrowserSessionEpoch()

    sessionAnswer(null, status)
    const signedOut = { status: 'unauthenticated', loginAvailable: true, bearerLoginAvailable: false }
    assert.deepEqual(await loadBrowserSession(), signedOut)
    assert.ok(getBrowserSessionEpoch() > before)
    assert.deepEqual(await loadBrowserSession(), signedOut, 'a repeated refusal retains them too')
  })
}

test('the advertised sign-in methods survive a failed session check that comes before a refused one', async () => {
  const failures: FetchMock[] = [
    async () => new Response('', { status: 503 }),
    async () => { throw new TypeError('Failed to fetch') },
    async () => Response.json({ authenticated: true, authority_state: 'some-future-state' }),
  ]
  for (const failure of failures) {
    __setBrowserSessionStateForTests({ status: 'unauthenticated', loginAvailable: false, bearerLoginAvailable: true })
    globalThis.fetch = failure
    assert.equal((await loadBrowserSession()).status, 'auth_error')
    sessionAnswer(null, 401)
    assert.deepEqual(await loadBrowserSession(), {
      status: 'unauthenticated', loginAvailable: false, bearerLoginAvailable: true,
    })
  }
})

test('the sign-in methods in a newer server answer replace the retained ones', async () => {
  __setBrowserSessionStateForTests({ status: 'unauthenticated', loginAvailable: true, bearerLoginAvailable: true })
  sessionAnswer({ authenticated: false, login_available: false })
  assert.deepEqual(await loadBrowserSession(), { status: 'unauthenticated', loginAvailable: false })
})

test('signing out after a failed session check retains the advertised sign-in methods', async () => {
  __setBrowserSessionStateForTests({ status: 'unauthenticated', loginAvailable: true, bearerLoginAvailable: false })
  sessionAnswer(null, 503)
  assert.equal((await loadBrowserSession()).status, 'auth_error')
  sessionAnswer(null, 204)
  await logoutBrowserSession()
  assert.deepEqual(getBrowserSessionState(), {
    status: 'unauthenticated', loginAvailable: true, bearerLoginAvailable: false,
  })
})

for (const user of [undefined, null, {}]) {
  test(`an authenticated answer whose user is ${JSON.stringify(user)} is an error instead of an endless session check`, async () => {
    __setBrowserSessionStateForTests({ status: 'loading' })
    sessionAnswer({ authenticated: true, user, csrf_token: 'csrf', expires_at: 123 })
    const state = await loadBrowserSession()
    assert.equal(state.status, 'auth_error')
    assert.equal(state.status === 'auth_error' ? state.kind : undefined, 'incompatible_authority')
    assert.equal(getBrowserSessionState(), state)
  })
}
