import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { AhpClient, InMemoryTransport } from '@microsoft/agent-host-protocol/client'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { PhoenixAgentHost, __setPhoenixHostForTests, type AgentHostClient } from '../../lib/api/phoenix-agent-host.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

const startedAt = '2026-12-19T10:00:00.000Z'
const SESSION = 'ahp-session:/s1'
const CHAT = 'ahp-chat:/s1'
type Action = Record<string, unknown>
type Turn = Record<string, unknown> & { id: string }

const user = (text: string) => ({ text, origin: { kind: 'user' } })
const finished = (id: string, text: string): Turn => ({ id, startedAt, duration: 1, state: 'complete', message: user(text), responseParts: [{ kind: 'markdown', id: `${id}-m`, content: `${text} is done` }] })
const command = (id: string, title: string): Action[] => [
  { type: 'chat/toolCallStart', turnId: id, toolCallId: `${id}-c`, toolName: 'execute', displayName: 'Terminal' },
  { type: 'chat/toolCallReady', turnId: id, toolCallId: `${id}-c`, invocationMessage: title, confirmationTitle: title, options: [{ id: 'yes', label: 'Allow', kind: 'approve' }, { id: 'no', label: 'Deny', kind: 'deny' }] },
]

/**
 * Phoenix with its own client, on the open chat `s1` of a scripted host. What
 * the host tells about the chat comes from another client of it, unless this
 * one asked for it.
 */
async function openChat(t: TestContext, { retries }: { retries?: number[] } = {}) {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const turns = [finished('t0', 'First')]
  /** What else the host's snapshot of the session has. */
  const known: Action = {}
  /** What else its snapshot of the chat has. */
  const knownChat: Action = {}
  let away = false
  const log: string[] = []
  const dispatched: Array<{ channel: string; action: Action }> = []
  let seq = 0
  let opened = 0
  let subscribed = 0
  let finishCreate: (() => void) | undefined
  let held: Array<() => void> | undefined
  const sessions = [SESSION, 'ahp-session:/s2']
  const agents = [{ provider: 'claude', displayName: 'Claude', description: '', models: [] }, { provider: 'other', displayName: 'Other', description: '', models: [] }]
  let far: ReturnType<typeof InMemoryTransport.pair>[1]
  const open = async () => {
    opened += 1
    if (away) throw new Error('refused')
    const [near, end] = InMemoryTransport.pair()
    far = end
    void (async () => {
      for (let frame = await end.recv(); frame; frame = await end.recv()) {
        if (frame.kind !== 'text') continue
        const { id, method, params } = JSON.parse(frame.text)
        log.push(`${method} ${params?.channel ?? ''}`)
        if (method === 'dispatchAction') { dispatched.push(params); continue }
        if (id === undefined) continue
        let result: unknown = null
        if (method === 'initialize') result = { protocolVersion: '1.1.0', serverSeq: seq, snapshots: [{ resource: 'ahp-root://', fromSeq: seq, state: { agents } }] }
        if (method === 'listSessions') result = { items: sessions.map((resource) => ({ resource, title: resource === SESSION ? 'Shared chat' : 'Second chat', provider: 'claude', status: 1 })) }
        if (method === 'createSession') { finishCreate = () => far.send(JSON.stringify({ jsonrpc: '2.0', id, result: null })); continue }
        if (method === 'subscribe') {
          subscribed += 1
          const uri = String(params.channel)
          const state = uri.startsWith('ahp-session:')
            ? { provider: 'claude', title: '', status: 1, createdAt: startedAt, modifiedAt: startedAt, lifecycle: 'ready', chats: [], defaultChat: uri.replace('session', 'chat'), ...(uri === SESSION ? known : {}) }
            : { resource: uri, title: '', status: 1, modifiedAt: startedAt, turns: uri === CHAT ? [...turns] : [], ...(uri === CHAT ? knownChat : {}) }
          result = { snapshot: { resource: uri, fromSeq: seq, state } }
        }
        const answer = () => { void end.send(JSON.stringify({ jsonrpc: '2.0', id, result })) }
        if (method === 'subscribe' && held) held.push(answer)
        else answer()
      }
    })()
    const client = new AhpClient(near)
    client.connect()
    return client as unknown as AgentHostClient
  }
  const phoenix = new PhoenixAgentHost(open, async () => ['claude'], retries)
  __setPhoenixHostForTests(phoenix)
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability/>)
  t.after(async () => {
    await view.unmount()
    await phoenix.shutdown()
    __setPhoenixHostForTests(undefined)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  })
  const settle = (ms = 200) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  /** Waits for `ready`, for as long as a busy machine takes. */
  const when = async (ready: () => boolean) => {
    for (let step = 0; step < 250 && !ready(); step += 1) await settle(20)
    assert.ok(ready(), String(ready))
    await settle(150)
  }
  const press = (label: string, within = document.body as ParentNode) => act(async () => {
    const button = [...within.querySelectorAll<HTMLButtonElement>('button')].find((entry) => entry.getAttribute('aria-label') === label || entry.textContent?.trim() === label)
    assert.ok(button, `no button ${label}`)
    button.click()
  })
  const toggle = () => act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  const composer = () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
  await toggle()
  await settle(50)
  await press('Switch Phoenix thread')
  await press('Shared chat')
  await settle(50)
  return {
    phoenix, turns, known, knownChat, dispatched, log, settle, when, press, toggle, composer,
    opened: () => opened,
    subscribed: () => subscribed,
    finishCreate: () => finishCreate?.(),
    /** Keeps the answers to `subscribe` back until `answer`. */
    hold: () => { held = [] },
    answer: () => { const waiting = held; held = undefined; waiting?.forEach((send) => send()) },
    /** The host applies actions of the chat, in one go. */
    tell: (...actions: Action[]) => {
      for (const action of actions) far.send(JSON.stringify({ jsonrpc: '2.0', method: 'action', params: { channel: CHAT, serverSeq: ++seq, action } }))
    },
    /** The host applies actions of the session. */
    tellSession: (...actions: Action[]) => {
      for (const action of actions) far.send(JSON.stringify({ jsonrpc: '2.0', method: 'action', params: { channel: SESSION, serverSeq: ++seq, action } }))
    },
    refuse: (rejectionReason: string) => far.send(JSON.stringify({ jsonrpc: '2.0', method: 'action', params: { ...dispatched.at(-1), serverSeq: ++seq, rejectionReason } })),
    askers: () => [...document.querySelectorAll('[data-phoenix-asker]')].map((entry) => entry.textContent),
    begin: (id: string, text: string): Action => ({ type: 'chat/turnStarted', turnId: id, startedAt: '2026-12-19T10:05:00.000Z', message: user(text) }),
    notify: (method: string, params: Action) => far.send(JSON.stringify({ jsonrpc: '2.0', method, params })),
    drop: () => far.close(),
    /** Whether a new connection is refused. */
    leave: (gone: boolean) => { away = gone },
    messages: () => [...document.querySelectorAll('[data-phoenix-message]')].map((entry) => entry.querySelector('.phoenix-msg-user, p')?.textContent),
    approvals: () => [...document.querySelectorAll('[aria-label="Approval request"] .phoenix-approval-action')].map((entry) => entry.textContent),
    working: () => [...document.querySelectorAll('[data-phoenix-panel] [role=status]')].some((entry) => entry.textContent?.includes('Working')),
    alert: () => document.querySelector('[data-phoenix-panel] [role=alert]')?.textContent,
    write: async (text: string) => {
      const input = composer()
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(input, text)
        input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
      })
    },
    submit: () => act(async () => composer().form!.requestSubmit()),
  }
}

test('a turn another client starts shows in the open chat, with its approval, and can be answered there', async (t) => {
  const chat = await openChat(t)
  assert.deepEqual(chat.messages(), ['First', 'First is done'])
  await chat.write('my draft')
  chat.tell(chat.begin('t1', 'Clean up'), ...command('t1', 'rm -rf build'))
  await chat.settle()
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Clean up'])
  assert.deepEqual(chat.approvals(), ['rm -rf build'])
  assert.ok(chat.working(), 'the panel says that a turn runs')
  await chat.press('Allow')
  await chat.settle(20)
  const { channel, action } = chat.dispatched.at(-1)!
  assert.deepEqual([channel, action.type, action.toolCallId, action.approved], [CHAT, 'chat/toolCallConfirmed', 't1-c', true])
  chat.tell(action, { type: 'chat/responsePart', turnId: 't1', part: { kind: 'markdown', id: 'm', content: 'Cleaned' } }, { type: 'chat/turnComplete', turnId: 't1', duration: 5 })
  await chat.settle()
  assert.deepEqual(chat.approvals(), [])
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Clean up', 'Cleaned'])
  assert.equal(chat.working(), false)
  assert.equal(chat.composer().value, 'my draft')
})

