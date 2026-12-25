import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test, { afterEach, before } from 'node:test'
import React from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

const page = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: page })

// happy-dom has no layout, so the strip gets one here: every page link is `pillWidth` wide, the strip as
// wide as `room`, and scrolling stops at both ends as it does in a browser.
let pillWidth = 90
const STRIP_LEFT = 104
let room = 954
let resized: () => void = () => {}

const isStrip = (element: Element) => element.classList.contains('orbit-pills')
const contentWidth = (strip: Element) => strip.children.length * pillWidth
const offsets = new WeakMap<Element, number>()

function define(name: string, get: (this: HTMLElement) => number, set?: (this: HTMLElement, value: number) => void) {
  Object.defineProperty(page.HTMLElement.prototype, name, { configurable: true, get, set })
}

before(() => {
  define('clientWidth', function () { return isStrip(this) ? Math.min(room, contentWidth(this)) : 0 })
  define('scrollWidth', function () { return isStrip(this) ? contentWidth(this) : 0 })
  define('offsetWidth', function () { return isStrip(this) ? Math.min(room, contentWidth(this)) : pillWidth })
  define('offsetLeft', function () {
    return isStrip(this) ? STRIP_LEFT : STRIP_LEFT + [...(this.parentElement?.children ?? [])].indexOf(this) * pillWidth
  })
  define('scrollLeft', function () { return offsets.get(this) ?? 0 }, function (value) {
    offsets.set(this, Math.max(0, Math.min(value, this.scrollWidth - this.clientWidth)))
  })
  Object.defineProperty(globalThis, 'ResizeObserver', {
    configurable: true,
    value: class {
      constructor(callback: () => void) { resized = callback }
      observe() {}
      unobserve() {}
      disconnect() { resized = () => {} }
    },
  })
  const sheet = document.createElement('style')
  sheet.textContent = readFileSync(new URL('../../app/globals.css', import.meta.url), 'utf8')
  document.head.append(sheet)
})

type View = Awaited<ReturnType<typeof mount>>
let view: View | undefined

afterEach(async () => {
  await view?.unmount()
  view = undefined
  room = 954
  pillWidth = 90
})

async function mount(open: string) {
  const [{ OrbitSheet }, { ConsoleShellProvider }, { SETTINGS_PAGES }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('./orbit-sheet.tsx'),
    import('./console-shell-context.tsx'),
    import('@/components/orbit/pages/settings/settings-nav.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('./orbit-shell.test-helpers.tsx'),
  ])
  const items = SETTINGS_PAGES.filter((item) => !item.unlisted).map((item) => ({ id: item.id, label: item.label, href: item.href, icon: item.icon, tooltip: item.sub }))
  const tree = (href: string, counts = {}) => (
    <ShellRoute pathname={href}>
      <ConsoleShellProvider>
        <div className="console-root orbit-root">
          <OrbitSheet space={{ id: 'settings', label: 'Settings', icon: items[0].icon, key: ',', items }} title="Settings" activeItemId={items.find((item) => item.href === href)?.id} counts={counts}>
            <p>page</p>
          </OrbitSheet>
        </div>
      </ConsoleShellProvider>
    </ShellRoute>
  )
  document.body.replaceChildren()
  const rendered = await renderClient(tree(open))
  const strip = rendered.container.querySelector<HTMLElement>('.orbit-pills')!
  return { ...rendered, strip, show: (href: string, counts = {}) => rendered.rerender(tree(href, counts)) }
}

/** Where the open page's link sits inside the visible part of the strip. */
function current(strip: HTMLElement) {
  const pill = strip.querySelector<HTMLElement>('[aria-current="page"]')
  assert.ok(pill, 'one page is marked as open')
  const left = pill.offsetLeft - strip.offsetLeft - strip.scrollLeft
  return { left, right: left + pill.offsetWidth }
}

function assertCurrentShown(strip: HTMLElement, at: string) {
  const { left, right } = current(strip)
  assert.ok(left >= 0 && right <= strip.clientWidth, `${at}: the open page's link spans ${left}-${right} of ${strip.clientWidth}`)
}

test('opening a page late in the Settings strip shows its link, at desktop and phone widths', async () => {
  for (const width of [954, 480, 200]) {
    room = width
    view = await mount('/settings/setup/')
    assertCurrentShown(view.strip, `${width}px`)
    await view.unmount()
    view = undefined
  }
})

test('the strip follows to the next page only when its link is out of view', async () => {
  view = await mount('/settings/')
  assert.equal(view.strip.scrollLeft, 0)
  await view.show('/settings/core/')
  assert.equal(view.strip.scrollLeft, 0, 'a link already in view does not move the strip')
  await view.show('/settings/design-system/')
  assertCurrentShown(view.strip, 'last page')
  await view.show('/settings/')
  assertCurrentShown(view.strip, 'first page')
})

test('a strip that gets narrower keeps the open page in view', async () => {
  view = await mount('/settings/teams/')
  assert.equal(view.strip.scrollLeft, 0)
  room = 400
  resized()
  assertCurrentShown(view.strip, 'after Phoenix docks')
})

test('a new count or a content resize leaves the strip where the user scrolled it', async () => {
  view = await mount('/settings/')
  view.strip.scrollLeft = 500
  await view.show('/settings/', { 's-doctor': 3 })
  resized()
  assert.equal(view.strip.scrollLeft, 500)
})

test('links that get wider under an untouched strip do not push the open page out of view', async () => {
  view = await mount('/settings/design-system/')
  pillWidth = 100
  resized()
  assertCurrentShown(view.strip, 'after the font loads')
})

test('the strip marks each side that has more pages, and nothing when all fit', async () => {
  view = await mount('/settings/')
  const { strip } = view
  const sides = () => [strip.hasAttribute('data-more-before'), strip.hasAttribute('data-more-after')]
  const scrollTo = (left: number) => {
    strip.scrollLeft = left
    strip.dispatchEvent(new Event('scroll'))
  }
  assert.deepEqual(sides(), [false, true])
  scrollTo(300)
  assert.deepEqual(sides(), [true, true])
  scrollTo(9999)
  assert.deepEqual(sides(), [true, false])
  room = 5000
  resized()
  assert.deepEqual(sides(), [false, false])
})

test('the strip can be scrolled with a mouse: it has a scrollbar', async () => {
  // Outside `.console-root`, whose rule for every scrollbar happy-dom ranks above this one.
  const strip = document.createElement('nav')
  strip.className = 'orbit-pills'
  document.body.replaceChildren(strip)
  const style = getComputedStyle(strip)
  assert.equal(style.overflowX, 'auto')
  assert.notEqual(style.scrollbarWidth, 'none')
})
