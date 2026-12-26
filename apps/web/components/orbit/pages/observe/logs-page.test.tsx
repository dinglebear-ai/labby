import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import React, { act } from 'react'
import { __setBrowserSessionStateForTests } from '../../../../lib/auth/session-store.ts'
import { installTestDom, renderClient } from '../../../../lib/testing/dom-test-utils.tsx'
import { LogsPage } from './logs-page.tsx'

test('Logs page has the prototype head, level chips, follow toggle and mono rows', async () => {
  const window = installTestDom()
  const previousFetch = globalThis.fetch
  let copiedText = ''
  Object.defineProperty(window.navigator, 'clipboard', {
    configurable: true,
    value: { writeText: async (value: string) => { copiedText = value } },
  })
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: 100, csrfToken: 'csrf', isAdmin: true })
  const requests: Array<{ params: Record<string, unknown> }> = []
  globalThis.fetch = async (_input, init) => {
    const request = JSON.parse(String(init?.body))
    requests.push(request)
    return new Response(JSON.stringify({ kind: 'server_logs', entries: [{
      timestamp: '2026-09-09T12:00:00Z', level: 'ERROR', service: 'gateway', target: null,
      message: 'Request timed out', action: null, kind: 'timeout', file: 'labby.jsonl',
      fields: { message: '<script>not executable</script>', elapsed_ms: 250 },
    }], available_sources: ['gateway', 'upstream.pool'], available_sources_complete: true, matched: 1, scanned_lines: 3, malformed_lines: 0, scanned_bytes: 100, max_scan_bytes: 1024 * 1024, truncated: false }), { status: 200 })
  }
  const view = await renderClient(<LogsPage />)
  try {
    const click = async (element: Element) => {
      await act(async () => { element.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)); await Promise.resolve() })
    }
    assert.equal(view.container.querySelector('h1')?.textContent, 'Logs')
    assert.match(view.container.textContent ?? '', /Live control-plane and upstream events\./)
    assert.ok(view.container.querySelector('input[aria-label="Filter logs"][placeholder="Filter by server, tool or text"]'))
    const chips = [...view.container.querySelectorAll('[aria-label="Log levels"] button')].map((button) => button.textContent?.replace(/\d+$/, ''))
    assert.deepEqual(chips, ['All', 'Info', 'Warn', 'Error', 'Debug'])
    const sourcePicker = view.container.querySelector('[role="combobox"][aria-label="Log source"]')
    assert.ok(sourcePicker)

    const stream = view.container.querySelector('[role="log"]'); assert.ok(stream)
    assert.equal(stream.getAttribute('aria-live'), 'polite')
    assert.ok(stream.querySelector('[data-log-header="1"]')?.classList.contains('sticky'))
    const row = stream.querySelector<HTMLElement>('[data-log-line="1"]'); assert.ok(row)
    assert.match(row.textContent ?? '', /ERROR.*gateway.*Request timed out.*250ms/)
    // Every cell has a column of its own, so no line or header wraps onto a second row; phones hide the source.
    const css = readFileSync(new URL('../../../../app/orbit/observe.css', import.meta.url), 'utf8')
    const columns = [...css.matchAll(/\.observe-log-row \{[^}]*?grid-template-columns: ([^;!]+)/g)].map(([, tracks]) => tracks.trim().replace(/\([^)]*\)/g, '').split(/\s+/).length)
    const header = stream.querySelector('[data-log-header="1"]')!
    assert.deepEqual(columns, [header.children.length, header.children.length - 1])
    assert.deepEqual(columns, [row.children.length + 1, row.children.length])
    assert.equal(row.parentElement!.children.length, 2, 'expand and copy occupy the same grid with separate native controls')
    await click(row)
    assert.equal(row.getAttribute('aria-expanded'), 'true')
    assert.match(stream.querySelector('[data-log-detail="1"]')?.textContent ?? '', /<script>not executable<\/script>/)
    assert.equal(stream.querySelector('script'), null)
    const copy = row.parentElement!.querySelector('button[aria-label="Copy log line"]'); assert.ok(copy)
    await click(copy)
    assert.match(copiedText, /2026-09-09T12:00:00Z ERROR gateway Request timed out/)
    assert.equal(row.getAttribute('aria-expanded'), 'true')

    const pause = view.container.querySelector('[title="Pause live tail"]'); assert.ok(pause)
    assert.equal(pause.getAttribute('aria-pressed'), 'true')
    await click(pause)
    assert.equal(stream.getAttribute('aria-live'), 'off')
    assert.ok(view.container.querySelector('[title="Follow live tail"]'))
    assert.match(view.container.querySelector('[data-orbit-page-head]')?.textContent ?? '', /Paused/)

    const chip = (label: string) => [...view.container.querySelectorAll('[aria-label="Log levels"] button')].find((button) => button.textContent?.startsWith(label))!
    await click(chip('Error'))
    assert.deepEqual(requests.at(-1)?.params.levels, ['ERROR'])
    await click(chip('Warn'))
    assert.deepEqual(requests.at(-1)?.params.levels, ['ERROR', 'WARN'])
    assert.equal(chip('All').getAttribute('aria-pressed'), 'false')
    await click(chip('All'))
    assert.equal(requests.at(-1)?.params.levels, undefined)
    assert.equal(requests.at(-1)?.params.stop_after_limit, false)
    assert.match(view.container.textContent ?? '', /source list complete for this retained-file query within the 1 MiB scan budget/i)
  } finally {
    await view.unmount()
    globalThis.fetch = previousFetch
  }
})