test('each question about one call is answered with the id its own option has', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Release'), ...command('t1', 'npm test'))
  await chat.settle()
  // Another client answered, and the agent asked again: this one has yet to hear of either.
  await chat.press('Allow')
  await chat.settle(20)
  const { channel, action } = chat.dispatched.at(-1)!
  assert.equal(action.selectedOptionId, 'yes')
  chat.notify('action', { channel, serverSeq: 90, action, rejectionReason: 'the agent offers no such answer "yes"' })
  const [, again] = command('t1', 'npm publish')
  chat.tell({ ...action }, { ...again, options: [{ id: '2#yes', label: 'Allow', kind: 'approve' }, { id: '2#no', label: 'Deny', kind: 'deny' }], _meta: { labby: { needsOption: true } } })
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['npm publish'])
  assert.equal(document.querySelector('[aria-label="Approval request"]')?.textContent?.includes('2#'), false)
  await chat.press('Allow')
  await chat.settle(20)
  assert.deepEqual([chat.dispatched.at(-1)!.action.toolCallId, chat.dispatched.at(-1)!.action.selectedOptionId], ['t1-c', '2#yes'])
})

/** The labels of the answers on the only approval card. */
const answersOf = () => [...document.querySelectorAll('[aria-label="Approval request"] button')].map((button) => button.textContent)

test('an approval without options is answered with a plain yes or no', async (t) => {
  const chat = await openChat(t)
  const [start, ask] = command('t1', 'npm test')
  chat.tell(chat.begin('t1', 'Test'), start, { ...ask, options: undefined })
  await chat.settle()
  assert.deepEqual(answersOf(), ['Approve', 'Deny'])
  await chat.press('Approve')
  await chat.settle(20)
  const yes = { type: 'chat/toolCallConfirmed', turnId: 't1', toolCallId: 't1-c', approved: true, confirmed: 'user-action' }
  assert.deepEqual(chat.dispatched.at(-1)?.action, yes)
  chat.refuse('the call is over')
  await chat.settle()
  assert.match(chat.alert() ?? '', /the call is over/)
  await chat.press('Deny')
  await chat.settle(20)
  const no = { type: 'chat/toolCallConfirmed', turnId: 't1', toolCallId: 't1-c', approved: false, reason: 'denied' }
  assert.deepEqual(chat.dispatched.at(-1)?.action, no)
  chat.tell(no)
  await chat.settle()
  assert.deepEqual(chat.approvals(), [])
})

test('an approval without options that needs one, or with none of a known kind, can only be denied', async (t) => {
  const chat = await openChat(t)
  const [start, ask] = command('t1', 'npm test')
  const only: Action[] = [
    { options: undefined, _meta: { labby: { needsOption: true } } },
    { options: [], _meta: { labby: { needsOption: true } } },
    { options: [{ id: 'plan', label: 'Allow the plan', kind: 'plan' }] },
  ]
  for (const [index, ready] of only.entries()) {
    const call = { toolCallId: `c${index}` }
    chat.tell(...(index ? [] : [chat.begin('t1', 'Test')]), { ...start, ...call }, { ...ask, ...call, ...ready })
    await chat.settle()
    assert.deepEqual(answersOf(), ['Deny'])
    await chat.press('Deny')
    await chat.settle(20)
    const { action } = chat.dispatched.at(-1)!
    assert.deepEqual([action.toolCallId, action.approved, 'selectedOptionId' in action], [call.toolCallId, false, false])
    chat.tell(action)
    await chat.settle()
  }
})

test('an approval whose options only approve can be denied too, whatever their ids are', async (t) => {
  const chat = await openChat(t)
  const [start, ask] = command('t1', 'npm test')
  chat.tell(chat.begin('t1', 'Test'), start, { ...ask, options: ['Deny', 'deny', ''].map((id) => ({ id, label: `Allow ${id}`, kind: 'approve' })) })
  await chat.settle()
  assert.deepEqual(answersOf(), ['Allow Deny', 'Allow deny', 'Allow ', 'Deny'])
  await chat.press('Deny')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched.at(-1)?.action, { type: 'chat/toolCallConfirmed', turnId: 't1', toolCallId: 't1-c', approved: false, reason: 'denied' })
})

/** Another client's tool has run, and that client wants its result looked at first. */
const ran = (result: Action = {}): Action => ({ type: 'chat/toolCallComplete', turnId: 't1', toolCallId: 't1-c', requiresResultConfirmation: true, result: { success: true, pastTenseMessage: 'Read the open file', content: [{ type: 'text', text: 'port: 1\nport: 2' }], ...result } })

test('a tool result that waits for approval shows whole and is answered as a result', async (t) => {
  const chat = await openChat(t)
  const [start, ask] = command('t1', 'Read the file')
  const running = [start, { ...ask, toolInput: '{"path":"a.yml"}', confirmed: 'not-needed' }]
  chat.tell(chat.begin('t1', 'Look'), ...running, ran({ structuredContent: { lines: 2 } }))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['Read the open file'])
  assert.deepEqual(answersOf(), ['Approve', 'Deny'])
  const card = document.querySelector('[aria-label="Approval request"]')!
  const fields = Object.fromEntries([...card.querySelectorAll('pre')].map((pre) => [pre.previousElementSibling?.textContent, pre.textContent]))
  assert.deepEqual(fields, { 'result.success': 'true', 'result.content.0.type': 'text', 'result.content.0.text': 'port: 1\nport: 2', 'result.structuredContent.lines': '2', path: 'a.yml' })
  assert.match(card.textContent ?? '', /already ran/)
  await chat.press('Approve')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched.at(-1), { channel: CHAT, clientSeq: 1, action: { type: 'chat/toolCallResultConfirmed', turnId: 't1', toolCallId: 't1-c', approved: true } })
  chat.refuse('tool call result not pending confirmation')
  await chat.settle()
  assert.match(chat.alert() ?? '', /not pending confirmation/)
  assert.deepEqual(chat.approvals(), ['Read the open file'], 'it still waits')
  await chat.press('Deny')
  await chat.settle(20)
  const { action } = chat.dispatched.at(-1)!
  assert.deepEqual(action, { type: 'chat/toolCallResultConfirmed', turnId: 't1', toolCallId: 't1-c', approved: false })
  chat.tell(action)
  await chat.settle()
  assert.deepEqual(chat.approvals(), [])
  assert.equal(chat.alert(), undefined)
})

test('a call that was approved asks again with its result, also when that comes at once', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Look'), ...command('t1', 'Read the file'))
  await chat.settle()
  await chat.press('Allow')
  await chat.settle(20)
  chat.tell(chat.dispatched.at(-1)!.action, ran({ success: false, pastTenseMessage: { markdown: 'Could not read it' }, content: undefined, error: { message: 'no such file' } }))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['Could not read it'])
  const said = document.querySelector('[aria-label="Approval request"]')?.textContent ?? ''
  assert.match(said, /result\.successfalse.*result\.error\.messageno such file/)
  await chat.press('Approve')
  await chat.settle(20)
  assert.equal(chat.dispatched.at(-1)!.action.type, 'chat/toolCallResultConfirmed')
  // The answer to the call is done, so this refusal is the result's.
  chat.refuse('try again')
  await chat.settle()
  assert.match(chat.alert() ?? '', /try again/)
  assert.deepEqual(chat.approvals(), ['Could not read it'])
})

test('a result stops waiting when its turn is stopped', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Look'), ...command('t1', 'Read the file'), ran())
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['Read the open file'])
  chat.tell({ type: 'chat/turnCancelled', turnId: 't1', duration: 1 })
  await chat.settle()
  assert.deepEqual(chat.approvals(), [])
})

