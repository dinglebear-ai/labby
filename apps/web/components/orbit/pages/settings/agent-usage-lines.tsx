import type { AgentAccountUsage, AgentUsageWindow } from '@/lib/api/agent-accounts-client'

const at = (time: string): string => new Date(time).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' })

function windowText(window: AgentUsageWindow): string {
  const used = window.limit_reached
    ? 'limit reached'
    : window.used_percent === null ? 'use not given' : `${window.used_percent}% used`
  const resets = window.resets_at ? `, resets ${at(window.resets_at)}` : ''
  // Always said: a page left open does not know what happened since.
  return `${window.name}: ${used}${resets} (as of ${at(window.read_at)})`
}

/** How much of its plan the account called `name` has used, one line for each limit. */
export function AgentUsageLines({ name, usage }: { name: string; usage: AgentAccountUsage | undefined }): React.ReactElement {
  return (
    <>
      <p role="status" className="sr-only">{usage ? (usage.windows.length ? `Plan use of ${name} is shown.` : `Plan use of ${name} is not known.`) : ''}</p>
      {usage ? (
        <ul className="text-xs text-aurora-text-muted" aria-label={`Plan use of ${name}`}>
          {usage.windows.map((window, index) => (
            <li key={`${window.name}-${index}`} className={window.limit_reached ? 'text-aurora-error' : undefined}>{windowText(window)}</li>
          ))}
          {usage.message ? <li>Plan use: {usage.message}</li> : usage.windows.length === 0 ? <li>Plan use: not known</li> : null}
        </ul>
      ) : <p className="text-xs text-aurora-text-muted">Reading plan use…</p>}
    </>
  )
}
