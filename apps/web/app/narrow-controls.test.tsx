import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test, { afterEach, before } from 'node:test'
import React from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

const page = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: page })

// The shell clips sideways (`.orbit-root`, `.orbit-sheet-body`), so a control past the edge cannot
// be scrolled to. No browser runs here: the real stylesheet cascades over the real components at each
// width, and `placeRow` lays the row out from the computed values.

type View = { container: HTMLElement; unmount: () => Promise<void> }
type Box = { left: number; right: number; line: number }

/** 320px is 1280px at 400% zoom; 700 and 900 are the last widths of the phone rules. */
const WIDTHS = [320, 360, 390, 430, 560, 700, 768, 900]

let view: View | undefined

before(() => {
  const sheet = document.createElement('style')
  sheet.textContent = readFileSync(new URL('./globals.css', import.meta.url), 'utf8')
  document.head.append(sheet)
})

afterEach(async () => {
  await view?.unmount()
  view = undefined
})

function setWidth(width: number) {
  page.happyDOM.setViewport({ width, height: 800 })
  // happy-dom keeps computed styles until the document changes, not until the viewport does.
  document.body.setAttribute('data-width', String(width))
}

const px = (value: string) => Number.parseFloat(value) || 0

function style(selector: string, from: ParentNode = document) {
  const element = from.querySelector(selector)
  assert.ok(element, `${selector} is rendered`)
  return getComputedStyle(element)
}

const sidePadding = (box: CSSStyleDeclaration) => px(box.paddingLeft) + px(box.paddingRight)

/** Room a page has inside the full-width phone sheet. */
const pageRoom = (width: number) => width - sidePadding(style('.orbit-sheet-body'))

/** One flex row by the flexbox algorithm: break into lines, shrink to the item minimum, then justify. */
function placeRow(row: CSSStyleDeclaration, items: Array<{ width: number; min?: number; shrink?: number }>, room: number): Box[] {
  const gap = px(row.columnGap || row.gap)
  const lines: Array<typeof items> = [[]]
  let used = 0
  for (const item of items) {
    const next = used === 0 ? item.width : used + gap + item.width
    if (row.flexWrap === 'wrap' && used > 0 && next > room) {
      lines.push([item])
      used = item.width
    } else {
      lines[lines.length - 1].push(item)
      used = next
    }
  }
  return lines.flatMap((line, index) => {
    const gaps = gap * (line.length - 1)
    let over = line.reduce((sum, item) => sum + item.width, gaps) - room
    const sizes = line.map((item) => item.width)
    // Items that reach their minimum hand the rest of the overflow to the others.
    for (let pass = 0; over > 0.01 && pass < line.length; pass += 1) {
      const able = line.map((item, at) => ((item.shrink ?? 1) > 0 && sizes[at] > (item.min ?? item.width) ? item.width : 0))
      const total = able.reduce((sum, value) => sum + value, 0)
      if (total === 0) break
      const share = over / total
      able.forEach((weight, at) => {
        const size = Math.max(line[at].min ?? line[at].width, sizes[at] - weight * share)
        over -= sizes[at] - size
        sizes[at] = size
      })
    }
    const free = Math.max(0, room - gaps - sizes.reduce((sum, value) => sum + value, 0))
    const around = row.justifyContent === 'space-around' ? free / line.length : 0
    let left = row.justifyContent === 'flex-end' ? free : around / 2
    return sizes.map((size) => {
      const box = { left, right: left + size, line: index }
      left = box.right + gap + around
      return box
    })
  })
}

/** The width the actions get below a title: their own if it fits, less only if they may shrink. */
function actionsWidth(actions: CSSStyleDeclaration, widths: number[], room: number): number {
  const natural = widths.reduce((sum, value) => sum + value, px(actions.columnGap || actions.gap) * (widths.length - 1))
  return actions.flexShrink === '0' ? natural : Math.min(natural, room)
}

function assertInside(boxes: Box[], room: number, at: string) {
  boxes.forEach((box, index) => {
    assert.ok(box.left >= -0.01 && box.right <= room + 0.01, `${at}: control ${index + 1} spans ${box.left.toFixed(1)}-${box.right.toFixed(1)} of ${room}`)
  })
}

