'use client'

import { useSearchParams } from 'next/navigation'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { X } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitPageHead } from '@/components/orbit/orbit-page'
import { useBrowserSession } from '@/lib/auth/session'
import { addressOf, placeOf, type ActivityChoice, type OpenSession, type Place, type SessionFilter, type View } from './agent-activity-choice'
import { AgentActivityNow } from './agent-activity-now'
import { AgentActivityOverview } from './agent-activity-overview'
import { AgentActivitySession } from './agent-activity-session'
import { AgentActivitySessions, ALL_TIME } from './agent-activity-sessions'
import { dimensionName } from './agent-activity-words'
import { AgentUsagePage } from './agent-usage-page'
import { Choices, PERIODS } from './agent-usage-parts'

const VIEWS: ReadonlyArray<{ id: View; label: string }> = [
  { id: 'overview', label: 'Overview' },
  { id: 'sessions', label: 'Sessions' },
  { id: 'tokens', label: 'Tokens and cost' },
]

/** Workspace › Agent usage: what every agent session does and did, and what it used. */
export function AgentActivityPage(): React.ReactElement {
  const login = useBrowserSession()
  // The server lets nobody else see other people's sessions or linked Labbys.
  const seesAll = login.status === 'authenticated' && login.isAdmin === true && login.isConfiguredAdmin === true
  const [place, setPlace] = useState<Place>(() => placeOf(''))
  const [days, setDays] = useState<number>(6)
  /** The list begins with every session there is. */
  const [listDays, setListDays] = useState<number>(ALL_TIME)
  const [filters, setFilters] = useState<SessionFilter[]>([])
  const [tool, setTool] = useState<string>()
  const [recorded, setRecorded] = useState(false)
  const [span, setSpan] = useState<ActivityChoice['span']>()

  // Changes with the browser's back button and with a link to this page.
  const params = useSearchParams()
  useEffect(() => { setPlace(placeOf(window.location.search)) }, [params])

  const go = useCallback((next: Place, instead = false): void => {
    const address = `${window.location.pathname}${addressOf(next)}`
    if (instead) window.history.replaceState(null, '', address)
    else window.history.pushState(null, '', address)
    setPlace(next)
  }, [])

  const { view, open } = place
  const [everyone, linked] = [place.everyone && seesAll, place.linked && seesAll]
  const shownDays = view === 'sessions' ? listDays : days
  const choice = useMemo<ActivityChoice>(() => ({ days: shownDays, span, everyone, linked, filters, tool, recorded }), [shownDays, span, everyone, linked, filters, tool, recorded])
  const show = (next: View): void => go({ ...place, view: next, open: undefined })
  const openOne = ({ session, labby }: OpenSession): void => go({ ...place, view: 'sessions', open: { session, labby } })

  function sessionsOf(more: { filter?: SessionFilter; tool?: string; span?: ActivityChoice['span'] }): void {
    const { filter } = more
    if (filter) setFilters([...filters.filter((other) => other.by !== filter.by), filter])
    if (more.tool !== undefined) setTool(more.tool)
    if (more.span) setSpan(more.span)
    setListDays(days)
    setRecorded(true)
    show('sessions')
  }

  function showEveryone(next: boolean): void {
    if (!next) setFilters(filters.filter((filter) => filter.by !== 'person'))
    go({ ...place, everyone: next }, true)
  }

  const views = <Choices label="View" options={VIEWS} value={view} onChange={show} />
  if (view === 'tokens') return <AgentUsagePage views={views} />

  const removable = [
    ...filters.map((filter) => ({ id: filter.by as string, label: dimensionName(filter.by), name: filter.name, remove: () => setFilters(filters.filter((other) => other !== filter)) })),
    ...(tool === undefined ? [] : [{ id: 'tool', label: 'Tool', name: tool, remove: () => setTool(undefined) }]),
    ...(recorded && view === 'sessions' ? [{ id: 'recorded', label: 'Only', name: 'with recorded turns', remove: () => setRecorded(false) }] : []),
    ...(span ? [{ id: 'span', label: 'Time', name: span.label, remove: () => setSpan(undefined) }] : []),
  ]
  const periods = PERIODS.map(({ days: id, label }) => ({ id: id as number, label }))
  const pickDays = (next: number): void => {
    setSpan(undefined)
    if (view === 'sessions') setListDays(next)
    else setDays(next)
  }

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Agent usage' }]} />
      <div className="orbit-page">
        <OrbitPageHead eyebrow="Workspace" title="Agent usage" sub="What every agent session does and did: what runs, what waits, what failed and what it used." />
        {views}
        {open ? <AgentActivitySession key={JSON.stringify(open)} open={open} everyone={everyone} onBack={() => show('sessions')} /> : (
          <>
            <div className="orbit-toolbar">
              <Choices label="Period" options={view === 'sessions' ? [...periods, { id: ALL_TIME, label: 'All time' }] : periods} value={span ? Number.NaN : shownDays} onChange={pickDays} />
              {removable.map(({ id, label, name, remove }) => (
                <button key={id} type="button" className="orbit-filter-chip" aria-label={`Stop showing only ${id === 'recorded' ? name : `${label.toLowerCase()} ${name}`}`} onClick={remove}>
                  {label}: <span className="max-w-52 truncate text-aurora-text-primary">{name}</span><X size={13} aria-hidden="true" />
                </button>
              ))}
              {seesAll ? (
                <div className="orbit-toolbar-extra">
                  <Choices label="Whose sessions" options={[{ id: 'mine', label: 'My sessions' }, { id: 'everyone', label: 'Everyone' }]} value={everyone ? 'everyone' : 'mine'} onChange={(id) => showEveryone(id === 'everyone')} />
                  <Choices label="Where" options={[{ id: 'here', label: 'This Labby' }, { id: 'linked', label: 'All my Labbys' }]} value={linked ? 'linked' : 'here'} onChange={(id) => go({ ...place, linked: id === 'linked' }, true)} />
                </div>
              ) : null}
            </div>
            {view === 'overview' ? (
              <>
                <AgentActivityNow everyone={everyone} linked={linked} onOpen={openOne} />
                <AgentActivityOverview choice={choice} onSessions={sessionsOf} onOpen={openOne} />
              </>
            ) : <AgentActivitySessions choice={choice} onOpen={openOne} />}
          </>
        )}
      </div>
    </>
  )
}
