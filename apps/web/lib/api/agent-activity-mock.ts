import type {
  Activity, ActivityBucket, ActivityGroup, ActivityQuery, ActivityReport, ActivitySplit, AgentEvent, LiveReport, LiveSession,
  SessionLine, SessionList, SessionQuery, SessionReport, ToolCount, TurnActivity, TurnOutcome,
} from './agent-activity-client.ts'

/** Made-up sessions for the mock build. */
const ACCOUNTS = [
  { agent: 'Claude', provider: 'claude', account: 'a1', label: 'personal (Claude)', model: 'claude-opus-5-6' },
  { agent: 'Codex', provider: 'codex', account: 'a2', label: 'work (Codex)', model: 'gpt-5.5-codex' },
  { agent: 'Claude', provider: 'claude', account: 'a3', label: 'spare (Claude)', model: 'claude-haiku-5-5' },
]
const TITLES = [
  'Fix the export button', 'Plan the release', 'Review the login page', 'Speed up the search', 'Write the backup guide',
  'Find why the disk fills up', 'Move the settings page', 'Test the new installer', 'Clean up old branches', 'Sort the photo library',
]
const REASONS = ['limit', 'provider_down', 'agent_exited', 'network', 'context_full', 'labby_stopped']
const LABBYS = [null, null, 'den', 'laptop']
const HOUR = 3_600_000
const RECORDING = { ok: true, waiting: 0 }
/** Those with recorded turns; the rest were brought over. */
const RECORDED = 412
const SESSIONS = 34_012

const NONE: Activity = {
  turns: 0, running: 0, complete: 0, cancelled: 0, failed: 0, interrupted: 0, retried: 0, recovered: 0, subagent_turns: 0, subagent_failed: 0,
  ran_ms: null, ran_unknown: 0, waited_ms: null, waited_unknown: 0, questions: 0, tools: 0, tools_failed: 0, tools_denied: 0, tool_ms: null, tool_unknown: 0,
}

function did(turns: number, failed: number, running = 0): Activity {
  const cancelled = Math.floor(turns / 14)
  return {
    turns, running, failed, cancelled, complete: Math.max(0, turns - failed - cancelled - running), interrupted: 0,
    retried: Math.ceil(failed * 1.4), recovered: Math.ceil(failed * 1.1), subagent_turns: Math.floor(turns / 5), subagent_failed: Math.floor(turns / 90),
    ran_ms: turns * 214_000, ran_unknown: running, waited_ms: turns * 31_000, waited_unknown: 0, questions: Math.ceil(turns / 4),
    tools: turns * 17, tools_failed: Math.floor(turns * 0.7), tools_denied: Math.floor(turns / 25), tool_ms: turns * 96_000, tool_unknown: running,
  }
}

function sum(all: Activity[]): Activity {
  const total = { ...NONE }
  for (const one of all) for (const key of Object.keys(NONE) as Array<keyof Activity>) total[key] = (total[key] ?? 0) + (one[key] ?? 0)
  return total
}

const ago = (ms: number): string => new Date(Date.now() - ms).toISOString()

const PROBLEMS: AgentEvent[] = [
  { at: ago(HOUR * 0.6), kind: 'at_limit', reason: 'limit', account_label: 'personal (Claude)', session: 'b21f0c44-1', title: 'Speed up the search' },
  { at: ago(HOUR * 5), kind: 'exited', reason: 'agent_exited', account_label: 'work (Codex)', session: '77ce01aa-2', title: 'Plan the release' },
  { at: ago(HOUR * 26), kind: 'start_failed', reason: 'sign_in', account_label: 'spare (Claude)', session: '5d3a9b10-3', title: 'Sort the photo library' },
].map((event) => ({ provider: 'claude', account: 'a1', to_account: null, ms: null, ...event }))