test('a result comes into view although the approval of its call was read before', async (t) => {
  const chat = await openChat(t)
  const had = Object.getOwnPropertyDescriptor(window.HTMLElement.prototype, 'scrollIntoView')
  const seen: Array<string | null | undefined> = []
  Object.defineProperty(window.HTMLElement.prototype, 'scrollIntoView', { configurable: true, value(this: HTMLElement) { seen.push(this.querySelector('.phoenix-approval-action')?.textContent) } })
  t.after(() => { if (had) Object.defineProperty(window.HTMLElement.prototype, 'scrollIntoView', had); else Reflect.deleteProperty(window.HTMLElement.prototype, 'scrollIntoView') })
  chat.tell(chat.begin('t1', 'Look'), ...command('t1', 'Read the file'))
  await chat.settle()
  // Another client approves the call, and it is done before the panel draws again.
  chat.tell({ type: 'chat/toolCallConfirmed', turnId: 't1', toolCallId: 't1-c', approved: true, confirmed: 'user-action' }, ran())
  await chat.settle()
  assert.deepEqual(seen, ['Read the file', 'Read the open file'])
})

test('a question another client raises shows, and goes when that client answers it', async (t) => {
  const chat = await openChat(t)
  const questions = [{ id: 'c', message: 'Which color?', kind: 'text' }]
  chat.tell(chat.begin('t1', 'Paint'), { type: 'chat/inputRequested', request: { id: 'q1', questions } })
  await chat.settle()
  assert.match(document.querySelector('form[aria-label="Agent question"]')?.textContent ?? '', /Which color\?/)
  chat.tell({ type: 'chat/inputCompleted', requestId: 'q1', response: 'accept' })
  await chat.settle()
  assert.ok(document.querySelector('form[aria-label="Agent question"]') === null)
})

test('a burst of actions is drawn in a few passes, and its end is never left out', async (t) => {
  const chat = await openChat(t)
  let passes = 0
  new window.MutationObserver(() => { passes += 1 }).observe(document.querySelector('[role=log]') as never, { childList: true, subtree: true, characterData: true })
  chat.tell(chat.begin('t1', 'Count'), { type: 'chat/responsePart', turnId: 't1', part: { kind: 'markdown', id: 'm', content: '' } })
  for (let n = 0; n < 500; n += 1) chat.tell({ type: 'chat/delta', turnId: 't1', partId: 'm', content: `${n},` })
  await chat.settle()
  assert.match(chat.messages().at(-1) ?? '', /^0,1,.*,499,$/)
  assert.ok(passes <= 10, `${passes} passes for 500 actions`)
})

test('what changes elsewhere leaves a transcript cut for an edit as it is', async (t) => {
  const chat = await openChat(t)
  await chat.press('Edit message')
  assert.equal(chat.composer().value, 'First')
  const cut = chat.messages()
  assert.ok(!cut.includes('First'))
  chat.notify('action', { channel: SESSION, serverSeq: 50, action: { type: 'session/titleChanged', title: 'New name' } })
  await chat.settle()
  assert.deepEqual(chat.messages(), cut, 'the chat itself did not change')
})

test('a message refused because another client was first gives the draft back and follows the turn that runs', async (t) => {
  const chat = await openChat(t)
  await chat.write('Mine')
  await chat.submit()
  await chat.settle(20)
  const mine = chat.dispatched.at(-1)!.action
  assert.equal(mine.type, 'chat/turnStarted')
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Mine'], 'the message shows before the host has it')
  chat.tell(chat.begin('t1', 'Theirs'), ...command('t1', 'ls'))
  chat.notify('action', { channel: CHAT, serverSeq: 60, action: mine, rejectionReason: 'a turn is already in progress' })
  await chat.settle()
  assert.match(chat.alert() ?? '', /a turn is already in progress/)
  assert.equal(chat.composer().value, 'Mine')
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Theirs'])
  assert.deepEqual(chat.approvals(), ['ls'])
  assert.ok(chat.working())
})

test('a new chat that is still starting keeps its message, and the chat it leaves does not end the wait', async (t) => {
  const chat = await openChat(t)
  await chat.press('Edit message')
  await chat.write('Something else')
  await chat.submit()
  await chat.settle(500)
  chat.tell(chat.begin('t1', 'Theirs'), { type: 'chat/turnComplete', turnId: 't1', duration: 1 })
  await chat.settle(500)
  assert.ok(chat.working(), 'the message is still on its way')
  assert.equal(chat.messages().at(-1), 'Something else')
  chat.finishCreate()
  await chat.settle()
  const sent = chat.dispatched.at(-1)!
  assert.notEqual(sent.channel, CHAT)
  assert.deepEqual((sent.action.message as { text: string }).text, 'Something else')
})

test('an approval the host does not take comes back', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'), ...command('t1', 'rm -rf build'))
  await chat.settle()
  await chat.press('Allow')
  assert.deepEqual(chat.approvals(), [])
  await chat.settle(20)
  chat.notify('action', { channel: CHAT, serverSeq: 70, action: chat.dispatched.at(-1)!.action, rejectionReason: 'not now' })
  await chat.settle(600)
  assert.deepEqual(chat.approvals(), ['rm -rf build'])
})

test('a chat closed by another client during its turn stops waiting', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'), ...command('t1', 'rm -rf build'))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf build'])
  chat.notify('root/sessionRemoved', { channel: 'ahp-root://', session: SESSION })
  await chat.settle(600)
  assert.deepEqual(chat.approvals(), [])
  assert.equal(chat.working(), false)
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Clean up'], 'what was said stays to read')
})

test('a turn of another client can be steered and stopped', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Theirs'))
  await chat.settle()
  await chat.write('hurry')
  await chat.submit()
  await chat.press('Stop Phoenix')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched.map(({ action }) => [action.type, action.turnId ?? (action.message as { text: string }).text]), [['chat/pendingMessageSet', 'hurry'], ['chat/turnCancelled', 't1']])
  chat.tell(chat.dispatched.at(-1)!.action)
  await chat.settle()
  assert.equal(chat.working(), false)
})

test('a connection that drops during a turn of another client is opened again, with what happened meanwhile', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Theirs'))
  await chat.settle()
  chat.turns.push(finished('t1', 'Theirs'))
  chat.drop()
  await chat.settle(900)
  assert.equal(chat.opened(), 2)
  assert.equal(chat.messages().at(-1), 'Theirs is done')
  assert.equal(chat.working(), false)
})

/** The turn this page sent last, as a snapshot of the host has it while it waits for an approval. */
const running = (action: Action): Action => ({ activeTurn: { id: action.turnId, startedAt, message: action.message, responseParts: [{ kind: 'toolCall', toolCall: { toolCallId: 'c1', toolName: 'execute', displayName: 'Terminal', status: 'pending-confirmation', invocationMessage: 'rm -rf build', confirmationTitle: 'rm -rf build', options: [{ id: 'yes', label: 'Allow', kind: 'approve' }] } }] } })
test('a message whose turn the agent fails stays in the chat and is not given back', async (t) => {
  const chat = await openChat(t)
  await chat.write('Mine')
  await chat.submit()
  await chat.settle(20)
  const mine = chat.dispatched.at(-1)!.action
  chat.tell(mine)
  await chat.write('and more')
  chat.tell({ type: 'chat/error', turnId: mine.turnId, duration: 1, part: { kind: 'error', error: { errorType: 'agent', message: 'the agent ran out of credit' } } })
  await chat.when(() => !chat.working())
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Mine'])
  assert.equal(chat.composer().value, 'and more', 'only what was typed since is in the composer')
  assert.match(chat.alert() ?? '', /the agent ran out of credit/)
  // Drawing the chat again changes none of it.
  chat.tellSession({ type: 'session/titleChanged', title: 'Shared chat' })
  await chat.settle()
  assert.deepEqual([chat.messages().length, chat.composer().value], [3, 'and more'])
})

const starts = (dispatched: Array<{ action: Action }>) => dispatched.filter(({ action }) => action.type === 'chat/turnStarted').length

async function sendMine(chat: Awaited<ReturnType<typeof openChat>>) {
  await chat.write('Mine')
  await chat.submit()
  await chat.settle(20)
  return chat.dispatched.at(-1)!.action
}

