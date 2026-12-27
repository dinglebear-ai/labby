import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test, { afterEach, before } from 'node:test'
import React from 'react'

import { __setBrowserSessionStateForTests } from '@/lib/auth/session-store.ts'
import { installTestDom } from '@/lib/testing/dom-install.ts'

const page = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: page })
for (const name of ['NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: page[name] })

// No browser runs here: the real stylesheet cascades over the real top bar and dock, and the menu's
// box is worked out from its declared top, natural height and height limit.

let unmount: (() => Promise<void>) | undefined

const css = readFileSync(new URL('./globals.css', import.meta.url), 'utf8')
const panels = ['phoenix', 'logs-drawer'].map((name) => readFileSync(new URL(`./orbit/${name}.css`, import.meta.url), 'utf8')).join('\n')

before(() => {
  const sheet = document.createElement('style')
  sheet.textContent = `${css}\n${panels}`
  document.head.append(sheet)
  // happy-dom does not take the layer variables from the stylesheet's `:root`.
  for (const [, name, value] of css.matchAll(/(--z-[a-z]+): (\d+);/g)) document.documentElement.style.setProperty(name, value)
})

afterEach(async () => {
  await unmount?.()
  unmount = undefined
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
})

async function mountChrome() {
  const [{ ConsoleTopbar }, { OrbitDock, ORBIT_DOCK_TOOLS }, { ConsoleShellProvider }, { consoleSpaces }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('@/components/console/console-topbar.tsx'),
    import('@/components/console/orbit-dock.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/components/console/nav-model.ts'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: true,
    authority: { schemaVersion: 1, compatibilityGeneration: 1, principalId: 'fixture', organizationId: 'fixture', activeOwner: { kind: 'personal', id: 'fixture' }, teams: [], projects: [], capabilities: ['platform.manage'], generation: 1 } })
  document.body.replaceChildren()
  const view = await renderClient(
    <ShellRoute pathname="/gateways">
      <ConsoleShellProvider>
        <div className="console-root orbit-root">
          <ConsoleTopbar status={{ kind: 'loading' }} />
          <OrbitDock spaces={consoleSpaces} activeSpace="gateway" tools={ORBIT_DOCK_TOOLS} />
          <div className="orbit-logs-drawer" />
          <section className="phoenix-panel" />
        </div>
      </ConsoleShellProvider>
    </ShellRoute>,
  )
  unmount = view.unmount
  const toggle = async (label: string) => {
    const button = view.container.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)
    assert.ok(button, `${label} is rendered`)
    await React.act(async () => button.click())
    // happy-dom keeps an ancestor's computed style when only its `:has()` match changes.
    view.container.querySelector('.orbit-chrome')?.setAttribute('data-menu-open', button.getAttribute('aria-expanded') ?? '')
  }
  return { container: view.container, toggle }
}

const px = (value: string) => Number.parseFloat(value) || 0

/** A computed layer, `40` or `calc(40 + 1)`, as a number. */
function layer(selector: string): number {
  const element = document.querySelector(selector)
  assert.ok(element, `${selector} is rendered`)
  const terms = getComputedStyle(element).zIndex.replace(/^calc\((.*)\)$/, '$1')
  assert.match(terms, /^\d+( \+ \d+)?$/)
  return terms.split('+').reduce((sum, term) => sum + Number(term), 0)
}

test('the account menu ends on screen and scrolls to every row when the screen is short', async () => {
  const { container, toggle } = await mountChrome()
  await toggle('Account menu')
  const menu = container.querySelector<HTMLElement>('[role="menu"][aria-label="Account"]')
  assert.ok(menu)
  const rows = [...menu.querySelectorAll<HTMLElement>('[data-menurow="1"]')]
  assert.deepEqual(rows.map((row) => row.textContent), ['Light appearance', 'Settings⌘,', 'Credentials and tokens', 'Docs', 'Sign Out'])
  // Head 57, two groups with 5px padding, one divider and the frame.
  const natural = 57 + rows.reduce((sum, row) => sum + px(row.style.height), 0) + 20 + 1 + 2
  const top = px(menu.style.top)
  const limit = menu.style.maxHeight.match(/^calc\(100dvh - (\d+)px\)$/)
  // 180px is 720px at 400% zoom.
  for (const height of [180, 256, 312, 320, 390, 720]) {
    const size = Math.min(natural, limit ? height - Number(limit[1]) : Number.POSITIVE_INFINITY)
    assert.ok(top + size <= height, `${height}px: the menu ends at ${top + size}`)
    assert.ok(size >= 64, `${height}px: at least two rows show at once, ${size}px`)
    if (top + natural + 10 <= height) assert.equal(size, natural, `${height}px: the menu keeps its full height where it fits`)
  }
  assert.equal(menu.style.overflowY, 'auto')
})

test('the account menu stays inside a screen narrower than its full width needs', async () => {
  const { container, toggle } = await mountChrome()
  await toggle('Account menu')
  const menu = container.querySelector<HTMLElement>('[role="menu"][aria-label="Account"]')
  assert.ok(menu)
  const limit = menu.style.maxWidth.match(/^calc\(100vw - (\d+)px\)$/)
  // 256px is 1280px at 500% zoom.
  for (const width of [256, 320, 390]) {
    const size = Math.min(px(menu.style.width), limit ? width - Number(limit[1]) : Number.POSITIVE_INFINITY)
    const left = width - px(menu.style.right) - size
    assert.ok(left >= 0, `${width}px: the menu starts at ${left}`)
    if (width >= 320) assert.equal(size, 236, `${width}px: the menu keeps its full width where it fits`)
  }
})

for (const label of ['Account menu', 'Switch workspace']) {
  test(`${label}: the open menu is above the dock, the logs drawer and Phoenix, which it reaches on a small screen`, async () => {
    const { container, toggle } = await mountChrome()
    for (const width of [320, 1280]) {
      page.happyDOM.setViewport({ width, height: 320 })
      await toggle(label)
      const [chrome, dock] = [layer('.orbit-chrome'), layer('.orbit-dock')]
      // All three come later in the page, so an equal layer paints them over the menu.
      for (const selector of ['.orbit-dock', '.orbit-logs-drawer', '.phoenix-panel']) {
        assert.ok(chrome > layer(selector), `${width}px: menu layer ${chrome}, ${selector} layer ${layer(selector)}`)
      }
      assert.ok(chrome < Number(css.match(/--z-modal: (\d+);/)?.[1]), 'a modal dialog stays above the menu')
      await toggle(label)
      assert.ok(container.querySelector('[role="menu"]') === null)
      assert.equal(layer('.orbit-chrome'), dock, 'a closed menu leaves the layers as they were')
    }
  })
}
