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

/** The whole console frame around a page; a settings page that holds an unsaved edit unless told otherwise. */
async function renderShell(t: TestContext, path = '/settings/surfaces', page: React.ReactNode = null, capabilities = ['scope.read']) {
  globalThis.fetch = (async () => new Response(JSON.stringify({ kind: 'forbidden', message: 'not in this test' }), { status: 403, headers: { 'content-type': 'application/json' } })) as typeof fetch
  __setBrowserSessionStateForTests({
    status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf',
    authority: {
      schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
      activeOwner: { kind: 'team', id: 'team-a' }, activeTeamId: 'team-a',
      teams: [{ id: 'team-a', role: 'member', membershipEpoch: 1, policyEpoch: 1 }], projects: [],
      capabilities, generation: 3,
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
          <ConsoleShell><input aria-label="Allowed hosts" />{page}</ConsoleShell>
        </SWRConfig>
      </PathnameContext.Provider>
    </AppRouterContext.Provider>
  )
  const view = await renderClient(at(path))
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
  const shell = await renderShell(t, '/settings/surfaces', null, ['scope.read', 'platform.manage'])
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

test('the first tab stop skips the chrome and moves focus to the page', async (t) => {
  const { view } = await renderShell(t)
  const skip = view.container.querySelector<HTMLAnchorElement>('a[href], button, input, [tabindex="0"]')
  assert.equal(skip?.textContent, 'Skip to content')
  const main = view.container.querySelector<HTMLElement>('main')!
  assert.equal(skip.getAttribute('href'), `#${main.id}`)
  assert.equal(main.tabIndex, -1, 'the page itself is no extra tab stop')
  main.scrollTop = 400
  const click = new window.MouseEvent('click', { bubbles: true, cancelable: true })
  await act(async () => { skip.focus(); skip.dispatchEvent(click as never) })
  assert.equal(document.activeElement === main, true)
  assert.equal(click.defaultPrevented, true, 'the address and history stay as they were')
})

test('Escape on a selected table row closes the inspector, lets the row go and stays on the page', async (t) => {
  const { OrbitTable } = await import('@/components/orbit/orbit-page.tsx')
  const { view, pushed, press } = await renderShell(t, '/gateways', (
    <OrbitTable columns={[{ id: 'name', label: 'Name', width: '1fr', render: (row: string) => row }]} rows={['alpha', 'beta']} rowKey={(row) => row} rowLabel={(row) => `Open ${row}`} rowHref={(row) => `/gateways/${row}`} />
  ))
  const link = view.container.querySelector<HTMLElement>('[data-orbit-row="alpha"] a')!
  await click(link)
  assert.ok(view.container.querySelector('[data-orbit-inspector]'))
  assert.equal(view.container.querySelectorAll('[aria-selected="true"]').length, 1)
  await press('Escape')
  assert.ok(view.container.querySelector('[data-orbit-inspector]') === null)
  assert.equal(view.container.querySelectorAll('[aria-selected="true"]').length, 0)
  assert.deepEqual(pushed, [])
  assert.equal(document.activeElement === link, true)
})

test('a held Escape closes the inspector and keeps the page', async (t) => {
  const { OrbitTable } = await import('@/components/orbit/orbit-page.tsx')
  const { view, field, pushed, press } = await renderShell(t, '/gateways', (
    <OrbitTable columns={[{ id: 'name', label: 'Name', width: '1fr', render: (row: string) => row }]} rows={['alpha']} rowKey={(row) => row} onOpen={() => {}} />
  ))
  await click(view.container.querySelector<HTMLElement>('[data-orbit-row="alpha"]')!)
  await press('Escape')
  await press('Escape', { repeat: true })
  await press('Escape', { repeat: true })
  assert.ok(view.container.querySelector('[data-orbit-inspector]') === null)
  assert.deepEqual(pushed, [], 'the page must stay')
  assert.equal(field.value, 'labby.example.test')
  await press('Escape')
  assert.deepEqual(pushed, ['/'], 'a second press leaves the page')
})

test('a held shell key acts once', async (t) => {
  const { pushed, press } = await renderShell(t, '/settings/surfaces', null, ['scope.read', 'platform.manage'])
  await press(',', { metaKey: true })
  const repeat = new window.KeyboardEvent('keydown', { key: ',', metaKey: true, repeat: true, bubbles: true, cancelable: true })
  await act(async () => { document.body.dispatchEvent(repeat as never) })
  assert.deepEqual(pushed, ['/settings'])
  assert.equal(repeat.defaultPrevented, true, 'the browser does not get the repeats either')
})

test('a closed sheet over a map offers no page to skip to', async (t) => {
  const matchMedia = window.matchMedia
  t.after(() => { window.matchMedia = matchMedia })
  window.matchMedia = ((query: string) => ({ matches: query.includes('min-width'), media: query, addEventListener: () => {}, removeEventListener: () => {} })) as never
  const { view, goTo } = await renderShell(t, '/settings/surfaces', null, ['platform.manage'])
  const count = (selector: string) => view.container.querySelectorAll(selector).length
  assert.deepEqual([count('main'), count('a[href="#console-main"]')], [1, 1])
  await goTo('/usage')
  assert.deepEqual([count('main'), count('a[href="#console-main"]')], [0, 0])
})
