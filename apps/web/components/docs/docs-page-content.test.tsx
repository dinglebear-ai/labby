import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'
import { SearchParamsContext } from 'next/dist/shared/lib/hooks-client-context.shared-runtime'

import { installTestDom } from '@/lib/testing/dom-install.ts'

const testWindow = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

// happy-dom fires hashchange after pushState; browsers do not. Only `goTo` sends one.
const addressChanges = new WeakSet<Event>()
window.addEventListener('hashchange', (event) => { if (!addressChanges.has(event)) event.stopImmediatePropagation() })

const FILES: Record<string, string> = {
  'README.md': '# Overview\n\nWelcome to the overview.',
  'NOTES.md': '---\ntitle: "Notes"\nupdated: "2026-12-25"\n---\n\n# Notes\n\nText.',
  'runtime/CONFIG.md': [
    '# Configuration',
    '[Limits](#limits) [Second limits](#limits-1) [Precedence](#env--toml-precedence) [Café](#caf%C3%A9)',
    '[Gone](#no-such-section) [Bad escape](#%E0%A4%A) [Top](#top) [Note link](#user-content-fn-1) Text[^1]',
    '## Limits', 'First.', '## `ENV` & TOML precedence', 'Order.', '## Limits', 'Second.', '## Café', 'Last.', '[^1]: A footnote.',
  ].join('\n\n'),
}
const MANIFEST = {
  version: 1,
  documents: Object.entries(FILES).map(([path, text]) => ({ path, title: path, section: 'Overview', bytes: text.length, status: null })),
}

/** Text of each heading the page scrolled to, in order. */
const jumps: string[] = []
const mounted: Array<() => Promise<void>> = []

test.beforeEach(() => {
  jumps.length = 0
  Object.defineProperty(window.HTMLElement.prototype, 'scrollIntoView', {
    configurable: true,
    value(this: HTMLElement) { jumps.push(this.textContent ?? '') },
  })
})
test.afterEach(async () => { for (const close of mounted.splice(0)) await close() })

async function openDocs(url: string) {
  const [{ renderClient }, { ShellRoute, pushed }, { DocsPageContent }] = await Promise.all([
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
    import('./docs-page-content'),
  ])
  const requests: string[] = []
  const previousFetch = globalThis.fetch
  globalThis.fetch = async (input) => {
    const path = String(input)
    requests.push(path)
    if (path === '/_docs/manifest.json') return new Response(JSON.stringify(MANIFEST))
    const text = FILES[decodeURIComponent(path.replace('/_docs/', ''))]
    return text === undefined ? new Response('', { status: 404 }) : new Response(text)
  }
  testWindow.happyDOM.setURL('http://localhost' + url)
  pushed.length = 0
  const page = () => (
    <ShellRoute pathname="/docs">
      <SearchParamsContext.Provider value={new URLSearchParams(window.location.search)}>
        <DocsPageContent />
      </SearchParamsContext.Provider>
    </ShellRoute>
  )
  const view = await renderClient(page())
  mounted.push(async () => { await view.unmount(); globalThis.fetch = previousFetch })
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  await settle()

  const main = () => view.container.querySelector('section[aria-label="Document"]') as HTMLElement
  return {
    requests,
    pushed,
    main,
    /** Follow a link by its text; answers whether the page handled the click itself. */
    follow: async (label: string, init: MouseEventInit = {}) => {
      const link = [...main().querySelectorAll('a')].find((anchor) => anchor.textContent === label)
      assert.ok(link, `no link named ${label}`)
      const click = new MouseEvent('click', { bubbles: true, cancelable: true, button: 0, ...init })
      // The browser's own follow-up is not under test, only whether the page left it to the browser.
      let handled = false
      window.addEventListener('click', (event) => { handled = event.defaultPrevented; event.preventDefault() }, { once: true })
      await act(async () => { link.dispatchEvent(click) })
      return handled
    },
    goTo: async (next: string) => {
      const { hash } = window.location
      testWindow.happyDOM.setURL('http://localhost' + next)
      if (window.location.hash !== hash) {
        const change = new Event('hashchange')
        addressChanges.add(change)
        await act(async () => { window.dispatchEvent(change) })
      }
      await view.rerender(page())
      await settle()
    },
  }
}

test('a section link moves to its section, keeps the page and records the address', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md')
  assert.deepEqual(jumps, [])

  assert.equal(await docs.follow('Limits'), true)
  assert.deepEqual(jumps, ['Limits'])
  assert.equal(window.location.href, 'http://localhost/docs?doc=runtime%2FCONFIG.md#limits')
  assert.equal(document.activeElement?.textContent, 'Limits')

  assert.equal(await docs.follow('Precedence'), true)
  assert.equal(await docs.follow('Café'), true)
  assert.deepEqual(jumps, ['Limits', 'ENV & TOML precedence', 'Café'])
})