test('a message the host has when the connection drops stays sent, and its turn goes on in the panel', async (t) => {
  const chat = await openChat(t)
  const mine = await sendMine(chat)
  Object.assign(chat.knownChat, running(mine))
  chat.drop()
  await chat.settle(100)
  assert.deepEqual([chat.composer().value, chat.working(), chat.messages().at(-1)], ['', true, 'Mine'], 'while the connection is down')
  await chat.when(() => chat.approvals().length > 0)
  assert.equal(chat.opened(), 2)
  assert.deepEqual([chat.composer().value, chat.working(), chat.alert()], ['', true, undefined])
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Mine'])
  assert.deepEqual(chat.approvals(), ['rm -rf build'], 'what the turn waits for can be answered')
  chat.tell({ type: 'chat/turnComplete', turnId: mine.turnId, duration: 5 })
  await chat.settle()
  assert.equal(chat.working(), false)
  assert.equal(starts(chat.dispatched), 1)
})

test('a message whose turn ended while the connection was down shows its answer and is not given back', async (t) => {
  const chat = await openChat(t)
  const mine = await sendMine(chat)
  chat.turns.push(finished(String(mine.turnId), 'Mine'))
  chat.drop()
  await chat.when(() => !chat.working())
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Mine', 'Mine is done'])
  assert.deepEqual([chat.composer().value, chat.working(), chat.alert()], ['', false, undefined])
})

test('a message the host does not have after a drop goes back to the composer, before what was typed since', async (t) => {
  const chat = await openChat(t)
  await sendMine(chat)
  await chat.write('and more')
  chat.drop()
  await chat.when(() => !chat.working())
  assert.equal(chat.composer().value, 'Mine\nand more')
  assert.match(chat.alert() ?? '', /does not find this message in the chat/)
  assert.deepEqual(chat.messages(), ['First', 'First is done'])
  assert.equal(chat.working(), false)
})

test('a connection that drops twice during one turn still keeps the message', async (t) => {
  const chat = await openChat(t, { retries: [20, 20, 20] })
  const mine = await sendMine(chat)
  Object.assign(chat.knownChat, running(mine))
  chat.drop()
  await chat.when(() => chat.approvals().length > 0)
  delete chat.knownChat.activeTurn
  chat.turns.push(finished(String(mine.turnId), 'Mine'))
  chat.drop()
  await chat.when(() => !chat.working())
  assert.equal(chat.opened(), 3)
  assert.deepEqual([chat.messages().at(-1), chat.composer().value, chat.working()], ['Mine is done', '', false])
})

test('an idle chat catches up by itself after its connection drops', async (t) => {
  const chat = await openChat(t)
  chat.tellSession(added(), needsApproval('rm -rf old'))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf old'])
  chat.turns.push(finished('t1', 'Theirs'))
  chat.drop()
  await chat.settle(100)
  assert.deepEqual(chat.messages(), ['First', 'First is done'], 'what it last had, until then')
  await chat.when(() => chat.messages().length > 2)
  assert.equal(chat.opened(), 2)
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Theirs', 'Theirs is done'])
  assert.deepEqual(chat.approvals(), [], 'what was answered elsewhere is no longer asked')
  chat.tell(chat.begin('t2', 'Next'))
  await chat.settle()
  assert.deepEqual([chat.messages().at(-1), chat.working()], ['Next', true], 'and it is live again')
})

test('a new connection leaves a transcript cut for an edit as it is, unless the chat changed', async (t) => {
  const chat = await openChat(t, { retries: [20, 20] })
  await chat.press('Edit message')
  const cut = chat.messages()
  chat.drop()
  await chat.when(() => chat.log.filter((line) => line === `subscribe ${CHAT}`).length === 2)
  assert.deepEqual(chat.messages(), cut)
  chat.turns.push(finished('t1', 'Theirs'))
  chat.drop()
  await chat.when(() => chat.messages().includes('Theirs'))
})

test('a host that stays away is tried a few times, then the panel says so, and the message waits for the next connection', async (t) => {
  const chat = await openChat(t, { retries: [10, 20, 30] })
  const mine = await sendMine(chat)
  chat.leave(true)
  chat.drop()
  await chat.when(() => chat.alert() !== undefined)
  await chat.settle(1_000)
  assert.equal(chat.opened(), 4, 'three more after the first')
  assert.match(chat.alert() ?? '', /lost its connection to the agent service/)
  assert.deepEqual([chat.composer().value, chat.messages().at(-1)], ['', 'Mine'], 'nobody knows yet whether the host has it')
  chat.leave(false)
  chat.turns.push(finished(String(mine.turnId), 'Mine'))
  await chat.toggle()
  await chat.settle(50)
  await chat.toggle()
  await chat.when(() => !chat.working())
  assert.equal(chat.opened(), 5)
  assert.deepEqual([chat.messages().at(-1), chat.composer().value, chat.working(), chat.alert()], ['Mine is done', '', false, undefined])
  assert.equal(starts(chat.dispatched), 1)
})

test('after retries run out, a missing message returns ahead of the new draft when the chat reopens', async (t) => {
  const chat = await openChat(t, { retries: [10] })
  await sendMine(chat)
  await chat.write('and more')
  chat.leave(true)
  chat.drop()
  await chat.when(() => chat.alert() !== undefined)
  assert.equal(chat.composer().value, 'and more')
  chat.leave(false)
  await chat.toggle()
  await chat.when(() => !chat.composer())
  await chat.toggle()
  await chat.when(() => !chat.working())
  assert.equal(chat.composer().value, 'Mine\nand more')
  assert.match(chat.alert() ?? '', /does not find this message in the chat/)
  assert.equal(starts(chat.dispatched), 1)
})

test('an idle chat whose host stays away says so, until something reaches the host again', async (t) => {
  const chat = await openChat(t, { retries: [10, 10] })
  chat.leave(true)
  chat.drop()
  await chat.when(() => chat.alert() !== undefined)
  assert.equal(chat.opened(), 3)
  assert.match(chat.alert() ?? '', /lost its connection to the agent service/)
  assert.deepEqual(chat.messages(), ['First', 'First is done'])
  chat.leave(false)
  await chat.write('/')
  await chat.when(() => chat.alert() === undefined)
  assert.equal(chat.opened(), 4)
  assert.equal(chat.alert(), undefined)
})

test('a connection that opens and drops over and over is not opened without end', async (t) => {
  const chat = await openChat(t, { retries: [5, 5, 5] })
  for (let step = 0; step < 10; step += 1) {
    chat.drop()
    await chat.settle(60)
  }
  assert.equal(chat.opened(), 4)
})

test('a late reopen read cannot unsubscribe a closed panel’s pending send', async (t) => {
  const chat = await openChat(t)
  const mine = await sendMine(chat)
  Object.assign(chat.knownChat, running(mine))
  await chat.toggle()
  await chat.when(() => chat.log.filter((line) => line === `subscribe ${CHAT}`).length === 2)
  const read = chat.phoenix.read.bind(chat.phoenix)
  let finish!: () => void
  const held = new Promise<void>((resolve) => { finish = resolve })
  let delayed = false
  t.mock.method(chat.phoenix, 'read', async (id: string, following?: boolean) => {
    const session = await read(id, following)
    if (!following && !delayed) { delayed = true; await held }
    return session
  })
  await chat.toggle()
  await chat.when(() => delayed)
  await chat.toggle()
  await chat.when(() => chat.log.filter((line) => line === `subscribe ${CHAT}`).length === 3)
  chat.log.length = 0
  finish()
  await chat.settle()
  assert.deepEqual(chat.log, [])
  chat.tell({ type: 'chat/turnComplete', turnId: mine.turnId, duration: 5 })
  await chat.when(() => chat.log.includes(`unsubscribe ${SESSION}`))
})

test('closing during reconnect leaves recovery in charge of a pending send', async (t) => {
  const chat = await openChat(t, { retries: [200, 200] })
  const mine = await sendMine(chat)
  chat.drop()
  await chat.settle(20)
  chat.log.length = 0
  await chat.toggle()
  chat.turns.push(finished(String(mine.turnId), 'Mine'))
  await chat.when(() => chat.log.includes(`unsubscribe ${SESSION}`))
  await chat.toggle()
  await chat.when(() => chat.messages().at(-1) === 'Mine is done' && !chat.working())
})

