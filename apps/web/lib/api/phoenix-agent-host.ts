// Phoenix as an Agent Host Protocol client of Labby's agent host
// (`/v1/agent-host`). Microsoft's client does the protocol: the handshake,
// subscriptions, the reducers that apply each action and dispatch. This file
// only keeps one connection, mirrors the root, session and chat channels, and
// answers the calls Phoenix's panel makes.
import { listAgentSessionMoves, type AgentSessionMove } from './agent-moves-client.ts'
import { SUPPORTED_PROTOCOL_VERSIONS, chatReducer, type ActionEnvelope, type ChatAction, type ChatState, type ChangesetOperationTargetKind, type CompletionItemKind, type ContentEncoding, type SessionSummary, type Snapshot, type StateAction } from '@microsoft/agent-host-protocol'
import { AhpClient, AhpClientError, AhpStateMirror, RpcError, type SubscriptionEvent } from '@microsoft/agent-host-protocol/client'
import { WebSocketTransport } from '@microsoft/agent-host-protocol/ws'
import { performServiceAction } from './service-action-client.ts'
import { PhoenixApiError, type PhoenixAttachment, type PhoenixModel, type PhoenixSession, type PhoenixSessionList, type PhoenixSessionSummary, type PhoenixStatus, type PhoenixTurnControl } from './phoenix-client.ts'
import { agentSettings, changeableSettings, reasonText, type PhoenixSetting, type PhoenixSettingValue, type PhoenixSettings } from './phoenix-agent-settings.ts'
import { phoenixCompletions, type PhoenixCompletion } from './phoenix-completions.ts'
import type { PhoenixMention } from './phoenix-mentions.ts'
import { MOST_READ, PhoenixDiscardError, contentOf, type PhoenixContent, type PhoenixFolderChanges } from './phoenix-changes.ts'
import { projectAgentHostChat, projectAgentHostWaits, type AgentHostChat, type AgentHostSession, type AgentHostSummary, type PhoenixAnswers, type PhoenixAsker, type PhoenixChatView, type PhoenixApprovalOption, type PhoenixPendingApproval } from './phoenix-agent-host-projection.ts'

const ROOT = 'ahp-root://'
// SessionStatus is a bit set; this is its in-progress bit.
const IN_PROGRESS = 8
const CLOSED = 'This chat was closed somewhere else'
/** The operation of a changeset that puts one file back. */
export const DISCARD = 'revert'

/** What to say of the earlier messages that a chat restored after a restart does not show, if it has some. */
function unreadHistory(meta: Record<string, unknown> | undefined): string | undefined {
  if (meta?.historyUnread !== true) return undefined
  const told = meta.acp as { method?: unknown; error?: unknown } | undefined
  if (told?.method === 'session/load' && told.error) return `The earlier messages of this chat could not be read: ${reasonText(told.error)}`
  return 'This chat has earlier messages that are not shown.'
}
/** What a chat that is followed says once its connection stays down. */
export const AGENT_HOST_LOST = 'Phoenix lost its connection to the agent service and could not open it again, so this chat may be out of date. Close Phoenix and open it to try again.'

/** The local wait ends only when connected or when recovery has stopped. */
export function recoveryWaitResult(connected: boolean, opening: boolean, recovering: boolean): true | undefined {
  if (connected) return true
  if (!opening && !recovering) throw new Error(AGENT_HOST_LOST)
}
// How long each try to open a dropped connection waits, about a minute in all.
const RETRY_MS = [500, 1_000, 2_000, 4_000, 8_000, 15_000, 30_000]
// Longer than the host waits for a chat that guidance attaches (labby-agent-host READ_WAIT, 10 s) before it refuses it.
const STEER_ANSWER_MS = 15_000
/** What guidance says that the host has not answered: it may have arrived. */
export const STEER_UNANSWERED = 'The agent service has not answered, so your guidance may or may not have reached the agent. Check the chat before you send it again.'
// A connection that lasts this long ends a row of tries.
const STEADY_MS = 20_000

/** The connection ended by itself, so what was on its way may or may not have arrived. */
class Dropped extends Error {}

/** What the agent host connection needs from Microsoft's client; tests pass a stand-in. */
export type AgentHostClient = Pick<AhpClient, 'initialize' | 'attachSubscription' | 'subscribe' | 'unsubscribe' | 'dispatch' | 'request' | 'shutdown' | 'connectionState'>
export type AgentHostOpener = () => Promise<AgentHostClient>
/** Labby's own providers, which run under the caller's Labby accounts (labby-agent-host `ProviderKind::has_accounts`). */
const ACCOUNT_PROVIDERS = new Set(['claude', 'codex'])

/** The providers the caller has an agent host account for. */
export type AgentHostAccounts = () => Promise<string[]>

// The host advertises every agent it can run, with or without an account, so
// Phoenix asks which ones this caller can sign in to.
async function listAccountProviders(machine = ''): Promise<string[]> {
  const accounts = await performServiceAction<Array<{ provider?: string }>, PhoenixApiError>({
    action: 'agent_host.accounts.list',
    params: {},
    serviceLabel: 'Agent service',
    url: agentHostPath(machine),
    source: 'agent-host',
    createError: (message, status, code) => new PhoenixApiError(status, message, code),
  })
  return [...new Set((Array.isArray(accounts) ? accounts : []).map((account) => String(account.provider ?? '')).filter(Boolean))]
}

/** Of this Labby's agent host, or, with a name, of a linked machine's, which this Labby relays. */
function agentHostPath(machine: string): string {
  return machine ? `/v1/agent-host/peers/${encodeURIComponent(machine)}` : '/v1/agent-host'
}

function socketUrl(machine: string): string {
  const url = new URL(agentHostPath(machine), window.location.href)
  url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:'
  return url.toString()
}

export async function openBrowserClient(machine = ''): Promise<AgentHostClient> {
  const transport = await WebSocketTransport.connect(socketUrl(machine))
  const client = new AhpClient(transport)
  client.connect()
  return client
}

/** AHP's code for a request that names a state which is not the current one any more. */
const CONFLICT = -32011

/** The code of a refusal that the host itself sent. Nothing when the request had no answer. */
const refusalCode = (reason: unknown): number | undefined => {
  const code = (reason as { code?: unknown } | undefined)?.code
  return typeof code === 'number' ? code : undefined
}

/** What the host said, without the client's note that it was a call. */
const saidBy = (reason: unknown): string => (reason instanceof Error ? reason.message : String(reason)).replace(/^RPC error -?\d+: /, '')

/** Whether a request ended without a word from the host: too late, or with its connection. */
const isUnanswered = (reason: unknown): boolean => reason instanceof AhpClientError && !(reason instanceof RpcError)

/** `reason`, in plain words when it is only the client's. */
const plainly = (reason: unknown): unknown => isUnanswered(reason) ? new Error('The agent service did not answer, or the connection to it was lost.', { cause: reason }) : reason

/** A chat as the list shows it. */
function listed(summary: SessionSummary): PhoenixSessionSummary {
  const { resource, title, provider, status, activity, changes, project, workingDirectories, modifiedAt } = summary
  const running = Boolean(Number(status) & IN_PROGRESS)
  return {
    session_id: resource,
    title: title || 'Phoenix',
    preview: '',
    model: provider,
    message_count: 0,
    turn_status: running ? 'in_progress' : 'ready',
    ...(running && activity ? { activity } : {}),
    ...(changes?.files ? { changes: { files: changes.files, added: changes.additions ?? 0, removed: changes.deletions ?? 0 } } : {}),
    ...(project?.displayName ? { project: project.displayName } : {}),
    ...(workingDirectories?.length === 1 ? { workspace: String(workingDirectories[0]) } : {}),
    ...(modifiedAt ? { modifiedAt } : {}),
  }
}

