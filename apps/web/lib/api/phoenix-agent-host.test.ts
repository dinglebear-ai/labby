import test from 'node:test'
import assert from 'node:assert/strict'

import { scriptedAgentHost } from '../testing/agent-host-script.ts'
import { AGENT_HOST_LOST, PhoenixAgentHost, agentHostAttachments, openPhoenixHost, recoveryWaitResult, type AgentHostClient } from './phoenix-agent-host.ts'
import { PhoenixApiError } from './phoenix-client.ts'
import { projectAgentHostChat, type AgentHostChat } from './phoenix-agent-host-projection.ts'

const startedAt = '2026-12-19T10:00:00.000Z'

test('local recovery wait completes, waits or reports a terminal uncertain connection', () => {
  for (const opening of [false, true]) {
    for (const recovering of [false, true]) {
      assert.equal(recoveryWaitResult(true, opening, recovering), true)
      if (opening || recovering) {
        assert.equal(recoveryWaitResult(false, opening, recovering), undefined)
      } else {
        assert.throws(() => recoveryWaitResult(false, opening, recovering), { message: AGENT_HOST_LOST })
      }
    }
  }
})

test('a finished turn reads as the user message, its streamed answer and its tools in order', () => {
  const chat: AgentHostChat = {
    resource: 'ahp-chat:/c1',
    turns: [{
      id: 't1',
      startedAt,
      state: 'complete',
      message: { text: 'Which servers are offline?' },
      responseParts: [
        { kind: 'markdown', id: 'm1', content: 'Checking. ' },
        { kind: 'toolCall', toolCall: { toolCallId: 'call-1', toolName: 'gateway', displayName: 'gateway', status: 'completed', toolInput: '{"action":"server.list"}' } },
        { kind: 'markdown', id: 'm2', content: 'None are offline.' },
      ],
    }],
  }
  const view = projectAgentHostChat(chat, { usage: { input: 120, output: 30 } })
  assert.deepEqual(view.messages.map((message) => [message.role, message.text]), [
    ['user', 'Which servers are offline?'],
    ['assistant', 'Checking. None are offline.'],
  ])
  assert.deepEqual(view.events.map((event) => event.method), [
    'item/agentMessage/delta', 'item/completed', 'item/agentMessage/delta', 'thread/tokenUsage/updated',
  ])
  const times = view.events.map((event) => event.received_at_ms ?? 0)
  assert.deepEqual(times, [...times].sort((left, right) => left - right))
  assert.equal(view.running, false)
  assert.deepEqual(view.approvals, [])
})

test('a message reads as its writer wrote it, without the context an app added for the agent', () => {
  const added = "\n\nContext for this turn, from Desk (not the person's words):\nThe open issue is 7."
  const end = '\n\nEnd of the context from Desk.'
  const said = (text: string) => projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [{ id: 't1', startedAt, state: 'complete', message: { text }, responseParts: [] }],
  } as AgentHostChat).messages[0]?.text
  assert.equal(said(`Say hi${added}`), 'Say hi')
  assert.equal(said(`Say hi${added}${end}\n\nAnd bye`), 'Say hi\n\nAnd bye')
  assert.equal(said(`Say hi\n\nEarlier conversation (context only):\nHello${added}${end}`), 'Say hi')
  const asked = "What is Context for this turn, from Desk (not the person's words):?"
  assert.equal(said(asked), asked)
})

test('turns without a start time keep their place and claim no time', () => {
  const turn = (id: string, startedAt?: string) => ({ id, ...(startedAt ? { startedAt } : {}), state: 'complete', message: { text: id }, responseParts: [{ kind: 'markdown', content: `${id} done` }] })
  const view = projectAgentHostChat({ resource: 'ahp-chat:/c1', turns: [turn('old'), turn('now', startedAt), turn('elsewhere')] })
  const inOrder = [...view.messages].sort((a, b) => (a.created_at_ms ?? 0) - (b.created_at_ms ?? 0))
  assert.deepEqual(inOrder.map((message) => message.text), ['old', 'old done', 'now', 'now done', 'elsewhere', 'elsewhere done'])
  assert.deepEqual(view.messages.map((message) => message.time_unknown ?? false), [true, true, false, false, true, true])
})

test('turns keep the order of the host when a start time is earlier than, equal to or close to the one before', () => {
  const at = (ms: number) => new Date(Date.parse(startedAt) + ms).toISOString()
  const turn = (id: string, startedAt: string) => ({ id, startedAt, state: 'complete', message: { text: id }, responseParts: [{ kind: 'markdown', content: `${id} ` }, { kind: 'reasoning', id: `r-${id}`, content: 'hm' }, { kind: 'markdown', content: 'done' }] })
  const view = projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [turn('one', at(0)), turn('behind', at(-300_000)), turn('tied', at(0)), turn('close', at(2)), turn('later', at(60_000))],
    activeTurn: { ...turn('running', at(-86_400_000)), state: undefined },
  })
  const places = [...view.messages.map((message) => [message.turn_id, message.created_at_ms ?? 0] as const), ...view.events.map((event) => [(event.params as { turnId: string }).turnId, event.received_at_ms ?? 0] as const)]
  assert.equal(new Set(places.map(([, place]) => place)).size, places.length, 'no two entries share a place')
  const inOrder = places.sort((a, b) => a[1] - b[1]).map(([id]) => id)
  assert.deepEqual(inOrder.filter((id, index) => id !== inOrder[index - 1]), ['one', 'behind', 'tied', 'close', 'later', 'running'])
  const shown = view.messages.filter((message) => message.role === 'user').map((message) => message.sent_at_ms ?? message.created_at_ms)
  assert.deepEqual(shown, [0, -300_000, 0, 2, 60_000, -86_400_000].map((ms) => Date.parse(startedAt) + ms), 'the time shown is the one the turn came with')
})

test('a turn that starts in the millisecond of the last entry above it, a message or an event, goes below it', () => {
  const turn = (id: string, ms: number, state: string) => ({ id, startedAt: new Date(Date.parse(startedAt) + ms).toISOString(), state, message: { text: id }, responseParts: [{ kind: 'markdown', content: 'done' }] })
  for (const state of ['complete', 'cancelled']) {
    const alone = projectAgentHostChat({ resource: 'ahp-chat:/c1', turns: [turn('above', 0, state)] })
    const last = Math.max(...alone.messages.map((message) => message.created_at_ms ?? 0), ...alone.events.map((event) => event.received_at_ms ?? 0))
    const { messages } = projectAgentHostChat({ resource: 'ahp-chat:/c1', turns: [turn('above', 0, state), turn('below', last - Date.parse(startedAt), 'complete')] })
    const below = messages.find((message) => message.turn_id === 'below')
    assert.deepEqual([below?.created_at_ms, below?.sent_at_ms], [last + 1, last], state)
  }
})

