import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { Window } from 'happy-dom'

import { browserApi } from '@/lib/api/browser-client'
import type { BrowserIdentity } from '@/lib/types/browser'

function installDom() {
  const window = new Window()
  for (const key of ['document', 'navigator', 'HTMLElement', 'HTMLButtonElement', 'Node', 'Event', 'MouseEvent', 'PointerEvent', 'KeyboardEvent', 'CustomEvent', 'DOMException', 'MutationObserver'] as const) {
    Object.defineProperty(globalThis, key, { configurable: true, value: window[key] })
  }
  Object.defineProperty(globalThis, 'window', { configurable: true, value: window })
  Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
  Object.defineProperty(globalThis, 'getComputedStyle', { configurable: true, value: window.getComputedStyle.bind(window) })
  Object.defineProperty(globalThis, 'requestAnimationFrame', { configurable: true, value: (callback: FrameRequestCallback) => window.setTimeout(() => callback(Date.now()), 0) })
  Object.defineProperty(globalThis, 'cancelAnimationFrame', { configurable: true, value: window.clearTimeout.bind(window) })
  Object.defineProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT', { configurable: true, value: true })
  return window
}

const identity: BrowserIdentity = {
  id: 'browser-1', display_name: 'Operator Chrome', extension_id: 'abcdefghijklmnopabcdefghijklmnop',
  paired_at: 1, last_seen_at: null, revoked_at: null, connected: true,
}

function button(label: string, root: ParentNode = document.body) {
  const found = [...root.querySelectorAll('button')].find((entry) => entry.textContent?.trim() === label)
  assert.ok(found, `missing ${label} button`)
  return found
}

test('failed revocation preserves confirmation for retry; successful retry closes it', async () => {
  const window = installDom()
  const { BrowsersPage } = await import('./browsers-page')
  const { createRoot } = await import('react-dom/client')
  const original = { ...browserApi }
  let calls = 0
  let rejectFirst!: (error: Error) => void
  const firstRevoke = new Promise<BrowserIdentity>((_resolve, reject) => { rejectFirst = reject })
  browserApi.list = async () => [identity]
  browserApi.pairings = async () => []
  browserApi.sessions = async () => ({ sessions: [], next_cursor: null, detail_warnings: [] })
  browserApi.revoke = async () => {
    calls += 1
    if (calls === 1) return firstRevoke
    return { ...identity, revoked_at: 2 }
  }
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  try {
    await act(async () => root.render(<BrowsersPage />))
    assert.match(container.textContent ?? '', /1 connected/)
    assert.equal(container.querySelectorAll('[data-console-hero-stat-icon]').length, 0)
    assert.ok(container.querySelector('[data-browser-connection-dot]'))
    const revoke = container.querySelector<HTMLButtonElement>('button[aria-label="Revoke Operator Chrome"]')
    assert.ok(revoke, 'paired browser row keeps a revoke control')
    await act(async () => revoke.click())
    assert.ok(document.querySelector('[data-slot="alert-dialog-content"]'))
    await act(async () => {
      const confirm = button('Revoke browser')
      confirm.click()
      confirm.click()
    })
    assert.equal(calls, 1, 'overlapping confirmations must send only one revocation')
    await act(async () => rejectFirst(new Error('Revocation denied; sign in again.')))
    assert.equal(calls, 1)
    assert.ok(document.querySelector('[data-slot="alert-dialog-content"]'), 'failed revocation must leave its confirmation open')
    await act(async () => button('Revoke browser').click())
    assert.equal(calls, 2)
    assert.ok(document.querySelector('[data-slot="alert-dialog-content"]') === null)
  } finally {
    await act(async () => root.unmount())
    container.remove()
    Object.assign(browserApi, original)
    await window.happyDOM.close()
  }
})



test('partial browser session detail failures stay visible without blanking the bridge', async () => {
  const window = installDom()
  const { BrowsersPage } = await import('./browsers-page')
  const { createRoot } = await import('react-dom/client')
  const original = { ...browserApi }
  browserApi.list = async () => [identity]
  browserApi.pairings = async () => []
  browserApi.sessions = async () => ({
    sessions: [],
    next_cursor: null,
    detail_warnings: ['Session stale-session details unavailable: session disappeared'],
  })
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  try {
    await act(async () => root.render(<BrowsersPage />))
    assert.ok(document.body.textContent?.includes('Part of the browser connection needs attention'))
    assert.ok(document.body.textContent?.includes('stale-session'))
    assert.ok(document.body.textContent?.includes('Operator Chrome'))
    assert.equal(document.body.textContent?.includes('Browsers can’t be shown right now'), false)
  } finally {
    await act(async () => root.unmount())
    container.remove()
    Object.assign(browserApi, original)
    await window.happyDOM.close()
  }
})

