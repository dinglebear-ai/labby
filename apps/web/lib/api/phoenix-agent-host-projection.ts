// Projects Agent Host Protocol chat state into the message and event shapes
// Phoenix's conversation and timeline already render. Pure and transport-free:
// the agent host owns the state, this only reads it.
import type { PhoenixEvent, PhoenixMessage } from './phoenix-client.ts'

// The protocol's enums are `const enum`s, which type stripping cannot read, so
// the few values Phoenix needs are spelled here as the protocol's strings.
type Part = { kind: string; [key: string]: unknown }
type ToolCall = {
  toolCallId: string
  toolName: string
  displayName?: string
  status: string
  invocationMessage?: unknown
  toolInput?: unknown
  confirmationTitle?: unknown
  edits?: { items?: unknown }
  pastTenseMessage?: unknown
  options?: Array<{ id: string; label: string; kind: string }>
  [key: string]: unknown
}
type InputRequest = { id: string; message?: string; url?: string; questions?: PhoenixQuestion[]; answers?: PhoenixAnswers }
type TurnLike = {
  id: string
  startedAt?: string
  duration?: number
  message: { text?: string; attachments?: Array<{ label?: string; type?: string; displayKind?: string }> }
  responseParts: Part[]
  state?: string
}
export type AgentHostChat = {
  resource: string
  title?: string
  activity?: string
  turns: TurnLike[]
  activeTurn?: TurnLike
  _meta?: Record<string, unknown>
}

/**
 * What the agent host worked out for every app, in the session's `_meta.labby`.
 * A number it does not know is missing.
 */
export type AgentHostSummary = {
  notices?: Array<{ id: string; level: 'info' | 'warning' | 'error'; text: string; at: string; turn?: string }>
  usage?: {
    /** All input, with what came from a cache. */
    input?: number
    cached?: number
    output?: number
    context?: { used: number; size: number }
    cost?: { amount: number; currency: string }
    limits?: Array<{ window: string; used_percent?: number; resets_at?: string }>
  }
}

/** What Phoenix reads of an AHP session: its chats, and what each of them waits for. */
export type AgentHostSession = {
  defaultChat?: string
  chats?: Array<{ resource: string; title?: string; interactivity?: string }>
  inputNeeded?: Array<{ kind: string; chat: string; turnId?: string; toolCall?: ToolCall; request?: InputRequest }>
}

/** Another chat of the session, such as a subagent's, that asks and gets the answer. */
export type PhoenixAsker = { chat: string; name?: string; subagent?: boolean }

/** An answer the operator can give to an approval. One without an id is a plain yes or no, not an option of the host's. */
export type PhoenixApprovalOption = { id?: string; label: string; kind: 'approve' | 'deny' }

/** A tool call that waits for the operator's approval, to run or to give the agent its result. */
export type PhoenixPendingApproval = {
  /** Missing when the open chat itself asks. */
  asker?: PhoenixAsker
  turnId: string
  toolCallId: string
  title: string
  detail?: string
  /** The result that waits, as JSON. Missing when the call itself does. */
  result?: string
  /** All that the call was given, as the host sent it. */
  input?: string
  /** The file changes the host announced for the call, as JSON. */
  edits?: string
  options: PhoenixApprovalOption[]
}

/** A question the agent asked that waits for an answer, or a link it wants opened. */
export type PhoenixPendingInput = {
  /** Missing when the open chat itself asks. */
  asker?: PhoenixAsker
  requestId: string
  /** What is asked as a whole. Empty when the questions say it all. */
  message: string
  link?: PhoenixLink
  questions?: PhoenixQuestion[]
  /** What was typed before, when the agent host asks again. */
  answers?: PhoenixAnswers
}

export type PhoenixQuestion = {
  id: string
  title?: string
  message: string
  required?: boolean
  kind: 'text' | 'number' | 'integer' | 'boolean' | 'single-select' | 'multi-select'
  options?: Array<{ id: string; label: string; description?: string; recommended?: boolean }>
  /** Whether a choice also takes an answer that is typed. */
  allowFreeformInput?: boolean
  min?: number
  max?: number
  format?: string
  defaultValue?: string | number | boolean
}