test('a closed panel follows its own turn over a dropped connection, and then lets the chat go', async (t) => {
  const chat = await openChat(t, { retries: [20, 20, 20] })
  const mine = await sendMine(chat)
  Object.assign(chat.knownChat, running(mine))
  await chat.toggle()
  await chat.when(() => chat.log.filter((line) => line === `subscribe ${CHAT}`).length === 2)
  delete chat.knownChat.activeTurn
  chat.turns.push(finished(String(mine.turnId), 'Mine'))
  chat.log.length = 0
  chat.drop()
  await chat.when(() => chat.log.includes(`unsubscribe ${SESSION}`))
  assert.equal(chat.log.at(-1), `unsubscribe ${SESSION}`)
  await chat.toggle()
  await chat.settle()
  assert.deepEqual([chat.messages().at(-1), chat.composer().value, chat.working()], ['Mine is done', '', false])
})

test('no connection is opened again once the panel is closed or the identity changes', async (t) => {
  const chat = await openChat(t, { retries: [100, 100, 100] })
  chat.leave(true)
  chat.drop()
  await chat.settle(20)
  await chat.toggle()
  await chat.settle(500)
  assert.equal(chat.opened(), 1, 'closed before the first try')
  chat.leave(false)
  await chat.toggle()
  await chat.settle(50)
  assert.equal(chat.opened(), 2)
  await sendMine(chat)
  chat.drop()
  await chat.settle(20)
  await act(() => chat.phoenix.shutdown())
  await chat.settle(500)
  assert.equal(chat.opened(), 2, 'another identity ends the wait of its own turn too')
})

test('a chat whose panel closes while its connection comes back is let go', async (t) => {
  const chat = await openChat(t, { retries: [10] })
  chat.hold()
  chat.log.length = 0
  chat.drop()
  for (let step = 0; step < 30 && !chat.log.includes(`subscribe ${SESSION}`); step += 1) await chat.settle(20)
  await chat.toggle()
  chat.answer()
  await chat.settle()
  const left = (uri: string) => chat.log.filter((line) => line === `subscribe ${uri}`).length - chat.log.filter((line) => line === `unsubscribe ${uri}`).length
  assert.deepEqual([left(SESSION), left(CHAT)], [0, 0])
})

for (const [what, sent, act] of [
  ['an answer', 'chat/toolCallConfirmed', (chat) => chat.press('Allow')],
  ['a declined question', 'chat/inputCompleted', (chat) => chat.press('Decline')],
  ['a stop', 'chat/turnCancelled', (chat) => chat.press('Stop Phoenix')],
  ['guidance', 'chat/pendingMessageSet', async (chat) => { await chat.write('Be brief'); await chat.submit() }],
] satisfies Array<[string, string, (chat: Awaited<ReturnType<typeof openChat>>) => Promise<unknown>]>) {
  test(`a chat whose panel closes while ${what} waits for the connection is let go once it is sent`, async (t) => {
    const chat = await openChat(t, { retries: [100, 10, 10] })
    const asks = [needsApproval('rm -rf old'), needsAnswer()]
    chat.knownChat.activeTurn = { id: 't1', startedAt, message: user('Theirs'), responseParts: [] }
    chat.known.inputNeeded = asks.map(({ request }) => request)
    chat.tell(chat.begin('t1', 'Theirs'))
    chat.tellSession(added(), ...asks)
    await chat.settle()
    chat.drop()
    await chat.settle(10)
    chat.hold()
    await act(chat)
    await chat.toggle()
    chat.log.length = 0
    chat.answer()
    await chat.when(() => chat.dispatched.some(({ action }) => action.type === sent))
    chat.tellSession(settled('tool:w1'), settled('input:q1'))
    const count = (line: string) => chat.log.filter((entry) => entry === line).length
    await chat.when(() => count(`subscribe ${CHAT}`) > 0 && count(`subscribe ${CHAT}`) === count(`unsubscribe ${CHAT}`))
    const opened = chat.opened()
    chat.drop()
    await chat.settle(300)
    assert.equal(chat.opened(), opened, 'nothing is opened again for a closed panel')
  })
}

test('a host that restarted and names the turn anew does not make Phoenix say that the message never came', async (t) => {
  const chat = await openChat(t, { retries: [10, 10] })
  await sendMine(chat)
  chat.turns.length = 0
  chat.drop()
  await chat.when(() => chat.alert() !== undefined)
  chat.tell({ type: 'chat/turnsLoaded', turns: [finished('u1', 'First'), finished('u2', 'Mine')] })
  await chat.when(() => chat.messages().length > 0)
  assert.deepEqual(chat.messages(), ['First', 'First is done', 'Mine', 'Mine is done'])
  assert.match(chat.alert() ?? '', /Check the chat for it before you send it again/)
  assert.deepEqual([chat.composer().value, chat.working()], ['Mine', false])
})

test('a chat Phoenix left, by another chat or a closed panel, is not drawn any more', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Theirs'))
  await chat.settle()
  assert.ok(chat.working())
  const before = chat.subscribed()
  await chat.toggle()
  await chat.settle(900)
  assert.equal(chat.subscribed(), before, 'a closed panel does not watch the turn of another client')
  await chat.toggle()
  await chat.settle(50)
  assert.deepEqual(chat.messages(), ['First', 'First is done'], 'read again from the host')
  await chat.press('Switch Phoenix thread')
  chat.tell(chat.begin('t2', 'Late'))
  await chat.settle(20)
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find((entry) => entry.textContent === '+New')!.click())
  await chat.settle()
  assert.deepEqual(chat.messages(), [])
  assert.equal(chat.working(), false)
})

test('a new chat that is still starting is not mixed up with a turn that goes on in the chat it leaves', async (t) => {
  const chat = await openChat(t)
  await chat.press('Edit message')
  await chat.write('Something else')
  await chat.submit()
  await chat.settle(50)
  chat.tell(chat.begin('t1', 'Theirs'), ...command('t1', 'ls'))
  await chat.settle(600)
  assert.equal(chat.messages().at(-1), 'Something else')
  assert.deepEqual(chat.approvals(), [], 'the approval belongs to the other chat')
  await chat.press('Stop Phoenix')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched, [], 'the turn of the other client is not stopped')
  await chat.toggle()
  await chat.settle(50)
  await chat.toggle()
  await chat.settle()
  assert.equal(chat.messages().at(-1), 'Something else', 'also after the panel was closed and opened')
  assert.ok(chat.working())
})

test('coming back to a chat while the new one still starts follows it again', async (t) => {
  const chat = await openChat(t)
  await chat.press('Edit message')
  await chat.write('Something else')
  await chat.submit()
  await chat.settle(50)
  await chat.press('Switch Phoenix thread')
  await chat.press('Shared chat')
  await chat.settle(50)
  chat.tell(chat.begin('t1', 'Theirs'), { type: 'chat/turnComplete', turnId: 't1', duration: 1 })
  await chat.settle()
  assert.equal(chat.messages().at(-1), 'Theirs')
  assert.equal(chat.working(), false)
})

test('Working is what the open chat does, right after another chat or the panel is opened', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Theirs'))
  await chat.settle()
  assert.ok(chat.working())
  await chat.toggle()
  await chat.settle(50)
  await chat.toggle()
  await chat.settle(50)
  assert.equal(chat.working(), false, 'the turn ended while the panel was closed')
  chat.tell(chat.begin('t2', 'Theirs'))
  await chat.settle()
  assert.ok(chat.working())
  await chat.press('Switch Phoenix thread')
  await chat.press('Second chat')
  await chat.settle(50)
  assert.deepEqual(chat.messages(), [])
  assert.equal(chat.working(), false)
})

test('a panel closed during its own turn lets go of the chat when the turn ends', async (t) => {
  const chat = await openChat(t)
  await chat.write('Mine')
  await chat.submit()
  await chat.settle(20)
  chat.turns.push(finished(String(chat.dispatched.at(-1)!.action.turnId), 'Mine'))
  chat.log.length = 0
  await chat.toggle()
  // In short steps, since a step renders when it ends.
  for (let step = 0; step < 18; step += 1) await chat.settle(50)
  assert.deepEqual(chat.log.slice(-4), [`subscribe ${SESSION}`, `subscribe ${CHAT}`, `unsubscribe ${CHAT}`, `unsubscribe ${SESSION}`])
  await chat.toggle()
  await chat.settle(50)
  assert.equal(chat.messages().at(-1), 'Mine is done')
  assert.equal(chat.working(), false)
})