test('a running turn exposes its pending approval and question, and no final answer', () => {
  const view = projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [],
    activeTurn: {
      id: 't2',
      startedAt,
      message: { text: '', attachments: [{ label: 'notes.md' }] },
      responseParts: [
        { kind: 'toolCall', toolCall: { toolCallId: 'call-2', toolName: 'shell', displayName: 'Run command', status: 'pending-confirmation', invocationMessage: 'rm -rf build', options: [{ id: 'allow_once', label: 'Allow', kind: 'approve' }, { id: 'reject_once', label: 'Deny', kind: 'deny' }] } },
        { kind: 'inputRequest', request: { id: 'q1', message: 'Which branch?' } },
      ],
    },
  })
  assert.equal(view.running, true)
  assert.deepEqual(view.messages, [{ role: 'user', text: 'Attached: notes.md', created_at_ms: Date.parse(startedAt), turn_id: 't2' }])
  assert.equal(view.approvals.length, 1)
  assert.equal(view.approvals[0].title, 'rm -rf build')
  assert.deepEqual(view.approvals[0].options.map((option) => option.kind), ['approve', 'deny'])
  assert.deepEqual(view.inputs, [{ requestId: 'q1', message: 'Which branch?' }])
})

test('a question that waits brings its choices and what was answered before', () => {
  const questions = [{ id: 'color', message: 'Which color?', kind: 'single-select', options: [{ id: 'r', label: 'Red' }] }]
  const answers = { color: { state: 'draft', value: { kind: 'selected', value: 'r' } } }
  const inputs = (request: object, response?: string) => projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [],
    activeTurn: { id: 't1', startedAt, message: { text: 'go' }, responseParts: [{ kind: 'inputRequest', request, response }] },
  }).inputs
  assert.deepEqual(inputs({ id: 'q1', questions }), [{ requestId: 'q1', message: '', questions }])
  assert.deepEqual(inputs({ id: 'q1#1', message: 'Please fix', questions, answers }), [{ requestId: 'q1#1', message: 'Please fix', questions, answers }])
  assert.deepEqual(inputs({ id: 'q1', questions }, 'accept'), [])
})

test('only a web address that shows where it goes becomes a link', () => {
  const link = (url: string) => projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [],
    activeTurn: { id: 't1', startedAt, message: { text: 'go' }, responseParts: [{ kind: 'inputRequest', request: { id: 'q1', message: 'Sign in', url } }] },
  }).inputs[0].link
  assert.deepEqual(link('HTTPS://Example.com:8443/sign-in'), { url: 'https://example.com:8443/sign-in', host: 'example.com:8443' })
  assert.equal(link('javascript:alert(1)')?.host, undefined)
  assert.equal(link('https://example.com@evil.test/')?.host, undefined)
  // The first letter of this one is Cyrillic, and the address says so.
  const lookalike = link('https://\u0430pple.com/')
  assert.equal(lookalike?.host, 'xn--pple-43d.com')
  assert.match(lookalike?.warning ?? '', /imitate another site/)
})

test('a failed turn reports its error', () => {
  const view = projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [{ id: 't3', startedAt, state: 'error', message: { text: 'go' }, responseParts: [{ kind: 'error', error: { message: 'adapter exited' } }] }],
  })
  assert.equal(view.error, 'adapter exited')
})

test('text attachments travel as text and images as embedded data', () => {
  const text = 'data:text/plain;base64,' + Buffer.from('hello').toString('base64')
  assert.deepEqual(agentHostAttachments([
    { type: 'text', url: text, name: 'a.txt' },
    { type: 'image', url: 'data:image/png;base64,AAAA', name: 'b.png' },
  ]), [
    { type: 'simple', label: 'a.txt', modelRepresentation: 'File a.txt:\nhello' },
    { type: 'embeddedResource', label: 'b.png', data: 'AAAA', contentType: 'image/png' },
  ])
})

/** A stand-in host: it answers the handshake and session calls and records dispatches. */
function fakeHost(lifecycle: 'ready' | 'failed' = 'ready', agents = [{ provider: 'claude', displayName: 'Claude', description: 'Claude Code', models: [] }]) {
  const unsubscribed: string[] = []
  const dispatched: Array<{ channel: string; action: Record<string, unknown> }> = []
  const requests: Array<{ method: string; params: Record<string, unknown> }> = []
  const sessionUri = { current: '' }
  const chatUri = 'ahp-chat:/default'
  const empty = (async function* () {})()
  const client = {
    connectionState: { status: 'connected' },
    initialize: async () => ({ protocolVersion: '1.1.0', serverSeq: 0, snapshots: [{ resource: 'ahp-root://', fromSeq: 0, state: { agents } }] }),
    attachSubscription: () => empty,
    subscribe: async (uri: string) => ({
      result: {
        snapshot: uri.startsWith('ahp-chat:')
          ? { resource: uri, fromSeq: 0, state: { resource: uri, title: '', status: 1, modifiedAt: startedAt, turns: [] } }
          : { resource: uri, fromSeq: 0, state: { provider: 'claude', title: '', status: 1, createdAt: startedAt, modifiedAt: startedAt, lifecycle, ...(lifecycle === 'failed' ? { creationError: { message: 'adapter exited' } } : {}), chats: [], defaultChat: chatUri } },
      },
      subscription: empty,
    }),
    dispatch: (channel: string, action: Record<string, unknown>) => { dispatched.push({ channel, action }); return { clientSeq: dispatched.length } },
    request: async (method: string, params: Record<string, unknown>) => {
      requests.push({ method, params })
      if (method === 'createSession') sessionUri.current = String(params.channel)
      return method === 'listSessions' ? { items: [] } : null
    },
    unsubscribe: async (uri: string) => { unsubscribed.push(uri) },
    shutdown: async () => undefined,
  }
  return { client: client as unknown as AgentHostClient, dispatched, requests, sessionUri, chatUri, unsubscribed }
}

