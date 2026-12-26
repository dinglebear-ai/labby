import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install'
import type { TokenUse, UsageGroup, UsageReport } from '@/lib/api/agent-usage-client'
import { costText, dayBefore, fullCount, gaps, tokensOf } from './agent-usage-numbers'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
globalThis.ResizeObserver ??= class { observe() {} unobserve() {} disconnect() {} } as unknown as typeof ResizeObserver

const NOTHING: TokenUse = {
  input_tokens: null, cache_read_tokens: null, cache_write_tokens: null, output_tokens: null, total_tokens: null,
  turns: 0, turns_running: 0, turns_unknown: 0, turns_partial: 0, cost_usd: null, turns_without_cost: 0,
}
const USED: TokenUse = {
  ...NOTHING, input_tokens: 1_000, cache_read_tokens: 20_000, cache_write_tokens: 500, output_tokens: 300,
  total_tokens: 21_800, turns: 4, cost_usd: 0.5,
}

function report(by: UsageReport['by'], groups: UsageGroup[], more: Partial<UsageReport> = {}): UsageReport {
  return {
    since: '2026-12-19T00:00:00Z', until: '2026-12-25T09:00:00Z', by, bucket: 'day', totals: USED, groups, more_groups: 0,
    series: [{ ...USED, start: '2026-12-25T00:00:00Z' }], recorded_from: '2026-12-20T09:00:00Z', turns_lost: 0,
    recording: { ok: true, waiting: 0 }, everyone: false, ...more,
  }
}
const group = (name: string, key: string | null = name): UsageGroup => ({ ...USED, name, key, yours: true })

type Call = { action: string; params: Record<string, unknown> }
type Session = import('@/lib/auth/session-store').BrowserSessionState
const person = (flags: object): Session => ({ status: 'authenticated', user: { sub: 'user' }, expiresAt: 1, csrfToken: 'csrf', authorityState: 'ready', ...flags }) as Session

const originalFetch = globalThis.fetch
test.afterEach(() => { globalThis.fetch = originalFetch })

async function open(reply: (call: Call) => Response, session: Session = person({})) {
  const calls: Call[] = []
  globalThis.fetch = async (_url, init) => {
    const call = JSON.parse(String(init?.body)) as Call
    calls.push(call)
    return reply(call)
  }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { __setBrowserSessionStateForTests } = await import('@/lib/auth/session-store')
  __setBrowserSessionStateForTests(session)
  const { AgentUsagePage } = await import('./agent-usage-page')
  const view = await renderClient(<AgentUsagePage />)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  await settle()
  return {
    ...view,
    text: () => view.container.textContent ?? '',
    reports: () => calls.filter((call) => call.action === 'agent_host.usage.report').map((call) => call.params),
    calls,
    button: (name: string) => [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name),
    click: async (target: Element | null | undefined) => {
      assert.ok(target, 'nothing to click')
      await act(async () => (target as HTMLElement).click())
      await settle()
    },
  }
}

test('unknown counts stay unknown', () => {
  assert.equal(tokensOf(NOTHING, 'input'), null)
  assert.equal(tokensOf({ ...NOTHING, cache_write_tokens: 5 }, 'input'), 5)
  assert.equal(tokensOf(USED, 'input'), 1_500)
  assert.equal(fullCount(null), 'unknown')
  assert.equal(costText(null), 'unknown')
  assert.equal(costText(0), '$0.00')
  assert.equal(costText(0.004), 'under $0.01')
})

test('a period begins at the start of a day, also across a month', () => {
  assert.equal(dayBefore(new Date(2026, 11, 25, 23, 59), 0), '2026-12-25')
  assert.equal(dayBefore(new Date(2027, 0, 3, 0, 1), 6), '2026-12-28')
})

test('the report says what its numbers leave out', () => {
  assert.deepEqual(gaps(report('model', [])), [])
  const lines = gaps(report('model', [], { totals: { ...USED, turns_unknown: 1, turns_partial: 2, turns_running: 1 }, turns_lost: 3 }))
  assert.match(lines[0], /^1 turn is not in the token counts/)
  assert.match(lines[1], /^2 turns are counted only in part/)
  assert.match(lines[2], /^3 turns are missing/)
  assert.match(lines[3], /^1 turn is still running/)
})