function uuid(): string {
  return globalThis.crypto.randomUUID()
}

function decodeBase64Text(dataUrl: string): string {
  const encoded = dataUrl.split(',', 2)[1] ?? ''
  const bytes = Uint8Array.from(atob(encoded), (char) => char.charCodeAt(0))
  return new TextDecoder().decode(bytes)
}

/** What can go with a message: a file from this browser, or something of the host's that the message names. */
export type PhoenixSent = PhoenixAttachment | PhoenixMention

/** Phoenix attachments as AHP message attachments the host turns into ACP prompt blocks. */
export function agentHostAttachments(attachments: PhoenixSent[]) {
  return attachments.map((attachment) => {
    if (attachment.type === 'mention') return attachment.attachment
    if (attachment.type === 'text') {
      return { type: 'simple', label: attachment.name, modelRepresentation: `File ${attachment.name}:\n${decodeBase64Text(attachment.url)}` }
    }
    const [header = '', data = ''] = attachment.url.split(',', 2)
    const contentType = header.slice('data:'.length).split(';', 1)[0] || 'application/octet-stream'
    return { type: 'embeddedResource', label: attachment.name, data, contentType }
  })
}

/** Each machine has folders of its own. */
const folderKey = (machine: string) => 'labby.phoenix.agentHostFolder' + (machine && `:${machine}`)

/** The folder that agent sessions start in on a machine, as the operator set it in Phoenix settings. */
export function agentHostWorkingFolder(machine = ''): string {
  try {
    return globalThis.localStorage?.getItem(folderKey(machine))?.trim() ?? ''
  } catch {
    return ''
  }
}

export function setAgentHostWorkingFolder(folder: string, machine = ''): void {
  try {
    if (folder.trim()) globalThis.localStorage?.setItem(folderKey(machine), folder.trim())
    else globalThis.localStorage?.removeItem(folderKey(machine))
  } catch {
    // Storage can be unavailable; the folder then lasts for this page only.
  }
}