function report(query: ActivityQuery & { by: ActivitySplit }): ActivityReport {
  const now = new Date()
  const first = query.since?.includes('T') ? new Date(query.since) : new Date(`${query.since}T00:00:00`)
  const last = query.until ? new Date(query.until) : now
  const hourly = last.getTime() - first.getTime() < 48 * HOUR
  const step = hourly ? HOUR : 24 * HOUR
  const scale = (query.linked ? 1.6 : 1) * (query.everyone ? 2 : 1) * (hourly ? 0.1 : 1)
  const series = Array.from({ length: Math.max(1, Math.ceil((last.getTime() - first.getTime()) / step)) }, (_, index): ActivityBucket => {
    const turns = Math.round([0, 46, 71, 38, 88, 64, 12][(index * 5 + 3) % 7] * scale)
    return { start: new Date(first.getTime() + index * step).toISOString(), ...did(turns, Math.round(turns * [0.02, 0.05, 0.16][index % 3])) }
  })
  const totals = sum(series)
  const names: Record<ActivitySplit, string[]> = {
    agent: ['Claude', 'Codex'], account: ACCOUNTS.map(({ label }) => label), model: ACCOUNTS.map(({ model }) => model), person: ['You', 'bob@example.com'],
  }
  const groups = names[query.by].map((label, index): ActivityGroup => ({
    ...did(Math.round(totals.turns / 2 ** (index + 1)), Math.round(totals.failed / 3 ** (index + 1))), key: label, label, provider: index % 2 ? 'codex' : 'claude',
  }))
  const tools = [['Bash', 0.41, 0.06], ['Read', 0.26, 0.004], ['Edit', 0.17, 0.02], ['Grep', 0.08, 0], ['WebFetch', 0.04, 0.12], ['mcp__labby__codemode', 0.03, 0.05]] as const
  return {
    since: first.toISOString(), until: last.toISOString(), by: query.by, bucket: hourly ? 'hour' : 'day', totals, sessions: Math.ceil(totals.turns / 5),
    lengths: { median_ms: 96_000, p95_ms: 1_140_000 }, groups, more_groups: 0, series,
    reasons: REASONS.map((reason, index) => ({ reason, turns: Math.ceil(totals.failed / 2 ** (index + 1)) })),
    tools: tools.map(([tool, share, failed]): ToolCount => {
      const calls = Math.round(totals.tools * share)
      return { tool, calls, failed: Math.round(calls * failed), denied: tool === 'Bash' ? totals.tools_denied : 0, ms: calls * (tool === 'Bash' ? 9_400 : 600), timed: calls }
    }),
    more_tools: 0,
    agents: { started: 61, started_again: 188, start_failed: 3, set_aside: 1, exited: 4, at_limit: 6, account_moved: 5, account_move_failed: 0 },
    problems: PROBLEMS, recorded_from: '2026-12-01T09:00:00Z', lost: 0, everyone: query.everyone, recording: RECORDING, ...labbys(query.linked),
  }
}

const labbys = (linked: boolean): Pick<ActivityReport, 'labbys'> => (linked ? {
  labbys: [{ name: null, ok: true }, { name: 'den', ok: true }, { name: 'laptop', ok: true }, { name: 'attic', ok: false, message: '`attic` did not answer within 10 seconds' }],
} : {})

function sessionAt(index: number, linked: boolean, everyone: boolean): SessionLine {
  const from = ACCOUNTS[index % ACCOUNTS.length]
  const recorded = index < RECORDED
  const yours = !everyone || index % 4 !== 3
  const turns = recorded ? 3 + (index * 7) % 41 : 0
  const failed = recorded && index % 5 === 1 ? 1 + (index % 3) : 0
  const phase = ([
    'waiting', 'working', null, 'quiet'] as const)[index] ?? null
  const outcome: TurnOutcome | null = !recorded ? null : phase ? 'running' : failed ? 'failed' : index % 9 === 4 ? 'cancelled' : 'complete'
  return {
    ...did(turns, failed, phase ? 1 : 0), session: `${(index * 48_271 + 11_939).toString(16).padStart(8, '0')}-made-up`, labby: linked ? LABBYS[index % LABBYS.length] : null,
    title: yours ? `${TITLES[index % TITLES.length]}${index >= TITLES.length ? ` ${Math.floor(index / TITLES.length) + 1}` : ''}` : null,
    yours, person: yours ? null : 'bob@example.com', provider: from.provider, agent: from.agent, account: from.account, account_label: from.label, model: recorded ? from.model : null,
    last_active: ago(recorded ? index * 1.7 * HOUR : 40 * 24 * HOUR + index * 0.4 * HOUR), phase, outcome, reason: failed ? REASONS[index % REASONS.length] : null, recorded,
  }
}

function sessions(query: SessionQuery): SessionList {
  const narrowed = query.recorded || query.since !== undefined || query.tool !== undefined || Object.keys(query.only).length > 0
  let all = Array.from({ length: narrowed ? 58 : SESSIONS }, (_, index) => sessionAt(index, query.linked, query.everyone))
  const { outcome, reason, agent, account } = query.only
  if (outcome === 'failed' || reason) all = all.filter((one) => one.failed > 0)
  if (agent) all = all.filter((one) => one.agent === agent)
  if (account) all = all.filter((one) => one.account_label === account)
  const search = query.search?.toLowerCase()
  if (search) all = all.filter((one) => one.title?.toLowerCase().includes(search) || one.session.startsWith(search))
  const sizes = { recent: () => 0, turns: (one) => one.turns, failures: (one) => one.failed, time: (one) => one.ran_ms ?? 0, waited: (one) => one.waited_ms ?? 0, tools: (one) => one.tools } satisfies Record<SessionQuery['sort'], (one: SessionLine) => number>
  const size: (one: SessionLine) => number = sizes[query.sort]
  all.sort((a, b) => size(b) - size(a))
  return {
    items: all.slice(query.offset, query.offset + query.limit), total: all.length, recorded: all.filter((one) => one.recorded).length,
    offset: query.offset, recording: RECORDING, ...labbys(query.linked),
  }
}

