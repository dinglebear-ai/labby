import type { OrbitTone } from '@/components/orbit/orbit-page'
import type { Activity, ActivityDimension, ActivityReport, AgentEvent, LiveSession, SessionPhase, TurnOutcome } from '@/lib/api/agent-activity-client'

/** How a turn ended, in the order the chart stacks it. */
export const ENDS = [
  { id: 'finished', label: 'Finished', color: 'var(--activity-finished)' },
  { id: 'stopped', label: 'Stopped by a person', color: 'var(--activity-stopped)' },
  { id: 'failed', label: 'Failed', color: 'var(--activity-failed)' },
] as const

export type End = (typeof ENDS)[number]['id']

/** A turn that Labby's own stop cut short did not get done, so it counts as failed. */
export function endsOf(activity: Activity, end: End): number {
  if (end === 'finished') return activity.complete
  if (end === 'stopped') return activity.cancelled
  return activity.failed + activity.interrupted
}

const REASONS: Record<string, string> = {
  limit: 'The account was at its limit',
  sign_in: 'The account needs a new sign-in',
  provider_down: 'The provider had an error or was too busy',
  network: 'The network failed',
  context_full: 'The chat got too long for the model',
  in_use_elsewhere: 'The chat was in use elsewhere',
  agent_exited: 'The agent stopped by itself',
  agent_not_started: 'The agent did not start',
  too_many_agents: 'Too many agents ran at once',
  labby_stopped: 'Labby stopped or restarted',
  other: 'Another error',
}

export const reasonText = (reason: string | null | undefined): string => (reason ? REASONS[reason] ?? reason.replaceAll('_', ' ') : 'No reason given')

const OUTCOMES: Record<TurnOutcome, { label: string; tone: OrbitTone }> = {
  running: { label: 'Running', tone: 'accent' },
  complete: { label: 'Finished', tone: 'success' },
  cancelled: { label: 'Stopped', tone: 'neutral' },
  failed: { label: 'Failed', tone: 'error' },
  interrupted: { label: 'Cut short', tone: 'warn' },
}

export const outcomeOf = (outcome: string): { label: string; tone: OrbitTone } => OUTCOMES[outcome as TurnOutcome] ?? { label: outcome, tone: 'neutral' }

export const PHASES: Record<SessionPhase, { label: string; tone: OrbitTone }> = {
  waiting: { label: 'Waits for you', tone: 'warn' },
  quiet: { label: 'May be stuck', tone: 'error' },
  working: { label: 'Working', tone: 'accent' },
  idle: { label: 'Idle', tone: 'neutral' },
}

/** What a waiting session of somebody else waits for is not the reader. */
export function phaseOf(phase: SessionPhase, yours: boolean): { label: string; tone: OrbitTone } {
  return phase === 'waiting' && !yours ? { ...PHASES.waiting, label: 'Waits for a person' } : PHASES[phase]
}

const DIMENSIONS: Record<ActivityDimension, string> = {
  agent: 'Agent', account: 'Account', model: 'Model', person: 'Person', session: 'Session', outcome: 'Turns', reason: 'Why it failed',
}

export const dimensionName = (by: ActivityDimension): string => DIMENSIONS[by]

/** A length of time in its two largest units. Null is not known. */
export function lengthText(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return 'unknown'
  if (ms > 0 && ms < 1_000) return `${Math.round(ms)} ms`
  const seconds = Math.floor(ms / 1_000)
  if (seconds < 60) return `${seconds} s`
  const [minutes, hours, days] = [Math.floor(seconds / 60), Math.floor(seconds / 3_600), Math.floor(seconds / 86_400)]
  const two = (large: number, unit: string, small: number, part: string): string => (small ? `${large.toLocaleString()} ${unit} ${small} ${part}` : `${large.toLocaleString()} ${unit}`)
  if (minutes < 60) return two(minutes, 'min', seconds % 60, 's')
  if (hours < 24) return two(hours, 'h', minutes % 60, 'min')
  return two(days, 'd', hours % 24, 'h')
}

