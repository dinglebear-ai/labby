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
  options?: Array<{ id: string; label: string; kind: string }>
  [key: string]: unknown
}
type TurnLike = {
  id: string
  startedAt?: string
  duration?: number
  message: { text?: string; attachments?: Array<{ label?: string }> }
  responseParts: Part[]
  usage?: { inputTokens?: number; outputTokens?: number; cacheReadTokens?: number; _meta?: Record<string, unknown> } | undefined
  state?: string
}
export type AgentHostChat = {
  resource: string
  title?: string
  turns: TurnLike[]
  activeTurn?: TurnLike
  _meta?: Record<string, unknown>
}

/** A tool call that waits for the operator's approval. */
export type PhoenixPendingApproval = {
  turnId: string
  toolCallId: string
  title: string
  detail?: string
  /** All that the call was given, as the host sent it. */
  input?: string
  /** The file changes the host announced for the call, as JSON. */
  edits?: string
  options: Array<{ id: string; label: string; kind: 'approve' | 'deny' }>
}

/** A question the agent asked that waits for an answer, or a link it wants opened. */
export type PhoenixPendingInput = {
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
  if (value && typeof value === 'object' && 'value' in value && typeof (value as { value: unknown }).value === 'string') {
    return ((value as { value: string }).value).trim() || undefined
  }
  return undefined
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

const FINISHED = new Set(['completed', 'cancelled'])

function userText(turn: TurnLike): string {
  const said = turn.message.text?.trim() ?? ''
  const labels = (turn.message.attachments ?? []).map((attachment) => attachment.label).filter(Boolean)
  if (said) return said
  return labels.length ? `Attached: ${labels.join(', ')}` : ''
}

const TEXT_URI = 'data:text/plain;charset=utf-8;base64,'

/** Puts the text in place of a content reference whose address holds it. */
function withText(_key: string, value: unknown) {
  const uri = value && typeof value === 'object' ? (value as { uri?: unknown }).uri : undefined
  if (typeof uri !== 'string' || !uri.startsWith(TEXT_URI)) return value
  try {
    return new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(Uint8Array.from(atob(uri.slice(TEXT_URI.length)), (byte) => byte.charCodeAt(0)))
  } catch {
    return value
  }
}

function projectTurn(turn: TurnLike, finished: boolean, view: PhoenixChatView) {
  const started = Date.parse(turn.startedAt ?? '')
  const timed = Number.isFinite(started)
  // A turn from before Labby restarted has no start time, and stays behind the one above it.
  const above = Math.max(view.messages.at(-1)?.created_at_ms ?? 0, view.events.at(-1)?.received_at_ms ?? 0)
  // One millisecond per part keeps the server's order when start times tie.
  const base = timed ? started : above + 1
  const time = timed ? {} : { time_unknown: true as const }
  let tick = 0
  const at = () => base + ++tick
  view.messages.push({ role: 'user', text: userText(turn), created_at_ms: base, ...time, turn_id: turn.id })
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
      push(FINISHED.has(call.status) ? 'item/completed' : 'item/started', {
        item: {
          type: 'dynamicToolCall',
          id: call.toolCallId,
          tool: call.displayName || call.toolName,
          status: failed ? 'failed' : call.status,
          arguments: input,
        },
      })
      if (failed) {
        const error = call.error && typeof call.error === 'object' ? call.error as { message?: unknown } : {}
        push('error', { message: text(error.message) ?? text(call.pastTenseMessage) ?? `${call.displayName || call.toolName} failed` })
      }
      if (call.status === 'pending-confirmation' && !finished) {
        view.approvals.push({
          turnId: turn.id,
          toolCallId: call.toolCallId,
          title: text(call.confirmationTitle) ?? text(call.invocationMessage) ?? call.displayName ?? call.toolName,
          detail: text(call.invocationMessage),
          // Input that is no text names where the host keeps it.
          input: typeof call.toolInput === 'string' || !call.toolInput ? call.toolInput as string | undefined : JSON.stringify({ toolInput: call.toolInput }),
          edits: call.edits?.items ? JSON.stringify({ edits: call.edits.items }, withText) : undefined,
          options: (call.options ?? [])
            .filter((option) => option.kind === 'approve' || option.kind === 'deny')
            .map((option) => ({ id: option.id, label: option.label, kind: option.kind as 'approve' | 'deny' })),
        })
      }
    } else if (part.kind === 'inputRequest') {
      const request = part.request as { id: string; message?: string; url?: string; questions?: PhoenixQuestion[]; answers?: PhoenixAnswers }
      const message = request.message ?? request.questions?.map((question) => question.message).filter(Boolean).join('\n') ?? (request.url ? 'The agent asks you to open a link' : 'The agent asked a question')
      push('item/completed', { item: { type: 'inputRequest', id: request.id, text: message } })
      if (part.response === undefined && !finished) {
        const questions = request.questions?.length ? { message: request.message ?? '', questions: request.questions, ...(request.answers ? { answers: request.answers } : {}) } : { message }
        view.inputs.push({ requestId: request.id, ...questions, ...(request.url ? { link: agentLink(request.url) } : {}) })
      }
    } else if (part.kind === 'error') {
      push('error', { message: errorText(part) })
    } else if (part.kind === 'systemNotification') {
      push('status/notification', { message: text(part.content) })
    }
  }
  if (turn.usage) {
    // The host puts the agent's own context report (used of size) in _meta.context.
    const context = turn.usage._meta?.context && typeof turn.usage._meta.context === 'object' ? turn.usage._meta.context as { used?: unknown; size?: unknown } : {}
    const used = typeof context.used === 'number' ? context.used : undefined
    const size = typeof context.size === 'number' ? context.size : undefined
    const input = turn.usage.inputTokens
    const output = turn.usage.outputTokens
    const total = used ?? (input !== undefined || output !== undefined ? (input ?? 0) + (output ?? 0) : undefined)
    if (total !== undefined || size !== undefined) {
      push('thread/tokenUsage/updated', {
        tokenUsage: { total: { totalTokens: total, inputTokens: input, outputTokens: output, cachedInputTokens: turn.usage.cacheReadTokens }, modelContextWindow: size },
      })
    }
  }
  if (!finished) return
  if (answer.length) view.messages.push({ role: 'assistant', text: answer.join(''), created_at_ms: at(), ...time, turn_id: turn.id })
  if (turn.state === 'cancelled') push('turn/status', { message: 'Stopped' })
}

/** Phoenix's view of one AHP chat: finished turns, then the running one. */
export function projectAgentHostChat(chat: AgentHostChat | undefined): PhoenixChatView {
  const view: PhoenixChatView = { messages: [], events: [], approvals: [], inputs: [], running: false }
  if (!chat) return view
  chat.turns.forEach((turn) => projectTurn(turn, true, view))
  if (chat.activeTurn) {
    view.running = true
    projectTurn(chat.activeTurn, false, view)
  }
  const last = chat.turns.at(-1)
  if (!view.running && last?.state === 'error') {
    const failure = [...last.responseParts].reverse().find((part) => part.kind === 'error')
    view.error = failure ? errorText(failure) : 'The agent turn failed'
  }
  return view
}
