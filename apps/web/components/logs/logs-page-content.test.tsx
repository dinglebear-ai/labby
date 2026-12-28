import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { LogsPageContent, mergeKnownLogSources } from './logs-page-content.tsx'

const logEntry = (service: string) => ({
  timestamp: '2026-09-09T12:00:00Z',
  level: 'INFO',
  service,
  target: null,
  message: 'message',
  action: null,
  kind: null,
  file: 'labby.jsonl',
  fields: {},
})

test('source choices remain stable when a later filtered response omits a source', () => {
  const initial = mergeKnownLogSources([], [logEntry('gateway'), logEntry('upstream.pool')])
  const filtered = mergeKnownLogSources(initial, [logEntry('gateway')])

  assert.deepEqual(filtered, ['gateway', 'upstream.pool'])
})

test('log stream retains pause and filter controls with accessible literal row details', async () => {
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
    }], filters: { levels: request.params.levels ?? [] }, available_sources: ['gateway', 'upstream.pool'], available_sources_complete: true, matched: 1, scanned_lines: 3, malformed_lines: 0, scanned_bytes: 100, max_scan_bytes: 1024 * 1024, truncated: false }), { status: 200 })
  }
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<LogsPageContent />)
  try {
    const sourcePicker = view.container.querySelector('[role="combobox"][aria-label="Log source"]')
    assert.ok(sourcePicker)
    assert.equal(sourcePicker.getAttribute('data-visible-label'), '1')
    assert.ok(view.container.querySelector('select[aria-label="Log source"]') === null)
    const stream = view.container.querySelector('[role="log"]'); assert.ok(stream)
    assert.equal(stream.getAttribute('aria-live'), 'polite')
    const header = stream.querySelector<HTMLElement>('[data-log-header="1"]'); assert.ok(header)
    assert.ok(header.classList.contains('sticky'))
    const row = stream.querySelector<HTMLElement>('[data-log-line="1"]'); assert.ok(row)
    assert.equal(row.getAttribute('aria-expanded'), 'false')
    await act(async () => { row.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)) })
    assert.equal(row.getAttribute('aria-expanded'), 'true')
    assert.match(stream.querySelector('[data-log-detail="1"]')?.textContent ?? '', /<script>not executable<\/script>/)
    assert.ok(stream.querySelector('script') === null)
    const copy = row.parentElement!.querySelector<HTMLButtonElement>('button[aria-label="Copy log line"]'); assert.ok(copy)
    await act(async () => { copy.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)); await Promise.resolve() })
    assert.match(copiedText, /2026-09-09T12:00:00Z ERROR gateway Request timed out/)
    assert.equal(row.getAttribute('aria-expanded'), 'true')
    assert.equal(copy.getAttribute('aria-label'), 'Log line copied')
    const pause = view.container.querySelector('[title="Pause live tail"]'); assert.ok(pause)
    await act(async () => { pause.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)) })
    assert.equal(stream.getAttribute('aria-live'), 'off')
    const errorFilter = [...view.container.querySelectorAll('button[aria-pressed]')].find(button => button.textContent?.includes('ERROR')); assert.ok(errorFilter)
    await act(async () => { errorFilter.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)) })
    assert.deepEqual(requests.at(-1)?.params.levels, ['ERROR'])
    const warnFilter = [...view.container.querySelectorAll('button[aria-pressed]')].find(button => button.textContent?.includes('WARN')); assert.ok(warnFilter)
    await act(async () => { warnFilter.dispatchEvent((new window.MouseEvent('click', { bubbles: true }) as unknown as Event)) })
    assert.deepEqual(requests.at(-1)?.params.levels, ['ERROR', 'WARN'])
    assert.equal(requests.at(-1)?.params.stop_after_limit, false)
    assert.equal(stream.getAttribute('aria-live'), 'off')
    assert.ok(view.container.querySelector('[title="Follow live tail"]'))
    assert.match(view.container.textContent ?? '', /source list complete for this retained-file query within the 1 MiB scan budget/i)
  } finally {
    await view.unmount()
    globalThis.fetch = previousFetch
  }
})

