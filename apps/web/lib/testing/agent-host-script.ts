// A scripted agent host behind Microsoft's own client, for tests that need the
// protocol: what it holds is plain data that a test changes and tells of.
import { AhpClient, InMemoryTransport } from '@microsoft/agent-host-protocol/client'
import type { AgentHostClient } from '../api/phoenix-agent-host.ts'

type Params = Record<string, unknown> & { channel?: string }
export type HostAction = Record<string, unknown>

/** What a request fails with. */
export class HostError extends Error {
  constructor(readonly code: number, message: string) {
    super(message)
  }
}

const at = '2026-12-19T10:00:00.000Z'

export function scriptedAgentHost() {
  const chatOf = (session: string) => session.replace('ahp-session:', 'ahp-chat:')
  let far: ReturnType<typeof InMemoryTransport.pair>[1] | undefined
  let seq = 0
  const host = {
    /** Every request and notification, as `method channel`. */
    log: [] as string[],
    dispatched: [] as Array<{ channel: string; action: HostAction }>,
    requests: [] as Array<{ method: string; params: Params }>,
    /** What `initialize` says besides the usual. */
    hello: {} as Record<string, unknown>,
    agents: [{ provider: 'claude', displayName: 'Claude', description: '', models: [] }] as object[],
    /** Session summaries, and what the state of a session or its first chat has besides the usual. */
    sessions: [{ resource: 'ahp-session:/s1', title: 'Shared chat', provider: 'claude', status: 1 }] as Array<Record<string, unknown> & { resource: string }>,
    state: {} as Record<string, Record<string, unknown>>,
    chat: {} as Record<string, Record<string, unknown>>,
    /** The state of each other channel, such as a changeset. One that is missing is not found. */
    channels: {} as Record<string, unknown>,
    /** Answers to requests. One that throws a `HostError` refuses. */
    answers: {} as Record<string, (params: Params) => unknown>,
    /** Channels whose `subscribe` is never answered. */
    mute: [] as string[],
    /** How long a client waits for an answer, in milliseconds. */
    patience: undefined as number | undefined,
    /** Whether a new connection is refused, or never answered. */
    away: false as boolean | 'silent',
    opened: 0,
    chatOf,
    open: async (): Promise<AgentHostClient> => {
      host.opened += 1
      if (host.away === 'silent') await new Promise(() => undefined)
      if (host.away) throw new Error('refused')
      const [near, end] = InMemoryTransport.pair()
      far = end
      void serve(end)
      const client = new AhpClient(near, { requestTimeoutMs: host.patience })
      client.connect()
      return client as unknown as AgentHostClient
    },
    /** The host applies actions of a channel, in one go. */
    tell: (channel: string, ...actions: HostAction[]) => {
      for (const action of actions) host.notify('action', { channel, serverSeq: ++seq, action })
    },
    /** The host takes the last action that was dispatched, or refuses it. */
    take: (rejectionReason?: string) => host.notify('action', { ...host.dispatched.at(-1), serverSeq: ++seq, ...(rejectionReason ? { rejectionReason } : {}) }),
    notify: (method: string, params: object) => { void far?.send(JSON.stringify({ jsonrpc: '2.0', method, params })) },
    drop: () => far?.close(),
    /** The channels that are subscribed to by now, oldest first. */
    watched: (prefix: string) => {
      const open: string[] = []
      for (const line of host.log) {
        const [method, channel] = line.split(' ')
        if (!channel.startsWith(prefix)) continue
        if (method === 'subscribe') open.push(channel)
        if (method === 'unsubscribe') open.splice(open.indexOf(channel), 1)
      }
      return open
    },
  }

  const snapshot = (uri: string) => {
    const state = uri.startsWith('ahp-session:')
      ? { provider: 'claude', title: '', status: 1, createdAt: at, modifiedAt: at, lifecycle: 'ready', chats: [], defaultChat: chatOf(uri), ...host.state[uri] }
      : uri.startsWith('ahp-chat:')
        ? { resource: uri, title: '', status: 1, modifiedAt: at, turns: [], ...host.chat[uri] }
        : host.channels[uri]
    if (!state) throw new HostError(-32008, `channel not found: ${uri}`)
    return { snapshot: { resource: uri, fromSeq: seq, state } }
  }
  const usual: typeof host.answers = {
    initialize: () => ({ protocolVersion: '1.1.0', serverSeq: seq, snapshots: [{ resource: 'ahp-root://', fromSeq: seq, state: { agents: host.agents } }], ...host.hello }),
    listSessions: () => ({ items: host.sessions }),
    resolveSessionConfig: () => ({ schema: { type: 'object', properties: {} }, values: {} }),
    subscribe: ({ channel }) => host.mute.includes(String(channel)) ? new Promise(() => undefined) : snapshot(String(channel)),
  }

  async function serve(end: NonNullable<typeof far>) {
    for (let frame = await end.recv(); frame; frame = await end.recv()) {
      if (frame.kind !== 'text') continue
      const { id, method, params } = JSON.parse(frame.text) as { id?: number; method: string; params: Params }
      host.log.push(`${method} ${params?.channel ?? ''}`)
      if (method === 'dispatchAction') host.dispatched.push(params as never)
      if (id === undefined) continue
      host.requests.push({ method, params })
      void answer(end, id, method, params)
    }
  }

  async function answer(end: NonNullable<typeof far>, id: number, method: string, params: Params) {
    let said: object
    try {
      said = { result: await (host.answers[method] ?? usual[method])?.(params) ?? null }
    } catch (error) {
      said = { error: { code: error instanceof HostError ? error.code : -32603, message: (error as Error).message } }
    }
    await end.send(JSON.stringify({ jsonrpc: '2.0', id, ...said }))
  }

  return host
}
export type ScriptedAgentHost = ReturnType<typeof scriptedAgentHost>

/** A changed file as Labby lists it. */
export function changesetFile(path: string, { folder = '/work/app', nonce = 'n1', before = true, after = true, size, diff = { added: 1, removed: 1 } }: { folder?: string; nonce?: string; before?: boolean; after?: boolean; size?: number; diff?: { added: number; removed: number } | null } = {}) {
  const uri = 'file://' + encodeURI(`${folder}/${path}`)
  return {
    id: uri,
    nonce,
    edit: {
      ...(before ? { before: { uri, content: { uri: `labby-changeset-blob:/${path}`, nonce: 'blob' } } } : {}),
      ...(after ? { after: { uri, content: { uri, sizeHint: size ?? 10, nonce } } } : {}),
      ...(diff ? { diff } : {}),
    },
  }
}

export const DISCARD = { id: 'revert', label: 'Discard changes', scopes: ['resource'], confirmation: 'Discard the uncommitted changes in this file? This cannot be undone, and a new file is deleted for good.', status: 'idle' }

/** Gives a session of `host` a changeset for `folder`, and returns its URI. */
export function addChangeset(host: ScriptedAgentHost, files: object[], { session = 'ahp-session:/s1', folder = '/work/app', id = 'c1', status = 'ready', error }: { session?: string; folder?: string; id?: string; status?: string; error?: string } = {}): string {
  const uri = `ahp-changeset:/${id}`
  const known = (host.state[session]?.changesets ?? []) as object[]
  host.state[session] = { ...host.state[session], changesets: [...known, { label: 'Uncommitted changes', uriTemplate: uri, description: folder, changeKind: 'uncommitted', capabilities: { review: {} } }] }
  host.channels[uri] = { status, files, operations: [DISCARD], ...(error ? { error: { errorType: 'x', message: error } } : {}) }
  return uri
}
