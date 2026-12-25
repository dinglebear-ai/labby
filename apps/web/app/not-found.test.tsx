import assert from 'node:assert/strict'
import test from 'node:test'

import { installTestDom, renderClient } from '../lib/testing/dom-test-utils.tsx'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

test('an address without a page says so and leads back to Home', async () => {
  const { default: NotFound } = await import('./not-found.tsx')
  const view = await renderClient(<NotFound />)
  try {
    const headings = [...view.container.querySelectorAll('h1')].map((heading) => heading.textContent)
    assert.deepEqual(headings, ['Page not found'])
    assert.ok(view.container.querySelector('main'), 'the page has a main landmark')
    const links = [...view.container.querySelectorAll('a')]
    assert.deepEqual(links.map((link) => [link.textContent, link.getAttribute('href')]), [['Go to Home', '/']])
    links[0].focus()
    assert.equal(document.activeElement, links[0], 'the way back is reachable by keyboard')
    assert.doesNotMatch(view.container.textContent ?? '', /access|workspace/i)
  } finally {
    await view.unmount()
  }
})