test('Phoenix starts a session, then steers and stops it, through AHP actions', async () => {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work/my repo', setItem: () => undefined, removeItem: () => undefined } })
  const host = fakeHost()
  const phoenix = new PhoenixAgentHost(async () => host.client, async () => ['claude'])
  const status = await phoenix.status()
  assert.equal(status.available, true)
  assert.deepEqual((await phoenix.models()).models.map((model) => model.model), ['claude'])

  const started = await phoenix.start('claude')
  assert.equal(host.requests[0].method, 'createSession')
  assert.equal(host.requests[0].params.provider, 'claude')
  assert.deepEqual(host.requests[0].params.workingDirectories, ['file:///work/my%20repo'])
  assert.equal(started.session_id, host.sessionUri.current)

  await phoenix.steer(started.session_id, 'also check logs')
  assert.equal(host.dispatched[0].channel, host.chatUri)
  assert.equal(host.dispatched[0].action.type, 'chat/pendingMessageSet')
  assert.equal(host.dispatched[0].action.kind, 'steering')

  await phoenix.rename(started.session_id, 'Gateway health')
  assert.deepEqual(host.dispatched[1], { channel: started.session_id, action: { type: 'session/titleChanged', title: 'Gateway health' } })

  const deny = { id: 'reject_once', label: 'Deny', kind: 'deny' as const }
  await phoenix.confirm(started.session_id, { turnId: 't', toolCallId: 'c', title: 'Run', options: [deny] }, deny)
  assert.equal(host.dispatched[2].action.type, 'chat/toolCallConfirmed')
  assert.equal(host.dispatched[2].action.approved, false)

  await phoenix.close(started.session_id)
  assert.equal(host.requests.at(-1)?.method, 'disposeSession')
})

test('a message over the agent host limit is refused before it is sent', async () => {
  const { userMessage } = await import('./phoenix-agent-host.ts')
  const big = 'data:image/png;base64,' + 'A'.repeat(4 << 20)
  assert.throws(() => userMessage('look', [{ type: 'image', url: big, name: 'huge.png' }]), /4 MiB/)
  assert.equal(userMessage('hi', []).text, 'hi')
})

test('another signed-in identity gets its own agent host connection', async () => {
  const { phoenixAgentHost } = await import('./phoenix-agent-host.ts')
  const first = phoenixAgentHost('operator-a')
  assert.equal(phoenixAgentHost('operator-a'), first)
  assert.notEqual(phoenixAgentHost('operator-b'), first)
})

test('a tool that completes without success reads as failed, with its error', () => {
  const view = projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [{ id: 't4', startedAt, state: 'complete', message: { text: 'go' }, responseParts: [
      { kind: 'toolCall', toolCall: { toolCallId: 'call-3', toolName: 'shell', displayName: 'Run command', status: 'completed', success: false, error: { message: 'exit 1' } } },
    ] }],
  })
  const item = (view.events[0].params as { item: { status: string } }).item
  assert.equal(item.status, 'failed')
  assert.deepEqual(view.events[1], { method: 'error', params: { turnId: 't4', message: 'exit 1' }, received_at_ms: Date.parse(startedAt) + 2, sequence: 1 })
})

test('a command that failed shows its output and its code, each once', () => {
  const shown = (texts: string[], message: string) => {
    const content = texts.map((text) => ({ type: 'text', text }))
    const view = projectAgentHostChat({
      resource: 'ahp-chat:/c1',
      turns: [{ id: 't4', startedAt, state: 'complete', message: { text: 'go' }, responseParts: [
        { kind: 'toolCall', toolCall: { toolCallId: 'call-3', toolName: 'execute', displayName: 'cargo test', status: 'completed', success: false, content, error: { message } } },
      ] }],
    })
    const [call, ...errors] = view.events.map(({ params }) => params as { item?: { exitCode?: number }; message?: string })
    return [call.item?.exitCode, ...errors.map((error) => error.message)]
  }
  assert.deepEqual(shown(['no such file\n[exit code 2]'], 'Exit code 2'), [2, 'no such file'])
  assert.deepEqual(shown(['no such file\n[exit code 2]'], 'no such file\n[exit code 2]'), [2, 'no such file'], 'from an older host')
  assert.deepEqual(shown(['Exit code 7\nboom\n[exit code 7]'], 'Exit code 7'), [7, 'boom'], 'as Claude says it')
  assert.deepEqual(shown(['[exit code 1]'], 'Exit code 1'), [1], 'the call says that it failed, and how')
  assert.deepEqual(shown(['one', 'two\n[exit code 1]'], 'Exit code 1'), [1, 'one\ntwo'])
  assert.deepEqual(shown(['a\n[stopped by SIGKILL]'], 'Stopped by SIGKILL'), [undefined, 'a\n[stopped by SIGKILL]'])
  assert.deepEqual(shown(['a'], 'It broke'), [undefined, 'It broke'], 'not a command')
})

test('the agent host counts as available only for agents the caller has an account for', async () => {
  const host = fakeHost()
  const none = new PhoenixAgentHost(async () => host.client, async () => [])
  const status = await none.status()
  assert.equal(status.available, false)
  assert.match(status.reason ?? '', /no Claude or Codex account/)
  assert.deepEqual((await none.models()).models, [])
  const codexOnly = new PhoenixAgentHost(async () => host.client, async () => ['codex'])
  assert.equal((await codexOnly.status()).available, false)
})

test('a configured agent that brings its own login needs no account', async () => {
  const host = fakeHost('ready', [
    { provider: 'claude', displayName: 'Claude', description: 'Claude Code', models: [] },
    { provider: 'happier', displayName: 'Happier', description: 'Happier over ACP', models: [] },
  ])
  const noAccounts = new PhoenixAgentHost(async () => host.client, async () => [])
  assert.equal((await noAccounts.status()).available, true)
  assert.deepEqual((await noAccounts.models()).models.map((model) => model.model), ['happier'])
})

test('Phoenix names the reason when the host has no agents or the accounts cannot be read', async () => {
  const empty = new PhoenixAgentHost(async () => fakeHost('ready', []).client, async () => [])
  assert.match((await empty.status()).reason ?? '', /has no agents to run/)
  const unread = new PhoenixAgentHost(async () => fakeHost().client, async () => { throw new Error('database is locked') })
  assert.match((await unread.status()).reason ?? '', /could not read your agent accounts: database is locked/)
})