async function mountPage(actions: string[], menu?: string) {
  const [{ OrbitPageHead, OrbitButton, OrbitBadge }, { renderClient }] = await Promise.all([
    import('@/components/orbit/orbit-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  document.body.replaceChildren()
  const buttons = <>{actions.map((label) => <OrbitButton key={label}>{label}</OrbitButton>)}{menu ? <button type="button" className="orbit-icon-btn" aria-label={menu} /> : null}</>
  view = await renderClient(
    <div className="console-root orbit-root">
      <section className="orbit-glass orbit-sheet">
        <main data-main-scroll="1" className="orbit-sheet-body">
          <OrbitPageHead eyebrow="Gateway" title="Server" sub="What it does." badge={{ tone: 'success', label: 'Connected' }} actions={buttons} />
          <div className="orbit-card-head" data-composer-head>
            <span><h2 className="orbit-card-title">Skill</h2><OrbitBadge tone="accent">Draft</OrbitBadge></span>
            <span className="orbit-page-actions">{buttons}</span>
          </div>
        </main>
      </section>
      <aside className="orbit-glass orbit-inspector" />
    </div>,
  )
}

// Rounded widths of each page's labelled buttons in the 13px control face.
const PAGES = [
  { name: 'Skill sources', actions: ['Repositories, All skills', 'Sync all', 'Add repository'], widths: [218, 94, 144] },
  { name: 'Servers', actions: ['Scan configs', 'Reload all', 'Add server'], widths: [130, 119, 121] },
  { name: 'Home', actions: ['Refresh', '1h, 24h, 7d, 30d', 'Needs attention', 'Manage servers'], widths: [150, 201, 170, 155] },
  { name: 'Server', actions: ['Test', 'Reload', 'Edit', 'Remove'], widths: [82, 82, 83, 101], menu: 'More server actions' },
]

for (const { name, actions, widths, menu } of PAGES) {
  test(`${name}: every page action stays inside a narrow screen`, async () => {
    await mountPage(actions, menu)
    for (const width of WIDTHS) {
      setWidth(width)
      const row = style('.orbit-page-head > .orbit-page-actions')
      const all = menu ? [...widths, px(style('.orbit-icon-btn').minWidth) || 36] : widths
      const room = pageRoom(width)
      const boxes = placeRow(row, all.map((value) => ({ width: value })), actionsWidth(row, all, room))
      assertInside(boxes, room, `${width}px`)
      // The server menu opens leftwards from its button and is 192px wide.
      if (menu) assert.ok(boxes[boxes.length - 1].right >= 192, `${width}px: the open menu keeps its left edge on screen, right edge ${boxes[boxes.length - 1].right}`)
    }
  })
}

test('page actions keep one line, at their own width, where they fit', async () => {
  await mountPage(['Scan configs', 'Reload all', 'Add server'])
  setWidth(1280)
  const row = style('.orbit-page-head > .orbit-page-actions')
  const widths = [130, 119, 121]
  assert.equal(actionsWidth(row, widths, 1000), 386)
  assert.deepEqual(placeRow(row, widths.map((width) => ({ width })), 386).map((box) => box.line), [0, 0, 0])
})

// Rounded widths, as above: a filter named after a long server beside its More filters button,
// and Capabilities' refresh, Browse all and three 44px view buttons.
const TOOLBARS = [
  { name: 'Activity', widths: [211, 124] },
  { name: 'Capabilities', widths: [41, 115, 138] },
]

for (const { name, widths } of TOOLBARS) {
  test(`${name}: controls beside the search field stay inside a narrow screen`, async () => {
    const [{ OrbitToolbar }, { renderClient }] = await Promise.all([
      import('@/components/orbit/orbit-page.tsx'),
      import('@/lib/testing/dom-test-utils.tsx'),
    ])
    document.body.replaceChildren()
    view = await renderClient(
      <div className="console-root orbit-root">
        <main data-main-scroll="1" className="orbit-sheet-body">
          <OrbitToolbar search="" onSearch={() => {}} placeholder="Filter">{widths.map((width) => <button key={width} type="button" />)}</OrbitToolbar>
        </main>
      </div>,
    )
    for (const width of WIDTHS) {
      setWidth(width)
      const row = style('.orbit-toolbar-extra')
      const room = pageRoom(width)
      const boxes = placeRow(row, widths.map((value) => ({ width: value })), room)
      assertInside(boxes, room, `${width}px`)
    }
    setWidth(1280)
    assert.notEqual(style('.orbit-toolbar-extra').flexWrap, 'wrap', 'a desktop toolbar keeps its controls together')
  })
}

test('page actions inside a card head drop below its title instead of leaving the card', async () => {
  await mountPage(['New', 'Save'], 'More artifact actions')
  setWidth(320)
  assert.equal(style('[data-composer-head]').flexWrap, 'wrap')
  assert.notEqual(style('[data-composer-head] > .orbit-page-actions').flexShrink, '0')
})

test('a long page title breaks and its status badge drops below it', async () => {
  await mountPage(['Edit'])
  setWidth(320)
  assert.equal(style('.orbit-page-title-row').flexWrap, 'wrap')
  assert.equal(style('.orbit-page-title').overflowWrap, 'anywhere')
})

test('the inspector is never wider than the screen it floats over', async () => {
  await mountPage(['Edit'])
  for (const width of WIDTHS) {
    setWidth(width)
    const inspector = style('.orbit-inspector')
    const inset = inspector.maxWidth.match(/^calc\(100% - (\d+)px\)$/)
    const size = Math.min(px(inspector.width), inset ? width - Number(inset[1]) : Number.POSITIVE_INFINITY)
    assert.ok(width - px(inspector.right) - size >= 0, `${width}px: left edge at ${width - px(inspector.right) - size}`)
  }
})

test('every dock button stays on a phone screen, tall enough to touch', async () => {
  const [{ OrbitDock, ORBIT_DOCK_TOOLS }, { ConsoleShellProvider }, { consoleSpaces }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('@/components/console/orbit-dock.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/components/console/nav-model.ts'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  document.body.replaceChildren()
  view = await renderClient(
    <ShellRoute pathname="/gateways">
      <ConsoleShellProvider>
        <div className="console-root orbit-root">
          <OrbitDock spaces={consoleSpaces} activeSpace="gateway" tools={ORBIT_DOCK_TOOLS} />
        </div>
      </ConsoleShellProvider>
    </ShellRoute>,
  )
  const dock = view.container.querySelector('[data-orbit-dock]')!
  // 256px is 1280px at 500% zoom.
  for (const width of [256, 280, ...WIDTHS]) {
    setWidth(width)
    const row = getComputedStyle(dock)
    assert.equal(style('[data-dock-label]', dock).display, 'none')
    let edges = 0
    const items = [...dock.children].map((child) => {
      const box = getComputedStyle(child)
      const shrink = box.flexShrink === '' ? 1 : Number(box.flexShrink)
      if (!child.matches('.orbit-dock-btn')) {
        const margins = px(box.marginLeft) + px(box.marginRight)
        edges += margins
        return { width: px(box.width) + margins, shrink: 0 }
      }
      assert.equal(box.height, '44px')
      const icon = Number(child.querySelector('svg')?.getAttribute('width'))
      return { width: Math.max(px(box.minWidth), icon + sidePadding(box), 44), min: Math.max(px(box.minWidth), icon + sidePadding(box)), shrink }
    })
    assert.ok(edges > 0, 'the separator keeps some air')
    const room = width - sidePadding(row)
    const boxes = placeRow(row, items, room)
    assert.equal(boxes.length, 10, 'five spaces, the separator, Phoenix, Logs, Settings and Shortcuts')
    assertInside(boxes, room, `${width}px`)
    ;[...dock.children].forEach((child, at) => {
      if (child.matches('.orbit-dock-btn')) assert.ok(boxes[at].right - boxes[at].left >= (width >= 320 ? 33 : 24), `${width}px: ${child.getAttribute('aria-label')} is ${(boxes[at].right - boxes[at].left).toFixed(1)}px wide`)
    })
  }
  setWidth(1280)
  assert.equal(style('.orbit-dock-btn', dock).minWidth, '44px', 'the floating dock keeps 44px buttons')
})

test('the phone top bar ends above the sheet and keeps the search button clear of a long workspace name', async () => {
  const [{ ConsoleTopbar }, { ConsoleShellProvider }, { renderClient }, { ShellRoute }] = await Promise.all([
    import('@/components/console/console-topbar.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
  ])
  document.body.replaceChildren()
  view = await renderClient(
    <ShellRoute pathname="/gateways">
      <ConsoleShellProvider>
        <div className="console-root orbit-root">
          <ConsoleTopbar status={{ kind: 'loading' }} />
          <section className="orbit-glass orbit-sheet" />
        </div>
      </ConsoleShellProvider>
    </ShellRoute>,
  )
  // `calc(10px + env(...))` is 10px on a screen without insets.
  const inset = (value: string) => px(value.replace(/^calc\((\d+px) \+ env\([^)]*\)\)$/, '$1'))
  for (const width of WIDTHS) {
    setWidth(width)
    const chrome = style('.orbit-chrome')
    const search = style('[data-searchbar]')
    assert.ok(inset(chrome.top) + px(search.height) <= px(style('.orbit-sheet').top), `${width}px: the bar ends at ${inset(chrome.top) + px(search.height)}, the sheet starts at ${style('.orbit-sheet').top}`)
    // Bell 32, gap 10, avatar 38 with its 2px margin; the middle column is the only one with a floor.
    const middle = Number(chrome.gridTemplateColumns.match(/^auto minmax\((\d+)(?:px)?, ?1fr\) auto$/)?.[1] ?? 0)
    assert.ok(middle >= 44, `${width}px: the search button's column is at least 44px, columns are ${chrome.gridTemplateColumns}`)
    assert.ok(width - inset(chrome.left) - inset(chrome.right) - 2 * px(chrome.gap) - middle - 82 >= 46 + 60, `${width}px: the mark and the start of the workspace name fit`)
  }
  const name = style('[data-brand] .orbit-brand-switch > span')
  assert.equal(style('.orbit-brand-switch').maxWidth, '100%')
  assert.equal(name.textOverflow, 'ellipsis')
  assert.equal(name.overflow, 'hidden')
})
