import assert from 'node:assert/strict'
import test, { type TestContext } from 'node:test'
import React, { act } from 'react'

import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'
import { SWRConfig } from 'swr'

import { __setBrowserSessionStateForTests } from '@/lib/auth/session-store.ts'
import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

/** The whole console frame around a settings page that holds an unsaved edit. */
async function renderShell(t: TestContext) {
  globalThis.fetch = (async () => new Response(JSON.stringify({ kind: 'forbidden', message: 'not in this test' }), { status: 403, headers: { 'content-type': 'application/json' } })) as typeof fetch
  __setBrowserSessionStateForTests({
    status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf',
    authority: {
      schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
      activeOwner: { kind: 'team', id: 'team-a' }, activeTeamId: 'team-a',
      teams: [{ id: 'team-a', role: 'member', membershipEpoch: 1, policyEpoch: 1 }], projects: [],
      capabilities: ['scope.read'], generation: 3,
    },
  })
  const [{ ConsoleShell }, { renderClient }] = await Promise.all([
    import('./console-shell.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  document.body.replaceChildren()
  const pushed: string[] = []
  const router = { push: (href: string) => { pushed.push(href) }, replace: () => {}, back: () => {}, forward: () => {}, refresh: () => {}, prefetch: () => {} }
  const at = (pathname: string) => (
    <AppRouterContext.Provider value={router as never}>
      <PathnameContext.Provider value={pathname}>
        <SWRConfig value={{ provider: () => new Map(), shouldRetryOnError: false }}>
          <ConsoleShell><input aria-label="Allowed hosts" /></ConsoleShell>
        </SWRConfig>
      </PathnameContext.Provider>
    </AppRouterContext.Provider>
  )
  const view = await renderClient(at('/settings/surfaces'))
  t.after(() => view.unmount())
  const field = view.container.querySelector<HTMLInputElement>('input[aria-label="Allowed hosts"]')
  assert.ok(field)
  field.value = 'labby.example.test'
  return {
    view, pushed, field,
    goTo: (pathname: string) => view.rerender(at(pathname)),
    button: (label: string) => {
      const button = view.container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)
      assert.ok(button, `${label} must be in the top bar`)
      return button
    },
    press: (key: string, init: KeyboardEventInit = {}) => act(async () => {
      (document.activeElement ?? document.body).dispatchEvent(new window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init }) as never)
    }),
  }
}

const click = (button: HTMLElement) => act(async () => {
  button.dispatchEvent(new window.MouseEvent('mousedown', { bubbles: true }))
  button.focus()
  button.dispatchEvent(new window.MouseEvent('click', { bubbles: true }))
})

for (const label of ['Account menu', 'Switch workspace']) {
  test(`${label}: Escape closes the menu and leaves the page and its unsaved edit`, async (t) => {
    const shell = await renderShell(t)
    const button = shell.button(label)
    await click(button)
    assert.equal(button.getAttribute('aria-expanded'), 'true')
    await shell.press('Escape')
    assert.equal(button.getAttribute('aria-expanded'), 'false')
    // A key held a moment too long repeats; the repeats are still that press.
    await shell.press('Escape', { repeat: true })
    await shell.press('Escape', { repeat: true })
    assert.deepEqual(shell.pushed, [], 'the page must stay')
    assert.equal(shell.field.isConnected, true)
    assert.equal(shell.field.value, 'labby.example.test')
    assert.equal(document.activeElement === button, true)

    // With no menu open the shell's own Escape works as before.
    await shell.press('Escape')
    assert.deepEqual(shell.pushed, ['/'])
  })
}

test('the settings key shown in the account menu works from inside it', async (t) => {
  const shell = await renderShell(t)
  const button = shell.button('Account menu')
  await click(button)
  const rows = shell.view.container.querySelectorAll<HTMLElement>('[data-accountmenu] [data-menurow]')
  await act(async () => { rows[1].focus() })
  await shell.press(',', { metaKey: true })
  assert.deepEqual(shell.pushed, ['/settings'])
})

test('an open menu closes when a shell key takes the operator to another page', async (t) => {
  const shell = await renderShell(t)
  const button = shell.button('Account menu')
  await click(button)
  await shell.press(',', { metaKey: true })
  await shell.goTo('/settings')
  assert.equal(button.getAttribute('aria-expanded'), 'false')
})
