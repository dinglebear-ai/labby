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
async function openChat(t: TestContext) {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const turns = [finished('t0', 'First')]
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
            ? { provider: 'claude', title: '', status: 1, createdAt: startedAt, modifiedAt: startedAt, lifecycle: 'ready', chats: [], defaultChat: uri.replace('session', 'chat') }
            : { resource: uri, title: '', status: 1, modifiedAt: startedAt, turns: uri === CHAT ? turns : [] }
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
  const phoenix = new PhoenixAgentHost(open, async () => ['claude'])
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
    turns, dispatched, log, settle, press, toggle, composer,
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
    begin: (id: string, text: string): Action => ({ type: 'chat/turnStarted', turnId: id, startedAt: '2026-12-19T10:05:00.000Z', message: user(text) }),
    notify: (method: string, params: Action) => far.send(JSON.stringify({ jsonrpc: '2.0', method, params })),
    drop: () => far.close(),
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

test('a question another client raises shows, and goes when that client answers it', async (t) => {
  const chat = await openChat(t)
  const questions = [{ id: 'c', message: 'Which color?', kind: 'text' }]
  chat.tell(chat.begin('t1', 'Paint'), { type: 'chat/inputRequested', request: { id: 'q1', questions } })
  await chat.settle()
  assert.match(document.querySelector('form[aria-label="Agent question"]')?.textContent ?? '', /Which color\?/)
  chat.tell({ type: 'chat/inputCompleted', requestId: 'q1', response: 'accept' })
  await chat.settle()
  assert.equal(document.querySelector('form[aria-label="Agent question"]'), null)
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

test('a connection that drops on an idle chat keeps what it last showed and opens no new one by itself', async (t) => {
  const chat = await openChat(t)
  chat.drop()
  await chat.settle(600)
  assert.deepEqual(chat.messages(), ['First', 'First is done'])
  assert.equal(chat.working(), false)
  assert.equal(chat.opened(), 1)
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
