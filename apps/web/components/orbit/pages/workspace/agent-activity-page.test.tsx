import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install'
import type { Activity, ActivityReport, LiveReport, LiveSession, SessionLine, SessionList, SessionReport } from '@/lib/api/agent-activity-client'
import { addressOf, placeOf } from './agent-activity-choice'
import { agoText, doingText, endsOf, eventText, lengthText, phaseOf, reasonText, sessionName, shareText, sumText } from './agent-activity-words'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
// This DOM does not move its address with its history.
const moveTo = (address: string): void => (window as unknown as { happyDOM: { setURL: (url: string) => void } }).happyDOM.setURL(new URL(address, 'http://localhost').toString())
for (const step of ['pushState', 'replaceState'] as const) window.history[step] = (_state, _title, address) => moveTo(String(address))
globalThis.ResizeObserver ??= class { observe() {} unobserve() {} disconnect() {} } as unknown as typeof ResizeObserver

const NONE: Activity = {
  turns: 0, running: 0, complete: 0, cancelled: 0, failed: 0, interrupted: 0, retried: 0, recovered: 0, subagent_turns: 0, subagent_failed: 0,
  ran_ms: null, ran_unknown: 0, waited_ms: null, waited_unknown: 0, questions: 0, tools: 0, tools_failed: 0, tools_denied: 0, tool_ms: null, tool_unknown: 0,
}
const DID: Activity = { ...NONE, turns: 10, complete: 7, failed: 2, interrupted: 1, ran_ms: 600_000, ran_unknown: 1, tools: 4, tools_failed: 1, tool_ms: 8_000 }
const recording = { ok: true, waiting: 0 }

const REPORT: ActivityReport = {
  since: '2026-12-19T00:00:00Z', until: '2026-12-26T00:00:00Z', by: 'agent', bucket: 'day', totals: DID, sessions: 3, lengths: { median_ms: 61_000, p95_ms: 600_000 },
  groups: [{ ...DID, key: 'claude', label: 'Claude', provider: 'claude' }], more_groups: 0,
  series: [{ ...NONE, start: '2026-12-24T12:00:00Z' }, { ...DID, start: '2026-12-25T12:00:00Z' }],
  reasons: [{ reason: 'limit', turns: 2 }], tools: [{ tool: 'Bash', calls: 4, failed: 1, denied: 0, ms: 8_000, timed: 4 }], more_tools: 0,
  agents: { started: 1, started_again: 0, start_failed: 0, set_aside: 0, exited: 1, at_limit: 0, account_moved: 0, account_move_failed: 0 },
  problems: [{ at: '2026-12-25T09:00:00Z', kind: 'exited', reason: null, session: 'gone-1', title: 'Broke down', provider: 'claude', account: null, to_account: null, ms: null, labby: 'den' }],
  recorded_from: '2026-12-20T09:00:00Z', lost: 0, everyone: false, recording,
}
const line = (session: string, more: Partial<SessionLine> = {}): SessionLine => ({
  ...DID, session, labby: null, title: `Chat ${session}`, yours: true, person: null, provider: 'claude', agent: 'Claude', account: null, account_label: null, model: null,
  last_active: '2026-12-25T09:00:00Z', phase: null, outcome: 'failed', reason: 'limit', recorded: true, ...more,
})
const LIST: SessionList = { items: [line('s1'), line('old', { ...NONE, recorded: false, outcome: null, reason: null })], total: 120, recorded: 60, offset: 0, recording }
const LIVE_ONE: LiveSession = {
  session: 'live-1', labby: null, title: 'Runs now', yours: true, person: null, provider: 'claude', agent: 'Claude', account: null, account_label: null, phase: 'waiting', failed: false,
  turn_started: '2026-12-25T09:00:00Z', waiting_since: '2026-12-25T09:01:00Z', quiet_ms: 0, tool: null, tool_since: null, subagents: 0,
}
const LIVE: LiveReport = { sessions: [LIVE_ONE], agents_running: 1, agents_limit: 12, left_alone: [], recording }
const ONE: SessionReport = {
  session: 's1', title: 'Chat s1', yours: true, person: null, agent: 'Claude', account_label: null, created: null, changed: null, phase: null, kept: true,
  turns: [{ started: '2026-12-25T09:00:00Z', ended: null, outcome: 'interrupted', reason: 'labby_stopped', retries: 1, subagent: false, provider: 'claude', account_label: null, model: null, ran_ms: null, waited_ms: 0, questions: 0, tools: [{ tool: 'Bash', calls: 3, failed: 1, denied: 0, ms: 5, timed: 3 }], went_on: true, tokens: null, cost_usd: null }],
  more_turns: false, events: [], tokens: null, cost_usd: null,
}