function live(query: { everyone: boolean; linked: boolean }): LiveReport {
  const doing: Array<Partial<LiveSession>> = [
    { waiting_since: ago(4 * 60_000), quiet_ms: 240_000 },
    { tool: 'Bash', tool_since: ago(41_000), quiet_ms: 3_000, subagents: 2 },
    { quiet_ms: 0 },
    { quiet_ms: 1_460_000, tool: 'WebFetch', tool_since: ago(1_460_000) },
  ]
  const running = [0, 3, 1].map((index): LiveSession => {
    const { session, labby, title, yours, person, provider, agent, account, account_label, phase } = sessionAt(index, query.linked, query.everyone)
    return {
      session, labby, title, yours, person, provider, agent, account, account_label, phase: phase ?? 'idle', failed: false,
      turn_started: ago((index + 1) * 460_000), waiting_since: null, quiet_ms: 0, tool: null, tool_since: null, subagents: 0, ...doing[index],
    }
  })
  return {
    sessions: running, agents_running: query.linked ? 9 : 5, agents_limit: query.linked ? 32 : 12,
    left_alone: [{ labby: null, agent: 'Claude', account_label: 'spare (Claude)', until: ago(-8 * 60_000), reason: 'sign_in' }], recording: RECORDING, ...labbys(query.linked),
  }
}

function session(query: { session: string; everyone: boolean }): SessionReport {
  const index = Math.max(0, Array.from({ length: SESSIONS }, (_, at) => at).findIndex((at) => sessionAt(at, false, false).session === query.session))
  const line = sessionAt(index, false, query.everyone)
  const turns = Array.from({ length: Math.min(12, line.turns) }, (_, at): TurnActivity => {
    const outcome: TurnOutcome = at === 0 && line.phase ? 'running' : at === 1 && line.failed ? 'failed' : at === 4 ? 'cancelled' : 'complete'
    return {
      started: ago(index * 1.7 * HOUR + at * 2.3 * HOUR), ended: outcome === 'running' ? null : ago(index * 1.7 * HOUR + at * 2.3 * HOUR - 214_000), outcome,
      reason: outcome === 'failed' ? line.reason : null, retries: at === 2 ? 1 : 0, subagent: at === 5, provider: line.provider, account_label: line.account_label, model: line.model,
      went_on: false, ran_ms: outcome === 'running' ? null : 60_000 + at * 47_000, waited_ms: at % 3 ? 0 : 31_000, questions: at % 3 ? 0 : 1,
      tools: [{ tool: 'Bash', calls: 4 + at, failed: at % 4 === 1 ? 1 : 0, denied: 0, ms: 21_000, timed: 4 + at }, { tool: 'Read', calls: 9, failed: 0, denied: 0, ms: 900, timed: 9 }],
      tokens: outcome === 'running' ? null : 214_000 + at * 31_000, cost_usd: outcome === 'running' || line.provider === 'codex' ? null : 0.41 + at * 0.07,
    }
  })
  return {
    session: line.session, title: line.title, yours: line.yours, person: line.person, agent: line.agent, account_label: line.account_label,
    created: ago(index * 1.7 * HOUR + 80 * HOUR), changed: line.last_active, phase: line.phase, kept: true, turns, more_turns: false,
    events: line.recorded ? [
      { ...PROBLEMS[0], at: ago(index * 1.7 * HOUR + 3 * HOUR) },
      { ...PROBLEMS[0], at: ago(index * 1.7 * HOUR + 3 * HOUR + 4_000), kind: 'account_moved', to_account: 'a3', to_account_label: 'spare (Claude)', reason: null },
      { ...PROBLEMS[0], at: ago(index * 1.7 * HOUR + 28 * HOUR), kind: 'started', ms: 1_900, reason: null },
    ] : [],
    tokens: line.recorded ? turns.reduce((all, turn) => all + (turn.tokens ?? 0), 0) : null, cost_usd: line.recorded && line.provider === 'claude' ? 6.12 : null,
  }
}

export function mockActivity(action: string, params: object): unknown {
  if (action === 'report') return report(params as Parameters<typeof report>[0])
  if (action === 'sessions') return sessions(params as SessionQuery)
  if (action === 'now') return live(params as Parameters<typeof live>[0])
  return session(params as Parameters<typeof session>[0])
}