test('a chat that is being read again when the panel closes is let go once it is read', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Theirs'))
  await chat.settle()
  chat.log.length = 0
  chat.hold()
  chat.drop()
  for (let step = 0; step < 30 && !chat.log.includes(`subscribe ${SESSION}`); step += 1) await chat.settle(50)
  await chat.toggle()
  chat.answer()
  await chat.settle(600)
  assert.deepEqual(chat.log.slice(-4), [`subscribe ${SESSION}`, `subscribe ${CHAT}`, `unsubscribe ${CHAT}`, `unsubscribe ${SESSION}`])
})

test('editing a message takes its answer off the screen, and keeps what came before', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Second'), { type: 'chat/responsePart', turnId: 't1', part: { kind: 'markdown', id: 'm', content: 'Second is done' } }, { type: 'chat/turnComplete', turnId: 't1', duration: 1 })
  await chat.settle()
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>('button[aria-label="Edit message"]')].at(-1)!.click())
  assert.deepEqual(chat.messages(), ['First', 'First is done'])
  assert.equal(chat.composer().value, 'Second')
})

test('files over the four a message takes are left out with a word about it', async (t) => {
  const chat = await openChat(t)
  const had = globalThis.FileReader
  globalThis.FileReader = window.FileReader as never
  t.after(() => { globalThis.FileReader = had })
  const picker = document.querySelector<HTMLInputElement>('[aria-label="Attach image or file"]')!
  const pick = async (count: number) => {
    Object.defineProperty(picker, 'files', { configurable: true, value: Array.from({ length: count }, (_, n) => new window.File(['x'], `${n}.txt`, { type: 'text/plain' })) })
    await act(async () => { picker.dispatchEvent(new window.Event('change', { bubbles: true }) as unknown as Event); await new Promise((resolve) => setTimeout(resolve, 50)) })
  }
  await pick(3)
  assert.equal(chat.alert(), undefined)
  await pick(2)
  assert.match(chat.alert() ?? '', /at most four attachments/)
  assert.equal(document.querySelectorAll('[aria-label="Phoenix attachments"] button').length, 4)
})

const WORKER = 'ahp-chat:/worker'
const added = (title = 'cleanup', chat = WORKER): Action => ({ type: 'session/chatAdded', summary: { resource: chat, title, status: 1, modifiedAt: startedAt, interactivity: 'read-only' } })
/** What the host lists in the session when a call or a question of `chat` waits. */
const needsApproval = (title: string, { chat = WORKER, call = 'w1' } = {}): Action => ({
  type: 'session/inputNeededSet',
  request: { kind: 'toolConfirmation', id: `${chat}#tool:${call}`, chat, turnId: 'wt', toolCall: { toolCallId: call, toolName: 'execute', displayName: 'Terminal', status: 'pending-confirmation', invocationMessage: title, confirmationTitle: title, toolInput: JSON.stringify({ command: title }), options: [{ id: 'yes', label: 'Allow', kind: 'approve' }, { id: 'no', label: 'Deny', kind: 'deny' }] } },
})
const needsAnswer = (id = 'q1'): Action => ({ type: 'session/inputNeededSet', request: { kind: 'chatInput', id: `${WORKER}#input:${id}`, chat: WORKER, request: { id, questions: [{ id: 'c', message: 'Which branch?', kind: 'text' }] } } })
const settled = (id: string): Action => ({ type: 'session/inputNeededRemoved', id: `${WORKER}#${id}` })

test('an approval of a subagent shows in the open chat with its name and input, and the answer goes to the subagent', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'))
  chat.tellSession(added(), needsApproval('rm -rf old'))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf old'])
  assert.deepEqual(chat.askers(), ['Asked by the subagent cleanup'])
  assert.equal(document.querySelector('[aria-label="Approval request"] pre')?.textContent, 'rm -rf old')
  await chat.press('Allow')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched.map(({ channel, action }) => [channel, action]), [[WORKER, { type: 'chat/toolCallConfirmed', turnId: 'wt', toolCallId: 'w1', selectedOptionId: 'yes', approved: true, confirmed: 'user-action' }]])
  chat.tellSession(settled('tool:w1'))
  await chat.settle(600)
  assert.deepEqual(chat.approvals(), [])
  assert.ok(chat.working(), 'the turn it works for goes on')
  assert.ok(!chat.log.includes(`subscribe ${WORKER}`), 'the session tells enough')
})

test('an approval of a subagent without options is answered with a plain yes in its chat', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'))
  const ask = needsApproval('rm -rf old') as { request: { toolCall: Action } }
  delete ask.request.toolCall.options
  chat.tellSession(added(), ask as unknown as Action)
  await chat.settle()
  assert.deepEqual(answersOf(), ['Approve', 'Deny'])
  await chat.press('Approve')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched.map(({ channel, action }) => [channel, action]), [[WORKER, { type: 'chat/toolCallConfirmed', turnId: 'wt', toolCallId: 'w1', approved: true, confirmed: 'user-action' }]])
})

test('a tool result of a subagent is answered in its chat, also when the session goes straight to it', async (t) => {
  const chat = await openChat(t)
  chat.tellSession(added(), needsApproval('Read the file'))
  await chat.settle()
  await chat.press('Allow')
  await chat.settle(20)
  const { request } = needsApproval('Read the file') as { request: Action }
  chat.tellSession({ type: 'session/inputNeededSet', request: { ...request, toolCall: { toolCallId: 'w1', toolName: 'look', displayName: 'Look', status: 'pending-result-confirmation', success: true, pastTenseMessage: 'Read it', content: [{ type: 'text', text: 'port: 1' }] } } })
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['Read it'])
  assert.deepEqual(chat.askers(), ['Asked by the subagent cleanup'])
  await chat.press('Approve')
  await chat.settle(20)
  assert.deepEqual([chat.dispatched.at(-1)!.channel, chat.dispatched.at(-1)!.action], [WORKER, { type: 'chat/toolCallResultConfirmed', turnId: 'wt', toolCallId: 'w1', approved: true }])
  chat.tellSession(settled('tool:w1'))
  await chat.settle()
  assert.deepEqual(chat.approvals(), [])
})

test('a question of a subagent is answered in the open chat, and stays with the reason when the host refuses the answer', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'))
  chat.tellSession(added(), needsAnswer())
  await chat.settle()
  assert.match(document.querySelector('form[aria-label="Agent question"]')?.textContent ?? '', /Asked by the subagent cleanup.*Which branch\?/)
  await chat.press('Answer')
  await chat.settle(20)
  assert.deepEqual([chat.dispatched.at(-1)!.channel, chat.dispatched.at(-1)!.action.type, chat.dispatched.at(-1)!.action.requestId], [WORKER, 'chat/inputCompleted', 'q1'])
  chat.refuse('The question c needs an answer.')
  await chat.settle()
  assert.match(document.querySelector('form[aria-label="Agent question"] [role=alert]')?.textContent ?? '', /needs an answer/)
  await chat.press('Decline')
  await chat.settle(20)
  chat.tellSession(settled('input:q1'))
  await chat.settle()
  assert.ok(document.querySelector('form[aria-label="Agent question"]') === null)
})

test('a subagent that goes on after the turn is answered while the chat is idle', async (t) => {
  const chat = await openChat(t)
  chat.tellSession(added(), needsApproval('rm -rf old'))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf old'])
  assert.equal(chat.working(), false)
  await chat.press('Deny')
  assert.deepEqual(chat.approvals(), [])
  await chat.settle(20)
  assert.equal(chat.dispatched.at(-1)!.action.approved, false)
  chat.refuse('not now')
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf old'], 'it still waits')
  assert.match(chat.alert() ?? '', /not now/)
})

test('calls of two chats with one id are answered apart, in the order they came', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'))
  chat.tellSession(added(), needsApproval('from the subagent', { call: 't1-c' }))
  await chat.settle()
  chat.tell(...command('t1', 'from the chat'))
  chat.tellSession(needsApproval('from the chat', { chat: CHAT, call: 't1-c' }))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['from the subagent', 'from the chat'], 'a new one does not push the one being read down')
  await chat.press('Allow')
  assert.deepEqual(chat.approvals(), ['from the chat'])
  await chat.settle(20)
  chat.tellSession(settled('tool:t1-c'))
  await chat.settle()
  await chat.press('Allow')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched.map(({ channel }) => channel), [WORKER, CHAT])
})