/** A sum of times, of which `unknown` more are not known, or only in part. */
export function sumText(ms: number | null, unknown: number): string {
  if (ms === null) return unknown ? 'unknown' : '0 s'
  return unknown ? `≥ ${lengthText(ms)}` : lengthText(ms)
}

/** A part of a whole, such as 3.2%. No whole has no share. */
export function shareText(part: number, whole: number): string {
  if (whole === 0) return 'none'
  const share = (part / whole) * 100
  if (part > 0 && share < 0.1) return 'under 0.1%'
  if (part < whole && share > 99.9) return 'over 99.9%'
  return `${share.toLocaleString(undefined, { maximumFractionDigits: share < 10 ? 1 : 0 })}%`
}

/** How long ago `then` was, such as 5 min ago. */
export function agoText(then: string, now: number): string {
  const ms = now - new Date(then).getTime()
  if (ms < 60_000) return 'just now'
  const minutes = Math.floor(ms / 60_000)
  if (minutes < 60) return `${minutes} min ago`
  if (minutes < 1_440) return `${Math.floor(minutes / 60)} h ago`
  if (minutes < 43_200) return `${Math.floor(minutes / 1_440)} d ago`
  return new Date(then).toLocaleDateString(undefined, { dateStyle: 'medium' })
}

export const timeText = (time: string): string => new Date(time).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })

/** What a session is called. A stranger's has no title to show. */
export function sessionName(session: { title?: string | null; session: string | null }): string {
  if (session.title) return session.title
  return session.session ? `Session ${session.session.slice(0, 8)}` : 'No session'
}

/** What happened to an agent, in words. */
export function eventText(event: AgentEvent): string {
  const why = event.reason ? `: ${reasonText(event.reason).toLowerCase()}` : ''
  const account = event.account_label ? ` (${event.account_label})` : ''
  switch (event.kind) {
    case 'started': return `Agent started${event.ms === null ? '' : ` in ${lengthText(event.ms)}`}`
    case 'started_again': return `Agent started again${event.ms === null ? '' : ` in ${lengthText(event.ms)}`}`
    case 'start_failed': return `Agent did not start${why}`
    case 'set_aside': return `Not started again${event.ms === null ? ' for a while' : ` for ${lengthText(event.ms)}`}, because it kept failing${account}`
    case 'exited': return `Agent stopped by itself${event.reason === 'agent_exited' ? '' : why}`
    case 'at_limit': return `Account at its limit${account}`
    case 'account_moved': return `Moved to ${event.to_account_label ?? 'another account'}`
    case 'account_move_failed': return `Could not move to another account${why}`
    default: return event.kind.replaceAll('_', ' ')
  }
}

/** What a session that runs now is at. */
export function doingText(session: LiveSession, now: number): string {
  const since = (time: string | null): string => (time ? lengthText(Math.max(0, now - new Date(time).getTime())) : 'some time')
  if (session.phase === 'waiting') return `for ${since(session.waiting_since)}`
  if (session.phase === 'idle') return session.failed ? 'its last turn failed' : 'its last turn ended'
  const tool = session.tool ? `, ${session.tool} for ${since(session.tool_since)}` : ''
  const quiet = session.phase === 'quiet' ? `nothing heard for ${lengthText(session.quiet_ms)}, ` : ''
  return `${quiet}turn runs for ${since(session.turn_started)}${tool}`
}

/** What the numbers leave out, in words. */
export function activityGaps(report: ActivityReport): string[] {
  const { totals, lost } = report
  const partly = totals.ran_unknown + totals.waited_unknown + totals.tool_unknown > 0
  return [
    ...(totals.running ? [`${totals.running === 1 ? '1 turn still runs and has' : `${totals.running.toLocaleString()} turns still run and have`} no outcome yet.`] : []),
    ...(partly ? ['Times with ≥ leave out turns that still run or that Labby’s own stop cut short.'] : []),
    ...(lost ? [`${lost === 1 ? '1 record is' : `${lost.toLocaleString()} records are`} missing, because saving failed for too long.`] : []),
  ]
}
