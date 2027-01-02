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
    assert.ok(document.querySelector('[role="alert"]') === null)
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
    assert.ok(document.querySelector('[role="alert"]') === null)
    assert.deepEqual(tokenField(), { invalid: null, describedBy: null, description: undefined })
    await reject()
    assert.ok(document.querySelector('[role="alert"]') !== first, 'a new alert replaces the previous one')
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
    assert.ok(document.querySelector('#labby-bearer-token') === null)
    const alerts = [...document.querySelectorAll('[role="alert"]')].map((alert) => alert.textContent)
    assert.deepEqual(alerts, ['Session store is unavailable.Request ID: req-7'])
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
  }
})

async function renderSignIn(options: {
  url?: string
  loginAvailable?: boolean
  bearerLoginAvailable?: boolean
  fetch: (url: string) => Promise<Response>
}) {
  installTestDom().happyDOM.setURL(options.url ?? 'http://127.0.0.1/')
  const originalFetch = globalThis.fetch
  globalThis.fetch = ((input: RequestInfo | URL) => options.fetch(String(input))) as typeof globalThis.fetch
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store.ts')
  const { AuthBootstrap } = await import('./auth-bootstrap.tsx')
  __setBrowserSessionStateForTests({
    status: 'unauthenticated',
    loginAvailable: options.loginAvailable ?? false,
    bearerLoginAvailable: options.bearerLoginAvailable ?? true,
  })
  const view = await renderClient(<AuthBootstrap>signed in</AuthBootstrap>)
  return {
    unmount: async () => {
      await view.unmount()
      globalThis.fetch = originalFetch
    },
  }
}

const alertTexts = () => [...document.querySelectorAll('[role="alert"]')].map((alert) => alert.textContent)
const accepted = (session: () => Response) => async (url: string) =>
  url === '/auth/session' ? session() : Response.json({ ok: true })

for (const [name, fetch, message] of [
  [
    'another session is open',
    async () => Response.json({ message: 'Sign out of the current browser session first.' }, { status: 409 }),
    'Sign out of the current browser session first.',
  ],
  [
    'a proxy answers for the server',
    async () => new Response('<html>bad gateway</html>', { status: 502 }),
    'Labby could not complete the token sign-in (HTTP 502). Try again.',
  ],
  [
    'the server cannot be reached',
    async () => { throw new TypeError('Failed to fetch') },
    'The sign-in page could not be reached. Try again.',
  ],
  [
    'the accepted token yields no session',
    accepted(() => Response.json({ authenticated: false, login_available: false, bearer_login_available: true })),
    'Labby accepted the exchange but did not create a browser session.',
  ],
] as Array<[string, (url: string) => Promise<Response>, string]>) {
  test(`announces the failure without marking the token invalid when ${name}`, async () => {
    const view = await renderSignIn({ fetch })
    try {
      await submitToken('operator-token')
      await waitFor(() => assert.deepEqual(alertTexts(), [message]))
      assert.equal(tokenField().invalid, null)
      assert.equal(tokenField().description, message)
    } finally {
      await view.unmount()
    }
  })
}

test('marks the token invalid when a refusal carries no message', async () => {
  const view = await renderSignIn({ fetch: async () => new Response('', { status: 401 }) })
  try {
    await submitToken('wrongtoken')
    await waitFor(() => assert.deepEqual(alertTexts(), ['Labby did not accept that access token.']))
    assert.equal(tokenField().invalid, 'true')
  } finally {
    await view.unmount()
  }
})

