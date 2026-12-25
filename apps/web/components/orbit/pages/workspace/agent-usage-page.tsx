'use client'

import dynamic from 'next/dynamic'
import { useCallback, useEffect, useRef, useState } from 'react'
import { CircleAlert, RefreshCw, X } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitBanner, OrbitButton, OrbitCard, OrbitMeter, OrbitPageHead, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import { AgentAccountsApiError } from '@/lib/api/agent-accounts-client'
import { readUsageReport, type TokenUse, type UsageDimension, type UsageGroup, type UsageReport } from '@/lib/api/agent-usage-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { useBrowserSession } from '@/lib/auth/session'
import { getErrorMessage } from '@/lib/utils'
import { bucketLabel, costText, dayBefore, fullCount, gaps, shortCount, TOKEN_KINDS, tokensOf, type TokenKind } from './agent-usage-numbers'
import { AgentPlanUseCard } from './agent-plan-use-card'

const AgentUsageChart = dynamic(() => import('./agent-usage-chart').then((module) => module.AgentUsageChart), {
  loading: () => <div className="h-[240px]" />,
})

const PERIODS = [
  { days: 0, label: 'Today' },
  { days: 6, label: '7 days' },
  { days: 29, label: '30 days' },
  { days: 89, label: '90 days' },
] as const

const SPLITS: ReadonlyArray<{ id: UsageDimension; label: string; one: string }> = [
  { id: 'person', label: 'People', one: 'Person' },
  { id: 'model', label: 'Models', one: 'Model' },
  { id: 'agent', label: 'Agents', one: 'Agent' },
  { id: 'account', label: 'Accounts', one: 'Account' },
  { id: 'pool', label: 'Pools', one: 'Pool' },
  { id: 'chat', label: 'Chats', one: 'Chat' },
  { id: 'machine', label: 'Machines', one: 'Machine' },
]

const nameOf = (split: UsageDimension): string => SPLITS.find(({ id }) => id === split)?.one ?? split

/** Coming back to the page reads it again once it is this old. */
const FRESH_MS = 60_000

/** One value the report is narrowed to. */
type Filter = { by: UsageDimension; key: string | null; name: string }

function failure(reason: unknown): string {
  return reason instanceof AgentAccountsApiError && reason.status === 404
    ? 'This gateway does not run agent chats, so it records no token use.'
    : getErrorMessage(reason, 'The token use could not be read.')
}

function Choices<Id extends string | number>({ label, options, value, onChange }: {
  label: string
  options: ReadonlyArray<{ id: Id; label: string }>
  value: Id
  onChange: (id: Id) => void
}): React.ReactElement {
  return (
    <div className="orbit-chips" role="group" aria-label={label}>
      {options.map((option) => (
        <button key={option.id} type="button" className="orbit-filter-chip" aria-pressed={option.id === value} onClick={() => onChange(option.id)}>{option.label}</button>
      ))}
    </div>
  )
}

function Tile({ label, value, title, note }: { label: string; value: string; title?: string; note?: string }): React.ReactElement {
  return (
    <div className="orbit-card grid content-start gap-1 px-4 py-3.5">
      <dt className="text-xs font-medium text-aurora-text-muted">{label}</dt>
      <dd className="m-0 grid gap-0.5">
        <span className="text-xl font-bold text-aurora-text-primary" title={title}>{value}</span>
        {note ? <span className="text-xs text-aurora-text-muted">{note}</span> : null}
      </dd>
    </div>
  )
}

const count = (value: number | null): React.ReactElement => (
  <span className={`tabular-nums${value === null ? ' text-aurora-text-muted' : ''}`} title={value === null ? 'No turn told this' : fullCount(value)}>{shortCount(value)}</span>
)

/** Says when a cost leaves some turns out. */
function costNote(use: TokenUse): string | undefined {
  if (use.cost_usd === null || use.turns_without_cost === 0) return undefined
  return `without ${use.turns_without_cost.toLocaleString()} of ${use.turns.toLocaleString()} turns`
}

