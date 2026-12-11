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