type Call = { action: string; params: Record<string, unknown> }
type Session = import('@/lib/auth/session-store').BrowserSessionState
const person = (flags: object): Session => ({ status: 'authenticated', user: { sub: 'user' }, expiresAt: 1, csrfToken: 'csrf', authorityState: 'ready', ...flags }) as Session
const ADMIN = person({ isAdmin: true, isConfiguredAdmin: true })

const originalFetch = globalThis.fetch
test.afterEach(() => { globalThis.fetch = originalFetch; window.history.replaceState(null, '', '/agent-usage') })

const answers: Record<string, unknown> = { report: REPORT, sessions: LIST, now: LIVE, session: ONE }

async function open({ session = person({}), address = '/agent-usage', reply = () => undefined }: { session?: Session; address?: string; reply?: (call: Call) => Response | undefined } = {}) {
  window.history.replaceState(null, '', address)
  const calls: Call[] = []
  globalThis.fetch = async (_url, init) => {
    const call = JSON.parse(String(init?.body)) as Call
    calls.push(call)
    return reply(call) ?? Response.json(answers[call.action.split('.').at(-1) ?? ''] ?? [])
  }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { __setBrowserSessionStateForTests } = await import('@/lib/auth/session-store')
  __setBrowserSessionStateForTests(session)
  const { AgentActivityPage } = await import('./agent-activity-page')
  const view = await renderClient(<AgentActivityPage />)
  const settle = (ms = 20) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  await settle()
  const of = (name: string) => calls.filter((call) => call.action === `agent_host.activity.${name}`).map((call) => call.params)
  return {
    ...view, calls, of, settle,
    last: (name: string) => of(name).at(-1),
    text: () => view.container.textContent ?? '',
    button: (name: string) => [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name),
    row: (name: string) => [...document.querySelectorAll('.orbit-tr')].find((item) => item.textContent?.includes(name)),
    click: async (target: Element | null | undefined) => {
      assert.ok(target, 'nothing to click')
      await act(async () => (target as HTMLElement).click())
      await settle()
    },
  }
}

test('lengths, shares and ages read well, and unknown is not zero', () => {
  assert.deepEqual([null, 0, 40, 59_999, 61_000, 3_600_000, 90_061_000].map((ms) => lengthText(ms)), ['unknown', '0 s', '40 ms', '59 s', '1 min 1 s', '1 h', '1 d 1 h'])
  assert.deepEqual([shareText(0, 0), shareText(0, 9), shareText(1, 5_000), shareText(1, 32), shareText(4_999, 5_000), shareText(5, 5)], ['none', '0%', 'under 0.1%', '3.1%', 'over 99.9%', '100%'])
  const now = Date.parse('2026-12-25T12:00:00Z')
  assert.deepEqual(['2026-12-25T11:59:30Z', '2026-12-25T12:09:00Z', '2026-12-25T10:59:00Z', '2026-12-22T12:00:00Z'].map((time) => agoText(time, now)), ['just now', 'just now', '1 h ago', '3 d ago'])
  assert.equal(endsOf(DID, 'failed'), 3, 'a turn that Labby cut short did not finish')
})

test('a sum says what of it is not known', () => {
  assert.deepEqual([sumText(null, 0), sumText(null, 2), sumText(61_000, 0), sumText(61_000, 2)], ['0 s', 'unknown', '1 min 1 s', '≥ 1 min 1 s'])
})