test('what subagents wait for is there when a chat is opened, also without a name, and other chats of the session are told apart', async (t) => {
  const chat = await openChat(t)
  const two = 'ahp-chat:/two'
  const list = [needsApproval('a'), needsApproval('b', { chat: 'ahp-chat:/w2' }), needsApproval('c', { chat: 'ahp-chat:/gone' }), needsApproval('d', { chat: two })]
  Object.assign(chat.known, {
    chats: [added('clean\u202eup').summary, added('Subagent', 'ahp-chat:/w2').summary, { ...added('Side work', two).summary as Action, interactivity: 'full' }],
    inputNeeded: [...list.map((entry) => entry.request), { ...needsApproval('e', { call: 'done' }).request as Action, toolCall: { toolCallId: 'done', toolName: 'look', status: 'pending-result-confirmation', success: true, pastTenseMessage: 'e' } }, { kind: 'chatInput', id: 'link', chat: WORKER, request: { id: 'l1', message: 'Sign in', url: 'https://example.com/in' } }, { kind: 'later', id: 'x', chat: WORKER }],
  })
  await chat.toggle()
  await chat.settle(50)
  await chat.toggle()
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['a', 'b', 'c', 'd', 'e'])
  assert.deepEqual(chat.askers(), ['Asked by the subagent clean[U+202E]up', 'Asked by a subagent', 'Asked by another chat of this session', 'Asked in the chat Side work', 'Asked by the subagent clean[U+202E]up', 'Asked by the subagent clean[U+202E]up'])
  assert.match(document.querySelector('[aria-label="Approval request"]')?.textContent ?? '', /Hidden characters are shown/)
  await chat.press('I opened it')
  await chat.settle(20)
  assert.deepEqual([chat.dispatched.at(-1)!.channel, chat.dispatched.at(-1)!.action.requestId], [WORKER, 'l1'])
})

test('a subagent that asks leaves a transcript cut for an edit as it is', async (t) => {
  const chat = await openChat(t)
  await chat.press('Edit message')
  const cut = chat.messages()
  chat.tellSession(added(), needsApproval('rm -rf old'))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf old'])
  assert.deepEqual(chat.messages(), cut)
})

test('what a subagent waited for goes when another client closes the session', async (t) => {
  const chat = await openChat(t)
  chat.tellSession(added(), needsApproval('rm -rf old'), needsAnswer())
  await chat.settle()
  assert.equal(document.querySelectorAll('[data-phoenix-approval]').length, 2)
  chat.notify('root/sessionRemoved', { channel: 'ahp-root://', session: SESSION })
  await chat.settle()
  assert.equal(document.querySelectorAll('[data-phoenix-approval]').length, 0)
})

test('an answer to a subagent whose connection drops brings the approval back, and can be given again', async (t) => {
  const chat = await openChat(t)
  chat.tellSession(added(), needsApproval('rm -rf old'))
  await chat.settle()
  await chat.press('Allow')
  await chat.settle(20)
  chat.drop()
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf old'])
  assert.match(chat.alert() ?? '', /connection closed/)
  Object.assign(chat.known, { chats: [added().summary], inputNeeded: [needsApproval('rm -rf old').request] })
  await chat.press('Allow')
  await chat.settle(50)
  assert.equal(chat.opened(), 2)
  assert.deepEqual(chat.dispatched.map(({ channel }) => channel), [WORKER, WORKER])
  chat.refuse('not now')
  await chat.settle()
  assert.match(chat.alert() ?? '', /not now/, 'also on the new connection')
})

test('an approval stays away while its answer is on the way, whatever else changes', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'), ...command('t1', 'ls'))
  chat.tellSession(added(), needsApproval('rm -rf old'), needsApproval('ls', { chat: CHAT, call: 't1-c' }))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['rm -rf old', 'ls'])
  await chat.press('Allow')
  chat.tellSession({ type: 'session/chatUpdated', chat: WORKER, changes: { status: 24 } })
  await chat.settle(600)
  assert.deepEqual(chat.approvals(), ['ls'])
  chat.tellSession(settled('tool:w1'), needsApproval('rm -rf new', { call: 'w2' }))
  await chat.settle()
  assert.deepEqual(chat.approvals(), ['ls', 'rm -rf new'])
})

test('a new chat starts without what a subagent of the chat before asks', async (t) => {
  const chat = await openChat(t)
  chat.tellSession(added(), needsApproval('rm -rf old'), needsAnswer())
  await chat.settle()
  await chat.press('Edit message')
  await chat.write('Something else')
  await chat.submit()
  await chat.settle(100)
  assert.deepEqual(chat.approvals(), ['rm -rf old'], 'the chat before is still open')
  chat.finishCreate()
  await chat.settle(600)
  assert.ok(![CHAT, WORKER].includes(chat.dispatched.at(-1)!.channel))
  assert.equal(document.querySelectorAll('[data-phoenix-approval]').length, 0)
  assert.equal(chat.messages().at(-1), 'Something else')
})

test('a question that comes while an approval is read leaves the approval in view, and is next', async (t) => {
  const proto = window.HTMLElement.prototype
  const before = Object.getOwnPropertyDescriptor(proto, 'scrollIntoView')
  const seen: Array<string | null> = []
  Object.defineProperty(proto, 'scrollIntoView', { configurable: true, value: function (this: HTMLElement) { seen.push(this.getAttribute('aria-label')) } })
  t.after(() => { if (before) Object.defineProperty(proto, 'scrollIntoView', before); else Reflect.deleteProperty(proto, 'scrollIntoView') })
  const chat = await openChat(t)
  chat.tellSession(added(), needsApproval('rm -rf old'))
  await chat.settle()
  chat.tellSession(needsAnswer())
  await chat.settle()
  assert.deepEqual(seen, ['Approval request'])
  assert.ok([...document.querySelectorAll('button')].some((button) => button.textContent === 'New question'))
  await chat.press('Allow')
  await chat.settle(20)
  assert.deepEqual(seen, ['Approval request', 'Agent question'])
  chat.refuse('not now')
  await chat.settle()
  assert.deepEqual(seen, ['Approval request', 'Agent question'], 'the question is read now')
  await chat.press('New approval request')
  assert.deepEqual(seen, ['Approval request', 'Agent question', 'Approval request'])
})

test('a chat that another client closes while its session goes on ends its turn, and takes no message', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Clean up'), ...command('t1', 'ls'))
  await chat.settle()
  assert.deepEqual([chat.working(), chat.approvals()], [true, ['ls']])
  chat.tellSession({ type: 'session/chatRemoved', chat: 'ahp-chat:/another' })
  await chat.settle()
  assert.ok(chat.working(), 'another chat of the session was closed')
  chat.tellSession({ type: 'session/chatRemoved', chat: CHAT })
  await chat.settle(600)
  assert.deepEqual([chat.working(), chat.approvals()], [false, []])
  assert.equal(chat.messages()[0], 'First', 'the transcript stays')
  await chat.write('Go on')
  await chat.submit()
  await chat.settle()
  assert.equal(chat.working(), false)
  assert.match(chat.alert() ?? '', /closed somewhere else/)
  assert.equal(chat.composer().value, 'Go on')
})

test('a session whose first chat is closed says so when it is opened', async (t) => {
  const chat = await openChat(t)
  await chat.toggle()
  await chat.settle(50)
  chat.known.defaultChat = undefined
  await chat.toggle()
  await chat.settle()
  assert.match(chat.alert() ?? '', /closed somewhere else/)
})

test('a chat restored after a restart says that it has earlier messages until they show', async (t) => {
  const chat = await openChat(t, { retries: [20, 20, 20] })
  const log = () => document.querySelector('[data-phoenix-panel] [role=log]')?.textContent ?? ''
  chat.known._meta = { historyUnread: true }
  chat.turns.length = 0
  chat.drop()
  await chat.when(() => /has earlier messages that are not shown/.test(log()))
  assert.doesNotMatch(log(), /Ask a question, or start with a suggestion/, 'it does not read as a new chat')
  chat.tellSession({ type: 'session/metaChanged', _meta: { historyUnread: true, acp: { method: 'session/load', error: { code: -32000, message: 'no such session' } } } })
  await chat.settle()
  assert.match(log(), /The earlier messages of this chat could not be read: no such session/)
  chat.tellSession({ type: 'session/metaChanged', _meta: {} })
  await chat.settle()
  assert.doesNotMatch(log(), /earlier messages/)
})

