import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { AppRouterContext } from 'next/dist/shared/lib/app-router-context.shared-runtime'
import { PathnameContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import { __setBrowserSessionStateForTests, getSessionProjectId, loadBrowserSession } from '@/lib/auth/session-store.ts'
import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const router = { push: () => {}, replace: () => {}, back: () => {}, forward: () => {}, refresh: () => {}, prefetch: () => {} }
const originalFetch = globalThis.fetch

/** What `/auth/session` answers: the server never knows which workspace the tab chose. */
function serverSession(principal: string, projects: string[], teams: string[] = []) {
  return {
    authenticated: true, authority_state: 'ready', user: { sub: `sub-${principal}`, email: `${principal}@example.com` },
    expires_at: 999, csrf_token: 'csrf', project_id: null, project: null,
    owner: { kind: 'personal', id: principal }, organization_id: 'org-1',
    teams: teams.map(id => ({ id, role: 'member', membership_epoch: 1, policy_epoch: 1 })),
    projects: projects.map(id => ({ id, role: 'member' })),
    capabilities: ['scope.read'], authority_generation: 5,
  }
}

let served: ReturnType<typeof serverSession>
test.beforeEach(() => {
  window.sessionStorage.clear()
  globalThis.fetch = async (input) => {
    assert.equal(input, '/auth/session')
    return Response.json(served)
  }
})
test.afterEach(() => {
  globalThis.fetch = originalFetch
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

/** Load the page in this tab: module state starts over, `sessionStorage` is what the tab kept. */
async function openPage() {
  __setBrowserSessionStateForTests({ status: 'loading' })
  document.body.replaceChildren()
  const [{ AuthBootstrap }, { WorkspaceSwitcher }, { Toaster }, { renderClient }] = await Promise.all([
    import('./auth-bootstrap.tsx'),
    import('../console/account-menu.tsx'),
    import('../ui/sonner.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  // The same nesting as app/(admin)/layout.tsx.
  const view = await renderClient(
    <AppRouterContext.Provider value={router as never}>
      <PathnameContext.Provider value="/skills">
        <AuthBootstrap><WorkspaceSwitcher variant="brand" /><Toaster /></AuthBootstrap>
      </PathnameContext.Provider>
    </AppRouterContext.Provider>,
  )
  const switcher = () => view.container.querySelector<HTMLButtonElement>('button[aria-label="Switch workspace"]')
  const settle = () => act(async () => { await new Promise(resolve => setTimeout(resolve, 20)) })
  for (let i = 0; i < 100 && !switcher(); i += 1) await settle()
  await settle()
  return {
    label: () => switcher()?.textContent,
    focused: () => document.activeElement === switcher(),
    page: () => document.body.textContent ?? '',
    choose: async (name: string) => {
      await act(async () => { switcher()!.click() })
      const row = [...view.container.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]')].find(item => item.querySelector('strong')?.textContent === name)
      assert.ok(row, `the menu must offer ${name}`)
      await act(async () => { row.click() })
      await settle()
    },
    settle,
    close: () => view.unmount(),
  }
}

test('the chosen workspace is still active after the page is reloaded', async () => {
  served = serverSession('ada', ['bootstrap-default'], ['team-a'])
  const first = await openPage()
  assert.equal(first.label(), 'Personal')
  await first.choose('bootstrap-default')
  assert.equal(first.label(), 'bootstrap-default')
  await first.close()

  const second = await openPage()
  assert.equal(second.label(), 'bootstrap-default')
  assert.equal(getSessionProjectId(), 'bootstrap-default')
  assert.doesNotMatch(second.page(), /no longer available/)
  await second.choose('Personal')
  await second.close()

  const third = await openPage()
  assert.equal(third.label(), 'Personal')
  assert.doesNotMatch(third.page(), /no longer available/)
  await third.close()
})

test('choosing a workspace says what is now shown and keeps the keyboard on the switcher', async () => {
  served = serverSession('ada', ['project-1', 'project-2'])
  const page = await openPage()
  assert.equal(page.focused(), false, 'opening the page does not take focus')
  // The second choice is the workspace already shown, which replaces nothing on the page.
  for (const name of ['project-1', 'project-1', 'Personal', 'project-2']) {
    await page.choose(name)
    assert.equal(page.label(), name)
    assert.match(page.page(), new RegExp(`Now showing ${name}`))
    assert.equal(page.focused(), true)
  }
  await page.close()
})

test('a chosen workspace that is gone after a reload is named, once', async () => {
  served = serverSession('ada', ['bootstrap-default'])
  const first = await openPage()
  await first.choose('bootstrap-default')
  await first.close()

  served = serverSession('ada', [])
  const second = await openPage()
  assert.equal(second.label(), 'Personal')
  assert.match(second.page(), /bootstrap-default is no longer available to you\. This tab now shows Personal\./)
  await second.close()

  const third = await openPage()
  assert.equal(third.label(), 'Personal')
  assert.doesNotMatch(third.page(), /no longer available/)
  await third.close()
})

test('the notice calls the workspace now shown what the switcher calls it', async () => {
  const bound = (projects: { id: string; role: string; name?: string }[]) => ({
    ...serverSession('ada', []), principal_id: 'ada', owner: { kind: 'project', id: 'project-9' }, project_id: 'project-9', projects,
  })
  const nine = { id: 'project-9', role: 'member', name: 'Project Nine' }
  served = bound([nine, { id: 'project-1', role: 'member' }]) as never
  const first = await openPage()
  await first.choose('project-1')
  await first.close()

  served = bound([nine]) as never
  const second = await openPage()
  assert.equal(second.label(), 'Project Nine')
  assert.match(second.page(), /project-1 is no longer available to you\. This tab now shows Project Nine\./)
  await second.close()
})

test('losing a workspace while the page is open says so, and choosing another one ends the notice', async () => {
  served = serverSession('ada', ['project-1', 'project-2'])
  const page = await openPage()
  await page.choose('project-1')
  for (let round = 0; round < 2; round += 1) {
    served = serverSession('ada', ['project-2'])
    await act(async () => { await loadBrowserSession() })
    await page.settle()
    assert.equal(page.label(), 'Personal')
    assert.match(page.page(), /project-1 is no longer available to you/)
    served = serverSession('ada', ['project-1', 'project-2'])
    await act(async () => { await loadBrowserSession() })
    await page.choose('project-2')
    assert.equal(page.label(), 'project-2')
    assert.doesNotMatch(page.page(), /no longer available/)
    await page.choose('project-1')
  }
  await page.close()
})

test('another person signing in in the same tab starts in Personal and is told nothing', async () => {
  served = serverSession('ada', ['bootstrap-default'])
  const first = await openPage()
  await first.choose('bootstrap-default')
  await first.close()

  served = serverSession('bea', ['bootstrap-default'])
  const second = await openPage()
  assert.equal(second.label(), 'Personal')
  assert.equal(getSessionProjectId(), undefined)
  assert.doesNotMatch(second.page(), /no longer available/)
  await second.close()

  served = serverSession('ada', ['bootstrap-default'])
  const third = await openPage()
  assert.equal(third.label(), 'Personal', 'the first person\'s choice ended when someone else signed in')
  await third.close()
})