test('an agent host that cannot be opened or never answers reports why', async () => {
  const refused = { status: async () => { throw new Error('socket closed') } }
  const failing = (status: number) => async () => { throw new PhoenixApiError(status, 'refused') }
  await assert.rejects(openPhoenixHost(refused, failing(404)), /does not run the agent service/)
  await assert.rejects(openPhoenixHost(refused, failing(403)), /sign in as an admin: refused/)
  await assert.rejects(openPhoenixHost(refused, failing(503)), /could not reach the agent service: refused/)
  await assert.rejects(openPhoenixHost(refused, async () => []), /passes WebSocket connections.*socket closed/)
  await assert.rejects(openPhoenixHost({ status: () => new Promise(() => undefined) }, async () => [], 20), /did not answer within 0\.02 seconds/)
})

test('a server that refuses the socket and answers nothing else is not waited for longer than a slow one', async () => {
  const refused = { status: async () => { throw new Error('socket closed') } }
  const opened = openPhoenixHost(refused, () => new Promise(() => undefined), 20).then(() => 'available', (reason: Error) => reason.message)
  const still = new Promise((resolve) => setTimeout(resolve, 500, 'still waiting'))
  assert.match(String(await Promise.race([opened, still])), /did not answer within 0\.02 seconds/)
})

test('the usage the host worked out feeds the context meter, once for the whole chat', async () => {
  const { phoenixContextWindow, phoenixTotalTokens } = await import('../../components/console/phoenix-event-timeline.tsx')
  // What the agent itself reported is on the turn, and is not read.
  const turn = (id: string) => ({ id, startedAt, state: 'complete', message: { text: 'go' }, usage: { inputTokens: 9, _meta: { context: { used: 9, size: 10 } } }, responseParts: [] })
  const chat = { resource: 'ahp-chat:/c1', turns: [turn('t1'), turn('t2')] }
  const view = projectAgentHostChat(chat, { usage: { input: 130, cached: 100, output: 5, context: { used: 42000, size: 200000 } } })
  assert.deepEqual(view.events.map((event) => event.method), ['thread/tokenUsage/updated'])
  assert.equal(phoenixTotalTokens(view.events), 42000)
  assert.equal(phoenixContextWindow(view.events), 200000)
  // All that the chat used is no measure of how full its context is.
  const unknown = projectAgentHostChat(chat, { usage: { input: 130, output: 5 } })
  assert.equal(phoenixTotalTokens(unknown.events), undefined)
  for (const summary of [undefined, {}, { usage: { limits: [{ window: 'PT5H', used_percent: 3 }] } }]) assert.deepEqual(projectAgentHostChat(chat, summary).events, [])
})

test('the notices of the session show where they came between the turns', () => {
  const turn = (id: string, ms: number) => ({ id, startedAt: new Date(Date.parse(startedAt) + ms).toISOString(), state: 'complete', message: { text: id }, responseParts: [{ kind: 'markdown', content: id }] })
  const notice = (level: 'info' | 'warning' | 'error', ms: number) => ({ id: level, level, text: `${level} text`, at: new Date(Date.parse(startedAt) + ms).toISOString() })
  const view = projectAgentHostChat({ resource: 'ahp-chat:/c1', turns: [turn('t1', 0), turn('t2', 60_000)] }, { notices: [notice('info', -5_000), { ...notice('warning', 5_000), turn: 't1' }, notice('error', 70_000)] })
  assert.deepEqual(view.events.map(({ method, params }) => [method, (params as { message?: string }).message]), [
    ['status/notification', 'info text'], ['item/agentMessage/delta', undefined], ['warning', 'warning text'], ['item/agentMessage/delta', undefined], ['error', 'error text'],
  ])
  assert.deepEqual(view.events.map((event) => event.sequence), [0, 1, 2, 3, 4])
})

test('a session the host fails to start reports its error and is released', async () => {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const host = fakeHost('failed')
  const phoenix = new PhoenixAgentHost(async () => host.client, async () => ['claude'])
  await assert.rejects(phoenix.start('claude'), /adapter exited/)
  assert.ok(host.unsubscribed.includes(host.sessionUri.current))
})

/**
 * Microsoft's real client over an in-memory socket, against a scripted host
 * that answers the handshake and subscriptions for one ready session. A test
 * that closes it and says nothing of tries passes none, since their timers
 * would keep the process running for a minute.
 */
async function scriptedHost(config?: () => Record<string, unknown>, turns: unknown[] = []) {
  const { AhpClient, InMemoryTransport } = await import('@microsoft/agent-host-protocol/client')
  const [near, far] = InMemoryTransport.pair()
  const session = 'ahp-session:/s1'
  const chat = 'ahp-chat:/s1'
  const subscribes: string[] = []
  const dispatched: Array<Record<string, unknown>> = []
  const created: Array<Record<string, unknown>> = []
  let seq = 0
  const snapshot = (uri: string) => uri.startsWith('ahp-session:')
    ? { resource: uri, fromSeq: seq, state: { provider: 'claude', title: '', status: 1, createdAt: startedAt, modifiedAt: startedAt, lifecycle: 'ready', chats: [], defaultChat: chat, ...config?.() } }
    : { resource: uri, fromSeq: seq, state: { resource: uri, title: '', status: 1, modifiedAt: startedAt, turns: [...turns] } }
  /** Channels that a subscribe does not find. */
  const refuse = new Set<string>()
  /** Channels that a subscribe does not find at first, and that then get no answer. */
  const stall = new Set<string>()
  const stalled = new Set<string>()
  void (async () => {
    for (let frame = await far.recv(); frame; frame = await far.recv()) {
      if (frame.kind !== 'text') continue
      const message = JSON.parse(frame.text)
      if (message.method === 'dispatchAction') { dispatched.push(message.params.action); continue }
      if (message.id === undefined) continue
      let result: unknown = null
      if (message.method === 'initialize') result = { protocolVersion: '1.1.0', serverSeq: seq, snapshots: [] }
      if (message.method === 'resolveSessionConfig') result = { schema: modeSchema(['ask', 'code']), values: { mode: 'ask' } }
      if (message.method === 'createSession') created.push(message.params)
      if (stalled.has(message.params.channel)) continue
      if (stall.has(message.params.channel)) stalled.add(message.params.channel)
      if (refuse.has(message.params.channel) || stall.has(message.params.channel)) {
        far.send(JSON.stringify({ jsonrpc: '2.0', id: message.id, error: { code: -32001, message: 'no such session' } }))
        continue
      }
      if (message.method === 'subscribe') {
        subscribes.push(message.params.channel)
        // Answer on a later tick, as a real socket does.
        await new Promise((resolve) => setTimeout(resolve, 5))
        result = { snapshot: snapshot(message.params.channel) }
      }
      far.send(JSON.stringify({ jsonrpc: '2.0', id: message.id, result }))
    }
  })()
  const action = (channel: string, value: Record<string, unknown>, rejectionReason?: string) => {
    seq += 1
    far.send(JSON.stringify({ jsonrpc: '2.0', method: 'action', params: { channel, serverSeq: seq, action: value, ...(rejectionReason ? { rejectionReason } : {}) } }))
  }
  const open = async () => {
    const client = new AhpClient(near)
    client.connect()
    return client as unknown as AgentHostClient
  }
  const notify = (method: string, params: Record<string, unknown>) => far.send(JSON.stringify({ jsonrpc: '2.0', method, params }))
  return { open, session, chat, refuse, stall, subscribes, dispatched, created, action, notify, close: () => far.close() }
}

