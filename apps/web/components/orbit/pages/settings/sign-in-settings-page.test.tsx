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
  ['with only the token', { login_available: false, bearer_login_available: true }, 'Not offered', 'Available'],
  ['with only OAuth', { login_available: true, bearer_login_available: false }, 'Available', 'Not offered'],
  ['with OAuth and the token', { login_available: true, bearer_login_available: true }, 'Available', 'Available'],
  ['with browser sign-in turned off', { login_available: false }, 'Not offered', 'Not reported'],
  ['that does not say which ways it offers', {}, 'Not reported', 'Not reported'],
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
  assert.deepEqual(shown, ['Not offered', 'Not offered', 'Mock preview'])
})

test("console labels the actual session state and does not invent a token configuration", async () => {
  const { renderClient } = await import("@/lib/testing/dom-test-utils")
  const { __setBrowserSessionStateForTests } = await import("@/lib/auth/session")
  const { SignInSettingsPage } = await import("./sign-in-settings-page")
  let requests = 0
  globalThis.fetch = async () => { requests += 1; throw new Error("No requests in this fixture") }
  const cases = [
    [{ status: "unauthenticated", loginAvailable: false, bearerLoginAvailable: true }, ["Not offered", "Available", "No browser session"]],
    [{ status: "loading" }, ["Not reported", "Not reported", "Checking session…"]],
    [{ status: "auth_error", message: "Example unavailable" }, ["Not reported", "Not reported", "Session unavailable"]],
  ] as const
  for (const [state, expected] of cases) {
    __setBrowserSessionStateForTests(state)
    const view = await renderClient(<SignInSettingsPage />)
    try {
      assert.deepEqual([...view.container.querySelectorAll(".orbit-badge, .hs-value")].map(control => control.textContent), [...expected])
    } finally { await view.unmount() }
  }
  assert.equal(requests, 0)
})

test('a callback on the wrong site includes the provider correction steps', async () => {
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { __setBrowserSessionStateForTests, loadBrowserSession } = await import('@/lib/auth/session')
  const { SignInSettingsPage } = await import('./sign-in-settings-page')
  globalThis.fetch = async (_url, init) => Response.json(init?.body ? {
    public_address: 'https://app.example',
    providers: [{
      id: 'google', name: 'Google', state: 'in_use', settings: [],
      return_address: 'https://old.example/callback',
      warning: { message: 'Wrong site', steps: ['Register the new callback', 'Remove the old setting'] },
    }],
  } : { authenticated: true, user: { sub: 'admin' }, csrf_token: 'csrf', expires_at: 4102444800000 })
  __setBrowserSessionStateForTests({ status: 'loading' })
  await loadBrowserSession()
  const view = await renderClient(<SignInSettingsPage />)
  try {
    assert.match(view.container.textContent ?? '', /https:\/\/old.example\/callback/)
    assert.match(view.container.querySelector('[role=alert]')?.textContent ?? '', /Wrong site.*Register the new callback.*Remove the old setting/)
  } finally { await view.unmount() }
})