for (const status of [401, 403]) {
  test(`keeps offering every sign-in method when the session check answers ${status}`, async () => {
    const view = await renderSignIn({ loginAvailable: true, fetch: accepted(() => new Response('', { status })) })
    try {
      await submitToken('operator-token')
      await waitFor(() =>
        assert.deepEqual(alertTexts(), ['Labby accepted the exchange but did not create a browser session.']),
      )
      assert.doesNotMatch(document.body.textContent ?? '', /can't sign in to this Labby from a browser yet/)
      assert.match(document.body.textContent ?? '', /Continue with sign-in provider/)
      assert.equal(tokenField().invalid, null)
    } finally {
      await view.unmount()
    }
  })
}

const setupLink = `http://127.0.0.1/settings/?tab=core#setup_handoff=${'a'.repeat(43)}`

test('says that the server is unreachable when a setup link cannot be checked', async () => {
  const view = await renderSignIn({ url: setupLink, fetch: async () => { throw new TypeError('Failed to fetch') } })
  try {
    await waitFor(() => assert.deepEqual(alertTexts(), ['The sign-in page could not be reached. Try again.']))
  } finally {
    await view.unmount()
  }
})

test('announces a sign-in failure when the screen has no token field', async () => {
  let view = await renderSignIn({
    url: setupLink,
    loginAvailable: true,
    bearerLoginAvailable: false,
    fetch: async () => new Response('', { status: 403 }),
  })
  try {
    await waitFor(() =>
      assert.deepEqual(alertTexts(), ['This local setup link expired or could not be verified. Run setup again.']),
    )
  } finally {
    await view.unmount()
  }

  // A server that stops offering token sign-in withdraws the form together with its message slot.
  view = await renderSignIn({
    fetch: accepted(() => Response.json({ authenticated: false, login_available: false, bearer_login_available: false })),
  })
  try {
    await submitToken('operator-token')
    await waitFor(() =>
      assert.deepEqual(alertTexts(), ['Labby accepted the exchange but did not create a browser session.']),
    )
    assert.ok(document.querySelector('#labby-bearer-token') === null)
  } finally {
    await view.unmount()
  }
})

for (const [name, url, returnTo] of [
  ['leaves the setup link out of', setupLink, '/settings/?tab=core'],
  ['keeps an ordinary page section in', 'http://127.0.0.1/docs/?doc=a#part-2', '/docs/?doc=a#part-2'],
]) {
  test(`${name} the address the sign-in provider returns to`, async () => {
    const view = await renderSignIn({ url, loginAvailable: true, fetch: async () => new Response('', { status: 403 }) })
    try {
      const targets: string[] = []
      Object.defineProperty(window.location, 'assign', { configurable: true, value: (target: string) => targets.push(target) })
      const provider = [...document.querySelectorAll('button')].find((button) => button.textContent === 'Continue with sign-in provider')
      assert.ok(provider, document.body.innerHTML)
      await act(async () => { provider.click() })
      assert.deepEqual(targets, [`/auth/login?return_to=${encodeURIComponent(returnTo)}`])
    } finally {
      await view.unmount()
    }
  })
}

async function openInThisTab(fragment: string) {
  await act(async () => {
    window.location.hash = fragment
    window.dispatchEvent(new window.Event('hashchange'))
  })
}

const handoff = (letter: string) => `setup_handoff=${letter.repeat(43)}`
const linkRefused = 'This local setup link expired or could not be verified. Run setup again.'

test('signs in with a setup link opened while the sign-in screen is showing', async () => {
  const requests: string[] = []
  const view = await renderSignIn({
    url: 'http://127.0.0.1/settings/?tab=core',
    fetch: async (url) => {
      requests.push(`${url} ${window.location.href}`)
      return url === '/auth/session'
        ? Response.json({ authenticated: true, user: { sub: 'operator' }, expires_at: 4102444800, csrf_token: 'csrf' })
        : Response.json({})
    },
  })
  try {
    await openInThisTab(handoff('a'))
    await waitFor(() => assert.equal(document.body.textContent, 'signed in'))
    // The link was out of the address bar before the first request left.
    assert.deepEqual(requests, [
      '/auth/setup-handoff/redeem http://127.0.0.1/settings/?tab=core',
      '/auth/session http://127.0.0.1/settings/?tab=core',
    ])
    await openInThisTab(handoff('b'))
    assert.equal(requests.length, 2)
  } finally {
    await view.unmount()
  }
})

test('tries each setup link opened after a refused one and announces it again', async () => {
  let requests = 0
  const view = await renderSignIn({ url: setupLink, fetch: async () => { requests += 1; return new Response('', { status: 403 }) } })
  try {
    await waitFor(() => assert.deepEqual(alertTexts(), [linkRefused]))
    const first = document.querySelector('[role="alert"]')
    // The same link again: its fragment left the address, so opening it is a change.
    await openInThisTab(handoff('a'))
    await waitFor(() => assert.equal(requests, 2))
    await waitFor(() => assert.deepEqual(alertTexts(), [linkRefused]))
    assert.ok(document.querySelector('[role="alert"]') !== first, 'a new alert replaces the previous one')

    await openInThisTab('setup_handoff=too-short')
    await waitFor(() => assert.deepEqual(alertTexts(), ['This setup link does not work. Run setup again.']))
    assert.equal(window.location.hash, '')
    assert.equal(requests, 2)
  } finally {
    await view.unmount()
  }
})

test('leaves an ordinary page section opened on the sign-in screen alone', async () => {
  let requests = 0
  const view = await renderSignIn({ fetch: async () => { requests += 1; return new Response('', { status: 403 }) } })
  try {
    await openInThisTab('part-2')
    assert.equal(window.location.hash, '#part-2')
    assert.equal(requests, 0)
  } finally {
    await view.unmount()
  }
})

test('shows the outcome of the setup link, not of the token sign-in it overtook', async () => {
  const answers = new Map<string, (response: Response) => void>()
  const view = await renderSignIn({ fetch: (url) => new Promise((resolve) => answers.set(url, resolve)) })
  const submitLabel = () => document.querySelector('button[type="submit"]')?.textContent
  try {
    await submitToken('wrongtoken')
    await openInThisTab(handoff('a'))
    await act(async () => { answers.get('/auth/bearer-session')?.(new Response('', { status: 401 })) })
    await waitFor(() => assert.equal(document.querySelector<HTMLInputElement>('#labby-bearer-token')?.value, ''))
    // The link is still being checked.
    assert.equal(submitLabel(), 'Signing in…')
    assert.deepEqual(alertTexts(), [])
    await act(async () => { answers.get('/auth/setup-handoff/redeem')?.(new Response('', { status: 403 })) })
    await waitFor(() => assert.deepEqual(alertTexts(), [linkRefused]))
    assert.equal(tokenField().invalid, null)
    assert.equal(submitLabel(), 'Continue')
  } finally {
    await view.unmount()
  }
})

for (const [name, redeemStatus, alerts] of [
  ['a refused setup link next to a failed session check', 403, ['Session store is unavailable.', linkRefused]],
  ['only the failed session check after an accepted setup link', 200, ['Session store is unavailable.']],
] as Array<[string, number, string[]]>) {
  test(`shows ${name}`, async () => {
    const requests: string[] = []
    const view = await renderSignIn({
      fetch: async (url) => {
        requests.push(url)
        if (url === '/auth/session') return Response.json({ message: 'Session store is unavailable.' }, { status: 503 })
        return Response.json({}, { status: url === '/auth/bearer-session' ? 200 : redeemStatus })
      },
    })
    try {
      // The accepted token leads to a session check that fails.
      await submitToken('operator-token')
      await waitFor(() => assert.deepEqual(alertTexts(), ['Session store is unavailable.']))
      requests.length = 0
      await openInThisTab(handoff('a'))
      await waitFor(() => assert.equal(requests.length, redeemStatus === 200 ? 2 : 1))
      await waitFor(() => assert.deepEqual(alertTexts(), alerts))
      assert.equal(window.location.hash, '')
    } finally {
      await view.unmount()
    }
  })
}

test('shows the outcome of the newest of two setup links that are checked at once', async () => {
  const answers: Array<(response: Response) => void> = []
  const view = await renderSignIn({ fetch: () => new Promise((resolve) => answers.push(resolve)) })
  const submitLabel = () => document.querySelector('button[type="submit"]')?.textContent
  try {
    await openInThisTab(handoff('a'))
    await openInThisTab(handoff('b'))
    assert.equal(answers.length, 2)
    await act(async () => { answers[0](new Response('', { status: 403 })) })
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
    assert.deepEqual(alertTexts(), [])
    assert.equal(submitLabel(), 'Signing in…')
    await act(async () => { answers[1](new Response('', { status: 403 })) })
    await waitFor(() => assert.deepEqual(alertTexts(), [linkRefused]))
    assert.equal(submitLabel(), 'Continue')
  } finally {
    await view.unmount()
  }
})

for (const [name, methods, unknown] of [
  ['first refused check', {}, true],
  ['one unknown method', { loginAvailable: false }, true],
  ['confirmed no methods', { loginAvailable: false, bearerLoginAvailable: false }, false],
] as const) {
  test(`sign-in presentation distinguishes ${name}`, async () => {
    installTestDom()
    const previousFetch = globalThis.fetch
    let requests = 0
    globalThis.fetch = (async () => { requests += 1; throw new Error('No network in this fixture') }) as typeof globalThis.fetch
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store.ts')
    const { LoginScreen } = await import('./login-screen.tsx')
    __setBrowserSessionStateForTests({ status: 'unauthenticated', ...methods })
    const view = await renderClient(<LoginScreen returnTo="/" />)
    try {
      const text = document.body.textContent ?? ''
      const retry = [...document.querySelectorAll('button')].find(button => button.textContent?.trim() === 'Retry')
      if (unknown) {
        assert.match(text, /Labby can’t tell how you can sign in/)
        assert.doesNotMatch(text, /can't sign in to this Labby from a browser yet/)
        assert.ok(retry)
      } else {
        assert.match(text, /can't sign in to this Labby from a browser yet/)
        assert.equal(retry, undefined)
      }
      assert.doesNotMatch(text, /Continue with sign-in provider/)
      assert.equal(document.querySelector('#labby-bearer-token'), null)
      assert.equal(requests, 0)
    } finally {
      await view.unmount()
      globalThis.fetch = previousFetch
    }
  })
}