const modeSchema = (choices: string[]) => ({ type: 'object', properties: { mode: { type: 'string', title: 'Mode', enum: choices, sessionMutable: true } } })

const settle = () => new Promise((resolve) => setTimeout(resolve, 30))

test('two reads of one session at once subscribe once and apply each action once', async () => {
  const host = await scriptedHost()
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await Promise.all([phoenix.read(host.session), phoenix.read(host.session)])
  host.action(host.chat, { type: 'chat/turnStarted', turnId: 't1', startedAt, message: { text: 'hi', origin: { kind: 'user' } } })
  host.action(host.chat, { type: 'chat/responsePart', turnId: 't1', part: { kind: 'markdown', id: 'm1', content: 'Hello' } })
  host.action(host.chat, { type: 'chat/delta', turnId: 't1', partId: 'm1', content: ' world' })
  host.action(host.chat, { type: 'chat/turnComplete', turnId: 't1', duration: 1 })
  await settle()
  const read = await phoenix.read(host.session)
  assert.deepEqual(read.messages.map((message) => message.text), ['hi', 'Hello world'])
  assert.deepEqual(host.subscribes.filter((uri) => uri === host.chat), [host.chat])
})

/** Opens each scripted host in turn; a missing one refuses. */
const oneByOne = (hosts: Array<Awaited<ReturnType<typeof scriptedHost>> | undefined>) => {
  const opener = { opened: 0, open: async () => { const next = hosts[opener.opened++]; if (!next) throw new Error('refused'); return next.open() } }
  return opener
}

test('a send whose connection drops ends on the next one, by what the host then has of it', async (t) => {
  const turn = (id: unknown) => ({ id, startedAt, duration: 1, state: 'complete', message: { text: 'hi', origin: { kind: 'user' } }, responseParts: [{ kind: 'markdown', id: 'm', content: 'Hello' }] })
  const outcome = async (has: boolean) => {
    const first = await scriptedHost()
    const turns: unknown[] = []
    const second = await scriptedHost(undefined, turns)
    const opener = oneByOne([first, undefined, second])
    const phoenix = new PhoenixAgentHost(opener.open, async () => ['claude'], [5, 5, 5])
    const sending = phoenix.send(first.session, 'hi').then((session) => session.messages.map((message) => message.text), (reason: Error) => reason.message)
    await t.waitFor(() => assert.equal(first.dispatched.length, 1))
    if (has) turns.push(turn(first.dispatched[0].turnId))
    first.close()
    const result = await sending
    assert.deepEqual([opener.opened, second.dispatched.length], [3, 0], 'the message is not sent again')
    await phoenix.shutdown()
    return result
  }
  assert.deepEqual(await outcome(true), ['hi', 'Hello'])
  assert.match(String(await outcome(false)), /does not find this message in the chat/)
})

test('a dropped connection is tried again a set number of times, and not at all for a chat that was let go', async () => {
  const host = await scriptedHost()
  const opener = oneByOne([host])
  const phoenix = new PhoenixAgentHost(opener.open, async () => ['claude'], [5, 5, 5])
  await phoenix.read(host.session)
  host.close()
  await new Promise((resolve) => setTimeout(resolve, 200))
  assert.equal(opener.opened, 4)
  await assert.rejects(phoenix.read(host.session, true), /lost its connection/)
  assert.equal(opener.opened, 4, 'reading a followed chat opens nothing')

  for (const leave of ['release', 'close'] as const) {
    const other = await scriptedHost()
    const left = oneByOne([other])
    const second = new PhoenixAgentHost(left.open, async () => ['claude'], [5, 5, 5])
    await second.read(other.session)
    await second[leave](other.session)
    assert.equal(second.watched(other.session), undefined, leave)
    other.close()
    await new Promise((resolve) => setTimeout(resolve, 100))
    assert.equal(left.opened, 1, leave)
  }
})

test('a send ends once every try to open its dropped connection failed', async (t) => {
  const host = await scriptedHost()
  const opener = oneByOne([host])
  const phoenix = new PhoenixAgentHost(opener.open, async () => ['claude'], [5, 5])
  const sending = assert.rejects(phoenix.send(host.session, 'hi'), { message: AGENT_HOST_LOST })
  await t.waitFor(() => assert.equal(host.dispatched.length, 1))
  host.close()
  await sending
  assert.deepEqual([opener.opened, host.dispatched.length], [3, 1], 'the message is not sent again')
  await phoenix.shutdown()
})

test('a send whose chat was let go while the connection was down waits until the chat is read again', async (t) => {
  const first = await scriptedHost()
  const turns: unknown[] = []
  const second = await scriptedHost(undefined, turns)
  const phoenix = new PhoenixAgentHost(oneByOne([first, second]).open, async () => ['claude'], [])
  let ended = false
  const sending = phoenix.send(first.session, 'hi').finally(() => { ended = true })
  await t.waitFor(() => assert.equal(first.dispatched.length, 1))
  first.close()
  await phoenix.release(first.session)
  await phoenix.status()
  await settle()
  assert.deepEqual([second.subscribes, ended], [[], false])
  turns.push({ id: first.dispatched[0].turnId, startedAt, duration: 1, state: 'complete', message: { text: 'hi', origin: { kind: 'user' } }, responseParts: [] })
  await phoenix.read(second.session)
  assert.deepEqual((await sending).messages.map((message) => message.text), ['hi'])
  await phoenix.shutdown()
})

