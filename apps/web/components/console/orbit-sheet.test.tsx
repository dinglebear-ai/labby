import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

async function mountSheet(pathname: string, spaceId: string | null, child?: React.ReactNode) {
  const [{ OrbitSheet }, { ConsoleShellProvider, useConsoleShell }, { consoleSpaces }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('./orbit-sheet.tsx'),
    import('./console-shell-context.tsx'),
    import('./nav-model.ts'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('./orbit-shell.test-helpers.tsx'),
  ])
  let shell: ReturnType<typeof useConsoleShell> | undefined
  function Probe() {
    shell = useConsoleShell()
    return null
  }
  document.body.replaceChildren()
  const space = consoleSpaces.find((candidate) => candidate.id === spaceId) ?? null
  const view = await renderClient(
    <ShellRoute pathname={pathname}>
      <ConsoleShellProvider>
        <Probe />
        <OrbitSheet space={space} title="Settings">{child ?? <p>page</p>}</OrbitSheet>
      </ConsoleShellProvider>
    </ShellRoute>,
  )
  return { view, shell: () => shell! }
}

test('the sheet shows the space pills with the current page marked', async () => {
  const { view } = await mountSheet('/browsers', 'gateway')
  const pills = [...view.container.querySelectorAll<HTMLAnchorElement>('.orbit-pills a')]
  assert.deepEqual(pills.map((pill) => pill.getAttribute('href')), ['/gateways', '/skill-sources', '/imports', '/browsers', '/clients', '/tools', '/loadouts', '/routes', '/virtual-servers', '/code-mode'])
  assert.equal(pills[3].getAttribute('aria-current'), 'page')
  assert.equal(pills[0].hasAttribute('aria-current'), false)
  assert.equal(view.container.querySelector('[data-orbit-sheet]')?.getAttribute('aria-label'), 'Gateway')
  await view.unmount()
})

test('a spaceless route shows its title and no pills', async () => {
  const { view } = await mountSheet('/settings/core', null)
  assert.equal(view.container.querySelector('.orbit-pills'), null)
  assert.match(view.container.querySelector('[data-sheet-head]')?.textContent ?? '', /Settings/)
  await view.unmount()
})

test('the body is the main landmark and AppHeader portals into the sheet header', async () => {
  const { AppHeader } = await import('../app-header.tsx')
  const { view } = await mountSheet('/gateways', 'gateway', <AppHeader breadcrumbs={[{ label: 'Gateway', href: '/gateways' }, { label: 'Github' }]} actions={<button type="button">Add</button>} />)
  await act(async () => {})
  const head = view.container.querySelector('[data-sheet-head]')!
  assert.match(head.querySelector('[data-crumb-slot]')?.textContent ?? '', /Github/)
  assert.equal(head.querySelector('[data-actioncluster] button')?.textContent, 'Add')
  assert.equal(view.container.querySelector('main[data-main-scroll]') !== null, true)
  await view.unmount()
})

test('every sheet has a close button back to its space map', async () => {
  const away = await mountSheet('/gateways', 'gateway')
  const close = away.view.container.querySelector('button[aria-label="Back to the map"]')
  assert.ok(close)
  assert.equal(close.getAttribute('title'), 'Back to the map — Esc')
  await away.view.unmount()
})
