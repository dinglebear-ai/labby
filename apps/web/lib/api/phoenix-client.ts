// The shapes Phoenix's panel reads. The agent host client in
// `phoenix-agent-host.ts` is the one that fills them.
import type { ServiceActionError } from './service-action-client'
import type { PhoenixPendingApproval, PhoenixPendingInput } from './phoenix-agent-host-projection'

export interface PhoenixStatus {
  available: boolean
  /** Why Phoenix is not available, and what the operator can do about it. */
  reason?: string
  /** An agent account of the caller's own is what is missing. */
  needsAccount?: true
  capabilities?: {
    session_lifecycle: string[]
    turn_lifecycle: string[]
    preserved_events: string[]
    inputs: string[]
    unsupported: string[]
  }
}

export interface PhoenixMessage {
  role: 'user' | 'assistant'
  text: string
  created_at_ms?: number
  /** `created_at_ms` only keeps the message in its place; nobody knows when it was sent. */
  time_unknown?: true
  /** The time to show, when the message needs another `created_at_ms` to keep its place. */
  sent_at_ms?: number
  turn_id?: string | null
  /** What went with the message, when its text does not list it already. */
  attachments?: Array<{ name: string; kind: string }>
}

export interface PhoenixSession {
  session_id: string
  status: 'ready'
  messages: PhoenixMessage[]
  events?: PhoenixEvent[]
  /** Tool calls and questions that wait for the operator. */
  approvals?: PhoenixPendingApproval[]
  inputs?: PhoenixPendingInput[]
  /** The agent the session runs. */
  provider?: string
  /** A turn is running, whether or not this page started it. */
  running?: boolean
  /** What the agent does now, such as “Running cargo test”. */
  activity?: string
  /** Says that the chat has earlier messages which are not in `messages`, and why when the host knows. */
  unread?: string
}

export interface PhoenixSessionSummary {
  session_id: string
  title: string
  preview: string
  model?: string | null
  message_count: number
  turn_status: 'ready' | 'in_progress'
  /** What its agent does now. */
  activity?: string
  /** What differed in its folders when the agent host last looked. */
  changes?: { files: number; added: number; removed: number }
  /** The name of the project it works on. */
  project?: string
  /** Exact single working directory URI for scoped topic search. */
  workspace?: string
  /** Last recorded change, from the authorized session summary. */
  modifiedAt?: string
}

export interface PhoenixSessionList {
  sessions: PhoenixSessionSummary[]
}

export interface PhoenixModel {
  id: string
  model: string
  displayName: string
  description: string
  contextWindow?: number
  isDefault: boolean
  inputModalities?: Array<'text' | 'image' | 'audio'>
}

export interface PhoenixAttachment {
  type: 'image' | 'audio' | 'text'
  url: string
  name: string
}

export interface PhoenixEvent {
  method: string
  params: unknown
  sequence?: number
  received_at_ms?: number
}

export interface PhoenixTurnControl {
  session_id: string
  status: 'interrupting' | 'steered'
  turn_id?: string
  turn?: unknown
}

export function phoenixSupports(status: PhoenixStatus | undefined, capability: string): boolean {
  if (!status?.capabilities) return false
  return Object.values(status.capabilities).some((values) =>
    Array.isArray(values) && values.includes(capability),
  ) && !status.capabilities.unsupported?.includes(capability)
}

export class PhoenixApiError extends Error implements ServiceActionError {
  constructor(public status: number, message: string, public code?: string) {
    super(message)
    this.name = 'PhoenixApiError'
  }
}