test('a connection that held for 20 seconds gets all tries again when it drops', async (t) => {
  let now = Date.now()
  t.mock.method(Date, 'now', () => now)
  const after = async (held: number) => {
    const hosts = await Promise.all([1, 2, 3, 4].map(() => scriptedHost()))
    const opener = oneByOne(hosts)
    const phoenix = new PhoenixAgentHost(opener.open, async () => ['claude'], [5])
    await phoenix.read(hosts[0].session)
    for (const [index, host] of hosts.slice(0, 3).entries()) {
      now += held
      host.close()
      if (index === 0 || held === 20_000) {
        await t.waitFor(() => {
          assert.equal(opener.opened, index + 2)
          assert.ok(phoenix.watched(host.session))
        })
      } else {
        await settle()
      }
    }
    await phoenix.shutdown()
    return opener.opened
  }
  assert.equal(await after(20_000), 4)
  assert.equal(await after(19_999), 2, 'one that drops sooner goes on with the same tries')
})

test('a send that waits for its connection ends when Phoenix lets the host go', async (t) => {
  const host = await scriptedHost()
  const opener = oneByOne([host])
  const phoenix = new PhoenixAgentHost(opener.open, async () => ['claude'], [20, 20])
  const sending = assert.rejects(phoenix.send(host.session, 'hi'), /connection closed/)
  await t.waitFor(() => assert.equal(host.dispatched.length, 1))
  host.close()
  await new Promise((resolve) => setTimeout(resolve, 5))
  await phoenix.shutdown()
  await sending
  await new Promise((resolve) => setTimeout(resolve, 100))
  assert.equal(opener.opened, 1)
})

test('a send ends when Phoenix lets the host go while the chat is read again', async (t) => {
  const first = await scriptedHost()
  const second = await scriptedHost()
  second.stall.add(second.chat)
  const phoenix = new PhoenixAgentHost(oneByOne([first, second]).open, async () => ['claude'], [5])
  const sending = phoenix.send(first.session, 'hi').then(() => 'sent', (reason: Error) => reason.message)
  await t.waitFor(() => assert.equal(first.dispatched.length, 1))
  first.close()
  await settle()
  await phoenix.shutdown()
  assert.equal(await Promise.race([sending, settle().then(() => 'still waiting')]), 'Phoenix closed its agent service connection')
})

test('a chat that is gone after a drop ends the send with the reason of the host', async (t) => {
  const first = await scriptedHost()
  const second = await scriptedHost()
  second.refuse.add(second.session)
  const phoenix = new PhoenixAgentHost(oneByOne([first, second]).open, async () => ['claude'], [5])
  const sending = assert.rejects(phoenix.send(first.session, 'hi'), /no such session/)
  await t.waitFor(() => assert.equal(first.dispatched.length, 1))
  first.close()
  await sending
  await phoenix.shutdown()
})

test('after the socket is replaced, the session is subscribed again on the new one and its actions apply', async () => {
  const first = await scriptedHost()
  const second = await scriptedHost()
  const hosts = [first, second]
  const phoenix = new PhoenixAgentHost(async () => (hosts.shift() ?? second).open(), async () => ['claude'], [])
  await phoenix.read(first.session)
  first.close()
  await settle()
  await phoenix.read(second.session)
  assert.ok(second.subscribes.includes(second.chat), `${second.subscribes}`)
  second.action(second.chat, { type: 'chat/turnStarted', turnId: 't1', startedAt, message: { text: 'hi', origin: { kind: 'user' } } })
  second.action(second.chat, { type: 'chat/turnComplete', turnId: 't1', duration: 1 })
  await settle()
  const read = await phoenix.read(second.session)
  assert.deepEqual(read.messages.map((message) => message.text), ['hi'])
})

test('a new chat is offered what its agent lists, and starts with the picks', async () => {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const host = await scriptedHost(() => ({ config: { schema: modeSchema(['ask', 'code']), values: { mode: 'ask' } }, _meta: { refusedConfig: { mode: 'not for this account' } } }))
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  assert.deepEqual(await phoenix.offered('claude'), [{ id: 'mode', title: 'Mode', choices: [{ value: 'ask', label: 'ask' }, { value: 'code', label: 'code' }], value: 'ask' }])
  const started = await phoenix.start('claude', undefined, undefined, { mode: 'code' })
  assert.equal(phoenix.settings(started.session_id)?.error, 'Mode was not changed: not for this account')
  assert.equal(host.created[0].provider, 'claude')
  assert.deepEqual(host.created[0].config, { mode: 'code' })
  host.close()
})

test('an answer the agent host refuses says why and leaves the question open', async () => {
  const host = await scriptedHost()
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  host.action(host.chat, { type: 'chat/turnStarted', turnId: 't1', startedAt, message: { text: 'hi', origin: { kind: 'user' } } })
  host.action(host.chat, { type: 'chat/inputRequested', request: { id: 'q1', questions: [{ id: 'c', message: 'Which color?', kind: 'text' }] } })
  await settle()
  const answer = { type: 'chat/inputCompleted', requestId: 'q1', response: 'accept' }
  const refused = assert.rejects(phoenix.answerInput(host.session, 'q1', 'accept'), { message: 'The question c needs an answer.' })
  await settle()
  assert.deepEqual(host.dispatched, [answer])
  host.action(host.chat, answer, 'The question c needs an answer.')
  await refused
  assert.deepEqual((await phoenix.read(host.session)).inputs?.map((request) => request.requestId), ['q1'])
  const taken = phoenix.answerInput(host.session, 'q1', 'accept')
  await settle()
  host.action(host.chat, answer)
  await taken
  assert.deepEqual((await phoenix.read(host.session)).inputs, [])
  host.close()
})

test('removing a session while the agent starts ends the wait on the live socket', { timeout: 5000 }, async () => {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work' } })
  const host = await scriptedHost(() => ({ lifecycle: 'creating' }))
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  const stop = phoenix.onChange(() => {
    const session = host.created[0]?.channel
    if (typeof session === 'string' && phoenix.titleOf(session) !== undefined) {
      stop()
      host.notify('root/sessionRemoved', { channel: 'ahp-root://', session })
    }
  })
  await assert.rejects(phoenix.start('claude'), { message: 'This chat was closed somewhere else' })
  host.close()
})

test('a chat closed by another client ends the turn and the answer that wait on it', async () => {
  const host = await scriptedHost()
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  const turn = assert.rejects(phoenix.send(host.session, 'hi'), { message: 'This chat was closed somewhere else' })
  host.action(host.chat, { type: 'chat/turnStarted', turnId: 't1', startedAt, message: { text: 'hi', origin: { kind: 'user' } } })
  host.action(host.chat, { type: 'chat/inputRequested', request: { id: 'q1', questions: [{ id: 'c', message: 'Which color?', kind: 'text' }] } })
  await settle()
  const answer = assert.rejects(phoenix.answerInput(host.session, 'q1', 'accept'), { message: 'This chat was closed somewhere else' })
  await settle()
  host.notify('root/sessionRemoved', { channel: 'ahp-root://', session: host.session })
  await Promise.all([turn, answer])
  host.close()
})

