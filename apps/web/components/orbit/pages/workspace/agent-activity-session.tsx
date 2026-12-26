'use client'

import { useCallback } from 'react'
import { ArrowLeft } from 'lucide-react'

import { OrbitBadge, OrbitButton, OrbitCard, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import { readSession, type TurnActivity } from '@/lib/api/agent-activity-client'
import type { OpenSession } from './agent-activity-choice'
import { FailedRead } from './agent-activity-notes'
import { eventText, lengthText, outcomeOf, phaseOf, reasonText, sessionName, timeText } from './agent-activity-words'
import { costText, fullCount, shortCount } from './agent-usage-numbers'
import { Tile } from './agent-usage-parts'
import { useAnswer } from './use-answer'

const toolsText = (turn: TurnActivity): string => turn.tools.map((tool) => `${tool.tool} ×${tool.calls.toLocaleString()}${tool.failed ? ` (${tool.failed.toLocaleString()} failed)` : ''}`).join(', ')

/** In place of a number that a newer line has. */
const WentOn = (): React.ReactElement => <span className="orbit-muted" title="This turn went on after Labby restarted. The newer line above has the number of both.">above</span>

const COLUMNS: OrbitColumn<TurnActivity>[] = [
  { id: 'started', label: 'Started', width: '164px', render: (turn) => timeText(turn.started) },
  {
    id: 'outcome', label: 'How it ended', width: 'minmax(210px, 2fr)',
    render: (turn) => {
      const { label, tone } = outcomeOf(turn.outcome)
      const notes = [
        ...(turn.reason ? [reasonText(turn.reason)] : []),
        ...(turn.retries ? [`went on ${turn.retries === 1 ? 'once' : `${turn.retries.toLocaleString()} times`} after an error`] : []),
        ...(turn.subagent ? ['by a subagent'] : []),
      ].join(', ')
      return <span className="flex min-w-0 items-center gap-2"><OrbitBadge tone={tone}>{label}</OrbitBadge>{notes ? <span className="orbit-muted truncate text-xs" title={notes}>{notes}</span> : null}</span>
    },
  },
  { id: 'ran', label: 'Took', width: '86px', align: 'end', render: (turn) => <span className="tabular-nums">{lengthText(turn.ran_ms)}</span> },
  { id: 'waited', label: 'Waited', width: '76px', align: 'end', render: (turn) => <span className="tabular-nums">{turn.questions ? lengthText(turn.waited_ms) : '0'}</span> },
  { id: 'tools', label: 'Tools', width: 'minmax(130px, 1.4fr)', render: (turn) => <span className="block truncate text-xs" title={toolsText(turn)}>{toolsText(turn) || <span className="orbit-muted">none</span>}</span> },
  { id: 'model', label: 'Model', width: 'minmax(90px, 1fr)', render: (turn) => <span className="block truncate text-xs" title={turn.account_label ?? undefined}>{turn.model ?? 'not given'}</span> },
  { id: 'tokens', label: 'Tokens', width: '66px', align: 'end', render: (turn) => (turn.went_on ? <WentOn /> : <span className="tabular-nums" title={fullCount(turn.tokens)}>{shortCount(turn.tokens)}</span>) },
  { id: 'cost', label: 'Cost', width: '66px', align: 'end', render: (turn) => (turn.went_on ? <WentOn /> : <span className="tabular-nums">{costText(turn.cost_usd)}</span>) },
]

/** One session: its turns, tools and what happened to its agent. */
export function AgentActivitySession({ open, everyone, onBack }: { open: OpenSession; everyone: boolean; onBack: () => void }): React.ReactElement {
  const { session, labby } = open
  const read = useCallback((signal: AbortSignal) => readSession(session, labby, everyone, signal), [session, labby, everyone])
  const { answer: report, error, loading, load } = useAnswer(read, 'The session could not be read.')
  const back = <div><OrbitButton tone="ghost" icon={<ArrowLeft aria-hidden="true" />} onClick={onBack}>All sessions</OrbitButton></div>
  const failed = error ? <FailedRead message={error} old={report !== undefined} loading={loading} onRetry={load} /> : null
  if (!report) return <>{back}{failed ?? <p role="status" className="orbit-muted text-sm">Reading the session…</p>}</>
  const phase = report.phase ? phaseOf(report.phase, report.yours) : undefined
  const facts = [
    report.account_label ?? report.agent,
    report.person,
    labby ? `on ${labby}` : null,
    report.created ? `begun ${timeText(report.created)}` : null,
    report.changed ? `last changed ${timeText(report.changed)}` : null,
    report.kept === false ? 'deleted since' : null,
    report.kept === null ? 'its title and dates could not be read' : null,
  ].filter(Boolean).join(', ')
  return (
    <>
      {back}
      {failed}
      <div aria-busy={loading} className="grid gap-4 transition-opacity" style={{ opacity: loading || error ? 0.6 : 1 }}>
        <div className="grid gap-1">
          <div className="flex flex-wrap items-center gap-3">
            <h2 className="m-0 text-lg font-bold text-aurora-text-primary">{sessionName(report)}</h2>
            {phase ? <OrbitBadge tone={phase.tone}>{phase.label}</OrbitBadge> : null}
          </div>
          <p className="orbit-muted m-0 text-xs">{facts}</p>
          <p className="orbit-muted orbit-mono m-0 text-xs">{report.session}</p>
        </div>
        <dl aria-label="All its turns" className="m-0 grid grid-cols-2 gap-3 md:grid-cols-4">
          <Tile label="Tokens" value={shortCount(report.tokens)} title={fullCount(report.tokens)} />
          <Tile label="Cost at API prices" value={costText(report.cost_usd)} />
        </dl>
        <OrbitTable
          columns={COLUMNS}
          rows={report.turns}
          rowKey={(turn) => `${turn.started}-${report.turns.indexOf(turn)}`}
          inspect={false}
          minWidth={1060}
          trailingWidth="0px"
          title="Turns"
          empty="Labby has no record of its turns. It records them since this page exists, not those from before or from another place."
        />
        {report.more_turns ? <p className="orbit-muted m-0 text-xs">Only its newest {report.turns.length.toLocaleString()} turns are listed.</p> : null}
        {report.events.length ? (
          <OrbitCard title="What happened to its agent">
            <ul className="m-0 grid list-none gap-0.5 px-4 pb-4 text-sm">
              {report.events.map((event, index) => (
                <li key={`${event.at}-${index}`} className="flex items-baseline gap-3 py-1">
                  <span className="orbit-muted w-40 shrink-0 text-xs">{timeText(event.at)}</span><span>{eventText(event)}</span>
                </li>
              ))}
            </ul>
          </OrbitCard>
        ) : null}
      </div>
    </>
  )
}