test('every state and reason has words', () => {
  assert.match(reasonText('limit'), /limit/)
  assert.equal(reasonText('some_new_thing'), 'some new thing')
  assert.equal(phaseOf('waiting', false).label, 'Waits for a person')
  assert.equal(sessionName({ title: null, session: '0123456789' }), 'Session 01234567')
  const event = { ...REPORT.problems[0], account_label: 'work' }
  assert.equal(eventText({ ...event, kind: 'started', ms: 1_500 }), 'Agent started in 1 s')
  assert.equal(eventText({ ...event, kind: 'account_moved', to_account_label: 'spare' }), 'Moved to spare')
  assert.match(eventText({ ...event, kind: 'start_failed', reason: 'sign_in' }), /new sign-in/)
  const now = Date.parse('2026-12-25T09:03:00Z')
  assert.equal(doingText(LIVE_ONE, now), 'for 2 min')
  assert.equal(doingText({ ...LIVE_ONE, phase: 'quiet', quiet_ms: 700_000, tool: 'Bash', tool_since: null }, now), 'nothing heard for 11 min 40 s, turn runs for 3 min, Bash for some time')
})

test('the address holds the place', () => {
  for (const address of ['', '?view=sessions', '?view=tokens', '?view=sessions&session=a%26b&labby=den&whose=everyone&where=linked']) assert.equal(addressOf(placeOf(address)), address)
  assert.equal(placeOf('?session=x').view, 'sessions')
  assert.equal(placeOf('?view=nonsense').view, 'overview')
})

test('the overview shows what runs and how it went, and a number leads to its sessions', async () => {
  const page = await open()
  try {
    assert.match(page.text(), /1 waits for a person\. 1 of at most 12 agents run/)
    assert.match(page.text(), /Runs now/)
    assert.doesNotMatch(page.text(), /Of the sessions with the turns shown here/)
    assert.match(page.text(), /30%/)
    assert.match(page.text(), /3 turns, 1 because Labby stopped/)
    assert.deepEqual([page.last('report')?.everyone, page.last('report')?.linked, page.last('report')?.only], [false, false, {}])
    assert.equal(page.button('Everyone'), undefined)
    assert.equal(page.button('All my Labbys'), undefined)
    await page.click([...document.querySelectorAll('button')].find((item) => item.textContent?.startsWith('The account was at its limit')))
    assert.deepEqual(page.last('sessions')?.only, { reason: 'limit' })
    assert.ok(page.last('sessions')?.since, 'the same time as the number')
    assert.equal(page.last('sessions')?.recorded, true, 'only what the number counts')
    assert.equal(window.location.search, '?view=sessions')
    await page.click(page.button('Stop showing only why it failed The account was at its limit'))
    assert.deepEqual(page.last('sessions')?.only, {})
    await page.click(page.button('Stop showing only with recorded turns'))
    assert.equal(page.last('sessions')?.recorded, false)
  } finally {
    await page.unmount()
  }
})

test('a tool, an agent, a day and a problem lead to sessions too', async () => {
  const page = await open()
  try {
    await page.click(page.row('Bash'))
    assert.equal(page.last('sessions')?.tool, 'Bash')
    await page.click(page.button('Overview'))
    assert.equal(page.last('report')?.tool, 'Bash', 'the choice stays')
    assert.match(page.text(), /Of the sessions with the turns shown here/)
    await page.click(page.row('Claude') === page.row('Runs now') ? [...document.querySelectorAll('.orbit-tr')].at(-2) : page.row('Claude'))
    await page.click(page.button('Overview'))
    await page.click(page.button('Show numbers'))
    await page.click([...document.querySelectorAll('table button')].at(-1))
    assert.deepEqual([page.last('sessions')?.since, page.last('sessions')?.until], ['2026-12-25T12:00:00Z', REPORT.until])
    await page.click(page.button('Overview'))
    await page.click([...document.querySelectorAll('button')].find((item) => item.textContent?.includes('Broke down')))
    assert.deepEqual([page.last('session')?.session, page.last('session')?.labby], ['gone-1', 'den'])
  } finally {
    await page.unmount()
  }
})

test('the list has every session, says what is not known, and turns pages', async () => {
  const page = await open({ address: '/agent-usage?view=sessions' })
  try {
    assert.equal(page.last('sessions')?.since, undefined, 'all of them')
    assert.match(page.row('Chat s1')?.textContent ?? '', /≥ 10 min/)
    assert.match(page.text(), /1 to 2 of 120 sessions\. 60 have no recorded turns/)
    assert.match(page.row('Chat old')?.textContent ?? '', /not known/)
    assert.doesNotMatch(page.row('Chat old')?.textContent ?? '', /0 s/)
    await page.click(page.button('Next'))
    assert.equal(page.last('sessions')?.offset, 50)
    await page.click(page.button('Most failed'))
    assert.deepEqual([page.last('sessions')?.offset, page.last('sessions')?.sort], [0, 'failures'])
    await page.click(page.row('Chat s1'))
    assert.equal(page.last('session')?.session, 's1')
    assert.match(page.text(), /Cut short/)
    assert.match(page.text(), /Bash ×3 \(1 failed\)/)
    assert.equal(page.row('Bash ×3')?.textContent?.match(/above/g)?.length, 2, 'the newer line has the tokens and the cost')
    assert.match(page.text(), /unknown/)
    assert.match(window.location.search, /session=s1/)
    await page.click(page.button('All sessions'))
    assert.match(page.text(), /1 to 2 of 120/)
  } finally {
    await page.unmount()
  }
})