test('a remotely removed session rejects chat and settings changes before dispatch', async () => {
  const host = await scriptedHost()
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  host.notify('root/sessionRemoved', { channel: 'ahp-root://', session: host.session })
  await settle()
  const outcomes = await Promise.allSettled([
    phoenix.send(host.session, 'new'),
    phoenix.steer(host.session, 'more'),
    phoenix.interrupt(host.session),
    phoenix.configure(host.session, 'mode', 'code'),
    phoenix.answerInput(host.session, 'q', 'decline'),
  ])
  assert.deepEqual(host.dispatched, [])
  for (const outcome of outcomes) {
    assert.equal(outcome.status, 'rejected')
    assert.equal(outcome.reason.message, 'This chat was closed somewhere else')
  }
  host.close()
})

test('a watched chat reads as the same object until it changes, and as nothing once the connection is down', async () => {
  const host = await scriptedHost()
  const opener = oneByOne([host])
  const phoenix = new PhoenixAgentHost(opener.open, async () => ['claude'], [5])
  assert.equal(phoenix.watched(host.session), undefined, 'not read yet')
  const read = await phoenix.read(host.session)
  assert.equal(phoenix.watched(host.session), read)
  host.action(host.session, { type: 'session/titleChanged', title: 'New name' })
  await settle()
  assert.equal(phoenix.watched(host.session), read, 'another channel changed')
  host.action(host.chat, { type: 'chat/turnStarted', turnId: 't1', startedAt, message: { text: 'hi', origin: { kind: 'user' } } })
  host.action(host.chat, { type: 'chat/inputRequested', request: { id: 'q1', questions: [{ id: 'c', message: 'Which color?', kind: 'text' }] } })
  await settle()
  assert.equal(phoenix.watched(host.session)?.running, true)
  assert.equal(phoenix.watched(host.session)?.inputs?.length, 1)
  host.notify('root/sessionRemoved', { channel: 'ahp-root://', session: host.session })
  await settle()
  const closed = phoenix.watched(host.session)
  assert.equal(await phoenix.read(host.session, true), closed, 'a final read keeps the cancelled view')
  assert.deepEqual([closed?.running, closed?.inputs, closed?.messages.map((message) => message.text)], [false, [], ['hi']], 'a closed chat waits for nothing')
  assert.equal(host.subscribes.length, 2, 'no call to the host')
  host.close()
  await settle()
  assert.equal(phoenix.watched(host.session), undefined)
  assert.equal(opener.opened, 1, 'no reconnect for a removed session')
})

test('what a subagent waits for changes the watched chat but not its messages, and a subagent at work changes nothing', async () => {
  const host = await scriptedHost()
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  const read = await phoenix.read(host.session)
  const chat = 'ahp-chat:/worker'
  const summary = { resource: chat, title: 'cleanup', status: 8, modifiedAt: startedAt, interactivity: 'read-only' }
  host.action(host.session, { type: 'session/chatAdded', summary })
  await settle()
  assert.equal(phoenix.watched(host.session), read)
  const toolCall = { toolCallId: 'w1', toolName: 'shell', status: 'pending-confirmation', invocationMessage: 'ls', options: [{ id: 'yes', label: 'Allow', kind: 'approve' }] }
  host.action(host.session, { type: 'session/inputNeededSet', request: { kind: 'toolConfirmation', id: 'n1', chat, turnId: 'wt', toolCall } })
  await settle()
  const waiting = phoenix.watched(host.session)!
  assert.deepEqual(waiting.approvals?.map(({ title, asker }) => [title, asker]), [['ls', { chat, name: 'cleanup', subagent: true }]])
  assert.equal(waiting.messages, read.messages)
  assert.equal(phoenix.watched(host.session), waiting)
  const answers = [phoenix.confirm(host.session, waiting.approvals![0], waiting.approvals![0].options[0]), phoenix.confirm(host.session, waiting.approvals![0], waiting.approvals![0].options[0])]
  await settle()
  host.action(host.session, { type: 'session/inputNeededRemoved', id: 'n1' })
  // The host refuses the second of two answers, once the first one was taken.
  host.action(chat, host.dispatched[1], 'duplicate of the action accepted')
  await Promise.all(answers)
  assert.deepEqual(phoenix.watched(host.session)?.approvals, [])
  assert.deepEqual(host.subscribes, [host.session, host.chat])
  host.close()
})

test('an answer is done once its own chat has it, while another chat waits with the same ids', async () => {
  const host = await scriptedHost()
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  const toolCall = { toolCallId: 'c', toolName: 'shell', status: 'pending-confirmation', invocationMessage: 'ls', options: [{ id: 'yes', label: 'Allow', kind: 'approve' }] }
  for (const name of ['one', 'two']) {
    const chat = `ahp-chat:/${name}`
    host.action(host.session, { type: 'session/inputNeededSet', request: { kind: 'toolConfirmation', id: `${name} call`, chat, turnId: 't', toolCall } })
    host.action(host.session, { type: 'session/inputNeededSet', request: { kind: 'chatInput', id: `${name} question`, chat, request: { id: 'q', message: 'Go on?' } } })
  }
  await settle()
  const { approvals = [], inputs = [] } = phoenix.watched(host.session)!
  const answers = [phoenix.confirm(host.session, approvals[0], approvals[0].options[0]), phoenix.answerInput(host.session, 'q', 'accept', undefined, inputs[0].asker)]
  await settle()
  for (const id of ['one call', 'one question']) host.action(host.session, { type: 'session/inputNeededRemoved', id })
  const late = new Promise((resolve) => { setTimeout(() => resolve('it waits for the other chat'), 200) })
  assert.notEqual(await Promise.race([Promise.all(answers), late]), 'it waits for the other chat')
  assert.deepEqual([...phoenix.watched(host.session)!.approvals!, ...phoenix.watched(host.session)!.inputs!].map(({ asker }) => asker?.chat), ['ahp-chat:/two', 'ahp-chat:/two'])
  host.close()
})