const heading = () => document.querySelector<HTMLElement>('.phoenix-title')?.textContent
const titleInput = () => document.querySelector<HTMLInputElement>('input[aria-label="Conversation title"]')
const draftTitle = async (text?: string) => {
  await act(async () => document.querySelector<HTMLElement>('.phoenix-title')!.click())
  if (text === undefined) return
  await act(async () => {
    const input = titleInput()!
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(input, text)
    input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
  })
}
const titleKey = (key: string) => act(async () => { titleInput()!.dispatchEvent(new window.KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }) as unknown as Event) })
const nameChat = async (text: string) => { await draftTitle(text); await titleKey('Enter') }
const threads = () => [...document.querySelectorAll('[aria-label="Phoenix threads"] button[aria-label^="Close "]')].map((entry) => entry.getAttribute('aria-label')!.slice('Close '.length))
const newChat = async (chat: Awaited<ReturnType<typeof openChat>>) => {
  await chat.press('Switch Phoenix thread')
  await chat.press('+New')
}

for (const when of ['before its first message', 'while it starts'] as const) {
  test(`a name given to a new chat ${when} is saved ahead of the message`, async (t) => {
    const chat = await openChat(t)
    await newChat(chat)
    if (when === 'before its first message') await nameChat('  Release plan ')
    await chat.write('Plan it')
    await chat.submit()
    await chat.settle(50)
    if (when === 'while it starts') await nameChat('Release plan')
    chat.finishCreate()
    await chat.settle()
    const [named, sent] = chat.dispatched
    assert.deepEqual(named.action, { type: 'session/titleChanged', title: 'Release plan' })
    assert.equal(sent.action.type, 'chat/turnStarted')
    assert.equal(sent.channel, named.channel.replace('session', 'chat'))
    assert.equal(chat.dispatched.length, 2)
    assert.equal(heading(), 'Release plan')
    await chat.press('Switch Phoenix thread')
    assert.ok(threads().includes('Release plan'), threads().join())
  })
}

test('a new chat without a name of its own is not given one, nor the name of the chat it leaves', async (t) => {
  const chat = await openChat(t)
  await chat.press('Edit message')
  await chat.submit()
  await chat.settle(50)
  chat.finishCreate()
  await chat.settle()
  assert.deepEqual(chat.dispatched.map(({ action }) => action.type), ['chat/turnStarted'])
  assert.equal(heading(), 'Phoenix')
})

test('a name another client gives the open chat shows in its title and in the threads', async (t) => {
  const chat = await openChat(t)
  assert.equal(heading(), 'Shared chat')
  chat.tellSession({ type: 'session/titleChanged', title: 'Theirs' })
  await chat.settle()
  assert.equal(heading(), 'Theirs')
  await chat.press('Switch Phoenix thread')
  assert.deepEqual(threads(), ['Theirs', 'Second chat'])
})

test('a name given here stays while the host has yet to take it, whatever else the host tells', async (t) => {
  const chat = await openChat(t)
  chat.tellSession({ type: 'session/titleChanged', title: 'Before' })
  await chat.settle()
  await nameChat('Mine')
  chat.tell(chat.begin('t1', 'Theirs'))
  await chat.settle()
  assert.equal(heading(), 'Mine')
  assert.deepEqual(chat.dispatched.map(({ action }) => action), [{ type: 'session/titleChanged', title: 'Mine' }])
})

test('a name that comes while the title is edited leaves the draft, and is what Escape goes back to', async (t) => {
  const chat = await openChat(t)
  await draftTitle('My draft')
  chat.tellSession({ type: 'session/titleChanged', title: 'Theirs' })
  await chat.settle()
  assert.equal(titleInput()?.value, 'My draft')
  await titleKey('Escape')
  assert.equal(heading(), 'Theirs')
  assert.deepEqual(chat.dispatched, [])
})

test('a title that is opened for editing and left as it is does not undo a name that came meanwhile', async (t) => {
  const chat = await openChat(t)
  await draftTitle()
  chat.tellSession({ type: 'session/titleChanged', title: 'Theirs' })
  await chat.settle()
  assert.equal(titleInput()?.value, 'Theirs')
  await titleKey('Enter')
  await chat.settle(20)
  assert.equal(heading(), 'Theirs')
  assert.deepEqual(chat.dispatched, [])
})

test('a name given while the connection was down shows once it is open again', async (t) => {
  const chat = await openChat(t)
  chat.tell(chat.begin('t1', 'Theirs'))
  await chat.settle()
  chat.known.title = 'Named meanwhile'
  chat.drop()
  await chat.when(() => heading() !== 'Shared chat')
  assert.equal(heading(), 'Named meanwhile')
})

test('a title half typed for the chat that is left does not name the new one', async (t) => {
  const chat = await openChat(t)
  await chat.press('Edit message')
  await chat.submit()
  await chat.settle(50)
  await draftTitle('For the old chat')
  chat.finishCreate()
  await chat.settle()
  assert.equal(titleInput()?.value, undefined)
  assert.equal(heading(), 'Phoenix')
  assert.deepEqual(chat.dispatched.map(({ action }) => action.type), ['chat/turnStarted'])
})

test('a title still being typed when the new chat starts is saved once it is done', async (t) => {
  const chat = await openChat(t)
  await newChat(chat)
  await chat.write('Plan it')
  await chat.submit()
  await chat.settle(50)
  await draftTitle('Release plan')
  chat.finishCreate()
  await chat.settle()
  assert.deepEqual(chat.dispatched.map(({ action }) => action.type), ['chat/turnStarted'])
  await titleKey('Enter')
  await chat.settle(20)
  assert.deepEqual(chat.dispatched[1].action, { type: 'session/titleChanged', title: 'Release plan' })
})

test('a title half typed for a chat that is left for another names neither', async (t) => {
  const chat = await openChat(t)
  await chat.press('Switch Phoenix thread')
  chat.hold()
  await chat.press('Second chat')
  await draftTitle('For the old chat')
  chat.answer()
  await chat.settle()
  assert.equal(titleInput()?.value, undefined)
  assert.equal(heading(), 'Second chat')
  assert.deepEqual(chat.dispatched, [])
})

test('a new chat whose name cannot be saved sends its message, and does not show that name', async (t) => {
  const chat = await openChat(t)
  await newChat(chat)
  await nameChat('Release plan')
  await chat.write('Plan it')
  await chat.submit()
  await chat.settle(50)
  t.mock.method(chat.phoenix, 'rename', async () => { throw new Error('no names today') })
  chat.finishCreate()
  await chat.settle()
  assert.deepEqual(chat.dispatched.map(({ action }) => action.type), ['chat/turnStarted'])
  assert.equal(chat.alert(), 'no names today')
  assert.equal(heading(), 'Phoenix')
  await chat.press('Switch Phoenix thread')
  assert.ok(threads().includes('Plan it'), threads().join())
})

test('a chat that another client closed takes no new name, and says so', async (t) => {
  const chat = await openChat(t)
  chat.notify('root/sessionRemoved', { channel: 'ahp-root://', session: SESSION })
  await chat.settle()
  await nameChat('Too late')
  await chat.settle(20)
  assert.match(chat.alert() ?? '', /closed somewhere else/)
  assert.equal(heading(), 'Shared chat')
  assert.deepEqual(chat.dispatched, [])
})

test('a chat whose panel closes while a new name waits for the connection is let go once it is sent', async (t) => {
  const chat = await openChat(t)
  await draftTitle('Mine')
  chat.hold()
  chat.drop()
  await chat.settle(5)
  await titleKey('Enter')
  await chat.toggle()
  await chat.when(() => chat.opened() === 2)
  chat.answer()
  await chat.when(() => chat.dispatched.length === 1)
  assert.deepEqual(chat.dispatched[0].action, { type: 'session/titleChanged', title: 'Mine' })
  const last = (method: string) => chat.log.lastIndexOf(`${method} ${SESSION}`)
  assert.ok(last('unsubscribe') > last('subscribe'), chat.log.join())
})