function columns(split: UsageDimension, largest: number): OrbitColumn<UsageGroup>[] {
  const tokens = TOKEN_KINDS.map((kind): OrbitColumn<UsageGroup> => ({
    id: kind.id, label: kind.label, width: '108px', align: 'end', render: (row) => count(tokensOf(row, kind.id)),
  }))
  return [
    { id: 'name', label: nameOf(split), width: 'minmax(150px, 1.6fr)', render: (row) => <span className="block truncate" title={row.name}>{row.name}</span> },
    { id: 'share', label: 'Share', width: 'minmax(80px, 1fr)', render: (row) => <OrbitMeter value={row.total_tokens ?? 0} max={largest} /> },
    ...tokens,
    { id: 'total', label: 'Total', width: '80px', align: 'end', render: (row) => <b>{count(row.total_tokens)}</b> },
    {
      id: 'turns', label: 'Turns', width: '84px', align: 'end',
      render: (row) => (
        <span className="tabular-nums" title={row.turns_unknown ? `${row.turns_unknown.toLocaleString()} of them did not say what they used` : undefined}>
          {row.turns.toLocaleString()}{row.turns_unknown ? <span className="text-aurora-warn"> *</span> : null}
        </span>
      ),
    },
    {
      id: 'cost', label: 'Cost', width: '92px', align: 'end',
      render: (row) => <span className={`tabular-nums${row.cost_usd === null ? ' text-aurora-text-muted' : ''}`} title={costNote(row)}>{costText(row.cost_usd)}{costNote(row) ? ' +' : ''}</span>,
    },
  ]
}

