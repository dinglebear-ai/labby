'use client'

import { useCallback } from 'react'

import { OrbitBadge, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import { readLive, type ActivityScope, type LiveSession } from '@/lib/api/agent-activity-client'
import { doingText, phaseOf, reasonText, sessionName, timeText } from './agent-activity-words'
import { FailedRead, MissingLabbys, NotSaved } from './agent-activity-notes'
import { useAnswer } from './use-answer'

const EVERY_MS = 10_000
/** Each linked Labby is asked over the network, a device even over SSH. */
const EVERY_LINKED_MS = 60_000
/** Sessions shown before the rest is only counted. */
const MOST = 50

function columns(now: number, scope: ActivityScope): OrbitColumn<LiveSession>[] {
  return [
    { id: 'name', label: 'Session', width: 'minmax(130px, 2fr)', render: (row) => <span className="block truncate" title={row.title ?? row.session}>{sessionName(row)}</span> },
    {
      id: 'state', label: 'State', width: 'minmax(260px, 2fr)',
      render: (row) => {
        const { label, tone } = phaseOf(row.phase, row.yours)
        return <span className="flex min-w-0 items-center gap-2"><OrbitBadge tone={tone}>{label}</OrbitBadge><span className="orbit-muted truncate text-xs">{doingText(row, now)}</span></span>
      },
    },
    { id: 'agent', label: 'Agent', width: 'minmax(120px, 1fr)', render: (row) => <span className="block truncate">{row.account_label ?? row.agent}</span> },
    ...(scope.everyone ? [{ id: 'person', label: 'Person', width: 'minmax(120px, 1fr)', render: (row: LiveSession) => <span className="block truncate">{row.person ?? 'You'}</span> }] : []),
    ...(scope.linked ? [{ id: 'labby', label: 'Labby', width: '110px', render: (row: LiveSession) => <span className="block truncate">{row.labby ?? 'This one'}</span> }] : []),
  ]
}

/** What runs now, those that need a person first. */
export function AgentActivityNow({ everyone, linked, onOpen }: ActivityScope & { onOpen: (session: LiveSession) => void }): React.ReactElement {
  const read = useCallback((signal: AbortSignal) => readLive({ everyone, linked }, signal), [everyone, linked])
  const { answer, error, loading, load } = useAnswer(read, 'What runs now could not be read.', linked ? EVERY_LINKED_MS : EVERY_MS)
  const scope = { everyone, linked }
  // The next read sets right what changed since the last.
  const now = Date.now()
  const counted = (phase: LiveSession['phase']): number => answer?.sessions.filter((session) => session.phase === phase).length ?? 0
  const many = (count: number, one: string, more: string): string[] => (count ? [`${count.toLocaleString()} ${count === 1 ? one : more}`] : [])
  const summary = [
    ...many(counted('waiting'), 'waits for a person', 'wait for a person'),
    ...many(counted('quiet'), 'is quiet and may be stuck', 'are quiet and may be stuck'),
    ...many(counted('working'), 'works', 'work'),
    ...many(counted('idle'), 'is idle', 'are idle'),
  ].join(', ')
  return (
    <section aria-label="Now" className="grid gap-3">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h2 className="orbit-card-title">Now</h2>
        {answer ? <span className="orbit-muted text-xs">{summary || 'No session runs'}. {answer.agents_running.toLocaleString()} of at most {answer.agents_limit.toLocaleString()} agents run{linked ? ' on all of them together' : ''}.</span> : null}
        {!answer && !error ? <span role="status" className="orbit-muted text-xs">Reading what runs now…</span> : null}
      </div>
      {error ? <FailedRead message={error} old={answer !== undefined} loading={loading} onRetry={load} /> : null}
      {answer ? (
        <div className="grid gap-3" style={{ opacity: error ? 0.6 : 1 }}>
          <NotSaved recording={answer.recording} />
          <MissingLabbys labbys={answer.labbys} />
          {answer.left_alone.length ? (
            <ul aria-label="Agents that are not started for a while" className="orbit-muted m-0 grid list-none gap-1 p-0 text-xs">
              {answer.left_alone.map((one) => (
                <li key={[one.labby, one.agent, one.account_label, one.until].join()} className="text-aurora-warn">
                  {one.account_label ?? one.agent}{one.labby ? ` on ${one.labby}` : ''} kept failing to start, so Labby waits until {timeText(one.until)}.{one.reason ? ` ${reasonText(one.reason)}.` : ''}
                </li>
              ))}
            </ul>
          ) : null}
          {answer.sessions.length ? (
            <OrbitTable
              columns={columns(now, scope)}
              rows={answer.sessions.slice(0, MOST)}
              rowKey={(row) => JSON.stringify([row.labby, row.session])}
              rowLabel={(row) => `${sessionName(row)}, ${phaseOf(row.phase, row.yours).label}. Show its turns`}
              onOpen={onOpen}
              inspect={false}
              minWidth={620}
              title="Now"
            />
          ) : null}
          {answer.sessions.length > MOST ? <p className="orbit-muted m-0 text-xs">{(answer.sessions.length - MOST).toLocaleString()} more run and are counted above.</p> : null}
        </div>
      ) : null}
    </section>
  )
}