test('usage and notices that the session alone tells of show without a change of the chat', async () => {
  const host = await scriptedHost(() => ({}))
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  const before = phoenix.watched(host.session)
  const labby = { notices: [{ id: 'n1', level: 'warning', text: 'The agent is signed out.', at: startedAt }] }
  host.action(host.session, { type: 'session/metaChanged', _meta: { labby } })
  await settle()
  const after = phoenix.watched(host.session)
  assert.notEqual(after, before)
  assert.deepEqual(after?.events?.map(({ method, params }) => [method, params]), [['warning', { message: 'The agent is signed out.' }]])
  // Another message of the agent's brings the same answer, so nothing is drawn again.
  host.action(host.session, { type: 'session/metaChanged', _meta: { labby: structuredClone(labby), acp: { method: 'session/status' } } })
  await settle()
  assert.equal(phoenix.watched(host.session), after)
  host.close()
})

test('a changed setting goes to the agent, and one it refuses goes back with the reason', async () => {
  const host = await scriptedHost(() => ({ config: { schema: modeSchema(['ask', 'code']), values: { mode: 'ask' } } }))
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  const before = phoenix.settings(host.session)
  assert.equal(before?.settings[0].value, 'ask')
  assert.equal(phoenix.settings(host.session), before)
  await phoenix.configure(host.session, 'mode', 'code')
  await settle()
  assert.deepEqual(host.dispatched[0], { type: 'session/configChanged', config: { mode: 'code' } })
  // The host shows the change at once and takes it back when the agent refuses it.
  host.action(host.session, { type: 'session/configChanged', config: { mode: 'code' } })
  await settle()
  assert.deepEqual([phoenix.settings(host.session)?.settings[0].value, phoenix.settings(host.session)?.error], ['code', undefined])
  host.action(host.session, { type: 'session/configChanged', config: { mode: 'ask' } })
  host.action(host.session, { type: 'session/metaChanged', _meta: { acp: { method: 'session/set_mode', configId: 'mode', error: { code: -32000, message: 'not now' } } } })
  await settle()
  assert.deepEqual([phoenix.settings(host.session)?.settings[0].value, phoenix.settings(host.session)?.error], ['ask', 'Mode was not changed: not now'])
  // The same change again, and this time it holds.
  await phoenix.configure(host.session, 'mode', 'code')
  host.action(host.session, { type: 'session/configChanged', config: { mode: 'code' } })
  await settle()
  assert.equal(phoenix.settings(host.session)?.error, undefined)
})

test('two quick changes keep the refusal of the first', async () => {
  const schema = { type: 'object', properties: { ...modeSchema(['ask', 'code']).properties, effort: { type: 'string', title: 'Effort', enum: ['low', 'high'], sessionMutable: true } } }
  const host = await scriptedHost(() => ({ config: { schema, values: { mode: 'ask', effort: 'low' } } }))
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  await phoenix.configure(host.session, 'mode', 'code')
  await phoenix.configure(host.session, 'effort', 'high')
  host.action(host.session, { type: 'session/configChanged', config: { mode: 'code' } })
  host.action(host.session, { type: 'session/configChanged', config: { effort: 'high' } })
  host.action(host.session, { type: 'session/configChanged', config: { mode: 'ask' } })
  host.action(host.session, { type: 'session/metaChanged', _meta: { acp: { configId: 'mode', error: { message: 'not now' } } } })
  await settle()
  assert.equal(phoenix.settings(host.session)?.error, 'Mode was not changed: not now')
  // The next change starts clean, and the old refusal does not come back with it.
  await phoenix.configure(host.session, 'effort', 'low')
  host.action(host.session, { type: 'session/configChanged', config: { effort: 'low' } })
  await settle()
  assert.equal(phoenix.settings(host.session)?.error, undefined)
})

test('choices that change during a chat are read again', async () => {
  let choices = ['ask', 'code']
  const host = await scriptedHost(() => ({ config: { schema: modeSchema(choices), values: { mode: 'ask' } } }))
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  await phoenix.read(host.session)
  choices = ['ask', 'code', 'plan']
  host.action(host.session, { type: 'session/metaChanged', _meta: { acpSession: { modes: 3 } } })
  await settle()
  assert.deepEqual(phoenix.settings(host.session)?.settings[0].choices.map((choice) => choice.value), choices)
  // Any other news from the agent asks for nothing.
  const reads = host.subscribes.length
  host.action(host.session, { type: 'session/metaChanged', _meta: { acpSession: { modes: 3 }, acp: { method: 'session/status' } } })
  await settle()
  assert.equal(host.subscribes.length, reads)
})

test('a connection that fails its handshake, or comes after Phoenix let the host go, is closed', async () => {
  const closed: string[] = []
  const client = (name: string, initialize: () => Promise<unknown>) => ({
    connectionState: { status: 'connected' },
    initialize,
    attachSubscription: () => (async function* () {})(),
    shutdown: async () => { closed.push(name) },
  }) as unknown as AgentHostClient
  const refused = new PhoenixAgentHost(async () => client('refused', async () => { throw new Error('no common protocol version') }), async () => [])
  await assert.rejects(refused.status(), /no common protocol version/)
  assert.deepEqual(closed, ['refused'])

  let answer!: () => void
  const late = new PhoenixAgentHost(async () => client('late', () => new Promise((resolve) => { answer = () => resolve({ protocolVersion: '1.1.0', serverSeq: 0, snapshots: [] }) })), async () => [])
  const opening = late.status()
  await new Promise((resolve) => setTimeout(resolve, 0))
  await late.shutdown()
  answer()
  await assert.rejects(opening, /closed its agent service connection/)
  assert.deepEqual(closed, ['refused', 'late'])
})

test('the list knows a chat that was added since, and what changed while the connection was down', async (t) => {
  const host = scriptedAgentHost()
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [5, 5])
  t.after(() => phoenix.shutdown())
  const when = (ready: () => boolean) => t.waitFor(() => assert.ok(ready(), String(ready)), { timeout: 5_000 })
  await phoenix.list()
  await phoenix.read('ahp-session:/s1')
  const added = 'ahp-session:/new'
  host.notify('root/sessionAdded', { channel: 'ahp-root://', summary: { resource: added, title: 'New', provider: 'claude', status: 8 } })
  host.notify('root/sessionSummaryChanged', { channel: 'ahp-root://', session: added, changes: { activity: 'Reading files' } })
  await when(() => phoenix.summaries().get(added)?.activity === 'Reading files')
  host.sessions = [{ ...host.sessions[0], project: { uri: 'file:///work/app', displayName: 'app' } }]
  host.drop()
  await when(() => phoenix.summaries().get('ahp-session:/s1')?.project === 'app')
})