test('session pagination exposes older bounded pages instead of hiding them', async () => {
  const window = installDom()
  const { BrowsersPage } = await import('./browsers-page')
  const { createRoot } = await import('react-dom/client')
  const original = { ...browserApi }
  const cursors: Array<string | undefined> = []
  browserApi.list = async () => []
  browserApi.pairings = async () => []
  browserApi.sessions = async (_signal, cursor) => {
    cursors.push(cursor)
    return cursor === 'older-page'
      ? { sessions: [], next_cursor: null, detail_warnings: [] }
      : { sessions: [], next_cursor: 'older-page', detail_warnings: [] }
  }
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  try {
    await act(async () => root.render(<BrowsersPage />))
    assert.deepEqual(cursors, [undefined])
    assert.match(container.textContent ?? '', /0 connected/)
    assert.ok(document.body.textContent?.includes('Session page 1'))
    await act(async () => button('Next pages').click())
    assert.deepEqual(cursors, [undefined, 'older-page'])
    assert.ok(document.body.textContent?.includes('Session page 2'))
    assert.ok(document.body.textContent?.includes('No active WebMCP pages on this session page'))
    await act(async () => button('Previous pages').click())
    assert.deepEqual(cursors, [undefined, 'older-page', undefined])
    assert.ok(document.body.textContent?.includes('Session page 1'))
  } finally {
    await act(async () => root.unmount())
    container.remove()
    Object.assign(browserApi, original)
    await window.happyDOM.close()
  }
})

for (const scenario of [
  { name: 'three detail warnings with connected sections', rejectedSections: 0, detailWarnings: 3, totalFailure: false },
  { name: 'two failed sections with one detail warning', rejectedSections: 2, detailWarnings: 1, totalFailure: false },
  { name: 'three failed top-level sections', rejectedSections: 3, detailWarnings: 0, totalFailure: true },
]) {
  test(`browser outage classification uses request statuses: ${scenario.name}`, async () => {
    const window = installDom()
    const { BrowsersPage } = await import('./browsers-page')
    const { createRoot } = await import('react-dom/client')
    const original = { ...browserApi }
    browserApi.list = async () => {
      if (scenario.rejectedSections >= 1) throw new Error('browsers unavailable')
      return [identity]
    }
    browserApi.pairings = async () => {
      if (scenario.rejectedSections >= 2) throw new Error('pairings unavailable')
      return []
    }
    browserApi.sessions = async () => {
      if (scenario.rejectedSections >= 3) throw new Error('sessions unavailable')
      return { sessions: [], next_cursor: null, detail_warnings: Array.from({ length: scenario.detailWarnings }, (_, index) => `Session ${index} details unavailable`) }
    }
    const container = document.createElement('div')
    document.body.appendChild(container)
    const root = createRoot(container)
    try {
      await act(async () => root.render(<BrowsersPage />))
      assert.equal(container.textContent?.includes('Browsers can’t be shown right now'), scenario.totalFailure)
      assert.equal(container.textContent?.includes('Part of the browser connection needs attention'), !scenario.totalFailure)
    } finally {
      await act(async () => root.unmount())
      container.remove()
      Object.assign(browserApi, original)
      await window.happyDOM.close()
    }
  })
}

test('a page tool shows its title and the other site that registered it', async () => {
  const window = installDom()
  const { BrowsersPage } = await import('./browsers-page')
  const { createRoot } = await import('react-dom/client')
  const original = { ...browserApi }
  const tool = { description: '', input_schema: {}, annotations: null }
  browserApi.list = async () => [identity]
  browserApi.pairings = async () => []
  browserApi.sessions = async () => ({
    sessions: [{
      id: 'session-1', browser_id: identity.id, tab_id: 1, document_id: 'doc', origin: 'https://shop.example',
      sanitized_path: '/', page_title: 'Shop', catalog_revision: 1, catalog_fingerprint: 'one', catalog_digest: 'digest',
      enabled: false, status: 'active', last_seen_at: 1,
      tools: [
        { ...tool, name: 'cart', title: 'Show the cart', origin: 'https://shop.example' },
        { ...tool, name: 'pay', origin: 'https://widgets.example' },
        { ...tool, name: 'help' },
      ],
    }],
    next_cursor: null,
    detail_warnings: [],
  })
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  try {
    await act(async () => root.render(<BrowsersPage />))
    const [cart, pay, help] = [...container.querySelectorAll('.gw-tool-chip')].map((chip) => chip.textContent ?? '')
    assert.match(cart, /Show the cart/)
    assert.doesNotMatch(cart, /Registered by/)
    assert.match(pay, /Registered by https:\/\/widgets\.example, not by this page/)
    assert.doesNotMatch(help, /Registered by/)
  } finally {
    await act(async () => root.unmount())
    container.remove()
    Object.assign(browserApi, original)
    await window.happyDOM.close()
  }
})
