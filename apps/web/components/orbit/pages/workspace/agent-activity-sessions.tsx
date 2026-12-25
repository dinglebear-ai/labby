'use client'

import { useCallback, useEffect, useState } from 'react'
import { Search } from 'lucide-react'

import { OrbitBadge, OrbitButton, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import { listSessions, type SessionLine, type SessionSort } from '@/lib/api/agent-activity-client'
import { agoText, endsOf, outcomeOf, phaseOf, reasonText, sessionName, sumText, timeText } from './agent-activity-words'
import { filtersToQuery, type ActivityChoice, type OpenSession } from './agent-activity-choice'
import { FailedRead, MissingLabbys, NotSaved } from './agent-activity-notes'
import { dayBefore } from './agent-usage-numbers'
import { Choices } from './agent-usage-parts'
import { useAnswer } from './use-answer'

const PAGE = 50
/** The page's `days` for a list without a start. */
export const ALL_TIME = -1

const SORTS: ReadonlyArray<{ id: SessionSort; label: string }> = [
  { id: 'recent', label: 'Newest' },
  { id: 'failures', label: 'Most failed' },
  { id: 'turns', label: 'Most turns' },
  { id: 'time', label: 'Longest' },
  { id: 'waited', label: 'Waited most' },
  { id: 'tools', label: 'Most tools' },
]

/** A count, which is not known for a session without a recorded turn. */
function known(row: SessionLine, text: string): React.ReactElement {
  return row.recorded ? <span className="tabular-nums">{text}</span> : <span className="orbit-muted" title="Labby has no record of its turns">–<span className="sr-only">not known</span></span>
}

function state(row: SessionLine): React.ReactElement {
  if (row.phase && row.phase !== 'idle') {
    const { label, tone } = phaseOf(row.phase, row.yours)
    return <OrbitBadge tone={tone}>{label}</OrbitBadge>
  }
  if (!row.outcome) return <span className="orbit-muted text-xs">Not recorded</span>
  const { label, tone } = outcomeOf(row.outcome)
  return <span title={row.outcome === 'failed' || row.outcome === 'interrupted' ? reasonText(row.reason) : undefined}><OrbitBadge tone={tone}>{label}</OrbitBadge></span>
}

function columns({ everyone, linked }: ActivityChoice, now: number): OrbitColumn<SessionLine>[] {
  return [
    { id: 'name', label: 'Session', width: 'minmax(160px, 2.4fr)', render: (row) => <span className="block truncate" title={row.title ?? row.session}>{sessionName(row)}</span> },
    { id: 'state', label: 'State', width: '172px', render: state },
    { id: 'agent', label: 'Agent', width: 'minmax(128px, 1fr)', render: (row) => <span className="block truncate" title={row.model ?? undefined}>{row.account_label ?? row.agent}</span> },
    ...(everyone ? [{ id: 'person', label: 'Person', width: 'minmax(120px, 1fr)', render: (row: SessionLine) => <span className="block truncate">{row.person ?? 'You'}</span> }] : []),
    ...(linked ? [{ id: 'labby', label: 'Labby', width: '110px', render: (row: SessionLine) => <span className="block truncate">{row.labby ?? 'This one'}</span> }] : []),
    { id: 'active', label: 'Last active', width: '96px', align: 'end', render: (row) => <span title={timeText(row.last_active)}>{agoText(row.last_active, now)}</span> },
    { id: 'turns', label: 'Turns', width: '54px', align: 'end', render: (row) => known(row, row.turns.toLocaleString()) },
    { id: 'failed', label: 'Failed', width: '58px', align: 'end', render: (row) => known(row, endsOf(row, 'failed').toLocaleString()) },
    { id: 'ran', label: 'Ran for', width: '96px', align: 'end', render: (row) => known(row, sumText(row.ran_ms, row.ran_unknown)) },
    { id: 'waited', label: 'Waited', width: '96px', align: 'end', render: (row) => known(row, sumText(row.waited_ms, row.waited_unknown)) },
    { id: 'tools', label: 'Tools', width: '54px', align: 'end', render: (row) => known(row, row.tools.toLocaleString()) },
  ]
}

/** Every session with what it did, those without recorded turns included. */
export function AgentActivitySessions({ choice, onOpen }: { choice: ActivityChoice; onOpen: (session: OpenSession) => void }): React.ReactElement {
  const { days, everyone, linked, filters, tool, span, recorded } = choice
  const [sort, setSort] = useState<SessionSort>('recent')
  const [typed, setTyped] = useState('')
  const [search, setSearch] = useState('')
  const [page, setPage] = useState({ choice, offset: 0 })
  // Another choice begins at its first page.
  const offset = page.choice === choice ? page.offset : 0

  useEffect(() => {
    const timer = window.setTimeout(() => { setSearch(typed.trim()) }, 300)
    return () => window.clearTimeout(timer)
  }, [typed])

  const read = useCallback((signal: AbortSignal) => listSessions({
    ...(span ? { since: span.since, until: span.until } : days === ALL_TIME ? {} : { since: dayBefore(new Date(), days) }),
    ...filtersToQuery(filters, tool), everyone, linked, sort, limit: PAGE, offset, recorded,
    ...(search ? { search } : {}),
    time_zone: Intl.DateTimeFormat().resolvedOptions().timeZone,
  }, signal), [days, everyone, linked, filters, tool, span, recorded, sort, search, offset])
  const { answer: list, error, loading, load } = useAnswer(read, 'The list of sessions could not be read.')
  const goTo = (next: number): void => setPage({ choice, offset: next })

  return (
    <>
      <div className="orbit-toolbar">
        <label className="orbit-search">
          <Search size={16} strokeWidth={1.7} aria-hidden="true" />
          <input className="orbit-input" aria-label="Search sessions" placeholder="Search by title or id" value={typed} onChange={(event) => { setTyped(event.target.value); goTo(0) }} />
        </label>
        <Choices label="Sort by" options={SORTS} value={sort} onChange={(next) => { setSort(next); goTo(0) }} />
      </div>
      {error ? <FailedRead message={error} old={list !== undefined} loading={loading} onRetry={load} /> : null}
      {!list && !error ? <p role="status" className="orbit-muted text-sm">Reading sessions…</p> : null}
      {list ? (
        <div aria-busy={loading} className="grid gap-3 transition-opacity" style={{ opacity: loading || error ? 0.6 : 1 }}>
          <NotSaved recording={list.recording} />
          <MissingLabbys labbys={list.labbys} />
          {list.index_problem ? <p role="alert" className="m-0 text-xs text-aurora-warn">Only sessions with recorded turns are listed, because the list of all of them could not be read: {list.index_problem}</p> : null}
          <OrbitTable
            columns={columns(choice, Date.now())}
            rows={list.items}
            rowKey={(row) => JSON.stringify([row.labby, row.session])}
            rowLabel={(row) => `${sessionName(row)}, ${row.recorded ? `${row.turns.toLocaleString()} turns` : 'turns not recorded'}. Show its turns`}
            onOpen={(row) => onOpen({ session: row.session, labby: row.labby })}
            inspect={false}
            minWidth={1100}
            trailingWidth="24px"
            title="Sessions"
            empty={search || filters.length || tool || span || recorded ? 'No session matches.' : 'There is no session in this period.'}
          />
          <div className="flex flex-wrap items-center gap-3">
            <span role="status" className="orbit-muted text-xs">
              {list.items.length ? `${(list.offset + 1).toLocaleString()} to ${(list.offset + list.items.length).toLocaleString()} of ` : ''}{list.total.toLocaleString()} sessions{list.total > list.recorded ? `. ${(list.total - list.recorded).toLocaleString()} have no recorded turns, so their numbers are not known` : ''}.
            </span>
            {list.offset > 0 || list.offset + list.items.length < list.total ? (
              <span className="ml-auto flex gap-2">
                <OrbitButton disabled={loading || list.offset === 0} onClick={() => goTo(Math.max(0, list.offset - PAGE))}>Previous</OrbitButton>
                <OrbitButton disabled={loading || list.offset + list.items.length >= list.total} onClick={() => goTo(list.offset + PAGE)}>Next</OrbitButton>
              </span>
            ) : null}
          </div>
        </div>
      ) : null}
    </>
  )
}
