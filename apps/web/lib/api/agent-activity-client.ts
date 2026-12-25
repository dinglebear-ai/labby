import { AgentAccountsApiError } from './agent-accounts-client.ts'
import { agentHostActionUrl } from './gateway-config.ts'
import { performServiceAction } from './service-action-client.ts'

/** What turns can be split by. */
export type ActivitySplit = 'agent' | 'account' | 'model' | 'person'
/** What they can be narrowed to. */
export type ActivityDimension = ActivitySplit | 'session' | 'outcome' | 'reason'
export type TurnOutcome = 'running' | 'complete' | 'cancelled' | 'failed' | 'interrupted'

/** Turns added up. */
export interface Activity {
  /** Turns of people's chats. The counts up to `recovered` are of these. */
  turns: number
  running: number
  complete: number
  /** Stopped by a person. */
  cancelled: number
  failed: number
  /** Cut short because Labby itself stopped. */
  interrupted: number
  /** Went on after an error. */
  retried: number
  /** Finished then. */
  recovered: number
  subagent_turns: number
  subagent_failed: number
  /** Waiting included. This and the other times are null when there is none to add up. */
  ran_ms: number | null
  /** Turns that still run or that Labby's stop cut short, so that `ran_ms` lacks at least their end. */
  ran_unknown: number
  waited_ms: number | null
  /** Such turns that waited. */
  waited_unknown: number
  questions: number
  /** Subagents' calls included, as in the next three. */
  tools: number
  tools_failed: number
  tools_denied: number
  tool_ms: number | null
  /** Such turns that called tools. */
  tool_unknown: number
}

export interface ActivityGroup extends Activity {
  key: string | null
  label?: string | null
  provider: string | null
}

export interface ActivityBucket extends Activity {
  start: string
}

export interface ToolCount {
  tool: string
  calls: number
  failed: number
  denied: number
  ms: number
  /** The calls that `ms` is of. */
  timed: number
}

/** Something that happened to a session's agent. */
export interface AgentEvent {
  at: string
  kind: string
  reason: string | null
  session: string | null
  /** Only of one's own session. */
  title?: string | null
  provider: string | null
  account: string | null
  account_label?: string | null
  to_account: string | null
  to_account_label?: string | null
  ms: number | null
  labby?: string | null
}

export interface AgentEvents {
  started: number
  started_again: number
  start_failed: number
  set_aside: number
  exited: number
  at_limit: number
  account_moved: number
  account_move_failed: number
}

export interface Recording {
  ok: boolean
  waiting: number
  failing_since?: string | null
  message?: string | null
}

/** Whether a Labby is in the numbers. No name is the Labby this page is of. */
export interface AskedLabby {
  name: string | null
  ok: boolean
  message?: string | null
}

interface Answer {
  recording: Recording
  /** Only when linked Labbys were asked too. */
  labbys?: AskedLabby[]
}

export interface ActivityReport extends Answer {
  since: string
  until: string
  by: ActivitySplit
  bucket: 'hour' | 'day'
  totals: Activity
  sessions: number
  /** Of finished turns. Null when none finished. */
  lengths: { median_ms: number | null; p95_ms: number | null }
  groups: ActivityGroup[]
  more_groups: number
  series: ActivityBucket[]
  reasons: Array<{ reason: string; turns: number }>
  tools: ToolCount[]
  more_tools: number
  agents: AgentEvents
  problems: AgentEvent[]
  recorded_from: string | null
  lost: number
  everyone: boolean
}

export type SessionPhase = 'waiting' | 'quiet' | 'working' | 'idle'

export interface SessionLine extends Activity {
  session: string
  labby: string | null
  title: string | null
  yours: boolean
  person: string | null
  provider: string
  agent: string
  account: string | null
  account_label: string | null
  model: string | null
  last_active: string
  phase: SessionPhase | null
  /** How its newest turn ended. */
  outcome: TurnOutcome | null
  reason: string | null
  /** Without a recorded turn its counts are not known. */
  recorded: boolean
}

export type SessionSort = 'recent' | 'turns' | 'failures' | 'time' | 'waited' | 'tools'

export interface SessionList extends Answer {
  items: SessionLine[]
  total: number
  recorded: number
  offset: number
  index_problem?: string | null
}

