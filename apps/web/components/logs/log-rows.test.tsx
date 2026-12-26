import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { toast } from 'sonner'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { installTestDom, renderClient } from '../../lib/testing/dom-test-utils.tsx'
import { LogsPage } from '../orbit/pages/observe/logs-page.tsx'
import { LogsPageContent } from './logs-page-content.tsx'

const line = (n: number) => ({
  timestamp: new Date(Date.UTC(2026, 8, 9, 12, 0, 0, n)).toISOString(), level: 'INFO', service: 'gateway', target: null,
  message: `line ${n}`, action: null, kind: null, file: 'labby.jsonl', fields: { n },
})

/** Newest first, as the server returns them. */
const windowEndingAt = (last: number, size = 250) => Array.from({ length: Math.min(size, last) }, (_, index) => line(last - index))

for (const [name, Page] of [['the Logs page', () => <LogsPage />], ['the server page Logs tab', () => <LogsPageContent embedded />]] as const) {
  async function open(t: TestContext, first: unknown[]) {
    const window = installTestDom()
    const previousFetch = globalThis.fetch
    const copied: string[] = []
    Object.defineProperty(window.navigator, 'clipboard', { configurable: true, value: { writeText: async (value: string) => { copied.push(value) } } })
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: 100, csrfToken: 'csrf', isAdmin: true })
    let entries = first
    globalThis.fetch = async () => new Response(JSON.stringify({ kind: 'server_logs', entries, available_sources: ['gateway'], available_sources_complete: true, matched: entries.length, scanned_lines: entries.length, malformed_lines: 0, scanned_bytes: 1, max_scan_bytes: 1, truncated: false }), { status: 200 })
    const view = await renderClient(<Page />)
    t.after(async () => { await view.unmount(); globalThis.fetch = previousFetch })
    const stream = view.container.querySelector<HTMLElement>('[role="log"]')!
    const row = (text: string) => [...stream.querySelectorAll<HTMLElement>('[data-log-line="1"]')].find((candidate) => new RegExp(`${text}\\b`).test(candidate.textContent ?? ''))!
    const key = (target: Element, value: string) => act(async () => { target.dispatchEvent(new window.KeyboardEvent('keydown', { key: value, bubbles: true, cancelable: true }) as unknown as Event) })
    return {
      window, stream, row, key, copied,
      /** Submitting the filter form runs the same load the 5-second poll does. */
      refresh: (next: unknown[]) => act(async () => {
        entries = next
        view.container.querySelector('form')!.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }) as unknown as Event)
        await new Promise((resolve) => setTimeout(resolve, 10))
      }),
    }
  }

  test(`${name}: an open, focused line survives refreshes of a full window`, async (t) => {
    const page = await open(t, windowEndingAt(250))
    const opened = page.row('line 200')
    opened.focus()
    await page.key(opened, 'Enter')
    assert.equal(opened.getAttribute('aria-expanded'), 'true')
    let inserted = 0
    const observer = new page.window.MutationObserver((records) => {
      for (const record of records) inserted += record.addedNodes.length
    })
    observer.observe(page.stream as never, { childList: true })
    await page.refresh(windowEndingAt(253))
    observer.disconnect()
    assert.equal(opened.isConnected, true)
    assert.equal(opened.getAttribute('aria-expanded'), 'true')
    assert.equal(document.activeElement === opened, true)
    assert.equal(inserted, 3, 'only the new lines are added, so only they are announced')
    assert.equal(page.stream.querySelectorAll('[data-log-line="1"]').length, 250)
  })

  test(`${name}: identical lines keep separate rows`, async (t) => {
    const twin = line(1)
    const page = await open(t, [line(2), twin, { ...twin }])
    const rows = [...page.stream.querySelectorAll<HTMLElement>('[data-log-line="1"]')]
    assert.equal(rows.length, 3)
    await page.key(rows[0], 'Enter')
    assert.deepEqual(rows.map((row) => row.getAttribute('aria-expanded')), ['true', 'false', 'false'])
    await page.refresh([line(3), line(2), twin, { ...twin }])
    assert.ok(rows.every((row) => row.isConnected))
    await page.refresh([line(4), line(3), line(2), twin])
    assert.deepEqual(rows.map((row) => row.isConnected), [false, true, true], 'the oldest copy is the one that leaves')
  })

  test(`${name}: Enter and Space on the copy button are left to the button`, async (t) => {
    const page = await open(t, [line(1)])
    const row = page.row('line 1')
    assert.equal(row.tagName, 'BUTTON', 'line expansion is a native button')
    assert.equal(row.querySelector('button'), null, 'the expansion button never contains another button')
    const copy = row.parentElement!.querySelector<HTMLButtonElement>('button[aria-label="Copy log line"]')!
    assert.equal(copy.parentElement, row.parentElement, 'copy is a sibling control')
    copy.focus()
    for (const value of ['Enter', ' ']) {
      const event = new page.window.KeyboardEvent('keydown', { key: value, bubbles: true, cancelable: true })
      await act(async () => { copy.dispatchEvent(event as unknown as Event) })
      assert.equal(event.defaultPrevented, false, 'the browser still turns the key into a click on the button')
      assert.equal(row.getAttribute('aria-expanded'), 'false')
    }
    await act(async () => { copy.click() })
    assert.equal(page.copied.length, 1)
    await page.key(row, ' ')
    assert.equal(row.getAttribute('aria-expanded'), 'true')
  })

  test(`${name}: a line counts as copied only when the browser copied it`, async (t) => {
    const page = await open(t, [line(1)])
    const copy = page.row('line 1').parentElement!.querySelector<HTMLButtonElement>('button[aria-label="Copy log line"]')!
    const clipboard = (value: unknown) => Object.defineProperty(page.window.navigator, 'clipboard', { configurable: true, value })
    const press = () => act(async () => { copy.click(); await new Promise((resolve) => setTimeout(resolve, 0)) })
    for (const missing of [undefined, { writeText: async () => { throw new Error('blocked') } }]) {
      const before = toast.getHistory().length
      clipboard(missing)
      await press()
      assert.equal(copy.getAttribute('aria-label'), 'Copy log line')
      assert.deepEqual(toast.getHistory().slice(before).map((each) => 'title' in each && each.title), ['Could not copy the log line. Select its text, or download the view.'])
    }
    const before = toast.getHistory().length
    clipboard({ writeText: async () => {} })
    await press()
    assert.equal(copy.getAttribute('aria-label'), 'Log line copied')
    assert.equal(toast.getHistory().length, before)
  })
}
