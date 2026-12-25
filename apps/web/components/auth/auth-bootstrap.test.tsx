import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { AuthBootstrap } from './auth-bootstrap.tsx'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'

function withAuthEnv<T>(run: () => T): T {
  const keys = [
    'NEXT_PUBLIC_API_TOKEN',
    'NEXT_PUBLIC_MOCK_DATA',
    'NEXT_PUBLIC_STANDALONE_BEARER_AUTH',
  ] as const
  const previous = new Map(keys.map((key) => [key, process.env[key]]))

  for (const key of keys) {
    delete process.env[key]
  }

  try {
    return run()
  } finally {
    for (const key of keys) {
      const value = previous.get(key)
      if (value === undefined) {
        delete process.env[key]
      } else {
        process.env[key] = value
      }
    }
  }
}

test('AuthBootstrap renders the auth_error login screen instead of the generic error state', () => {
  __setBrowserSessionStateForTests({
    status: 'auth_error',
    kind: 'internal_error',
    message: 'auth store unavailable',
    requestId: 'req-auth-123',
  })

  const markup = withAuthEnv(() =>
    renderToStaticMarkup(
      React.createElement(
        AuthBootstrap,
        null,
        React.createElement('div', null, 'children'),
      ),
    ),
  )

  assert.match(markup, /Authentication Error/)
  assert.match(markup, /auth store unavailable/)
  assert.match(markup, /Request ID: req-auth-123/)
  assert.match(markup, /Sign In Again/)
})

test('AuthBootstrap does not bypass hosted auth when NEXT_PUBLIC_API_TOKEN is set', () => {
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })

  const markup = withAuthEnv(() => {
    process.env.NEXT_PUBLIC_API_TOKEN = 'dev-token'

    return renderToStaticMarkup(
      React.createElement(
        AuthBootstrap,
        null,
        React.createElement('div', null, 'children'),
      ),
    )
  })

  assert.equal(markup.includes('children'), false)
})

function renderGate() {
  return withAuthEnv(() =>
    renderToStaticMarkup(
      React.createElement(AuthBootstrap, null, React.createElement('div', null, 'children')),
    ),
  )
}

const signedIn = {
  status: 'authenticated' as const,
  user: { sub: 'owner-subject', email: 'owner@example.com' },
  expiresAt: 124,
  csrfToken: 'csrf-owner',
}

test('AuthBootstrap shows owner setup instead of the app while owner bootstrap is pending', () => {
  __setBrowserSessionStateForTests({
    ...signedIn,
    authorityState: 'transport',
    ownerBootstrapAvailable: true,
    remediation: 'Complete owner bootstrap to enable multi-user authority.',
  })

  const markup = renderGate()
  assert.match(markup, /Finish setting up Labby/)
  assert.match(markup, /Complete owner bootstrap to enable multi-user authority\./)
  assert.match(markup, /owner@example\.com/)
  assert.match(markup, /name="organization_name"/)
  assert.match(markup, /name="project_name"/)
  assert.match(markup, /Complete owner bootstrap/)
  assert.equal(markup.includes('children'), false)
  assert.equal(markup.includes('Authentication Error'), false)
})

function assertNoBootstrapForm(markup: string) {
  assert.equal(markup.includes('name="organization_name"'), false)
  assert.equal(markup.includes('name="project_name"'), false)
  assert.equal(markup.includes('Complete owner bootstrap'), false)
  assert.match(markup, /Sign out/)
  assert.equal(markup.includes('children'), false)
}

test('AuthBootstrap never offers owner bootstrap to an unprovisioned identity', () => {
  // Even a stale or forged availability flag cannot surface the form once an
  // owner exists: unprovisioned is only reachable after bootstrap completed.
  __setBrowserSessionStateForTests({ ...signedIn, authorityState: 'unprovisioned', ownerBootstrapAvailable: true })

  const markup = renderGate()
  assert.match(markup, /No access yet/)
  assert.match(markup, /Ask an administrator/)
  assertNoBootstrapForm(markup)
})