export type PhoenixAnswer = { state: 'skipped'; freeformValues?: string[] } | {
  state: 'draft' | 'submitted'
  value:
    | { kind: 'text'; value: string }
    | { kind: 'number'; value: number }
    | { kind: 'boolean'; value: boolean }
    | { kind: 'selected'; value: string; freeformValues?: string[] }
    | { kind: 'selected-many'; value: string[]; freeformValues?: string[] }
}

/** By question id. */
export type PhoenixAnswers = Record<string, PhoenixAnswer>

/** A link an agent asks the operator to open. */
export type PhoenixLink = {
  /** The address as the browser reads it, which can differ from how the agent wrote it. */
  url: string
  /** The site it goes to. Missing when Phoenix does not offer the link. */
  host?: string
  /** Why the operator should look twice, or why there is nothing to open. */
  warning?: string
}

export type PhoenixChatView = {
  messages: PhoenixMessage[]
  events: PhoenixEvent[]
  approvals: PhoenixPendingApproval[]
  inputs: PhoenixPendingInput[]
  running: boolean
  /** The last finished turn's failure, when it ended in an error. */
  error?: string
}

/** Only web addresses become links, since anything else could run in the page, and only ones that show where they go. */
export function agentLink(text: string): PhoenixLink {
  const url = URL.canParse(text) ? new URL(text) : undefined
  if (!url || !['http:', 'https:'].includes(url.protocol)) return { url: text, warning: 'This is not a web address, so Phoenix cannot open it.' }
  // What stands before an @ can pose as the site.
  if (url.username || url.password) return { url: text, warning: 'This link has a name or password in it, which can hide where it goes, so Phoenix does not open it.' }
  const lookalike = url.hostname.split('.').some((label) => label.startsWith('xn--'))
  return { url: url.href, host: url.host, ...(lookalike ? { warning: 'The name of this site has special letters that can imitate another site. Open it only if you expected this one.' } : {}) }
}

function text(value: unknown): string | undefined {
  if (typeof value === 'string') return value.trim() || undefined
  const { value: plain, markdown } = value && typeof value === 'object' ? value as { value?: unknown; markdown?: unknown } : {}
  const said = markdown ?? plain
  return typeof said === 'string' ? said.trim() || undefined : undefined
}

function parseInput(value: unknown): Record<string, unknown> {
  if (value && typeof value === 'object' && !Array.isArray(value)) return value as Record<string, unknown>
  if (typeof value !== 'string') return {}
  try {
    const parsed: unknown = JSON.parse(value)
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed as Record<string, unknown> : {}
  } catch {
    return {}
  }
}

function errorText(part: Part): string {
  const error = part.error && typeof part.error === 'object' ? part.error as { message?: unknown } : {}
  return text(error.message) ?? 'The agent reported an error'
}

/**
 * How the program of a finished command ended, which the agent host writes at
 * the end of its output, and that output. The call itself shows a code, so the
 * output then goes without: also without the first line in which Claude tells it.
 */
function commandEnd({ content }: ToolCall): { code?: number; output: string } | undefined {
  const blocks = Array.isArray(content) ? content as Array<{ type?: unknown; text?: unknown }> : []
  const output = blocks.flatMap(({ type, text }) => type === 'text' && typeof text === 'string' ? [text] : []).join('\n')
  const end = /(?:^|\n)\[(?:exit code (-?\d+)|stopped by [^\]\n]+)\]\s*$/.exec(output)
  if (!end) return undefined
  if (end[1] === undefined) return { output }
  const [first, ...rest] = output.slice(0, end.index).split('\n')
  return { code: Number(end[1]), output: first === `Exit code ${end[1]}` ? rest.join('\n') : [first, ...rest].join('\n') }
}

const FINISHED = new Set(['completed', 'cancelled'])

/**
 * What an app adds for the agent behind the words of a message, under a line
 * of its own that says so. It goes up to the line that ends it, or to the end.
 */
