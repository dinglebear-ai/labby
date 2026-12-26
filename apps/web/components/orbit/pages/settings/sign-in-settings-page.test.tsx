import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'

import { installTestDom } from '@/lib/testing/dom-install'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
})

/** Opens the page the way the console does: signed in, with what `/auth/session` answered. */
async function open(methods: Record<string, unknown>) {
  globalThis.fetch = async () => Response.json({
    authenticated: true, user: { sub: 'operator' }, csrf_token: 'csrf', expires_at: 4102444800000, ...methods,
  })
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { __setBrowserSessionStateForTests, loadBrowserSession } = await import('@/lib/auth/session')
  const { SignInSettingsPage } = await import('./sign-in-settings-page')
  __setBrowserSessionStateForTests({ status: 'loading' })
  const loaded = await loadBrowserSession()
  assert.equal(loaded.status, 'authenticated')
  const view = await renderClient(<SignInSettingsPage />)
  const [browser, bearer] = [...view.container.querySelectorAll('.orbit-badge')].map((badge) => badge.textContent)
  await view.unmount()
  return { browser, bearer }
}

for (const [server, methods, browser, bearer] of [
  ['with only the token', { login_available: false, bearer_login_available: true }, 'Off', 'Active'],
  ['with only OAuth', { login_available: true, bearer_login_available: false }, 'Active', 'Off'],
  ['with OAuth and the token', { login_available: true, bearer_login_available: true }, 'Active', 'Active'],
  ['with browser sign-in turned off', { login_available: false }, 'Off', 'Off'],
  ['that does not say which ways it offers', {}, 'Off', 'Off'],
] as const) {
  test(`a server ${server} shows browser sign-in as ${browser} and the bearer as ${bearer}`, async () => {
    assert.deepEqual(await open(methods), { browser, bearer })
  })
}

test('the mock preview, which never asks a server for a session, shows no way to sign in and nothing pending', async (t) => {
  const mockData = process.env.NEXT_PUBLIC_MOCK_DATA
  process.env.NEXT_PUBLIC_MOCK_DATA = 'true'
  t.after(() => {
    if (mockData === undefined) delete process.env.NEXT_PUBLIC_MOCK_DATA
    else process.env.NEXT_PUBLIC_MOCK_DATA = mockData
  })
  let requests = 0
  globalThis.fetch = async () => { requests += 1; return new Response('', { status: 404 }) }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { __setBrowserSessionStateForTests } = await import('@/lib/auth/session')
  const { AuthBootstrap } = await import('@/components/auth/auth-bootstrap')
  const { SignInSettingsPage } = await import('./sign-in-settings-page')
  __setBrowserSessionStateForTests({ status: 'loading' })
  const view = await renderClient(<AuthBootstrap><SignInSettingsPage /></AuthBootstrap>)
  const shown = [...view.container.querySelectorAll('.orbit-badge, .hs-value')].map((control) => control.textContent)
  await view.unmount()
  assert.equal(requests, 0)
  assert.deepEqual(shown, ['Off', 'Off', 'Mock preview'])
})
