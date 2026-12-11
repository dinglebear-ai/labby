import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

type Shell = ReturnType<typeof import('./console-shell-context.tsx').useConsoleShell>

async function mountDock(pathname: string, hidden: string[] = []) {
  const [{ OrbitDock, ORBIT_DOCK_TOOLS }, { ConsoleShellProvider, useConsoleShell }, { consoleSpaces, spaceForPath }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('./orbit-dock.tsx'),
    import('./console-shell-context.tsx'),
    import('./nav-model.ts'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('./orbit-shell.test-helpers.tsx'),
  ])
  let shell: Shell | undefined
  function Probe() {
    shell = useConsoleShell()
    return null
  }
  document.body.replaceChildren()
  const spaces = consoleSpaces.filter((space) => !hidden.includes(space.id))
  const view = await renderClient(
    <ShellRoute pathname={pathname}>
      <ConsoleShellProvider>
        <Probe />
        <OrbitDock spaces={spaces} activeSpace={spaceForPath(pathname)} tools={ORBIT_DOCK_TOOLS} />
      </ConsoleShellProvider>
    </ShellRoute>,
  )
  return { view, shell: () => shell! }
}

test('the dock lists the five spaces in order and marks the active one', async () => {
  const { view } = await mountDock('/usage')
  const spaces = [...view.container.querySelectorAll('[data-space]')].map((node) => node.getAttribute('data-space'))
  assert.deepEqual(spaces, ['home', 'gateway', 'catalog', 'workspace', 'observe'])
  const observe = view.container.querySelector('[data-space="observe"]')
  assert.equal(observe?.getAttribute('aria-current'), 'page')
  assert.equal(observe?.getAttribute('title'), 'Observe — ⌘5')
  assert.equal(view.container.querySelector('[data-space="home"]')?.hasAttribute('aria-current'), false)
  assert.equal(view.container.querySelector('[data-space="home"] [data-dock-label]'), null, 'only the active space shows its label')
  await view.unmount()
})

test('a hidden space is absent from the dock', async () => {
  const { view } = await mountDock('/', ['observe'])
  assert.equal(view.container.querySelector('[data-space="observe"]'), null)
  await view.unmount()
})

test('clicking the active space reopens a closed sheet instead of navigating', async () => {
  const { view, shell } = await mountDock('/gateways')
  await act(async () => { shell().setSheetOpen(false) })
  assert.equal(shell().sheetOpen, false)
  const gateway = view.container.querySelector<HTMLAnchorElement>('[data-space="gateway"]')!
  await act(async () => { gateway.dispatchEvent(new window.MouseEvent('click', { bubbles: true, cancelable: true })) })
  assert.equal(shell().sheetOpen, true)
  await view.unmount()
})

test('Logs toggles the drawer state, Settings links to its route and Shortcuts opens the dialog state', async () => {
  const { view, shell } = await mountDock('/')
  const logs = view.container.querySelector<HTMLButtonElement>('[data-dock-tool="logs"]')!
  assert.equal(logs.tagName, 'BUTTON')
  assert.equal(logs.getAttribute('aria-label'), 'Logs')
  assert.equal(logs.getAttribute('title'), 'Logs — Ctrl+`')
  assert.equal(logs.getAttribute('aria-pressed'), 'false')
  await act(async () => { logs.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(shell().logsOpen, true)
  assert.equal(logs.getAttribute('aria-pressed'), 'true')
  await act(async () => { logs.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(shell().logsOpen, false)
  assert.equal(view.container.querySelector('[data-dock-tool="settings"]')?.getAttribute('href'), '/settings')
  const shortcuts = view.container.querySelector<HTMLButtonElement>('[data-dock-tool="shortcuts"]')!
  await act(async () => { shortcuts.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(shell().shortcutsOpen, true)
  await view.unmount()
})