test('a repeated heading is reached through its numbered link', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md')
  await docs.follow('Second limits')
  const [first, second] = [...docs.main().querySelectorAll('h2')].filter((heading) => heading.textContent === 'Limits')
  assert.ok(first && second)
  // Compared as booleans: printing two DOM trees in a failure exhausts memory.
  assert.equal(document.activeElement === second, true)
})

test('following the same section link twice moves again without a second history entry', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md')
  await docs.follow('Limits')
  const entries = window.history.length
  await docs.follow('Limits')
  assert.deepEqual(jumps, ['Limits', 'Limits'])
  assert.equal(window.history.length, entries)
})

test('a click that asks for a new tab is left to the browser', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md')
  for (const init of [{ ctrlKey: true }, { metaKey: true }, { shiftKey: true }, { altKey: true }]) {
    assert.equal(await docs.follow('Limits', init), false)
  }
  assert.deepEqual(jumps, [])
})

test('a link to a section the document lacks stays on the page', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md')
  assert.equal(await docs.follow('Gone'), true)
  assert.equal(await docs.follow('Bad escape'), true)
  assert.deepEqual(jumps, [])
  assert.match(docs.main().textContent ?? '', /Configuration/)
})

test('the start of the document and a footnote are reached too', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md')
  await docs.follow('Top')
  assert.match(jumps[0] ?? '', /^Configuration/)
  await docs.follow('Note link')
  assert.match(jumps[1] ?? '', /^\s*A footnote\./)
})

test('an address with a section opens the document at that section', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md#limits-1')
  assert.deepEqual(jumps, ['Limits'])
  await docs.goTo('/docs?doc=runtime%2FCONFIG.md#caf%C3%A9')
  assert.deepEqual(jumps, ['Limits', 'Café'])
  await docs.goTo('/docs?doc=README.md')
  assert.match(docs.main().textContent ?? '', /Welcome to the overview/)
})

test('leaving the section by Back returns to the start of the document', async () => {
  const docs = await openDocs('/docs?doc=runtime%2FCONFIG.md')
  await docs.follow('Café')
  await docs.goTo('/docs?doc=runtime%2FCONFIG.md')
  assert.equal(jumps.length, 2)
  assert.match(jumps[1] ?? '', /^Configuration/)
  await docs.goTo('/docs?doc=README.md')
  assert.equal(jumps.length, 2)
})

test('an unknown document is reported as missing instead of showing another one', async () => {
  const docs = await openDocs('/docs?doc=nope.md')
  const alert = docs.main().querySelector('[role="alert"]')
  assert.match(alert?.textContent ?? '', /Document not found/)
  assert.match(alert?.textContent ?? '', /nope\.md/)
  assert.doesNotMatch(docs.main().textContent ?? '', /Welcome to the overview/)
  assert.deepEqual(docs.requests, ['/_docs/manifest.json'])
  assert.equal(document.querySelectorAll('nav [aria-current="page"]').length, 0)

  const overview = [...docs.main().querySelectorAll('button')].find((button) => button.textContent === 'Open the overview')
  assert.ok(overview)
  await act(async () => { overview.click() })
  assert.deepEqual(docs.pushed, ['/docs'])

  await docs.goTo('/docs')
  assert.match(docs.main().textContent ?? '', /Welcome to the overview/)
  assert.doesNotMatch(docs.main().textContent ?? '', /Document not found/)
})

test('no requested document still opens the overview', async () => {
  for (const url of ['/docs', '/docs?doc=']) {
    const docs = await openDocs(url)
    assert.match(docs.main().textContent ?? '', /Welcome to the overview/)
    assert.doesNotMatch(docs.main().textContent ?? '', /not found/i)
    await mounted.pop()?.()
  }
})

test('front matter is shown as code, not as a heading', async () => {
  const docs = await openDocs('/docs?doc=NOTES.md')
  const headings = [...docs.main().querySelectorAll('h1, h2')].map((heading) => heading.textContent)
  assert.deepEqual(headings, ['Notes'])
  assert.match(docs.main().querySelector('pre')?.textContent ?? '', /updated: "2026-12-25"/)
})

test('the document is a region of the page, not a second main landmark', async () => {
  const docs = await openDocs('/docs')
  assert.equal(docs.main().querySelectorAll('main').length, 0)
  assert.equal(document.querySelectorAll('[data-docs-page] main').length, 0)
})