const ADDED_CONTEXT = /\n\n(?:Earlier conversation \(context only\):|Context for this turn, from [^\n(]+ \(not the person's words\):)\n[\s\S]*?(?:\n\nEnd of the context from [^\n]+\.(?=\n|$)|$)/g

function userText(turn: TurnLike): string {
  const said = turn.message.text?.replace(ADDED_CONTEXT, '').trim() ?? ''
  const labels = (turn.message.attachments ?? []).map((attachment) => attachment.label).filter(Boolean)
  if (said) return said
  return labels.length ? `Attached: ${labels.join(', ')}` : ''
}

/** What went with a message. One without a text of its own already reads as this list. */
function sentWith({ message }: TurnLike): Pick<PhoenixMessage, 'attachments'> {
  const attachments = (message.attachments ?? []).flatMap(({ label, type, displayKind }) => label ? [{ name: label, kind: displayKind ?? type ?? '' }] : [])
  return message.text?.trim() && attachments.length ? { attachments } : {}
}

const TEXT_URI = 'data:text/plain;charset=utf-8;base64,'

/** Puts the text in place of a content reference whose address holds it. */
function withText(_key: string, value: unknown) {
  const uri = value && typeof value === 'object' ? (value as { uri?: unknown }).uri : undefined
  if (typeof uri !== 'string' || !uri.startsWith(TEXT_URI)) return value
  try {
    const raw = atob(uri.slice(TEXT_URI.length))
    // Whole files come this way, and a loop reads them many times faster than Uint8Array.from.
    const bytes = new Uint8Array(raw.length)
    for (let at = 0; at < raw.length; at++) bytes[at] = raw.charCodeAt(at)
    return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(bytes)
  } catch {
    return value
  }
}

/**
 * The answers to an approval: the host's options, and a plain one where they
 * leave no way to say yes or no. A denial never has to name an option. An
 * approval does when the host offers options or says that it has to.
 */
function answersOf(call: ToolCall): PhoenixApprovalOption[] {
  const options = call.options ?? []
  const answers = options
    .filter((option) => option.kind === 'approve' || option.kind === 'deny')
    .map((option): PhoenixApprovalOption => ({ id: option.id, label: option.label, kind: option.kind as 'approve' | 'deny' }))
  const needsOption = (call._meta as { labby?: { needsOption?: unknown } } | undefined)?.labby?.needsOption === true
  if (!options.length && !needsOption) answers.push({ label: 'Approve', kind: 'approve' })
  if (!answers.some((answer) => answer.kind === 'deny')) answers.push({ label: 'Deny', kind: 'deny' })
  return answers
}

/** Input that is no text names where the host keeps it. */
function inputOf({ toolInput }: ToolCall): string | undefined {
  return typeof toolInput === 'string' || !toolInput ? toolInput as string | undefined : JSON.stringify({ toolInput })
}

/** What waits for the operator at a call, if anything does. */
function pendingApproval(turnId: string, call: ToolCall): PhoenixPendingApproval | undefined {
  if (call.status === 'pending-result-confirmation') {
    const { success, error, content, structuredContent } = call
    return {
      turnId,
      toolCallId: call.toolCallId,
      title: text(call.pastTenseMessage) ?? call.displayName ?? call.toolName,
      detail: text(call.invocationMessage),
      result: JSON.stringify({ result: { success, error, content, structuredContent } }),
      input: inputOf(call),
      options: [{ label: 'Approve', kind: 'approve' }, { label: 'Deny', kind: 'deny' }],
    }
  }
  if (call.status !== 'pending-confirmation') return undefined
  return {
    turnId,
    toolCallId: call.toolCallId,
    title: text(call.confirmationTitle) ?? text(call.invocationMessage) ?? call.displayName ?? call.toolName,
    detail: text(call.invocationMessage),
    input: inputOf(call),
    edits: call.edits?.items ? JSON.stringify({ edits: call.edits.items }, withText) : undefined,
    options: answersOf(call),
  }
}

function inputText(request: InputRequest): string {
  return request.message ?? request.questions?.map((question) => question.message).filter(Boolean).join('\n') ?? (request.url ? 'The agent asks you to open a link' : 'The agent asked a question')
}

function pendingInput(request: InputRequest): PhoenixPendingInput {
  const questions = request.questions?.length ? { message: request.message ?? '', questions: request.questions, ...(request.answers ? { answers: request.answers } : {}) } : { message: inputText(request) }
  return { requestId: request.id, ...questions, ...(request.url ? { link: agentLink(request.url) } : {}) }
}

function projectTurn(turn: TurnLike, finished: boolean, view: PhoenixChatView, usage?: AgentHostSummary['usage']) {
  const started = Date.parse(turn.startedAt ?? '')
  const timed = Number.isFinite(started)
  const above = Math.max(view.messages.at(-1)?.created_at_ms ?? 0, view.events.at(-1)?.received_at_ms ?? 0)
  // The host's order counts, so every turn stays below the one above it. Start times come from the
  // sender's clock, which can be behind, and a turn from before Labby restarted has none.
  const base = timed && started > above ? started : above + 1
  const time = !timed ? { time_unknown: true as const } : base === started ? {} : { sent_at_ms: started }
  // One millisecond per part keeps the order within the turn.
  let tick = 0
  const at = () => base + ++tick
  view.messages.push({ role: 'user', text: userText(turn), created_at_ms: base, ...time, turn_id: turn.id, ...sentWith(turn) })
  const answer: string[] = []
  const push = (method: string, params: Record<string, unknown>) => {
    view.events.push({ method, params: { turnId: turn.id, ...params }, received_at_ms: at(), sequence: view.events.length })
  }
  for (const part of turn.responseParts) {
    if (part.kind === 'markdown' && typeof part.content === 'string' && part.content) {
      answer.push(part.content)
      push('item/agentMessage/delta', { delta: part.content })
    } else if (part.kind === 'reasoning' && typeof part.content === 'string') {
      push('item/completed', { item: { type: 'reasoning', id: part.id, text: part.content } })
    } else if (part.kind === 'toolCall') {
      const call = part.toolCall as ToolCall
      const input = parseInput(call.toolInput)
      // A failed tool still completes in AHP, with success false and an error.
      const failed = call.status === 'completed' && call.success === false
      const end = call.status === 'completed' ? commandEnd(call) : undefined
      const code = end?.code
      push(FINISHED.has(call.status) ? 'item/completed' : 'item/started', {
        item: {
          type: 'dynamicToolCall',
          id: call.toolCallId,
          tool: call.displayName || call.toolName,
          status: failed ? 'failed' : call.status,
          arguments: input,
          ...(code ? { exitCode: code } : {}),
        },
      })
      if (failed) {
        const error = call.error && typeof call.error === 'object' ? call.error as { message?: unknown } : {}
        // Of a command the error is only how it ended, and what it said is in its output.
        if (!code || end?.output.trim()) push('error', { message: text(end?.output) ?? text(error.message) ?? text(call.pastTenseMessage) ?? `${call.displayName || call.toolName} failed` })
      }
      const approval = finished ? undefined : pendingApproval(turn.id, call)
      if (approval) view.approvals.push(approval)
    } else if (part.kind === 'inputRequest') {
      const request = part.request as InputRequest
      push('item/completed', { item: { type: 'inputRequest', id: request.id, text: inputText(request) } })
      if (part.response === undefined && !finished) view.inputs.push(pendingInput(request))
    } else if (part.kind === 'error') {
      push('error', { message: errorText(part) })
    } else if (part.kind === 'systemNotification') {
      push('status/notification', { message: text(part.content) })
    }
  }
  // Plan limits alone say nothing of this chat.
  if (usage && (usage.context || usage.input !== undefined || usage.output !== undefined)) {
    push('thread/tokenUsage/updated', {
      tokenUsage: { total: { totalTokens: usage.context?.used, inputTokens: usage.input, outputTokens: usage.output, cachedInputTokens: usage.cached }, modelContextWindow: usage.context?.size },
    })
  }
  if (!finished) return
  if (answer.length) view.messages.push({ role: 'assistant', text: answer.join(''), created_at_ms: at(), ...time, turn_id: turn.id })
  if (turn.state === 'cancelled') push('turn/status', { message: 'Stopped' })
}

const NOTICE_METHOD = { info: 'status/notification', warning: 'warning', error: 'error' }

/** Puts the session's notices among the events, by when they came. */
function addNotices(view: PhoenixChatView, notices: NonNullable<AgentHostSummary['notices']>) {
  if (!notices.length) return
  const last = view.events.at(-1)?.received_at_ms ?? 0
  for (const { level, text: message, at, turn } of notices) {
    const time = Date.parse(at)
    view.events.push({ method: NOTICE_METHOD[level] ?? NOTICE_METHOD.info, params: { ...(turn ? { turnId: turn } : {}), message }, received_at_ms: Number.isFinite(time) ? time : last, sequence: 0 })
  }
  view.events.sort((left, right) => (left.received_at_ms ?? 0) - (right.received_at_ms ?? 0))
  view.events.forEach((event, sequence) => { event.sequence = sequence })
}

/**
 * Phoenix's view of one AHP chat: finished turns, then the running one. The
 * session's `summary` has its notices, and what the whole chat used, which
 * shows at its newest turn.
 */
export function projectAgentHostChat(chat: AgentHostChat | undefined, summary: AgentHostSummary = {}): PhoenixChatView {
  const view: PhoenixChatView = { messages: [], events: [], approvals: [], inputs: [], running: false }
  if (!chat) return view
  const newest = chat.activeTurn ?? chat.turns.at(-1)
  const usageOf = (turn: TurnLike) => turn === newest ? summary.usage : undefined
  chat.turns.forEach((turn) => projectTurn(turn, true, view, usageOf(turn)))
  if (chat.activeTurn) {
    view.running = true
    projectTurn(chat.activeTurn, false, view, usageOf(chat.activeTurn))
  }
  addNotices(view, summary.notices ?? [])
  const last = chat.turns.at(-1)
  if (!view.running && last?.state === 'error') {
    const failure = [...last.responseParts].reverse().find((part) => part.kind === 'error')
    view.error = failure ? errorText(failure) : 'The agent turn failed'
  }
  return view
}

/** What the agent host calls a subagent that has no title. */
const UNTITLED = 'Subagent'

function askerOf(session: AgentHostSession, chat: string): PhoenixAsker {
  const summary = session.chats?.find((each) => each.resource === chat)
  const name = summary?.title?.trim()
  // The host makes the chats of subagents, and only those, read-only.
  const subagent = summary?.interactivity !== undefined && summary.interactivity !== 'full'
  return { chat, ...(name && !(subagent && name === UNTITLED) ? { name } : {}), ...(subagent ? { subagent } : {}) }
}

/**
 * What the whole session waits for: what its default chat does, as `own` has
 * it, and what the session lists for its other chats, in the order it came.
 */
export function projectAgentHostWaits(session: AgentHostSession, own: Pick<PhoenixChatView, 'approvals' | 'inputs'>): Pick<PhoenixChatView, 'approvals' | 'inputs'> {
  const needed = session.inputNeeded ?? []
  const approvals = [...own.approvals]
  const inputs = [...own.inputs]
  const places = new Map<string, number>()
  needed.forEach(({ kind, chat, turnId, toolCall, request }, place) => {
    places.set(`${chat} ${toolCall?.toolCallId ?? request?.id}`, place)
    if (chat === session.defaultChat) return
    const approval = kind === 'toolConfirmation' && turnId && toolCall ? pendingApproval(turnId, toolCall) : undefined
    if (approval) approvals.push({ asker: askerOf(session, chat), ...approval })
    else if (kind === 'chatInput' && request) inputs.push({ asker: askerOf(session, chat), ...pendingInput(request) })
  })
  // The chat can tell of its own a moment before the session lists it.
  const placeOf = (asker: PhoenixAsker | undefined, id: string) => places.get(`${asker?.chat ?? session.defaultChat} ${id}`) ?? needed.length
  return {
    approvals: approvals.sort((left, right) => placeOf(left.asker, left.toolCallId) - placeOf(right.asker, right.toolCallId)),
    inputs: inputs.sort((left, right) => placeOf(left.asker, left.requestId) - placeOf(right.asker, right.requestId)),
  }
}