test('AuthBootstrap withholds owner bootstrap from an ineligible caller before setup', () => {
  __setBrowserSessionStateForTests({
    ...signedIn,
    authorityState: 'transport',
    remediation: 'Complete owner bootstrap to enable multi-user authority.',
  })

  const markup = renderGate()
  assert.match(markup, /No access yet/)
  // Signing in worked, so the notice says which kind of account is needed and
  // where the operator lists it.
  assert.match(markup, /You are signed in, but this Labby is not ready for use yet/)
  assert.match(markup, /an administrator account listed in its configuration \(LABBY_AUTH_ADMIN_EMAIL\)/)
  assert.match(markup, /sign out and sign in with it/)
  assert.match(markup, /If you had access here before/)
  assertNoBootstrapForm(markup)
})

test('AuthBootstrap does not tell a listed administrator to sign in as one', () => {
  // The server withholds the form from an administrator while an offline
  // bootstrap is pending or the access store is unavailable.
  __setBrowserSessionStateForTests({ ...signedIn, authorityState: 'transport', isConfiguredAdmin: true })

  const markup = renderGate()
  assert.match(markup, /No access yet/)
  assert.match(markup, /setup cannot be finished on this page/)
  assert.match(markup, /labby doctor/)
  assert.match(markup, /restart Labby/)
  assert.doesNotMatch(markup, /sign in with it/)
  assertNoBootstrapForm(markup)
})

test('AuthBootstrap sends a token session to setup on the host where there is no account sign-in', () => {
  const token = { ...signedIn, authorityState: 'transport' as const, user: { sub: 'static-bearer', email: null } }

  __setBrowserSessionStateForTests({ ...token, loginAvailable: false })
  const tokenOnly = renderGate()
  assert.match(tokenOnly, /No access yet/)
  // `labby setup` is refused while an offline bootstrap is pending.
  assert.match(tokenOnly, /labby doctor.*pending bootstrap or a store migration.*otherwise run labby setup --role server, as the account that runs Labby.*then restart/)
  assert.doesNotMatch(tokenOnly, /LABBY_AUTH_ADMIN_EMAIL|sign in with it/)
  assertNoBootstrapForm(tokenOnly)

  // With an account sign-in beside the token, that is the way to finish setup.
  __setBrowserSessionStateForTests({ ...token, loginAvailable: true })
  assert.match(renderGate(), /LABBY_AUTH_ADMIN_EMAIL.*sign in with it/)
})

test('AuthBootstrap renders the app for a ready session', () => {
  __setBrowserSessionStateForTests({ ...signedIn, authorityState: 'ready' })

  assert.match(renderGate(), /children/)
})

test('authority changes replace the SWR cache and isolate late mutations', async () => {
  const { act } = await import('react')
  const { useSWRConfig } = await import('swr')
  const { installTestDom, renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  installTestDom()
  let current: ReturnType<typeof useSWRConfig> | undefined
  function CacheConsumer() {
    current = useSWRConfig()
    return React.createElement('span', null, 'cache consumer')
  }
  __setBrowserSessionStateForTests({ ...signedIn, projectId: 'first', isAdmin: true })
  const view = await renderClient(React.createElement(AuthBootstrap, null, React.createElement(CacheConsumer)))
  try {
    const first = current!
    await act(async () => { await first.mutate('/gateways', [{ capability_observation: { scope: 'credential', tools: { state: 'known', discovered: 91, exposed: 91 } } }], false) })
    assert.equal(first.cache.get('/gateways')?.data[0].capability_observation.tools.discovered, 91)
    await act(async () => {
      __setBrowserSessionStateForTests({ ...signedIn, projectId: 'second', isAdmin: true })
    })
    await view.rerender(React.createElement(AuthBootstrap, null, React.createElement(CacheConsumer)))
    assert.notEqual(current!.cache, first.cache)
    assert.equal(current!.cache.get('/gateways'), undefined)
    await act(async () => { await first.mutate('/gateways', ['late-first-project'], false) })
    assert.equal(current!.cache.get('/gateways'), undefined)
  } finally { await view.unmount() }
})
