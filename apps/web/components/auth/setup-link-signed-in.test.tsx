import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { __setBrowserSessionStateForTests, logoutBrowserSession } from '@/lib/auth/session-store.ts'
import { installTestDom } from '@/lib/testing/dom-install.ts'

const dom = installTestDom()
const originalFetch = globalThis.fetch
const link = `#setup_handoff=${'a'.repeat(43)}`
const user = { sub: 'operator', email: 'operator@example.com' }

let requests: string[]
test.beforeEach(() => { requests = [] })
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 20)) })

/** Load an address in a tab whose session check gives this answer. */
async function openPage(address: string, session: Record<string, unknown>) {
  dom.happyDOM.setURL(`http://127.0.0.1${address}`)
  __setBrowserSessionStateForTests({ status: 'loading' })
  globalThis.fetch = async (input) => {
    requests.push(String(input))
    if (String(input) === '/auth/session') return Response.json(session)
    return Response.json({}, { status: String(input) === '/auth/logout' ? 200 : 403 })
  }
  const { AuthBootstrap } = await import('./auth-bootstrap.tsx')
  const { renderClient } = await import('@/lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<AuthBootstrap><p>the app</p></AuthBootstrap>)
  await settle()
  return view
}

const signedIn = { authenticated: true, user, expires_at: 4102444800, csrf_token: 'csrf' }
const address = () => window.location.href.replace('http://127.0.0.1', '')

for (const [name, session, shown] of [
  ['the app', signedIn, /the app/],
  ['the no-access screen', { ...signedIn, authority_state: 'transport' }, /No access yet/],
] as const) {
  test(`a setup link opened while signed in leaves the address bar and is not redeemed: ${name}`, async () => {
    const view = await openPage(`/settings/?tab=core${link}`, session)
    try {
      assert.match(view.container.textContent ?? '', shown)
      assert.equal(address(), '/settings/?tab=core')

      // Opening a link to the page already shown changes only the fragment.
      await act(async () => {
        window.location.hash = link
        window.dispatchEvent(new window.Event('hashchange'))
      })
      assert.equal(address(), '/settings/?tab=core')
      assert.match(view.container.textContent ?? '', shown)
      assert.deepEqual(requests, ['/auth/session'])
    } finally {
      await view.unmount()
    }
  })
}

for (const [name, session] of [
  ['signed in', signedIn],
  ['signed out', { authenticated: false, bearer_login_available: true }],
] as const) {
  test(`the app router forgets the setup link too: ${name}`, async () => {
    // Next.js applies an address change to its router only when the state passed
    // is not its own; otherwise its next refresh writes the old address back.
    const history = window.history
    const original = history.replaceState
    const passed: Array<{ data: { __NA?: boolean } | null; url: string }> = []
    history.replaceState = function (data, unused, url) {
      passed.push({ data, url: String(url) })
      original.call(this, data, unused, url)
    }
    dom.happyDOM.setURL('http://127.0.0.1/')
    original.call(history, { __NA: true }, '', '/')
    const view = await openPage(`/settings/${link}`, session)
    try {
      assert.equal(address(), '/settings/')
      assert.equal(passed.length, 1)
      assert.ok(!passed[0].data?.__NA)
      assert.doesNotMatch(passed[0].url, /setup_handoff/)
    } finally {
      await view.unmount()
      history.replaceState = original
    }
  })
}

test('a setup link opened after signing out is redeemed', async () => {
  const view = await openPage('/settings/', signedIn)
  try {
    await act(async () => { await logoutBrowserSession() })
    await act(async () => {
      window.location.hash = link
      window.dispatchEvent(new window.Event('hashchange'))
    })
    await settle()
    assert.equal(address(), '/settings/')
    assert.deepEqual(requests, ['/auth/session', '/auth/logout', '/auth/setup-handoff/redeem'])
  } finally {
    await view.unmount()
  }
})

test('a page section opened while signed in stays in the address bar', async () => {
  const view = await openPage('/settings/#part-2', signedIn)
  try {
    assert.equal(address(), '/settings/#part-2')
  } finally {
    await view.unmount()
  }
})

test('nothing watches the address after the app is closed', async () => {
  const view = await openPage('/settings/', signedIn)
  await view.unmount()
  window.location.hash = link
  window.dispatchEvent(new window.Event('hashchange'))
  assert.equal(address(), `/settings/${link}`)
})