test('a person sees their own use, and a click narrows it', async () => {
  const page = await open((call) => Response.json(call.params.by === 'model' ? report('model', [group('opus')]) : report('chat', [group('Fix it', 'chat-1')])))
  try {
    assert.deepEqual([page.reports()[0].by, page.reports()[0].everyone, page.reports()[0].only], ['model', false, {}])
    assert.equal(page.button('Everyone'), undefined)
    assert.equal(page.button('People'), undefined)
    assert.equal(page.calls.some((call) => call.action.startsWith('agent_host.accounts')), false, 'accounts need an administrator')
    assert.match(page.text(), /opus/)
    await page.click(document.querySelector('.orbit-tr'))
    assert.deepEqual(page.reports().at(-1)?.only, { model: 'opus' })
    assert.equal(page.reports().at(-1)?.by, 'chat')
    assert.match(page.text(), /Fix it/)
    assert.equal(page.button('Models'), undefined, 'one model is shown already')
    await page.click(page.button('Stop showing only model opus'))
    assert.deepEqual(page.reports().at(-1)?.only, {})
  } finally {
    await page.unmount()
  }
})

test('turns without a value can be picked too', async () => {
  const page = await open(() => Response.json(report('model', [group('Model not given', null)])))
  try {
    await page.click(document.querySelector('.orbit-tr'))
    assert.deepEqual(page.reports().at(-1)?.only, { model: null })
  } finally {
    await page.unmount()
  }
})

test('an administrator can see everyone, split by person', async () => {
  const page = await open((call) => {
    if (call.action !== 'agent_host.usage.report') return Response.json([])
    return Response.json(call.params.everyone ? report('person', [group('bob@example.com', 'bob')], { everyone: true }) : report('model', [group('opus')]))
  }, person({ isAdmin: true, isConfiguredAdmin: true }))
  try {
    await page.click(page.button('Everyone'))
    assert.deepEqual([page.reports().at(-1)?.by, page.reports().at(-1)?.everyone], ['person', true])
    await page.click(document.querySelector('.orbit-tr'))
    assert.deepEqual(page.reports().at(-1)?.only, { person: 'bob' })
    await page.click(page.button('My use'))
    assert.deepEqual([page.reports().at(-1)?.everyone, page.reports().at(-1)?.only], [false, {}])
  } finally {
    await page.unmount()
  }
})

test('a failure says so, keeps the old numbers and can be tried again', async () => {
  let fails = true
  const page = await open(() => fails
    ? Response.json({ kind: 'service_unavailable', message: 'The record of token use is locked. Try again in a moment.' }, { status: 503 })
    : Response.json(report('model', [group('opus')])))
  try {
    assert.match(page.text(), /record of token use is locked/)
    assert.doesNotMatch(page.text(), /All tokens/)
    fails = false
    await page.click(page.button('Try again'))
    assert.match(page.text(), /opus/)
    assert.equal(document.querySelector('[role="alert"]'), null)
    fails = true
    await page.click(page.button('30 days'))
    assert.match(page.text(), /numbers below are from before/)
    assert.match(page.text(), /opus/)
  } finally {
    await page.unmount()
  }
})

test('the page says when use cannot be saved', async () => {
  const page = await open(() => Response.json(report('model', [], { recording: { ok: false, waiting: 2, failing_since: '2026-12-25T08:00:00Z', message: 'The disk is full. Free some space.' } })))
  try {
    assert.match(page.text(), /cannot save token use right now.*The disk is full.*2 turns wait/)
  } finally {
    await page.unmount()
  }
})

test('a gateway without agent chats says so', async () => {
  const page = await open(() => new Response('not found', { status: 404 }))
  try {
    assert.match(page.text(), /does not run agent chats/)
  } finally {
    await page.unmount()
  }
})

test("the numbers table keeps unknown apart from zero and lists hidden chart series", async () => {
  const start = "2026-12-24T00:00:00Z"
  const series = [
    { ...NOTHING, start: "2026-12-23T00:00:00Z" },
    { ...NOTHING, start, turns: 1, turns_unknown: 1 },
    { ...NOTHING, start: "2026-12-25T00:00:00Z", turns: 1, input_tokens: 0, cache_read_tokens: 0, output_tokens: 0 },
  ]
  const page = await open(() => Response.json(report("model", [], { series })))
  try {
    await page.click(page.button("Show numbers"))
    const table = document.querySelector("table")
    assert.ok(table)
    assert.deepEqual([...table.querySelectorAll("thead th")].map((cell) => cell.textContent), ["Day", "New input", "Cached input", "Output", "Turns"])
    const rows = [...table.querySelectorAll("tbody tr")]
    assert.equal(rows.length, 2)
    assert.deepEqual([...rows[0].querySelectorAll("td")].map((cell) => cell.textContent), ["unknown", "unknown", "unknown", "1"])
    assert.deepEqual([...rows[1].querySelectorAll("td")].map((cell) => cell.textContent), ["0", "0", "0", "1"])
    await page.click(page.button("Cached input"))
    assert.equal(page.button("Cached input")?.getAttribute("aria-pressed"), "false")
    assert.match(table.textContent ?? "", /Cached input/)
    assert.equal(table.querySelectorAll("tbody tr").length, 2)
  } finally {
    await page.unmount()
  }
})
