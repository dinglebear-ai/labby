import type { AgentAccountUsage, AgentUsageWindow } from '@/lib/api/agent-accounts-client'

/** Older than this, a reading says when it was taken. */
const FRESH_MS = 5 * 60_000

const at = (time: string): string => new Date(time).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })

function windowText(window: AgentUsageWindow): string {
  const used = window.limit_reached
    ? 'limit reached'
    : window.used_percent === null ? 'use not given' : `${window.used_percent}% used`
  const resets = window.resets_at ? `, resets ${at(window.resets_at)}` : ''
  const age = Date.now() - Date.parse(window.read_at) > FRESH_MS ? ` (as of ${at(window.read_at)})` : ''
  return `${window.name}: ${used}${resets}${age}`
}

/** How much of its plan an account has used, one line for each limit. */
export function AgentUsageLines({ usage }: { usage: AgentAccountUsage | undefined }): React.ReactElement {
  if (!usage) return <p className="text-xs text-aurora-text-muted">Reading plan use…</p>
  return (
    <ul className="text-xs text-aurora-text-muted" aria-label="Plan use">
      {usage.windows.map((window) => (
        <li key={window.name} className={window.limit_reached ? 'text-aurora-error' : undefined}>{windowText(window)}</li>
      ))}
      {usage.message ? <li>Plan use: {usage.message}</li> : null}
    </ul>
  )
}