export interface LiveSession {
  session: string
  labby: string | null
  title: string | null
  yours: boolean
  person: string | null
  provider: string
  agent: string
  account: string | null
  account_label: string | null
  phase: SessionPhase
  /** Its last turn ended in an error. */
  failed: boolean
  turn_started: string | null
  waiting_since: string | null
  /** Since its agent last said anything. */
  quiet_ms: number
  tool: string | null
  tool_since: string | null
  subagents: number
}

export interface LiveReport extends Answer {
  sessions: LiveSession[]
  agents_running: number
  agents_limit: number
  left_alone: Array<{ labby: string | null; agent: string; account_label: string | null; until: string; reason: string | null }>
}

export interface TurnActivity {
  started: string
  ended: string | null
  outcome: TurnOutcome
  reason: string | null
  retries: number
  subagent: boolean
  provider: string
  account_label: string | null
  model: string | null
  /** Null when Labby stopped before it ended. */
  ran_ms: number | null
  waited_ms: number | null
  questions: number
  tools: ToolCount[]
  /** It went on after Labby stopped, as a newer turn here, which has the tokens and cost of both. */
  went_on: boolean
  tokens: number | null
  cost_usd: number | null
}

export interface SessionReport {
  session: string
  title: string | null
  yours: boolean
  person: string | null
  agent: string | null
  account_label: string | null
  created: string | null
  changed: string | null
  phase: SessionPhase | null
  /** False once the session was deleted. Null when that, its title and dates could not be read. */
  kept: boolean | null
  /** The newest first. */
  turns: TurnActivity[]
  more_turns: boolean
  events: AgentEvent[]
  /** Of all its turns. */
  tokens: number | null
  cost_usd: number | null
}

/** Whose sessions, and on which Labbys. */
export interface ActivityScope {
  everyone: boolean
  /** Those on linked Labbys and devices too. */
  linked: boolean
}

export interface ActivityQuery extends ActivityScope {
  /** A day such as 2026-12-25, or a time. Leave it out for all sessions. */
  since?: string
  until?: string
  /** Where days begin. */
  time_zone: string
  only: Partial<Record<ActivityDimension, string | null>>
  tool?: string
}

export interface SessionQuery extends ActivityQuery {
  search?: string
  /** Only those with recorded turns in that time. */
  recorded?: boolean
  sort: SessionSort
  limit: number
  offset: number
}

async function ask<Result>(action: string, params: object, signal?: AbortSignal): Promise<Result> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') return (await import('./agent-activity-mock.ts')).mockActivity(action, params) as Result
  return performServiceAction<Result, AgentAccountsApiError>({
    action: `agent_host.activity.${action}`,
    params,
    signal,
    serviceLabel: 'Agent sessions',
    url: agentHostActionUrl(),
    createError: (message, status, code, param) => new AgentAccountsApiError(message, status, code, param),
  })
}

/** How turns went. */
export const readActivity = (query: ActivityQuery & { by: ActivitySplit }, signal?: AbortSignal): Promise<ActivityReport> => ask('report', query, signal)

/** Every session, with what it did. */
export const listSessions = (query: SessionQuery, signal?: AbortSignal): Promise<SessionList> => ask('sessions', query, signal)

/** What runs now. */
export const readLive = (scope: ActivityScope, signal?: AbortSignal): Promise<LiveReport> => ask('now', scope, signal)

/** The turns of one session. */
export async function readSession(session: string, labby: string | null, everyone: boolean, signal?: AbortSignal): Promise<SessionReport> {
  const report = await ask<SessionReport>('session', { session, everyone, ...(labby ? { labby } : {}) }, signal)
  // It can be from another Labby, and text that is something else would break the page.
  const texts = [report.session, report.title, report.person, report.agent, report.account_label, report.created, report.changed, report.phase]
  if (!Array.isArray(report.turns) || !Array.isArray(report.events) || texts.some((text) => text !== null && text !== undefined && typeof text !== 'string')) {
    throw new AgentAccountsApiError('Labby cannot read this session: the answer is not as expected. Update the Labby that it is on.', 502, 'agent_host_peer_refused')
  }
  return report
}
