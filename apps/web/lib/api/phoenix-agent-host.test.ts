import test from 'node:test'
import assert from 'node:assert/strict'

import { PhoenixAgentHost, agentHostAttachments, type AgentHostClient } from './phoenix-agent-host.ts'
import { projectAgentHostChat, type AgentHostChat } from './phoenix-agent-host-projection.ts'

const startedAt = '2026-12-19T10:00:00.000Z'

test('a finished turn reads as the user message, its streamed answer and its tools in order', () => {
  const chat: AgentHostChat = {
    resource: 'ahp-chat:/c1',
    turns: [{
      id: 't1',
      startedAt,
      state: 'complete',
      message: { text: 'Which servers are offline?' },
      usage: { inputTokens: 120, outputTokens: 30 },
      responseParts: [
        { kind: 'markdown', id: 'm1', content: 'Checking. ' },
        { kind: 'toolCall', toolCall: { toolCallId: 'call-1', toolName: 'gateway', displayName: 'gateway', status: 'completed', toolInput: '{"action":"server.list"}' } },
        { kind: 'markdown', id: 'm2', content: 'None are offline.' },
      ],
    }],
  }
  const view = projectAgentHostChat(chat)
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

test('a running turn exposes its pending approval and question, and no final answer', () => {
  const view = projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [],
    activeTurn: {
      id: 't2',
      startedAt,
      message: { text: '', attachments: [{ label: 'notes.md' }] },
      usage: undefined,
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

test('a failed turn reports its error', () => {
  const view = projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [{ id: 't3', startedAt, state: 'error', message: { text: 'go' }, usage: undefined, responseParts: [{ kind: 'error', error: { message: 'adapter exited' } }] }],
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
function fakeHost(lifecycle: 'ready' | 'failed' = 'ready') {
  const unsubscribed: string[] = []
  const dispatched: Array<{ channel: string; action: Record<string, unknown> }> = []
  const requests: Array<{ method: string; params: Record<string, unknown> }> = []
  const sessionUri = { current: '' }
  const chatUri = 'ahp-chat:/default'
  const empty = (async function* () {})()
  const client = {
    connectionState: { status: 'connected' },
    initialize: async () => ({ protocolVersion: '1.1.0', serverSeq: 0, snapshots: [{ resource: 'ahp-root://', fromSeq: 0, state: { agents: [{ provider: 'claude', displayName: 'Claude', description: 'Claude Code', models: [] }] } }] }),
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
  assert.equal(status.service, 'agent-host')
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

  await phoenix.confirm(started.session_id, { turnId: 't', toolCallId: 'c', title: 'Run', options: [{ id: 'reject_once', label: 'Deny', kind: 'deny' }] }, 'reject_once')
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
    turns: [{ id: 't4', startedAt, state: 'complete', message: { text: 'go' }, usage: undefined, responseParts: [
      { kind: 'toolCall', toolCall: { toolCallId: 'call-3', toolName: 'shell', displayName: 'Run command', status: 'completed', success: false, error: { message: 'exit 1' } } },
    ] }],
  })
  const item = (view.events[0].params as { item: { status: string } }).item
  assert.equal(item.status, 'failed')
  assert.deepEqual(view.events[1], { method: 'error', params: { turnId: 't4', message: 'exit 1' }, received_at_ms: Date.parse(startedAt) + 2, sequence: 1 })
})

test('the agent host counts as available only for agents the caller has an account for', async () => {
  const host = fakeHost()
  const none = new PhoenixAgentHost(async () => host.client, async () => [])
  assert.equal((await none.status()).available, false)
  assert.deepEqual((await none.models()).models, [])
  const codexOnly = new PhoenixAgentHost(async () => host.client, async () => ['codex'])
  assert.equal((await codexOnly.status()).available, false)
})

test('the context report from the host feeds the context meter', async () => {
  const { phoenixContextWindow, phoenixTotalTokens } = await import('../../components/console/phoenix-event-timeline.tsx')
  const view = projectAgentHostChat({
    resource: 'ahp-chat:/c1',
    turns: [{ id: 't5', startedAt, state: 'complete', message: { text: 'go' }, usage: { _meta: { context: { used: 42000, size: 200000 } } }, responseParts: [] }],
  })
  assert.equal(phoenixTotalTokens(view.events), 42000)
  assert.equal(phoenixContextWindow(view.events), 200000)
})

test('a session the host fails to start reports its error and is released', async () => {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const host = fakeHost('failed')
  const phoenix = new PhoenixAgentHost(async () => host.client, async () => ['claude'])
  await assert.rejects(phoenix.start('claude'), /adapter exited/)
  assert.ok(host.unsubscribed.includes(host.sessionUri.current))
})