/** A host path as the file URI AHP takes; a URI is passed through. */
export function folderUri(folder: string): string {
  if (/^[a-z]+:\/\//i.test(folder)) return folder
  return 'file://' + encodeURI(folder.startsWith('/') ? folder : '/' + folder)
}

/** `/v1/agent-host` refuses WebSocket messages over 4 MiB. */
export const AGENT_HOST_MESSAGE_LIMIT = 4 << 20
// Room for the JSON-RPC envelope around the message.
const ENVELOPE_ALLOWANCE = 16 << 10

export function userMessage(text: string, attachments: PhoenixSent[]) {
  const items = agentHostAttachments(attachments)
  const message = { text, origin: { kind: 'user' }, ...(items.length ? { attachments: items } : {}) }
  const size = new TextEncoder().encode(JSON.stringify(message)).length
  if (size + ENVELOPE_ALLOWANCE > AGENT_HOST_MESSAGE_LIMIT) {
    throw new Error('This message and its attachments are over the limit of 4 MiB. Remove or shrink an attachment and send it again.')
  }
  return message
}

function cancelled(turn: { id: string; startedAt: string }) {
  return { type: 'chat/turnCancelled', turnId: turn.id, duration: Math.max(0, Date.now() - Date.parse(turn.startedAt)) } as unknown as ChatAction
}

/**
 * The agent failed a turn that the host keeps: the chat has a turn with the id
 * this client gave it, so its message is in `session` and was not lost.
 */
export class PhoenixTurnFailed extends Error {
  session: PhoenixSession

  constructor(message: string, session: PhoenixSession) {
    super(message)
    this.name = 'PhoenixTurnFailed'
    this.session = session
  }
}

export class PhoenixAgentHost {
  private client?: AgentHostClient
  private opening?: Promise<AgentHostClient>
  private mirror = new AhpStateMirror()
  private readonly chats = new Map<string, ChatState>()
  private readonly subscribed = new Set<string>()
  private readonly subscribing = new Map<string, Promise<void>>()
  /** The sessions that were read and not let go, which every new connection subscribes again. */
  private readonly watching = new Set<string>()
  /** Under way while a dropped connection is opened again without being asked. */
  private recovering?: Promise<void>
  /** Tries since a connection last held. */
  private tries = 0
  private openedAt = 0
  /** Bumped by every connect, so a replaced socket's late events are ignored. */
  private generation = 0
  /** Bumped by every shutdown, so a connection still being made then is closed as well. */
  private shutdowns = 0
  private readonly listeners = new Set<() => void>()
  private readonly rejected = new Map<string, string>()
  /** The sessions as they were last listed, with what the host said of them since. */
  private known = new Map<string, SessionSummary>()
  private knownViews: ReadonlyMap<string, PhoenixSessionSummary> = new Map()
  /** Guidance whose answer from the host is waited for, by its id. */
  private readonly steered = new Map<string, (rejectionReason?: string) => void>()
  /** The same by chat. The host tells a refusal there, so a chat is not let go before. */
  private readonly unanswered = new Map<string, Promise<unknown>>()
  private triggers = ['/']
  // Sessions another client closed, or closed the first chat of: nothing more is said on them.
  private readonly removed = new Set<string>()
  // Sessions the host no longer has. It says nothing to what is asked of them.
  private readonly gone = new Set<string>()
  private failure?: Error
  /** Per session: what this page last asked for, and why it did not take. */
  private readonly asked = new Map<string, Record<string, PhoenixSettingValue>>()
  private readonly settingErrors = new Map<string, string>()
  /** The sequence number each session's config was last read at. */
  private readonly configSeq = new Map<string, number>()
  private readonly settingViews = new Map<string, { config: unknown; view: PhoenixSettings }>()
  /** What each state of a chat reads as; the reducers never change a state in place. */
  private readonly views = new WeakMap<ChatState, { view: PhoenixChatView; summary?: string; others?: AgentHostSession; session: PhoenixSession }>()
  /** One entry for each place that shows the file changes of a session. */
  private readonly followers = new Set<{ sessionId: string }>()
  /** Why a changeset could not be subscribed to. */
  private readonly changeErrors = new Map<string, string>()
  private readonly changeViews = new Map<string, PhoenixFolderChanges[]>()
  /** Chats that were only answered, whose refusals this connection listens to. */
  private readonly answered = new Set<string>()

  private providers?: Promise<string[]>
  private accountsFailure?: Error

  /** `machine` is the linked one whose agent host this is. */
  constructor(private readonly open: AgentHostOpener = openBrowserClient, private readonly accounts: AgentHostAccounts = listAccountProviders, private readonly retries = RETRY_MS, private readonly machine = '') {}

  /**
   * The host's agents this caller can run, in the host's order: Claude and
   * Codex with one of the caller's accounts, and any other configured agent,
   * which brings its own login.
   */
  private async usableAgents() {
    this.providers ??= (this.machine ? this.providersThere() : this.accounts()).then(
      (providers) => { this.accountsFailure = undefined; return providers },
      (reason: unknown) => { this.accountsFailure = reason instanceof Error ? reason : new Error(String(reason)); return [] },
    )
    const providers = await this.providers
    return this.mirror.root.agents.filter((agent) => !ACCOUNT_PROVIDERS.has(agent.provider) || providers.includes(agent.provider))
  }

  /**
   * This Labby cannot list the accounts of every linked machine, so the agent
   * host there is asked: it offers an account for each agent that has one.
   */
  private async providersThere(): Promise<string[]> {
    const client = await this.connection()
    const providers = this.mirror.root.agents.map(({ provider }) => provider).filter((provider) => ACCOUNT_PROVIDERS.has(provider))
    const offers = await Promise.all(providers.map((provider) => client.request('resolveSessionConfig', { channel: ROOT, provider })))
    return providers.filter((_, index) => offers[index].schema.properties.account)
  }

  private noAgentReason(): Pick<PhoenixStatus, 'reason' | 'needsAccount'> {
    if (this.accountsFailure) return { reason: `Phoenix could not read your agent accounts: ${this.accountsFailure.message}` }
    if (this.machine && this.mirror.root.agents.length === 0) return { reason: `The agent service on ${this.machine} has no agents to run. Install claude-agent-acp or codex-acp there, then restart its Labby.` }
    if (this.machine) return { reason: `You have no Claude or Codex account on ${this.machine} yet. Add one for a device under Settings, Devices, and for a linked Labby in its own settings.` }
    if (this.mirror.root.agents.length === 0) return { reason: "This Labby's agent service has no agents to run. Install claude-agent-acp or codex-acp for the user that runs Labby, then restart Labby." }
    return { reason: "You have no Claude or Codex account on this Labby's agent service yet. Add one in Settings, Agent accounts, then reopen Phoenix.", needsAccount: true }
  }

  /** Notified after every applied snapshot or action. */
  onChange(listener: () => void): () => void {
    this.listeners.add(listener)
    return () => { this.listeners.delete(listener) }
  }

  private changed() {
    for (const listener of this.listeners) listener()
  }

  private async connection(): Promise<AgentHostClient> {
    if (this.client?.connectionState.status === 'connected') return this.client
    if (!this.opening) {
      const flight: Promise<AgentHostClient> = this.connect().finally(() => {
        // One that was let go ends late, when the next can be under way.
        if (this.opening !== flight) return
        this.opening = undefined
        this.syncChanges()
        this.changed()
      })
      this.opening = flight
    }
    return this.opening
  }

  /** Connected, with what is watched subscribed again. */
  private get connected(): boolean {
    return !this.opening && this.client?.connectionState.status === 'connected'
  }

  /** Opens a dropped connection again while a chat is watched. */
  private recover() {
    this.recovering ??= this.retry().finally(() => { this.recovering = undefined; this.changed() })
  }

  // Each try waits longer than the one before, and a row of them ends, also
  // when the host takes every connection and drops it again.
  private async retry(): Promise<void> {
    while (!this.connected && this.watching.size > 0) {
      if (this.tries >= this.retries.length) {
        this.tries = 0
        return
      }
      const wait = this.retries[this.tries++]
      await new Promise((resolve) => setTimeout(resolve, wait))
      if (this.watching.size > 0) await (this.opening ?? this.connection()).catch(() => undefined)
    }
  }

  // A dropped socket is replaced on the next call or by `recover`, and every
  // chat Phoenix watches is subscribed again; the fresh snapshots replace the old state.
  private async connect(): Promise<AgentHostClient> {
    const shutdowns = this.shutdowns
    const client = await this.open().catch((reason: unknown) => { throw this.unreachable(reason) })
    try {
      await this.startOn(client, () => {
        if (shutdowns !== this.shutdowns) throw new Error('Phoenix closed its agent service connection')
      })
    } catch (reason) {
      void client.shutdown().catch(() => undefined)
      throw isUnanswered(reason) ? this.unreachable(reason) : reason
    }
    return client
  }

  private unreachable(cause: unknown): Error {
    return new Error(`Phoenix could not connect to ${this.machine || 'the agent service'}. Check that ${this.machine ? 'it' : 'Labby'} runs and can be reached, then try again.`, { cause })
  }

  private async startOn(client: AgentHostClient, checkWanted: () => void): Promise<void> {
    checkWanted()
    this.generation += 1
    this.mirror = new AhpStateMirror()
    this.chats.clear()
    this.subscribed.clear()
    // Sequence numbers start over when the host does.
    this.configSeq.clear()
    // A subscribe still pending on the replaced socket must not stand in for this one's.
    this.subscribing.clear()
    this.answered.clear()
    this.failure = undefined
    this.removed.clear()
    this.gone.clear()
    this.changeErrors.clear()
    void this.pump(client, this.generation, client.attachSubscription(ROOT))
    const result = await client.initialize({ clientId: uuid(), protocolVersions: SUPPORTED_PROTOCOL_VERSIONS, initialSubscriptions: [ROOT] })
    checkWanted()
    for (const snapshot of result.snapshots ?? []) this.applySnapshot(snapshot)
    this.subscribed.add(ROOT)
    this.triggers = result.completionTriggerCharacters ?? ['/']
    this.client = client
    this.openedAt = Date.now()
    // A channel that fails here stays unsubscribed, so the next read of it subscribes again.
    for (const sessionId of [...this.watching]) {
      // Let go meanwhile. What is watched now is the business of the next connection.
      if (client !== this.client) break
      await this.restore(client, sessionId).catch(() => undefined)
    }
    checkWanted()
    // What the list says of each chat can have changed while nobody heard of it.
    if (this.known.size > 0) void this.list().catch(() => undefined)
  }

  private async restore(client: AgentHostClient, sessionId: string): Promise<void> {
    if (this.watching.has(sessionId)) await this.subscribeOnce(client, sessionId)
    const chat = this.mirror.getSession(sessionId)?.defaultChat
    if (chat && this.watching.has(sessionId)) await this.subscribeOnce(client, chat)
    // Let go meanwhile, when there was no subscription to end yet.
    if (!this.watching.has(sessionId)) await this.release(sessionId)
  }

  private applySnapshot(snapshot: Snapshot) {
    if (snapshot.resource.startsWith('ahp-chat:')) this.chats.set(snapshot.resource, snapshot.state as ChatState)
    else this.mirror.applySnapshot(snapshot)
    if (snapshot.resource.startsWith('ahp-session:')) this.syncChanges()
    this.changed()
  }

  private applyAction(envelope: ActionEnvelope) {
    const action = envelope.action as StateAction & { id?: string; turnId?: string; requestId?: string; toolCallId?: string; chat?: string }
    if (action.type === 'chat/pendingMessageSet' && action.id) this.steered.get(action.id)?.(envelope.rejectionReason)
    if (envelope.rejectionReason) {
      if (action.type === 'chat/turnStarted' && action.turnId) this.rejected.set(action.turnId, envelope.rejectionReason)
      if (action.type === 'chat/inputCompleted' && action.requestId) this.rejected.set(`${envelope.channel} ${action.requestId}`, envelope.rejectionReason)
      if ((action.type === 'chat/toolCallConfirmed' || action.type === 'chat/toolCallResultConfirmed') && action.toolCallId) this.rejected.set(`${envelope.channel} ${action.toolCallId}`, envelope.rejectionReason)
      if (action.type === 'session/configChanged') this.settingErrors.set(envelope.channel, envelope.rejectionReason)
      this.changed()
      return
    }
    if (envelope.channel.startsWith('ahp-chat:')) {
      const current = this.chats.get(envelope.channel)
      if (current) this.chats.set(envelope.channel, chatReducer(current, action as ChatAction))
    } else if (action.type === 'session/configChanged' && envelope.serverSeq <= (this.configSeq.get(envelope.channel) ?? -1)) {
      // The config read since then already has it.
      return
    } else if (action.type === 'session/chatRemoved' && action.chat === this.mirror.getSession(envelope.channel)?.defaultChat) {
      // Phoenix shows only this chat of the session, so for the panel the session ends with it.
      this.sessionClosed(envelope.channel)
      return
    } else {
      const before = this.mirror.getSession(envelope.channel)?._meta?.acpSession
      this.mirror.apply(envelope)
      if (action.type === 'session/configChanged' || action.type === 'session/metaChanged') this.noteSettings(envelope.channel, before)
      if (action.type === 'session/changesetsChanged') this.syncChanges()
    }
    this.changed()
  }

  /** Keeps why a setting this page changed went back, and reads the choices again when the agent lists others. */
  private noteSettings(sessionId: string, before: unknown) {
    const state = this.mirror.getSession(sessionId)
    const asked = this.asked.get(sessionId)
    const told = state?._meta?.acp as { configId?: unknown; error?: unknown } | undefined
    if (asked && state) {
      const changed = Object.keys(asked)
      if (changed.every((id) => state.config?.values[id] === asked[id])) {
        this.settingErrors.delete(sessionId)
      } else if (told?.error && changed.some((id) => id === told.configId && state.config?.values[id] !== asked[id])) {
        this.settingErrors.set(sessionId, this.refusal(sessionId, String(told.configId), told.error))
      }
    }
    const now = state?._meta?.acpSession
    if (now !== before && JSON.stringify(now) !== JSON.stringify(before)) void this.readConfig(sessionId).catch(() => undefined)
  }

  private refusal(sessionId: string, id: string, reason: unknown): string {
    const title = this.mirror.getSession(sessionId)?.config?.schema.properties[id]?.title || id
    return `${title} was not changed: ${reasonText(reason)}`
  }

  /**
   * Reads a watched session's config again. AHP has no action for a changed
   * schema, so new choices come only with a snapshot.
   */
  private async readConfig(sessionId: string): Promise<void> {
    const client = await this.connection()
    const generation = this.generation
    const { snapshot } = await client.request('subscribe', { channel: sessionId })
    const current = this.mirror.getSession(sessionId)
    if (!snapshot || !current || generation !== this.generation || !this.subscribed.has(sessionId)) return
    this.configSeq.set(sessionId, snapshot.fromSeq)
    this.mirror.applySnapshot({ ...snapshot, state: { ...current, config: (snapshot.state as typeof current).config } })
    this.changed()
  }

  /** What `provider` offers for a new session. */
  async offered(provider: string): Promise<PhoenixSetting[]> {
    const client = await this.connection()
    const { schema, values } = await client.request('resolveSessionConfig', { channel: ROOT, provider })
    return agentSettings(schema, values)
  }

  /** The agent a watched session runs. */
  agentOf(sessionId: string): string | undefined {
    return this.mirror.getSession(sessionId)?.provider
  }

  /** The name the host has for a watched session, empty when it has none. */
  titleOf(sessionId: string): string | undefined {
    return this.mirror.getSession(sessionId)?.title
  }

  /** What a watched session can change now. The same object until it differs. */
  settings(sessionId: string): PhoenixSettings | undefined {
    const config = this.mirror.getSession(sessionId)?.config
    const error = this.settingErrors.get(sessionId)
    const known = this.settingViews.get(sessionId)
    if (known && known.config === config && known.view.error === error) return known.view
    if (!config && !error) return undefined
    const view = { settings: config ? changeableSettings(config.schema, config.values) : [], ...(error ? { error } : {}) }
    this.settingViews.set(sessionId, { config, view })
    return view
  }

  /** Asks a running session's agent for another value; a refusal shows up in `settings`. */
  async configure(sessionId: string, id: string, value: PhoenixSettingValue): Promise<void> {
    await this.subscribe(sessionId)
    const client = await this.connection()
    if (this.gone.has(sessionId)) throw new Error(CLOSED)
    // Once a refusal is shown, only what is asked from here on counts.
    this.asked.set(sessionId, { ...(this.settingErrors.has(sessionId) ? {} : this.asked.get(sessionId)), [id]: value })
    this.settingErrors.delete(sessionId)
    client.dispatch(sessionId, { type: 'session/configChanged', config: { [id]: value } } as unknown as StateAction)
    this.changed()
  }

  private async pump(client: AgentHostClient, generation: number, events: AsyncIterable<SubscriptionEvent>) {
    let failure: unknown
    try {
      for await (const event of events) {
        if (generation !== this.generation) continue
        if (event.type === 'action') this.applyAction(event.params)
        else if (event.type === 'sessionRemoved') {
          this.gone.add(event.params.session)
          this.sessionClosed(event.params.session)
        } else if (event.type === 'sessionAdded') this.noteSummary(event.params.summary.resource, {}, event.params.summary)
        else if (event.type === 'sessionSummaryChanged') this.noteSummary(event.params.session, event.params.changes)
      }
    } catch (error) {
      failure = error
    }
    if (generation !== this.generation) return
    // A dropped socket ends its subscriptions without an error; an unsubscribe ends one too, on a live socket.
    if (failure === undefined && client.connectionState.status === 'connected') return
    this.failure = new Dropped(failure instanceof Error ? failure.message : 'The agent service connection closed')
    // One that never got through its handshake is the business of whoever opened it.
    if (client === this.client) {
      if (Date.now() - this.openedAt >= STEADY_MS) this.tries = 0
      this.recover()
    }
    this.changed()
  }

  private noteSummary(sessionId: string, changes: Partial<SessionSummary>, before = this.known.get(sessionId)) {
    if (!before) return
    const now = { ...before, ...changes, resource: sessionId }
    this.known.set(sessionId, now)
    this.knownViews = new Map(this.knownViews).set(sessionId, listed(now))
    this.changed()
  }

  /** The listed sessions as they are by now. The same object until one differs. */
  summaries(): ReadonlyMap<string, PhoenixSessionSummary> {
    return this.knownViews
  }

  // The host closes a session without an action that ends its turn.
  private sessionClosed(sessionId: string) {
    this.removed.add(sessionId)
    this.watching.delete(sessionId)
    const uri = this.mirror.getSession(sessionId)?.defaultChat
    const chat = uri ? this.chats.get(uri) : undefined
    if (uri && chat?.activeTurn) this.chats.set(uri, chatReducer(chat, cancelled(chat.activeTurn)))
    this.syncChanges()
    this.changed()
  }

  // Always through connection(): a dropped socket is replaced, and its
  // channels subscribed again, before a cached subscription is trusted.
  private async subscribe(uri: string) {
    await this.subscribeOnce(await this.connection(), uri)
  }

  private async subscribeOnce(client: AgentHostClient, uri: string) {
    if (this.subscribed.has(uri)) return
    // One subscribe per channel: a second reader of the channel would apply every action twice.
    let pending = this.subscribing.get(uri)
    if (!pending) {
      const flight: Promise<void> = this.subscribeOn(client, uri).finally(() => {
        if (this.subscribing.get(uri) === flight) this.subscribing.delete(uri)
      })
      this.subscribing.set(uri, (pending = flight))
    }
    await pending
  }

  private async subscribeOn(client: AgentHostClient, uri: string) {
    const generation = this.generation
    const { result, subscription } = await client.subscribe(uri).catch((reason: unknown) => { throw plainly(reason) })
    // Answered on a socket replaced meanwhile: the new one subscribes for itself.
    if (generation !== this.generation) return
    this.subscribed.add(uri)
    if (result.snapshot) this.applySnapshot(result.snapshot)
    void this.pump(client, generation, subscription)
  }

  /** Resolves once `ready` holds, or rejects when the connection drops. */
  private waitFor<T>(ready: () => T | undefined): Promise<T> {
    return this.until(() => {
      if (this.failure) throw this.failure
      return ready()
    })
  }

  /** Resolves once `ready` holds, over any number of connections. */
  private until<T>(ready: () => T | undefined): Promise<T> {
    return new Promise((resolve, reject) => {
      const check = () => {
        try {
          const value = ready()
          if (value !== undefined) { stop(); resolve(value) }
        } catch (error) {
          stop()
          reject(error)
        }
      }
      const stop = this.onChange(check)
      check()
    })
  }

  private checkOpen(sessionId: string) {
    if (this.removed.has(sessionId)) throw new Error(CLOSED)
  }

  private async chatOf(sessionId: string): Promise<string> {
    await this.subscribe(sessionId)
    const chat = await this.waitFor(() => {
      const state = this.mirror.getSession(sessionId)
      // A session keeps its other chats when its first one is closed, and Phoenix opens only that one.
      if (state && !state.defaultChat && String(state.lifecycle) === 'ready') throw new Error(CLOSED)
      return state?.defaultChat
    })
    await this.subscribe(chat)
    // A final read can still show the cancelled turn after removal.
    if (!this.removed.has(sessionId)) this.watching.add(sessionId)
    return chat
  }

  private view(chatUri: string, summary?: AgentHostSummary) {
    return projectAgentHostChat(this.chats.get(chatUri) as AgentHostChat | undefined, summary)
  }

  private session(sessionId: string, chatUri: string): PhoenixSession {
    const chat = this.chats.get(chatUri)
    const state = this.mirror.getSession(sessionId)
    // The session lists what every chat of it waits for, so the others need no subscription. A closed one waits for nothing.
    const others = !this.removed.has(sessionId) && state?.inputNeeded?.some((request) => request.chat !== chatUri) ? state as unknown as AgentHostSession : undefined
    const unread = unreadHistory(state?._meta)
    // The chat's own word on it counts, since the session can have others that work.
    const activity = chat?.activeTurn ? chat.activity ?? state?.activity : undefined
    const summary = state?._meta?.labby as AgentHostSummary | undefined
    // The session's `_meta` is a new object at each message of the agent's that changes nothing here.
    const summed = summary && JSON.stringify(summary)
    const seen = chat && this.views.get(chat)
    const known = seen?.summary === summed ? seen : undefined
    if (known && known.others?.inputNeeded === others?.inputNeeded && known.others?.chats === others?.chats && known.session.unread === unread && known.session.activity === activity) return known.session
    const view = known?.view ?? this.view(chatUri, summary)
    const provider = state?.provider
    const { approvals, inputs } = others ? projectAgentHostWaits(others, view) : view
    const session: PhoenixSession = { session_id: sessionId, status: 'ready', ...(provider ? { provider } : {}), messages: view.messages, events: view.events, approvals, inputs, running: view.running, ...(unread ? { unread } : {}), ...(activity ? { activity } : {}) }
    if (chat) this.views.set(chat, { view, summary: summed, others, session })
    return session
  }

  /**
   * What a session that was read holds now, without a call to the host: the
   * same object until its chat, or what a subagent waits for, changes, and
   * nothing while the connection is down.
   */
  watched(sessionId: string): PhoenixSession | undefined {
    const chat = this.mirror.getSession(sessionId)?.defaultChat
    if (!chat || !this.chats.has(chat) || this.failure || this.client?.connectionState.status !== 'connected') return undefined
    return this.session(sessionId, chat)
  }

  async status(): Promise<PhoenixStatus> {
    await this.connection()
    // Accounts can change between openings, so availability reads them again.
    this.providers = undefined
    const agents = await this.usableAgents()
    return {
      available: agents.length > 0,
      ...(agents.length ? {} : this.noAgentReason()),
      capabilities: {
        session_lifecycle: ['start', 'read', 'list', 'rename', 'close'],
        turn_lifecycle: ['send', 'interrupt', 'steer'],
        preserved_events: [],
        inputs: ['text', 'image', 'audio'],
        unsupported: [],
      },
    }
  }

  /** The host's agents (Claude, Codex) in the model picker's shape. */
  async models(): Promise<{ models: PhoenixModel[] }> {
    await this.connection()
    const agents = await this.usableAgents()
    return {
      models: agents.map((agent, index) => ({
        id: agent.provider,
        model: agent.provider,
        displayName: agent.displayName,
        description: agent.description ?? '',
        isDefault: index === 0,
        inputModalities: ['text', 'image', 'audio'],
      })),
    }
  }

  async historySearchInfo(): Promise<HistorySearchInfo> {
    const client = await this.connection()
    const request = client.request as unknown as (method: string, params: object) => Promise<HistorySearchInfo>
    return request.call(client, '_labby/historySearchInfo', { channel: ROOT })
  }

  async historySearch(workspace: string, query: string, consentEndpoint: string | null, offset: number): Promise<HistorySearchResult> {
    const client = await this.connection()
    const request = client.request as unknown as (method: string, params: object) => Promise<HistorySearchResult>
    return request.call(client, '_labby/historySearch', { channel: ROOT, workspace: folderUri(workspace), query, ...(consentEndpoint === null ? { localOnly: true } : { consentEndpoint }), offset })
  }

  async list(): Promise<PhoenixSessionList> {
    const client = await this.connection()
    const known = new Map<string, SessionSummary>()
    let cursor: string | undefined
    do {
      const page = await client.request('listSessions', { channel: ROOT, limit: 100, cursor })
      for (const item of page.items) known.set(item.resource, item)
      cursor = page.nextCursor
    } while (cursor)
    this.known = known
    this.knownViews = new Map([...known].map(([id, summary]) => [id, listed(summary)]))
    this.changed()
    return { sessions: [...this.knownViews.values()] }
  }

  /** `model` is the agent to start, as `models` lists it, and `config` its settings. */
  async start(model?: string, _effort?: string, _signal?: AbortSignal, config: Record<string, PhoenixSettingValue> = {}): Promise<PhoenixSession> {
    const folder = agentHostWorkingFolder(this.machine)
    if (!folder) throw new Error(`Choose a working folder on ${this.machine || 'the computer that runs Labby'} in Phoenix settings, then send again.`)
    const client = await this.connection()
    const sessionId = `ahp-session:/${uuid()}`
    await client.request('createSession', { channel: sessionId, workingDirectories: [folderUri(folder)], ...(model ? { provider: model } : {}), ...(Object.keys(config).length ? { config } : {}) })
    try {
      await this.subscribe(sessionId)
      await this.waitFor(() => {
        this.checkOpen(sessionId)
        const state = this.mirror.getSession(sessionId)
        if (String(state?.lifecycle) === 'failed') throw new Error(state?.creationError?.message ?? 'The agent service could not start the session')
        return String(state?.lifecycle) === 'ready' ? true : undefined
      })
      // The settings came after the first snapshot. Without them the chat still works.
      await this.readConfig(sessionId).catch(() => undefined)
      const refused = Object.entries(this.mirror.getSession(sessionId)?._meta?.refusedConfig ?? {})
      if (refused.length) this.settingErrors.set(sessionId, refused.map(([id, why]) => this.refusal(sessionId, id, why)).join(' '))
      const chat = await this.chatOf(sessionId)
      return this.session(sessionId, chat)
    } catch (reason) {
      await this.release(sessionId)
      throw reason
    }
  }

  /**
   * With `following`, a dropped connection is waited for and not opened from
   * here, so that a chat that is read over and over adds no tries. Rejects with
   * `AGENT_HOST_LOST` once the tries ended.
   */
  async read(sessionId: string, following = false): Promise<PhoenixSession> {
    if (following) {
      await this.until(() => {
        return recoveryWaitResult(this.connected, Boolean(this.opening), Boolean(this.recovering))
      })
    }
    return this.session(sessionId, await this.chatOf(sessionId))
  }

  /**
   * Starts a turn and resolves when it ends. The host goes on with a turn whose
   * connection drops, so the wait goes on too, over the next connection, and
   * ends when retries run out unless the caller can wait for the chat to reopen.
   */
  async send(sessionId: string, input: string, attachments: PhoenixSent[] = [], waitForReopen = false): Promise<PhoenixSession> {
    const chat = await this.chatOf(sessionId)
    const client = await this.connection()
    this.checkOpen(sessionId)
    const turnId = uuid()
    const { generation, shutdowns } = this
    client.dispatch(chat, { type: 'chat/turnStarted', turnId, startedAt: new Date().toISOString(), message: userMessage(input, attachments) } as unknown as StateAction)
    const ended = () => {
      if (shutdowns !== this.shutdowns) throw new Error('Phoenix closed its agent service connection')
      const reason = this.rejected.get(turnId)
      if (reason) { this.rejected.delete(turnId); throw new Error(`The agent service refused the turn: ${reason}`) }
      this.checkOpen(sessionId)
      // Steering completes the turn and starts a successor that carries on,
      // so the send ends only once no turn is running.
      const state = this.chats.get(chat)
      const known = state?.turns.some((turn) => turn.id === turnId)
      // A restarted host gives a turn it had another id, so this does not say that it never came.
      if (state && !known && state.activeTurn?.id !== turnId && generation !== this.generation) throw new Error('The connection dropped, and Phoenix does not find this message in the chat. Check the chat for it before you send it again.')
      return known && !state?.activeTurn ? true : undefined
    }
    for (let done = false; !done;) {
      try {
        done = await this.waitFor(ended)
      } catch (reason) {
        if (!(reason instanceof Dropped)) throw reason
        await this.until(() => {
          if (shutdowns !== this.shutdowns) throw reason
          // A released chat also has to wait for a read, since it gets no automatic retries.
          if (waitForReopen || !this.watching.has(sessionId)) return this.connected || undefined
          return recoveryWaitResult(this.connected, Boolean(this.opening), Boolean(this.recovering))
        })
        // A chat that was let go meanwhile is not subscribed again from here.
        if (this.watching.has(sessionId)) await this.chatOf(sessionId).catch((unread: unknown) => { if (this.connected) throw unread })
      }
    }
    const { error } = this.view(chat)
    const session = this.session(sessionId, chat)
    if (error) throw new PhoenixTurnFailed(error, session)
    return session
  }

  async steer(sessionId: string, input: string, attachments: PhoenixSent[] = []): Promise<PhoenixTurnControl> {
    const chat = await this.chatOf(sessionId)
    const client = await this.connection()
    this.checkOpen(sessionId)
    const id = uuid()
    // The host refuses a chat that is gone or not the caller's, and says so only in its answer.
    const answered = attachments.some(({ type }) => type === 'mention')
      ? new Promise<{ refused?: string } | undefined>((resolve) => {
        const timer = setTimeout(resolve, STEER_ANSWER_MS)
        this.steered.set(id, (refused) => { clearTimeout(timer); resolve({ refused }) })
      }).finally(() => this.steered.delete(id))
      : undefined
    if (answered) {
      const flight: Promise<unknown> = Promise.all([this.unanswered.get(chat), answered]).finally(() => { if (this.unanswered.get(chat) === flight) this.unanswered.delete(chat) })
      this.unanswered.set(chat, flight)
    }
    client.dispatch(chat, { type: 'chat/pendingMessageSet', kind: 'steering', id, message: userMessage(input, attachments) } as unknown as StateAction)
    if (answered) {
      const answer = await answered
      if (!answer) throw new Error(STEER_UNANSWERED)
      if (answer.refused) throw new Error(`The agent service refused this message: ${answer.refused}`)
    }
    return { session_id: sessionId, status: 'steered' }
  }

  async interrupt(sessionId: string): Promise<PhoenixTurnControl> {
    const chat = await this.chatOf(sessionId)
    const client = await this.connection()
    this.checkOpen(sessionId)
    const active = this.chats.get(chat)?.activeTurn
    if (active) client.dispatch(chat, cancelled(active))
    return { session_id: sessionId, status: 'interrupting', turn_id: active?.id }
  }

  /** What a word starts with that the host completes. */
  completionTriggers(): string[] {
    return this.triggers
  }

  /** What the host offers for a message being typed, with the cursor at `offset`. */
  async completions(sessionId: string, text: string, offset: number): Promise<PhoenixCompletion[]> {
    const client = await this.connection()
    const channel = this.mirror.getSession(sessionId)?.defaultChat ?? sessionId
    const { items } = await client.request('completions', { channel, kind: 'userMessage' as CompletionItemKind, text, offset })
    return phoenixCompletions(items, offset)
  }

  /** Whether what is shown here follows the host now. */
  online(): boolean {
    return this.connected
  }

  /** The changesets of a session, one for each of its folders. */
  private changesetsOf(sessionId: string) {
    // A template with a part to fill in is for one turn, and needs that turn.
    return (this.mirror.getSession(sessionId)?.changesets ?? []).filter(({ uriTemplate }) => uriTemplate.startsWith('ahp-changeset:') && !uriTemplate.includes('{'))
  }

  /**
   * What differs in the folders of a watched session, for as long as somebody
   * follows it. Nothing when the host lists none. The same object until it differs.
   */
  fileChanges(sessionId: string): PhoenixFolderChanges[] | undefined {
    const changesets = this.removed.has(sessionId) ? [] : this.changesetsOf(sessionId)
    if (changesets.length === 0) return undefined
    const view = changesets.map(({ uriTemplate: uri, label, description }): PhoenixFolderChanges => {
      const state = this.subscribed.has(uri) ? this.mirror.changesets.get(uri) : undefined
      const error = this.changeErrors.get(uri)
      return { uri, label, folder: description ?? '', ...(state ? { state } : {}), ...(error ? { error } : {}) }
    })
    const known = this.changeViews.get(sessionId)
    const same = known?.length === view.length && view.every((folder, index) => (['uri', 'label', 'folder', 'state', 'error'] as const).every((key) => folder[key] === known[index][key]))
    if (known && same) return known
    this.changeViews.set(sessionId, view)
    return view
  }

  /**
   * Keeps `fileChanges` of a session up to date until the returned function is
   * called. The host looks at the folders every few seconds meanwhile.
   */
  followChanges(sessionId: string): () => void {
    const follower = { sessionId }
    if (![...this.followers].some((each) => each.sessionId === sessionId)) for (const { uriTemplate } of this.changesetsOf(sessionId)) this.changeErrors.delete(uriTemplate)
    this.followers.add(follower)
    this.syncChanges()
    return () => { if (this.followers.delete(follower)) this.syncChanges() }
  }

  /** Subscribes to the changesets that somebody follows, and to no others. */
  private syncChanges() {
    const { client, generation } = this
    if (!client || !this.connected) return
    const wanted = new Set([...this.followers].flatMap(({ sessionId }) => this.removed.has(sessionId) ? [] : this.changesetsOf(sessionId).map(({ uriTemplate }) => uriTemplate)))
    for (const uri of this.subscribed) {
      if (!uri.startsWith('ahp-changeset:') || wanted.has(uri)) continue
      this.subscribed.delete(uri)
      void client.unsubscribe(uri).catch(() => undefined)
    }
    for (const uri of wanted) {
      if (this.subscribed.has(uri) || this.subscribing.has(uri) || this.changeErrors.has(uri)) continue
      void this.subscribeOnce(client, uri).catch((reason: unknown) => {
        if (generation !== this.generation) return
        // The host can still take up what it did not answer in time.
        if (refusalCode(reason) === undefined) void client.unsubscribe(uri).catch(() => undefined)
        this.changeErrors.set(uri, saidBy(reason))
        this.changed()
      // It can have been let go, or become another one, meanwhile.
      }).then(() => this.syncChanges())
    }
  }

  /** What stands at a content address of a changed file. */
  async readContent(uri: string): Promise<PhoenixContent> {
    const client = await this.connection()
    const read = await client.request('resourceRead', { channel: ROOT, uri, encoding: 'utf-8' as ContentEncoding, position: 0, length: MOST_READ }).catch((reason: unknown) => { throw new Error(saidBy(plainly(reason)), { cause: reason }) })
    return contentOf(read)
  }

  /**
   * Makes one file as the last commit has it, if it still is as `nonce` says.
   * That cannot be undone, so it is asked for once and on no other connection.
   */
  async discardChange(changeset: string, { id, nonce }: { id: string; nonce: string }): Promise<void> {
    const { client } = this
    if (!client || !this.connected) throw new PhoenixDiscardError('The connection to the agent service is down, so nothing was changed.')
    try {
      await client.request('invokeChangesetOperation', { channel: changeset, operationId: DISCARD, target: { kind: 'resource' as ChangesetOperationTargetKind.Resource, resource: id, nonce } })
    } catch (reason) {
      const code = refusalCode(reason)
      if (code !== undefined) throw new PhoenixDiscardError(saidBy(reason), code === CONFLICT ? 'changed' : undefined)
      this.lookAgain(client, changeset)
      throw new PhoenixDiscardError('The agent service did not answer, so the changes may or may not have been discarded. Look at the list again.', 'unknown')
    }
  }

  /** Asks for a changeset anew, on a connection that may not have told of its last changes. */
  private lookAgain(client: AgentHostClient, changeset: string) {
    if (client !== this.client || !this.subscribed.delete(changeset)) return
    void client.unsubscribe(changeset).catch(() => undefined)
    this.syncChanges()
    this.changed()
  }

  async rename(sessionId: string, title: string): Promise<PhoenixSessionSummary> {
    await this.subscribe(sessionId)
    const client = await this.connection()
    if (this.gone.has(sessionId)) throw new Error(CLOSED)
    client.dispatch(sessionId, { type: 'session/titleChanged', title } as unknown as StateAction)
    return { session_id: sessionId, title, preview: '', message_count: 0, turn_status: 'ready' }
  }

  async close(sessionId: string): Promise<{ session_id: string; status: 'closed' }> {
    const client = await this.connection()
    await client.request('disposeSession', { channel: sessionId })
    await this.release(sessionId)
    return { session_id: sessionId, status: 'closed' }
  }

  /**
   * Stops watching a session and its chat, so the host can stop an idle
   * adapter. Its state is read again when the session is opened next.
   */
  async release(sessionId: string): Promise<void> {
    const chat = this.mirror.getSession(sessionId)?.defaultChat
    this.watching.delete(sessionId)
    const answered = chat && this.unanswered.get(chat)
    if (answered) {
      await answered
      // Somebody came back to it meanwhile.
      if (this.watching.has(sessionId)) return
    }
    const client = this.client
    for (const uri of [chat, sessionId]) {
      if (!uri || !this.subscribed.has(uri)) continue
      this.forgetSettings(uri)
      this.subscribed.delete(uri)
      this.chats.delete(uri)
      await client?.unsubscribe(uri).catch(() => undefined)
    }
  }

  private forgetSettings(sessionId: string) {
    this.asked.delete(sessionId)
    this.settingErrors.delete(sessionId)
    this.configSeq.delete(sessionId)
    this.settingViews.delete(sessionId)
  }

  /**
   * Sends an answer to the chat that asked, which can be a subagent's, and
   * resolves once nothing waits for it. Rejects with the reason when the agent
   * host refuses it.
   */
  private async answer(sessionId: string, asker: PhoenixAsker | undefined, id: string, action: object, waits: (session: PhoenixSession) => boolean): Promise<void> {
    const open = await this.chatOf(sessionId)
    const client = await this.connection()
    this.checkOpen(sessionId)
    const chat = asker?.chat ?? open
    // The host tells a refusal on the chat, also to a client that does not watch it.
    if (!this.subscribed.has(chat) && !this.answered.has(chat)) {
      this.answered.add(chat)
      void this.pump(client, this.generation, client.attachSubscription(chat))
    }
    const key = `${chat} ${id}`
    this.rejected.delete(key)
    client.dispatch(chat, action as unknown as StateAction)
    await this.waitFor(() => {
      const reason = this.rejected.get(key)
      if (reason) { this.rejected.delete(key); throw new Error(reason) }
      this.checkOpen(sessionId)
      return waits(this.session(sessionId, open)) ? undefined : true
    })
  }

  /** The caller's session moves that are not long over. */
  moves(signal?: AbortSignal): Promise<AgentSessionMove[]> {
    return listAgentSessionMoves(signal)
  }

  /** Answers a tool call's approval, or its result's, with what the operator picked of its options. Rejects with the reason when the agent host refuses the answer. */
  async confirm(sessionId: string, approval: PhoenixPendingApproval, option: PhoenixApprovalOption): Promise<void> {
    const { asker, toolCallId } = approval
    const base = { type: 'chat/toolCallConfirmed', turnId: approval.turnId, toolCallId, ...(option.id === undefined ? {} : { selectedOptionId: option.id }) }
    const result = approval.result !== undefined
    const action = result
      ? { type: 'chat/toolCallResultConfirmed', turnId: approval.turnId, toolCallId, approved: option.kind === 'approve' }
      : option.kind === 'deny'
      ? { ...base, approved: false, reason: 'denied' }
      : { ...base, approved: true, confirmed: 'user-action' }
    await this.answer(sessionId, asker, toolCallId, action, ({ approvals }) => approvals?.some((each) => each.toolCallId === toolCallId && (each.result !== undefined) === result && each.asker?.chat === asker?.chat) === true)
  }

  /** Answers a question, says that a link was opened, or declines either. Rejects with the reason when the agent host refuses the answer. */
  async answerInput(sessionId: string, requestId: string, response: 'accept' | 'decline', answers?: PhoenixAnswers, asker?: PhoenixAsker): Promise<void> {
    const action = { type: 'chat/inputCompleted', requestId, response, ...(answers ? { answers } : {}) }
    await this.answer(sessionId, asker, requestId, action, ({ inputs }) => inputs?.some((each) => each.requestId === requestId && each.asker?.chat === asker?.chat) === true)
  }

  async shutdown(): Promise<void> {
    this.shutdowns += 1
    // The end of the connection is no drop to recover from.
    this.generation += 1
    this.watching.clear()
    this.followers.clear()
    this.changeViews.clear()
    const client = this.client
    this.client = undefined
    this.opening = undefined
    this.subscribed.clear()
    this.chats.clear()
    this.rejected.clear()
    this.asked.clear()
    this.settingErrors.clear()
    this.configSeq.clear()
    this.settingViews.clear()
    this.known.clear()
    this.knownViews = new Map()
    this.providers = undefined
    this.mirror = new AhpStateMirror()
    this.failure = new Error('Phoenix closed its agent service connection')
    this.changed()
    this.failure = undefined
    await client?.shutdown().catch(() => undefined)
  }
}

/** What Phoenix's panel needs from the agent host; tests pass a stand-in. */
export type HistorySearchInfo = { available: boolean; localOnly?: boolean; endpoint?: string | null; limit: number }
export type HistorySearchResult = { eligible: number; searched: number; nextOffset?: number | null; items: { session: string; score: number }[] }

export type PhoenixHost = Pick<PhoenixAgentHost, 'status' | 'models' | 'list' | 'start' | 'read' | 'summaries' | 'watched' | 'send' | 'steer' | 'interrupt' | 'completions' | 'completionTriggers' | 'rename' | 'close' | 'release' | 'confirm' | 'answerInput' | 'agentOf' | 'titleOf' | 'settings' | 'offered' | 'configure' | 'onChange' | 'moves' | 'online' | 'fileChanges' | 'followChanges' | 'readContent' | 'discardChange'> & Partial<Pick<PhoenixAgentHost, 'historySearchInfo' | 'historySearch'>>

let shared: { identity: string; hosts: Map<string, PhoenixAgentHost> } | undefined
let testHost: PhoenixHost | ((machine: string) => PhoenixHost) | undefined

export function __setPhoenixHostForTests(host: typeof testHost): void {
  testHost = host
}

/**
 * The page's agent host connection for the signed-in identity, to this machine
 * or to a linked one. Each has its own, so nothing of one shows as another's.
 * Another identity gets new ones, and the old ones are closed with their state.
 */
export function phoenixAgentHost(identity = '', machine = ''): PhoenixHost {
  if (testHost) return typeof testHost === 'function' ? testHost(machine) : testHost
  if (shared && shared.identity !== identity) {
    for (const host of shared.hosts.values()) void host.shutdown()
    shared = undefined
  }
  shared ??= { identity, hosts: new Map() }
  const { hosts } = shared
  if (!hosts.has(machine)) hosts.set(machine, new PhoenixAgentHost(() => openBrowserClient(machine), undefined, undefined, machine))
  return hosts.get(machine)!
}

/** Ends the connection to a machine that is not shown any more. Its agents go on, and the next use of it connects again. */
export function closePhoenixAgentHost(identity: string, machine: string): void {
  if (shared?.identity === identity) void shared.hosts.get(machine)?.shutdown()
}

// The first connection starts the host, so it gets longer than a warm one needs.
const AGENT_HOST_WAIT_MS = 15_000

// A browser hides why a WebSocket was refused, so an ordinary request to the
// same route says it instead.
async function unreachableReason(accounts: AgentHostAccounts, cause: unknown): Promise<string> {
  try {
    await accounts()
  } catch (reason) {
    const status = reason instanceof PhoenixApiError ? reason.status : undefined
    if (status === 404) return 'This Labby does not run the agent service, which Phoenix needs. It starts once sign-in is set up and this version of Labby includes the gateway.'
    const detail = reason instanceof Error ? reason.message : String(reason)
    if (status === 401 || status === 403) return `Phoenix needs you to sign in as an admin: ${detail}`
    return `Phoenix could not reach the agent service: ${detail}`
  }
  // What the connection itself said, where Phoenix put it in plain words.
  const said = cause instanceof Error && cause.cause instanceof Error ? cause.cause : cause
  return 'Phoenix could not open its connection to the agent service. If a proxy stands in front of Labby, check that it passes WebSocket connections to /v1/agent-host.' + (said instanceof Error && said.message ? ` (${said.message})` : '')
}

/** A linked machine whose agent host could not be opened. */
export class PhoenixMachineAwayError extends Error {
  /** It is a linked Labby, which each person signs in to. */
  readonly signIn: boolean

  constructor(message: string, signIn: boolean, options?: ErrorOptions) {
    super(message, options)
    this.name = 'PhoenixMachineAwayError'
    this.signIn = signIn
  }
}

// This Labby answers for a device, and says of a linked Labby only that it is no device.
async function machineAway(machine: string, accounts: AgentHostAccounts, cause: unknown): Promise<PhoenixMachineAwayError> {
  const away = (reason: string, signIn = false) => new PhoenixMachineAwayError(reason, signIn, { cause })
  try {
    await accounts()
  } catch (reason) {
    if (reason instanceof PhoenixApiError && reason.code === 'unknown_instance') return away(`Phoenix could not open the agent service on ${machine}. Your chats there need your own sign-in to it. If you are signed in already, check that ${machine} runs and is still linked.`, true)
    return away(`Phoenix could not reach ${machine}: ${reason instanceof Error ? reason.message : String(reason)}`)
  }
  return away(`Phoenix could not open its connection to ${machine}. If a proxy stands in front of Labby, check that it passes WebSocket connections to /v1/agent-host.`)
}

/**
 * The host's status for this caller. When Phoenix cannot run, the status or
 * the error says why; there is no other backend to fall back to.
 */
export async function openPhoenixHost(host: Pick<PhoenixHost, 'status'>, accounts?: AgentHostAccounts, waitMs = AGENT_HOST_WAIT_MS, machine = ''): Promise<PhoenixStatus> {
  const ask = accounts ?? (() => listAccountProviders(machine))
  let timer: ReturnType<typeof setTimeout> | undefined
  const slow = new Promise<undefined>((resolve) => { timer = setTimeout(() => resolve(undefined), waitMs) })
  try {
    const status = await Promise.race([host.status(), slow])
    if (status) return status
  } catch (reason) {
    const why = await Promise.race([machine ? machineAway(machine, ask, reason) : unreachableReason(ask, reason), slow])
    if (why) throw why instanceof Error ? why : new Error(why, { cause: reason })
  } finally {
    clearTimeout(timer)
  }
  if (machine) throw new PhoenixMachineAwayError(`${machine} did not answer within ${waitMs / 1_000} seconds. Check that it runs and can be reached, then try again.`, false)
  throw new Error(`The agent service did not answer within ${waitMs / 1_000} seconds. Check that it can start in the Labby server's logs, then reopen Phoenix.`)
}
