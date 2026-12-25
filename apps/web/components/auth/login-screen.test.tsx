import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { installTestDom } from '../../lib/testing/dom-install.ts'

async function waitFor(assertion: () => void, timeoutMs = 2000) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    try {
      assertion()
      return
    } catch (error) {
      if (Date.now() > deadline) throw error
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 10))
      })
    }
  }
}

test('surfaces the exchange failure message and clears the token', async () => {
  installTestDom()
  const originalFetch = globalThis.fetch
  const requests: Array<{ url: string; init?: RequestInit }> = []
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    requests.push({ url: String(input), init })
    return new Response(
      JSON.stringify({ kind: 'forbidden', message: 'Browser token sign-in is not offered over this transport.' }),
      { status: 403, headers: { 'content-type': 'application/json' } },
    )
  }) as typeof globalThis.fetch
  // react-dom decides whether a DOM exists when it loads, so the renderer and
  // the component are imported only after the DOM is installed.
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store.ts')
  const { LoginScreen } = await import('./login-screen.tsx')
  __setBrowserSessionStateForTests({ status: 'unauthenticated', bearerLoginAvailable: true })

  const view = await renderClient(<LoginScreen returnTo="/" />)
  try {
    const input = document.querySelector<HTMLInputElement>('#labby-bearer-token')
    assert.ok(input, document.body.innerHTML)
    // The setup token is a long-lived operator credential: the form must not
    // invite a password manager to store it.
    assert.equal(input.getAttribute('autocomplete'), 'off')

    await act(async () => {
      const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set
      setValue?.call(input, 'operator-token')
      input.dispatchEvent(new window.Event('input', { bubbles: true }))
    })
    assert.equal(input.value, 'operator-token')
    const form = input.closest('form')
    assert.ok(form)
    await act(async () => {
      form.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }))
    })

    await waitFor(() =>
      assert.match(document.body.textContent ?? '', /Browser token sign-in is not offered over this transport\./),
    )
    assert.equal(requests.length, 1)
    assert.equal(requests[0].url, '/auth/bearer-session')
    assert.equal(new Headers(requests[0].init?.headers).get('authorization'), 'Bearer operator-token')
    // A rejected token must not linger in the form.
    assert.equal(document.querySelector<HTMLInputElement>('#labby-bearer-token')?.value, '')
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})

async function submitToken(token: string) {
  const input = document.querySelector<HTMLInputElement>('#labby-bearer-token')
  const form = input?.closest('form')
  assert.ok(input && form, document.body.innerHTML)
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(input, token)
    input.dispatchEvent(new window.Event('input', { bubbles: true }))
  })
  await act(async () => {
    form.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }))
  })
}

function tokenField() {
  const input = document.querySelector<HTMLInputElement>('#labby-bearer-token')
  assert.ok(input, document.body.innerHTML)
  const describedBy = input.getAttribute('aria-describedby')
  return {
    invalid: input.getAttribute('aria-invalid'),
    describedBy,
    description: describedBy ? document.getElementById(describedBy)?.textContent : undefined,
  }
}

test('announces every rejected token and ties the message to the token field', async () => {
  installTestDom()
  const originalFetch = globalThis.fetch
  const answers: Array<(response: Response) => void> = []
  globalThis.fetch = (() => new Promise<Response>((resolve) => answers.push(resolve))) as typeof globalThis.fetch
  const reject = async () => {
    await act(async () => {
      answers.shift()?.(Response.json({ message: 'invalid bearer credential' }, { status: 401 }))
    })
    await waitFor(() => assert.equal(document.querySelectorAll('[role="alert"]').length, 1))
  }
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store.ts')
  const { LoginScreen } = await import('./login-screen.tsx')
  __setBrowserSessionStateForTests({ status: 'unauthenticated', bearerLoginAvailable: true })

  const view = await renderClient(<LoginScreen returnTo="/" />)
  try {
    assert.equal(document.querySelector('[role="alert"]'), null)
    assert.deepEqual(tokenField(), { invalid: null, describedBy: null, description: undefined })

    await submitToken('wrongtoken')
    await reject()
    const first = document.querySelector('[role="alert"]')
    assert.equal(first?.textContent, 'invalid bearer credential')
    assert.equal(tokenField().invalid, 'true')
    assert.equal(tokenField().description, 'invalid bearer credential')

    // The old message goes while the next attempt runs, so the same refusal
    // enters the page as a new alert and is announced again.
    await submitToken('wrongtoken')
    assert.equal(document.querySelector('[role="alert"]'), null)
    assert.deepEqual(tokenField(), { invalid: null, describedBy: null, description: undefined })
    await reject()
    assert.notEqual(document.querySelector('[role="alert"]'), first)
    assert.equal(tokenField().description, 'invalid bearer credential')
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})

test('announces a refused setup link without marking the untouched token field invalid', async () => {
  installTestDom().happyDOM.setURL(`http://127.0.0.1/#setup_handoff=${'a'.repeat(43)}`)
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async () => Response.json({}, { status: 403 })) as typeof globalThis.fetch
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store.ts')
  const { LoginScreen } = await import('./login-screen.tsx')
  __setBrowserSessionStateForTests({ status: 'unauthenticated', bearerLoginAvailable: true })

  const view = await renderClient(<LoginScreen returnTo="/" />)
  try {
    await waitFor(() =>
      assert.match(document.querySelector('[role="alert"]')?.textContent ?? '', /setup link expired or could not be verified/),
    )
    assert.equal(tokenField().invalid, null)
    assert.match(tokenField().description ?? '', /setup link expired or could not be verified/)
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})

test('announces a session check that fails after the token was accepted', async () => {
  installTestDom()
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input: RequestInfo | URL) =>
    String(input) === '/auth/session'
      ? Response.json({ message: 'Session store is unavailable.' }, { status: 503, headers: { 'x-request-id': 'req-7' } })
      : Response.json({})) as typeof globalThis.fetch
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store.ts')
  const { AuthBootstrap } = await import('./auth-bootstrap.tsx')
  __setBrowserSessionStateForTests({ status: 'unauthenticated', bearerLoginAvailable: true })

  const view = await renderClient(<AuthBootstrap>signed in</AuthBootstrap>)
  try {
    await submitToken('operator-token')
    await waitFor(() => assert.match(document.body.textContent ?? '', /Session store is unavailable\./))
    assert.equal(document.querySelector('#labby-bearer-token'), null)
    const alerts = [...document.querySelectorAll('[role="alert"]')].map((alert) => alert.textContent)
    assert.deepEqual(alerts, ['Session store is unavailable.Request ID: req-7'])
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})