/** Workspace › Agent usage: who used how many tokens in agent chats. */
export function AgentUsagePage(): React.ReactElement {
  const session = useBrowserSession()
  const admin = session.status === 'authenticated' && session.isAdmin === true
  // The server lets nobody else see other people's use.
  const seesEveryone = admin && session.status === 'authenticated' && session.isConfiguredAdmin === true
  const [days, setDays] = useState<number>(6)
  const [everyone, setEveryone] = useState(false)
  const [split, setSplit] = useState<UsageDimension>('model')
  const [filters, setFilters] = useState<Filter[]>([])
  const [shown, setShown] = useState<ReadonlySet<TokenKind>>(() => new Set(TOKEN_KINDS.map((kind) => kind.id)))
  const [asTable, setAsTable] = useState(false)
  const [report, setReport] = useState<UsageReport>()
  const [error, setError] = useState<string>()
  const [loading, setLoading] = useState(true)
  const readAt = useRef(0)
  const reading = useRef<AbortController>(undefined)

  const load = useCallback(async (): Promise<void> => {
    reading.current?.abort()
    const controller = new AbortController()
    reading.current = controller
    readAt.current = Date.now()
    setLoading(true)
    try {
      const read = await readUsageReport({
        since: dayBefore(new Date(), days),
        by: split,
        only: Object.fromEntries(filters.map((filter) => [filter.by, filter.key])),
        everyone,
        time_zone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      }, controller.signal)
      if (controller.signal.aborted) return
      setReport(read)
      setError(undefined)
    } catch (reason) {
      if (controller.signal.aborted || isAbortError(reason)) return
      setError(failure(reason))
    }
    setLoading(false)
  }, [days, everyone, filters, split])

  useEffect(() => {
    void load()
    return () => reading.current?.abort()
  }, [load])

  useEffect(() => {
    const onFocus = (): void => { if (Date.now() - readAt.current > FRESH_MS) void load() }
    window.addEventListener('focus', onFocus)
    return () => window.removeEventListener('focus', onFocus)
  }, [load])

  const splits = SPLITS.filter(({ id }) => (id !== 'person' || everyone) && !filters.some((filter) => filter.by === id))

  function showEveryone(next: boolean): void {
    setEveryone(next)
    setFilters(next ? filters : filters.filter((filter) => filter.by !== 'person'))
    if (next && !filters.some((filter) => filter.by === 'person')) setSplit('person')
    else if (split === 'person') setSplit('model')
  }

  function narrow(row: UsageGroup): void {
    if (!report) return
    const next = [...filters, { by: report.by, key: row.key, name: row.name }]
    const free = SPLITS.filter(({ id }) => (id !== 'person' || everyone) && !next.some((filter) => filter.by === id))
    setFilters(next)
    setSplit((free.find(({ id }) => id === 'model') ?? free.find(({ id }) => id === 'chat') ?? free[0])?.id ?? split)
  }

  function toggle(kind: TokenKind): void {
    const next = new Set(shown)
    if (!next.delete(kind)) next.add(kind)
    if (next.size) setShown(next)
  }

  const totals = report?.totals
  const missing = report ? gaps(report) : []
  const canNarrow = report ? !filters.some((filter) => filter.by === report.by) : false
  const tiles = totals ? (
    <dl aria-label="Totals" className="m-0 grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
      <Tile label="All tokens" value={shortCount(totals.total_tokens)} title={fullCount(totals.total_tokens)} />
      <Tile
        label="New input"
        value={shortCount(tokensOf(totals, 'input'))}
        title={fullCount(tokensOf(totals, 'input'))}
        note={totals.cache_write_tokens ? `${shortCount(totals.cache_write_tokens)} went to the cache` : undefined}
      />
      <Tile label="Cached input" value={shortCount(totals.cache_read_tokens)} title={fullCount(totals.cache_read_tokens)} />
      <Tile label="Output" value={shortCount(totals.output_tokens)} title={fullCount(totals.output_tokens)} />
      <Tile label="Turns" value={totals.turns.toLocaleString()} />
      <Tile label="Cost at API prices" value={costText(totals.cost_usd)} note={costNote(totals)} />
    </dl>
  ) : null

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Agent usage' }]} />
      <div className="orbit-page">
        <OrbitPageHead
          eyebrow="Workspace"
          title="Agent usage"
          sub="How many tokens agent chats on this gateway used, and whose they were."
          actions={<OrbitButton icon={<RefreshCw aria-hidden="true" className={loading ? 'animate-spin' : undefined} />} disabled={loading} onClick={() => void load()}>Refresh</OrbitButton>} />
        <div className="orbit-toolbar">
          <Choices label="Period" options={PERIODS.map(({ days: id, label }) => ({ id, label }))} value={days} onChange={setDays} />
          {filters.map((filter) => (
            <button key={filter.by} type="button" className="orbit-filter-chip" aria-label={`Stop showing only ${nameOf(filter.by).toLowerCase()} ${filter.name}`} onClick={() => setFilters(filters.filter((other) => other !== filter))}>
              {nameOf(filter.by)}: <span className="max-w-52 truncate text-aurora-text-primary">{filter.name}</span><X size={13} aria-hidden="true" />
            </button>
          ))}
          {seesEveryone ? (
            <div className="orbit-toolbar-extra">
              <Choices label="Whose use" options={[{ id: 'mine', label: 'My use' }, { id: 'everyone', label: 'Everyone' }]} value={everyone ? 'everyone' : 'mine'} onChange={(id) => showEveryone(id === 'everyone')} />
            </div>
          ) : null}
        </div>

        {error ? (
          <div role="alert" className="orbit-banner">
            <CircleAlert size={16} aria-hidden="true" className="shrink-0 text-aurora-error" />
            <span className="orbit-banner-text"><b>{error}</b>{report ? <> <span className="orbit-muted">The numbers below are from before and may not match what you picked.</span></> : null}</span>
            <span className="orbit-banner-action"><OrbitButton disabled={loading} onClick={() => void load()}>Try again</OrbitButton></span>
          </div>
        ) : null}
        {report && !report.recording.ok ? (
          <OrbitBanner title="Labby cannot save token use right now.">
            {report.recording.message ? `${report.recording.message} ` : null}
            {report.recording.waiting > 0 ? `${report.recording.waiting.toLocaleString()} turns wait and are counted here. Labby keeps trying.` : 'Labby keeps trying.'}
          </OrbitBanner>
        ) : null}

        {!report && !error ? <p role="status" className="orbit-muted text-sm">Reading token use…</p> : null}
        {report && totals ? (
          <div aria-busy={loading} className="grid gap-4 transition-opacity" style={{ opacity: loading || error ? 0.6 : 1 }}>
            {tiles}
            {missing.length ? (
              <ul aria-label="What the numbers leave out" className="orbit-muted m-0 grid list-none gap-1 p-0 text-xs">
                {missing.map((line) => <li key={line}>{line}</li>)}
              </ul>
            ) : null}

            <OrbitCard
              title={`Tokens by ${report.bucket}`}
              actions={<div className="flex flex-wrap items-center justify-end gap-2">
                {TOKEN_KINDS.map((kind) => (
                  <button key={kind.id} type="button" className="orbit-filter-chip" aria-pressed={shown.has(kind.id)} title={shown.has(kind.id) ? `Hide ${kind.label.toLowerCase()}` : `Show ${kind.label.toLowerCase()}`} onClick={() => toggle(kind.id)}>
                    <span aria-hidden="true" className="size-2.5 rounded-sm" style={{ background: kind.color, opacity: shown.has(kind.id) ? 1 : 0.35 }} />{kind.label}
                  </button>
                ))}
                <OrbitButton tone="ghost" aria-pressed={asTable} onClick={() => setAsTable(!asTable)}>{asTable ? 'Show chart' : 'Show numbers'}</OrbitButton>
              </div>}
            >
              <div className="px-4 pb-4">
                {totals.turns === 0 ? (
                  <p className="orbit-muted m-0 py-10 text-center text-sm">{filters.length ? 'No turn in this period matches.' : 'No agent chat ran in this period.'}</p>
                ) : asTable ? (
                  <div className="max-h-[300px] overflow-auto">
                    <table className="w-full text-right text-xs tabular-nums">
                      <thead className="text-aurora-text-muted"><tr>
                        <th scope="col" className="py-1.5 text-left font-medium">{report.bucket === 'day' ? 'Day' : 'Hour'}</th>
                        {TOKEN_KINDS.map((kind) => <th key={kind.id} scope="col" className="font-medium">{kind.label}</th>)}
                        <th scope="col" className="font-medium">Turns</th>
                      </tr></thead>
                      <tbody>{report.series.filter((bucket) => bucket.turns > 0).map((bucket) => (
                        <tr key={bucket.start} className="border-t border-aurora-border-default">
                          <th scope="row" className="py-1.5 text-left font-medium">{bucketLabel(bucket, report.bucket, true)}</th>
                          {TOKEN_KINDS.map((kind) => <td key={kind.id}>{fullCount(tokensOf(bucket, kind.id))}</td>)}
                          <td>{bucket.turns.toLocaleString()}</td>
                        </tr>
                      ))}</tbody>
                    </table>
                  </div>
                ) : <AgentUsageChart series={report.series} size={report.bucket} shown={shown} />}
              </div>
            </OrbitCard>

            <Choices label="Split by" options={splits} value={split} onChange={setSplit} />
            <OrbitTable
              columns={columns(report.by, Math.max(0, ...report.groups.map((group) => group.total_tokens ?? 0)))}
              rows={report.groups}
              rowKey={(row) => JSON.stringify(row.key)}
              rowLabel={(row) => `${row.name}, ${fullCount(row.total_tokens)} tokens. Show only this`}
              onOpen={canNarrow ? narrow : undefined}
              inspect={false}
              minWidth={1000}
              title="Agent usage"
              empty="Nothing was used."
            />
            <p className="orbit-muted m-0 text-xs">
              {report.more_groups > 0 ? `${report.more_groups.toLocaleString()} smaller lines are not listed, but the totals count them. ` : null}
              {totals.cost_usd !== null ? 'Costs are the agents’ own estimates at API prices, which a Claude or Codex plan does not charge. ' : null}
              {report.by === 'model' && totals.cost_usd !== null && report.groups.some((group) => group.turns_without_cost > totals.turns_without_cost) ? 'A turn that used several models has one cost, which counts in the total and for none of them. ' : null}
              {report.recorded_from ? `Labby records token use since ${new Date(report.recorded_from).toLocaleDateString(undefined, { dateStyle: 'medium' })}. ` : null}
              A subagent’s tokens count for the chat that started it.
            </p>
          </div>
        ) : null}
        {seesEveryone && !everyone ? <AgentPlanUseCard /> : null}
      </div>
    </>
  )
}