test('typing searches once the typing stops', async () => {
  const page = await open({ address: '/agent-usage?view=sessions' })
  try {
    const before = page.of('sessions').length
    const input = document.querySelector('input')
    for (const text of ['d', 'do', 'door']) {
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set?.call(input, text)
        input?.dispatchEvent(new window.Event('input', { bubbles: true }))
      })
    }
    await page.settle(350)
    assert.equal(page.of('sessions').length, before + 1)
    assert.equal(page.last('sessions')?.search, 'door')
  } finally {
    await page.unmount()
  }
})

test('an administrator sees everyone and every Labby, and which one did not answer', async () => {
  const labbys = [{ name: null, ok: true }, { name: 'den', ok: false, message: 'it is off' }]
  const page = await open({ session: ADMIN, reply: (call) => (call.action.endsWith('.report') && call.params.linked ? Response.json({ ...REPORT, labbys }) : undefined) })
  try {
    await page.click(page.button('Everyone'))
    await page.click(page.button('All my Labbys'))
    assert.deepEqual([page.last('report')?.everyone, page.last('report')?.linked, page.last('now')?.everyone], [true, true, true])
    assert.match(page.text(), /den is not included: it is off/)
    assert.equal(window.location.search, '?whose=everyone&where=linked')
  } finally {
    await page.unmount()
  }
})

test('the address of an administrator does not open more for anyone else', async () => {
  const page = await open({ address: '/agent-usage?whose=everyone&where=linked' })
  try {
    assert.deepEqual([page.last('report')?.everyone, page.last('report')?.linked], [false, false])
  } finally {
    await page.unmount()
  }
})

test('one part that fails says so and leaves the others', async () => {
  let fails = true
  const page = await open({ reply: (call) => (call.action.endsWith('.report') && fails ? Response.json({ kind: 'service_unavailable', message: 'The record is locked.' }, { status: 503 }) : undefined) })
  try {
    assert.match(page.text(), /The record is locked\./)
    assert.match(page.text(), /Runs now/)
    fails = false
    await page.click(page.button('Try again'))
    assert.doesNotMatch(page.text(), /The record is locked\./)
    assert.match(page.text(), /30%/)
  } finally {
    await page.unmount()
  }
})

test('records that cannot be saved are told', async () => {
  const page = await open({ reply: (call) => (call.action.endsWith('.report') ? Response.json({ ...REPORT, recording: { ok: false, waiting: 3, message: 'The disk is full.' } }) : undefined) })
  try {
    assert.match(page.text(), /cannot save its records.*The disk is full\. Chats go on/)
  } finally {
    await page.unmount()
  }
})

test('one session with an odd title from a linked Labby does not break the page', async () => {
  const page = await open({
    session: ADMIN, address: '/agent-usage?view=sessions&session=s1&labby=den',
    reply: (call) => (call.action.endsWith('.session') ? Response.json({ ...ONE, title: { a: 1 }, labby: 'den' }) : undefined),
  })
  try {
    assert.match(page.text(), /cannot read this session/)
  } finally {
    await page.unmount()
  }
})

test('a session is only called deleted when it was', async () => {
  for (const [kept, says, not] of [[true, /Chat s1/, /deleted since|could not be read/], [false, /deleted since/, /could not be read/], [null, /title and dates could not be read/, /deleted since/]] as const) {
    const page = await open({ address: '/agent-usage?view=sessions&session=s1', reply: (call) => (call.action.endsWith('.session') ? Response.json({ ...ONE, kept }) : undefined) })
    try {
      assert.match(page.text(), says)
      assert.doesNotMatch(page.text(), not)
    } finally {
      await page.unmount()
    }
  }
})