test('embedded logs scope exact upstream fields inside the bounded query sample', async () => {
  const window = installTestDom()
  let requests = 0
  const previousFetch = globalThis.fetch
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: 100, csrfToken: 'csrf', isAdmin: true })
  let params: Record<string, unknown> = {}
  globalThis.fetch = async (_input, init) => {
    requests++
    params = JSON.parse(String(init?.body)).params
    const base = { timestamp: '2026-09-09T12:00:00Z', level: 'INFO', service: 'upstream.pool', target: null, action: null, kind: null, file: 'labby.jsonl' }
    return new Response(JSON.stringify({ kind: 'server_logs', entries: [
      { ...base, message: 'Exact upstream row', fields: { upstream: 'git' } },
      { ...base, message: 'Substring upstream row', fields: { upstream: 'github' } },
      { ...base, message: 'Unrelated text mentions git', fields: {} },
    ], available_sources: ['upstream.pool'], available_sources_complete: true, matched: 3, scanned_lines: 3, malformed_lines: 0, scanned_bytes: 100, max_scan_bytes: 1000, truncated: false }), { status: 200 })
  }
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<LogsPageContent embedded upstream="git" />)
  try {
    assert.ok(view.container.querySelector('h1') === null)
    assert.ok(view.container.querySelector('header') === null)
    assert.equal(params.query, 'git')
    assert.equal(params.upstream, undefined)
    assert.equal(params.limit, 250)
    assert.equal(params.stop_after_limit, true)
    assert.match(view.container.textContent ?? '', /Exact upstream row/)
    assert.doesNotMatch(view.container.textContent ?? '', /Substring upstream row|Unrelated text mentions git/)
    assert.match(view.container.textContent ?? '', /git · bounded sample/)
    const input = view.container.querySelector('input[aria-label="Filter log lines"]')
    assert.ok(input)
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(input, 'missing')
      input.dispatchEvent(new window.InputEvent('input', { bubbles: true }) as unknown as Event)
    })
    assert.doesNotMatch(view.container.textContent ?? '', /Exact upstream row/)
    await act(async () => view.container.querySelector<HTMLButtonElement>('[aria-label="Clear filter"]')!.click())
    assert.match(view.container.textContent ?? '', /Exact upstream row/)
    assert.equal(requests, 1)
  } finally {
    await view.unmount()
    globalThis.fetch = previousFetch
  }
})

/** Renders the page with every request held open, and the 5-second poll fired by hand. */
async function openPolled(t: TestContext) {
  const window = installTestDom()
  const previousFetch = globalThis.fetch
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: 100, csrfToken: 'csrf', isAdmin: true })
  let tick = () => {}
  window.setInterval = ((run: () => void, every: number) => { assert.equal(every, 5_000); tick = run; return 1 }) as never
  window.clearInterval = (() => { tick = () => {} }) as never
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 })
  const requests: Array<{ aborted: boolean; answer: (response: Response) => void }> = []
  globalThis.fetch = (_input, init) => new Promise((resolve, reject) => {
    const request = { aborted: false, answer: resolve }
    init?.signal?.addEventListener('abort', () => { request.aborted = true; reject(new DOMException('aborted', 'AbortError')) })
    requests.push(request)
  })
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<LogsPageContent />)
  t.after(async () => { await view.unmount(); globalThis.fetch = previousFetch })
  return {
    view, requests,
    poll: () => act(async () => { t.mock.timers.tick(5_000); tick(); await new Promise((resolve) => setTimeout(resolve, 0)) }),
    answer: (index: number, response: Response) => act(async () => { requests[index].answer(response); await new Promise((resolve) => setTimeout(resolve, 0)) }),
    alert: () => view.container.querySelector('[role="alert"]'),
  }
}

const logsAnswer = (message: string) => new Response(JSON.stringify({ kind: 'server_logs', entries: [{ ...logEntry('gateway'), message }], available_sources: ['gateway'], available_sources_complete: true, matched: 1, scanned_lines: 1, malformed_lines: 0, scanned_bytes: 1, max_scan_bytes: 1, truncated: false }), { status: 200 })
const logsFailure = () => new Response(JSON.stringify({ kind: 'internal_error', message: 'log directory is not readable' }), { status: 500 })

test('an answer that takes longer than one poll is still shown', async (t) => {
  const page = await openPolled(t)
  await page.poll()
  await page.poll()
  assert.equal(page.requests.length, 1, 'a poll does not start over while an answer is on its way')
  assert.equal(page.requests[0].aborted, false)
  await page.answer(0, logsAnswer('late but here'))
  assert.match(page.view.container.textContent ?? '', /late but here/)
  await page.poll()
  assert.equal(page.requests.length, 2, 'polling goes on after the answer')
})

test('a request that never answers is given up after 30 seconds', async (t) => {
  const page = await openPolled(t)
  for (let polls = 0; polls < 5; polls += 1) await page.poll()
  assert.equal(page.requests.length, 1)
  await page.poll()
  assert.equal(page.requests.length, 2)
  assert.equal(page.requests[0].aborted, true)
  await page.answer(1, logsAnswer('second try'))
  assert.match(page.view.container.textContent ?? '', /second try/)
})

test('an error that lasts is announced once and leaves with the next good answer', async (t) => {
  const page = await openPolled(t)
  await page.answer(0, logsFailure())
  const alert = page.alert()
  assert.match(alert?.textContent ?? '', /log directory is not readable/)
  await page.poll()
  assert.equal(page.requests.length, 2)
  assert.equal(page.alert() === alert, true, 'the same alert stays while the next poll runs')
  await page.answer(1, logsFailure())
  assert.equal(page.alert() === alert, true)
  await page.poll()
  await page.answer(2, logsAnswer('back again'))
  assert.ok(page.alert() === null)
  assert.match(page.view.container.textContent ?? '', /back again/)
})
