import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import type { AuthoritySnapshot } from '@/lib/auth/authority.ts'
import { __setBrowserSessionStateForTests, getBrowserSessionState } from '@/lib/auth/session-store.ts'
import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const pushed: string[] = []
const router = { push: (href: string) => { pushed.push(href) }, replace: () => {}, back: () => {}, forward: () => {}, refresh: () => {}, prefetch: () => {} }

const authority: AuthoritySnapshot = {
  schemaVersion: 1, compatibilityGeneration: 1, principalId: 'principal-1', organizationId: 'org-1',
  activeOwner: { kind: 'team', id: 'team-a' }, activeTeamId: 'team-a',
  teams: [{ id: 'team-a', role: 'member', membershipEpoch: 1, policyEpoch: 1 }],
  projects: [{ id: 'project-a', role: 'manager', name: 'Project Alpha' }],
  capabilities: ['scope.read'], generation: 3,
}

test.afterEach(() => {
  pushed.splice(0)
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

async function openSwitcher(snapshot: AuthoritySnapshot | undefined) {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', authority: snapshot })
  const [{ WorkspaceSwitcher }, { renderClient }] = await Promise.all([
    import('./account-menu.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  document.body.replaceChildren()
  const view = await renderClient(
    <AppRouterContext.Provider value={router as never}>
      <PathnameContext.Provider value="/">
        <WorkspaceSwitcher />
      </PathnameContext.Provider>
    </AppRouterContext.Provider>,
  )
  const switcher = view.container.querySelector<HTMLButtonElement>('[data-scopemenu] button[aria-label="Switch workspace"]')
  assert.ok(switcher, 'the workspace switcher must render under [data-scopemenu]')
  await act(async () => { switcher.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  const rows = [...view.container.querySelectorAll<HTMLButtonElement>('button[data-menurow="1"]')]
  const personal = rows.find(row => /Personal/.test(row.textContent ?? ''))
  assert.ok(personal, 'the Personal row must render')
  return { view, switcher, rows, personal }
}

test('the Personal workspace row is disabled while the authority projection is unavailable', async () => {
  const { view, rows, personal } = await openSwitcher(undefined)
  assert.equal(personal.disabled, true)
  assert.equal(personal.getAttribute('aria-disabled'), 'true')
  assert.match(personal.getAttribute('title') ?? '', /unavailable until the server projects your authority/)
  assert.equal(rows.length, 1, 'no team or project rows can exist without a projection')
  await act(async () => { personal.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.deepEqual(pushed, [])
  assert.equal(getBrowserSessionState().status, 'authenticated')
  await view.unmount()
})

test('with a projection the Personal row switches the workspace and project rows show display names', async () => {
  const { view, rows, personal } = await openSwitcher(authority)
  assert.equal(personal.disabled, false)
  const project = rows.find(row => /Project Alpha/.test(row.textContent ?? ''))
  assert.ok(project)
  assert.match(project.textContent ?? '', /project-a/)
  await act(async () => { personal.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  const state = getBrowserSessionState()
  assert.deepEqual(state.status === 'authenticated' ? state.authority?.activeOwner : undefined, { kind: 'personal', id: 'principal-1' })
  // The prototype keeps you on the page and re-scopes it in place.
  assert.deepEqual(pushed, [])
  await view.unmount()
})

test('the scope menu reads "Show me" and ends with Teams and invitations', async () => {
  const { view } = await openSwitcher(authority)
  const menu = document.querySelector('[data-scopemenu] [role="menu"]')
  assert.ok(menu)
  assert.match(menu.textContent ?? '', /^Show me/)
  assert.equal(menu.querySelector<HTMLAnchorElement>('a[href="/settings/teams"]')?.textContent, 'Teams and invitations')
  await view.unmount()
})

test('the workspace menu opens downward from the top chrome', async () => {
  const { view, switcher } = await openSwitcher(authority)
  assert.equal(switcher.getAttribute('aria-expanded'), 'true')
  const menu = view.container.querySelector<HTMLElement>('[data-scopemenu] [data-anim="menu"]')
  assert.ok(menu)
  assert.equal(menu.style.top, 'calc(100% + 4px)')
  assert.equal(menu.style.bottom, '')
  await view.unmount()
})

test('long workspace names and long lists stay inside the workspace menu', async () => {
  const long = 'x'.repeat(256)
  const { view, rows } = await openSwitcher({
    ...authority,
    teams: [{ id: long, role: 'member', membershipEpoch: 1, policyEpoch: 1 }],
    projects: [{ id: long, role: 'manager', name: long }],
  })
  const named = rows.filter(row => row.textContent?.includes(long))
  assert.equal(named.length, 2)
  for (const row of named) {
    const name = row.querySelector('strong')
    assert.equal(name?.style.textOverflow, 'ellipsis')
    assert.equal(name?.style.overflow, 'hidden')
    // A grid item is as wide as its text unless its own minimum is lifted.
    assert.equal(name?.parentElement?.style.minWidth, '0')
  }
  const menu = view.container.querySelector<HTMLElement>('[data-scopemenu] [data-anim="menu"]')
  assert.match(menu?.style.maxHeight ?? '', /dvh/)
  assert.equal(menu?.style.overflowY, 'auto')
  await view.unmount()
})

test('arrow keys skip a workspace that cannot be chosen, and a choice returns focus to the button', async () => {
  const unavailable = await openSwitcher(undefined)
  const down = () => act(async () => { document.activeElement?.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true })) })
  await act(async () => { unavailable.switcher.focus() })
  await down()
  assert.match(document.activeElement?.textContent ?? '', /Teams and invitations/)
  await unavailable.view.unmount()

  const { view, switcher, personal } = await openSwitcher(authority)
  await act(async () => { personal.focus(); personal.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(switcher.getAttribute('aria-expanded'), 'false')
  assert.equal(document.activeElement === switcher, true)
  await view.unmount()
})

/** Open one top-bar menu under a stand-in for the shell's own Escape shortcut, which listens on window first. */
async function openMenu(name: 'AccountMenu' | 'WorkspaceSwitcher') {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', authority })
  const [menus, { renderClient }, { resolveShortcut }] = await Promise.all([
    import('./account-menu.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('./orbit-shortcuts.ts'),
  ])
  const Menu = menus[name]
  const shellActions: string[] = []
  const shell = (event: KeyboardEvent) => {
    const action = resolveShortcut(event, { spaces: [], editable: false, overlay: false, sheetOpen: true, mapAvailable: false, logsOpen: false, inspectorOpen: false, phoenixOpen: false })
    if (action) shellActions.push(action.kind)
  }
  window.addEventListener('keydown', shell)
  document.body.replaceChildren()
  const view = await renderClient(
    <AppRouterContext.Provider value={router as never}>
      <PathnameContext.Provider value="/settings/surfaces">
        <Menu />
        <button type="button" id="elsewhere">Elsewhere</button>
      </PathnameContext.Provider>
    </AppRouterContext.Provider>,
  )
  const trigger = view.container.querySelector<HTMLButtonElement>('button[aria-expanded]')
  assert.ok(trigger)
  /** Resolves to whether the menu took the key away from the page. */
  const press = async (key: string, init: KeyboardEventInit = {}) => {
    const event = new window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init })
    await act(async () => { (document.activeElement ?? document.body).dispatchEvent(event) })
    return event.defaultPrevented
  }
  await act(async () => { trigger.focus(); trigger.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(trigger.getAttribute('aria-expanded'), 'true')
  return {
    view, trigger, press, shellActions,
    rows: () => [...view.container.querySelectorAll<HTMLElement>('[data-menurow="1"]')],
    close: async () => { window.removeEventListener('keydown', shell); await view.unmount() },
  }
}

for (const name of ['AccountMenu', 'WorkspaceSwitcher'] as const) {
  test(`${name}: Escape closes only the menu and returns focus to its button`, async () => {
    const menu = await openMenu(name)
    await menu.press('Escape')
    assert.equal(menu.trigger.getAttribute('aria-expanded'), 'false')
    assert.deepEqual(menu.shellActions, [], 'the shell must not also act on that Escape')
    assert.equal(document.activeElement === menu.trigger, true)

    await act(async () => { menu.trigger.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
    await act(async () => { menu.rows()[1].focus() })
    await menu.press('Escape')
    assert.deepEqual(menu.shellActions, [])
    assert.equal(document.activeElement === menu.trigger, true)

    // Repeats of a held key stop counting as that press once another key is used.
    assert.equal(await menu.press('Escape', { repeat: true }), true)
    await menu.press('Shift')
    assert.equal(await menu.press('Escape', { repeat: true }), false)
    menu.shellActions.splice(0)

    // With the menu closed, Escape is the shell's again.
    await menu.press('Escape')
    assert.deepEqual(menu.shellActions, ['backToMap'])
    await menu.close()
  })

  test(`${name}: the button names its menu, which follows it and takes arrow keys`, async () => {
    const menu = await openMenu(name)
    assert.equal(menu.trigger.getAttribute('aria-haspopup'), 'menu')
    const popup = document.getElementById(menu.trigger.getAttribute('aria-controls') ?? '')
    assert.equal(popup?.getAttribute('role'), 'menu')
    // Tab goes from the button into the menu, so the menu comes after it.
    assert.ok(menu.trigger.compareDocumentPosition(popup as Node) & 4)
    const enabled = menu.rows().filter((row) => !(row as HTMLButtonElement).disabled)
    assert.ok(enabled.every((row) => row.getAttribute('role') === 'menuitem'))
    const focused = () => enabled.findIndex((row) => row === document.activeElement)
    await menu.press('ArrowDown')
    assert.equal(focused(), 0)
    await menu.press('ArrowDown')
    assert.equal(focused(), 1)
    await menu.press('End')
    assert.equal(focused(), enabled.length - 1)
    await menu.press('ArrowDown')
    assert.equal(focused(), 0)
    await menu.press('ArrowUp')
    assert.equal(focused(), enabled.length - 1)
    await menu.press('ArrowUp')
    assert.equal(focused(), enabled.length - 2)
    await menu.press('Home')
    assert.equal(focused(), 0)

    // Combined with a modifier an arrow is the browser's or the system's.
    assert.equal(await menu.press('ArrowDown', { altKey: true }), false)
    assert.equal(focused(), 0)
    // Safari keeps focus on the body when a button is clicked.
    await act(async () => { (document.activeElement as HTMLElement).blur() })
    assert.equal(document.activeElement === document.body, true)
    assert.equal(await menu.press('ArrowUp'), true)
    assert.equal(focused(), enabled.length - 1)

    // A key on something else in the page is not the menu's.
    const outside = new window.KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true })
    document.getElementById('elsewhere')?.dispatchEvent(outside)
    assert.equal(outside.defaultPrevented, false)
    await menu.press('Escape')
    assert.equal(await menu.press('ArrowDown'), false, 'a closed menu takes no keys')
    await menu.close()
  })

  test(`${name}: moving focus elsewhere closes the menu`, async () => {
    const menu = await openMenu(name)
    await act(async () => { document.getElementById('elsewhere')?.focus() })
    assert.equal(menu.trigger.getAttribute('aria-expanded'), 'false')
    assert.equal(document.activeElement?.id, 'elsewhere')
    await menu.close()
  })
}
