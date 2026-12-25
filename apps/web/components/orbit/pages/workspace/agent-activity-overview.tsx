'use client'

import dynamic from 'next/dynamic'
import { useCallback, useState } from 'react'

import { OrbitButton, OrbitCard, OrbitMeter, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import { readActivity, type ActivityGroup, type ActivityReport, type ActivitySplit, type AgentEvents, type ToolCount } from '@/lib/api/agent-activity-client'
import { activityGaps, ENDS, endsOf, eventText, lengthText, reasonText, sessionName, shareText, sumText, timeText } from './agent-activity-words'
import { filtersToQuery, type ActivityChoice, type OpenSession, type SessionFilter } from './agent-activity-choice'
import { FailedRead, MissingLabbys, NotSaved } from './agent-activity-notes'
import { bucketLabel, dayBefore, shortCount } from './agent-usage-numbers'
import { Choices, Tile } from './agent-usage-parts'
import { useAnswer } from './use-answer'

const AgentActivityChart = dynamic(() => import('./agent-activity-chart').then((module) => module.AgentActivityChart), {
  loading: () => <div className="h-[220px]" />,
})

const SPLITS: ReadonlyArray<{ id: ActivitySplit; label: string; one: string }> = [
  { id: 'agent', label: 'Agents', one: 'Agent' },
  { id: 'account', label: 'Accounts', one: 'Account' },
  { id: 'model', label: 'Models', one: 'Model' },
  { id: 'person', label: 'People', one: 'Person' },
]

/** What happened to agents, the normal things last. */
const EVENTS: ReadonlyArray<{ id: keyof AgentEvents; label: string; bad: boolean }> = [
  { id: 'start_failed', label: 'Did not start', bad: true },
  { id: 'exited', label: 'Stopped by themselves', bad: true },
  { id: 'set_aside', label: 'Left alone for a while after failed starts', bad: true },
  { id: 'at_limit', label: 'Account at its limit', bad: true },
  { id: 'account_move_failed', label: 'Could not move to another account', bad: true },
  { id: 'account_moved', label: 'Moved to another account', bad: false },
  { id: 'started_again', label: 'Started again for an earlier chat', bad: false },
  { id: 'started', label: 'Started for a new chat', bad: false },
]

const TOOLS_SHOWN = 10
const PROBLEMS_SHOWN = 8

const number = (value: number): React.ReactElement => <span className="tabular-nums">{value.toLocaleString()}</span>

/** What failed, with its share of all. */
function share(part: number, whole: number): React.ReactElement {
  return <span className="tabular-nums" title={`${part.toLocaleString()} of ${whole.toLocaleString()}`}>{part ? <>{part.toLocaleString()} <span className="orbit-muted">({shareText(part, whole)})</span></> : '0'}</span>
}

/** Turns that are over, which a share can be of. */
const ended = (use: ActivityReport['totals']): number => use.complete + use.cancelled + use.failed + use.interrupted

function groupColumns(by: ActivitySplit, largest: number): OrbitColumn<ActivityGroup>[] {
  return [
    { id: 'name', label: SPLITS.find(({ id }) => id === by)?.one ?? by, width: 'minmax(150px, 1.6fr)', render: (row) => <span className="block truncate" title={row.label ?? undefined}>{row.label ?? row.key ?? 'Not given'}</span> },
    { id: 'share', label: 'Share', width: 'minmax(80px, 1fr)', render: (row) => <OrbitMeter value={row.turns} max={largest} /> },
    { id: 'turns', label: 'Turns', width: '80px', align: 'end', render: (row) => number(row.turns) },
    { id: 'failed', label: 'Failed', width: '120px', align: 'end', render: (row) => share(endsOf(row, 'failed'), ended(row)) },
    { id: 'retried', label: 'Retried', width: '80px', align: 'end', render: (row) => number(row.retried) },
    { id: 'ran', label: 'Ran for', width: '110px', align: 'end', render: (row) => <span className="tabular-nums">{sumText(row.ran_ms, row.ran_unknown)}</span> },
    { id: 'waited', label: 'Waited', width: '110px', align: 'end', render: (row) => <span className="tabular-nums">{sumText(row.waited_ms, row.waited_unknown)}</span> },
    { id: 'tools', label: 'Tool calls', width: '92px', align: 'end', render: (row) => number(row.tools) },
  ]
}

const TOOL_COLUMNS: OrbitColumn<ToolCount>[] = [
  { id: 'tool', label: 'Tool', width: 'minmax(140px, 1.6fr)', render: (row) => <span className="block truncate" title={row.tool}>{row.tool}</span> },
  { id: 'calls', label: 'Calls', width: '80px', align: 'end', render: (row) => number(row.calls) },
  { id: 'failed', label: 'Failed', width: '120px', align: 'end', render: (row) => share(row.failed, row.calls) },
  { id: 'denied', label: 'Not allowed', width: '104px', align: 'end', render: (row) => number(row.denied) },
  { id: 'each', label: 'Each took', width: '100px', align: 'end', render: (row) => <span className="tabular-nums" title={row.timed ? `${lengthText(row.ms)} in all, for ${row.timed.toLocaleString()} calls` : undefined}>{row.timed ? lengthText(row.ms / row.timed) : 'unknown'}</span> },
]

/** The number of a reason or event as a line that leads to its sessions. */
function CountLine({ label, count, most, tone, onOpen }: { label: string; count: number; most: number; tone: 'error' | 'accent'; onOpen?: () => void }): React.ReactElement {
  const line = (
    <>
      <span className="min-w-0 flex-1 text-left">{label}</span>
      <span className="w-24 shrink-0"><OrbitMeter value={count} max={most} tone={tone} /></span>
      <b className="w-14 shrink-0 text-right tabular-nums">{count.toLocaleString()}</b>
    </>
  )
  const look = 'flex w-full items-center gap-3 rounded-md px-2 py-1.5 text-sm text-aurora-text-primary'
  return <li>{onOpen ? <button type="button" className={`${look} cursor-pointer hover:bg-aurora-hover-bg`} onClick={onOpen}>{line}</button> : <div className={look}>{line}</div>}</li>
}

/** How turns went: ends, times, reasons, tools and agents, each leading to its sessions. */
export function AgentActivityOverview({ choice, onSessions, onOpen }: {
  choice: ActivityChoice
  /** Shows the sessions that this adds to what is chosen. */
  onSessions: (more: { filter?: SessionFilter; tool?: string; span?: ActivityChoice['span'] }) => void
  onOpen: (session: OpenSession) => void
}): React.ReactElement {
  const { days, everyone, linked, filters, tool, span } = choice
  const [picked, setSplit] = useState<ActivitySplit>('agent')
  const split = picked === 'person' && !everyone ? 'agent' : picked
  const [asTable, setAsTable] = useState(false)
  const [allTools, setAllTools] = useState(false)
  const read = useCallback((signal: AbortSignal) => readActivity({
    ...(span ? { since: span.since, until: span.until } : { since: dayBefore(new Date(), days) }),
    by: split, ...filtersToQuery(filters, tool), everyone, linked,
    time_zone: Intl.DateTimeFormat().resolvedOptions().timeZone,
  }, signal), [days, everyone, linked, filters, tool, span, split])
  const { answer: report, error, loading, load } = useAnswer(read, 'The record of sessions could not be read.')

  const failed = error ? <FailedRead message={error} old={report !== undefined} loading={loading} onRetry={load} /> : null
  if (!report) return failed ?? <p role="status" className="orbit-muted text-sm">Reading how sessions went…</p>

  const { totals, lengths } = report
  const bad = endsOf(totals, 'failed')
  const narrowed = filters.length > 0 || tool !== undefined || span !== undefined
  // Agents start and stop in a session, not in a turn.
  const ofTurns = tool !== undefined || filters.some(({ by }) => by === 'model' || by === 'outcome' || by === 'reason')
  const canPick = (by: SessionFilter['by']): boolean => !filters.some((filter) => filter.by === by)
  const largest = Math.max(0, ...report.groups.map((group) => group.turns))
  const events = EVENTS.filter(({ id }) => report.agents[id] > 0)
  const mostEvents = Math.max(0, ...events.map(({ id }) => report.agents[id]))
  const pickBucket = (index: number): void => {
    const bucket = report.series[index]
    if (!bucket) return
    const until = report.series[index + 1]?.start ?? report.until
    onSessions({ span: { since: bucket.start, until, label: bucketLabel(bucket, report.bucket, true) } })
  }

  return (
    <>
      {failed}
      <NotSaved recording={report.recording} />
      <MissingLabbys labbys={report.labbys} />
      <div aria-busy={loading} className="grid gap-4 transition-opacity" style={{ opacity: loading || error ? 0.6 : 1 }}>
        <dl aria-label="Totals" className="m-0 grid grid-cols-2 gap-3 md:grid-cols-4">
          <Tile label="Sessions with a turn" value={report.sessions.toLocaleString()} onOpen={report.sessions ? () => onSessions({}) : undefined} openLabel={`Show the ${report.sessions.toLocaleString()} sessions`} />
          <Tile label="Turns" value={totals.turns.toLocaleString()} note={totals.subagent_turns ? `and ${totals.subagent_turns.toLocaleString()} of subagents` : undefined} />
          <Tile
            label="Failed"
            value={shareText(bad, ended(totals))}
            note={totals.interrupted ? `${bad.toLocaleString()} turns, ${totals.interrupted.toLocaleString()} because Labby stopped` : `${bad.toLocaleString()} of ${ended(totals).toLocaleString()} turns`}
            onOpen={totals.failed && canPick('outcome') ? () => onSessions({ filter: { by: 'outcome', key: 'failed', name: 'Failed' } }) : undefined}
            openLabel="Show sessions with failed turns"
          />
          <Tile label="Went on after an error" value={totals.retried.toLocaleString()} note={totals.retried ? `${totals.recovered.toLocaleString()} of them then finished` : undefined} />
          <Tile label="A turn takes" value={lengthText(lengths.median_ms)} note={lengths.p95_ms === null ? 'no turn finished' : `19 of 20 take at most ${lengthText(lengths.p95_ms)}`} title="Half of the finished turns took at most this long" />
          <Tile label="Waited for a person" value={totals.questions ? sumText(totals.waited_ms, totals.waited_unknown) : 'never'} note={totals.questions ? `${totals.questions.toLocaleString()} times` : undefined} />
          <Tile label="Tool calls" value={shortCount(totals.tools)} title={totals.tools.toLocaleString()} note={totals.tools ? `${sumText(totals.tool_ms, totals.tool_unknown)} in all` : undefined} />
          <Tile label="Tool calls that failed" value={shareText(totals.tools_failed, totals.tools)} note={totals.tools_denied ? `and ${totals.tools_denied.toLocaleString()} were not allowed` : undefined} />
        </dl>

        <OrbitCard
          title={`Turns by ${report.bucket}`}
          actions={<div className="flex flex-wrap items-center justify-end gap-3">
            {ENDS.map((end) => <span key={end.id} className="flex items-center gap-1.5 text-xs text-aurora-text-muted"><span aria-hidden="true" className="size-2.5 rounded-sm" style={{ background: end.color }} />{end.label}</span>)}
            <OrbitButton tone="ghost" aria-pressed={asTable} onClick={() => setAsTable(!asTable)}>{asTable ? 'Show chart' : 'Show numbers'}</OrbitButton>
          </div>}
        >
          <div className="px-4 pb-4">
            {totals.turns === 0 ? (
              <p className="orbit-muted m-0 py-10 text-center text-sm">{narrowed ? 'No turn in this period matches.' : 'No session had a turn in this period.'}</p>
            ) : asTable ? (
              <div className="max-h-[300px] overflow-auto">
                <table className="w-full text-right text-xs tabular-nums">
                  <thead className="text-aurora-text-muted"><tr>
                    <th scope="col" className="py-1.5 text-left font-medium">{report.bucket === 'day' ? 'Day' : 'Hour'}</th>
                    {ENDS.map((end) => <th key={end.id} scope="col" className="font-medium">{end.label}</th>)}
                    <th scope="col" className="font-medium">Tool calls</th>
                  </tr></thead>
                  <tbody>{report.series.map((bucket, index) => (bucket.turns ? (
                    <tr key={bucket.start} className="border-t border-aurora-border-default">
                      <th scope="row" className="py-1.5 text-left font-medium"><button type="button" className="cursor-pointer underline underline-offset-2" onClick={() => pickBucket(index)}>{bucketLabel(bucket, report.bucket, true)}</button></th>
                      {ENDS.map((end) => <td key={end.id}>{endsOf(bucket, end.id).toLocaleString()}</td>)}
                      <td>{bucket.tools.toLocaleString()}</td>
                    </tr>
                  ) : null))}</tbody>
                </table>
              </div>
            ) : <AgentActivityChart series={report.series} size={report.bucket} onPick={pickBucket} />}
          </div>
        </OrbitCard>

        <div className="grid items-start gap-4 lg:grid-cols-2">
          <OrbitCard title="Why turns failed">
            {report.reasons.length ? (
              <ul className="m-0 grid list-none gap-0.5 px-2 pb-3">
                {report.reasons.map(({ reason, turns }) => (
                  <CountLine key={reason} label={reasonText(reason)} count={turns} most={report.reasons[0].turns} tone="error" onOpen={canPick('reason') ? () => onSessions({ filter: { by: 'reason', key: reason, name: reasonText(reason) } }) : undefined} />
                ))}
                {totals.recovered ? <li className="orbit-muted px-2 pt-1 text-xs">Turns that went on and then finished are counted here too.</li> : null}
              </ul>
            ) : <p className="orbit-muted m-0 px-4 pb-4 text-sm">No turn failed.</p>}
          </OrbitCard>
          <OrbitCard title="What happened to agents">
            {events.length ? (
              <ul className="m-0 grid list-none gap-0.5 px-2 pb-3">
                {events.map(({ id, label, bad: isBad }) => <CountLine key={id} label={label} count={report.agents[id]} most={mostEvents} tone={isBad ? 'error' : 'accent'} />)}
              </ul>
            ) : <p className="orbit-muted m-0 px-4 pb-4 text-sm">No agent started or stopped.</p>}
            {ofTurns ? <p className="orbit-muted m-0 px-4 pb-4 text-xs">Of the sessions with the turns shown here, whichever turn it was in.</p> : null}
          </OrbitCard>
        </div>

        {report.problems.length ? (
          <OrbitCard title="Newest problems with agents">
            <ul className="m-0 grid list-none gap-0.5 px-2 pb-3">
              {report.problems.slice(0, PROBLEMS_SHOWN).map((problem, index) => {
                const session = problem.session
                const text = (
                  <>
                    <span className="orbit-muted w-40 shrink-0 text-left text-xs">{timeText(problem.at)}</span>
                    <span className="min-w-0 flex-1 text-left">{eventText(problem)}</span>
                    <span className="orbit-muted max-w-[40%] shrink-0 truncate text-xs">{session ? sessionName(problem) : null}{problem.labby ? ` on ${problem.labby}` : ''}</span>
                  </>
                )
                const look = 'flex w-full items-baseline gap-3 rounded-md px-2 py-1.5 text-sm text-aurora-text-primary'
                return (
                  <li key={`${problem.at}-${index}`}>
                    {session
                      ? <button type="button" className={`${look} cursor-pointer hover:bg-aurora-hover-bg`} onClick={() => onOpen({ session, labby: problem.labby ?? null })}>{text}</button>
                      : <div className={look}>{text}</div>}
                  </li>
                )
              })}
            </ul>
          </OrbitCard>
        ) : null}

        <Choices label="Split by" options={SPLITS.filter(({ id }) => id !== 'person' || everyone)} value={split} onChange={setSplit} />
        <OrbitTable
          columns={groupColumns(report.by, largest)}
          rows={report.groups}
          rowKey={(row) => JSON.stringify([row.key, row.label])}
          rowLabel={(row) => `${row.label ?? row.key ?? 'Not given'}, ${row.turns.toLocaleString()} turns. Show its sessions`}
          onOpen={canPick(report.by) ? (row) => onSessions({ filter: { by: report.by, key: row.key, name: row.label ?? row.key ?? 'Not given' } }) : undefined}
          inspect={false}
          minWidth={900}
          title="Turns"
          empty="No turn matches."
        />

        {report.tools.length ? (
          <>
            <OrbitTable
              columns={TOOL_COLUMNS}
              rows={allTools ? report.tools : report.tools.slice(0, TOOLS_SHOWN)}
              rowKey={(row) => row.tool}
              rowLabel={(row) => `${row.tool}, ${row.calls.toLocaleString()} calls. Show the sessions that used it`}
              onOpen={tool === undefined ? (row) => onSessions({ tool: row.tool }) : undefined}
              inspect={false}
              minWidth={640}
              title="Tools"
            />
            {report.tools.length > TOOLS_SHOWN ? <div><OrbitButton tone="ghost" onClick={() => setAllTools(!allTools)}>{allTools ? 'Show fewer tools' : `Show all ${report.tools.length.toLocaleString()} tools`}</OrbitButton></div> : null}
          </>
        ) : null}

        <p className="orbit-muted m-0 text-xs">
          {activityGaps(report).map((line) => `${line} `)}
          {report.more_groups > 0 ? `${report.more_groups.toLocaleString()} smaller lines are not listed, but the totals count them. ` : null}
          {report.recorded_from ? `Labby records this since ${new Date(report.recorded_from).toLocaleDateString(undefined, { dateStyle: 'medium' })}, for as long as 400 days. ` : null}
          Chats from before then, or brought over from another place, are listed under Sessions without numbers. Labby keeps only counts and times here, never what was said.
        </p>
      </div>
    </>
  )
}
