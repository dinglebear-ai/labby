'use client'

import * as React from 'react'
import useSWR from 'swr'
import { useSyncExternalStore } from 'react'

import { fetchActivityTimeline, fetchUsageSlice } from '@/lib/api/metrics-client'
import { retryFailedRead } from '@/lib/hooks/retry-failed-read'
import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { HourInspector } from './map-inspector'
import { normalizeGatewayApiBase } from '@/lib/api/gateway-config'
import { getBrowserSessionContextIdentity, getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { GatewayMap } from './gateway-map'
import { ALL_READ, mapRead, mapReadBoth, readError, useGatewayMapData, type GatewayMapData } from './use-gateway-map-data'

const HOUR = 3_600_000
/** The mock lifts the Activity core above its timeline. */
const ACTIVITY_CORE: [number, number] = [0.45, 0.36]

/** Area and line paths for a series in a 1000×100 box. */
export function seriesPaths(values: readonly number[], max: number): { line: string; area: string } {
  if (values.length === 0) return { line: '', area: '' }
  const step = values.length > 1 ? 1000 / (values.length - 1) : 0
  const y = (value: number) => (max > 0 ? 96 - (Math.max(0, value) / max) * 88 : 96)
  const points = values.map((value, index) => `${(index * step).toFixed(1)} ${y(value).toFixed(1)}`)
  const line = `M${points.join(' L')}`
  return { line, area: `${line} L${((values.length - 1) * step).toFixed(1)} 100 L0 100 Z` }
}

/** The server drawn dashed on the timeline: a degraded one among the series, else the busiest. */
export function flaggedServer(series: Record<string, number[]>, servers: GatewayMapData['servers']): string | null {
  const names = Object.keys(series)
  if (names.length === 0) return null
  const degraded = names.find((name) => servers.some((server) => server.name === name && server.connected && !server.healthy))
  return degraded ?? names[0]
}

/**
 * Observe's map page: the gateway map at one hour of the last 24, with the
 * timeline beneath it. Clicking an hour scrubs the map to that hour's calls
 * per server and per client.
 */
export function ActivityMap() {
  const base = useGatewayMapData()
  const epoch = useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const context = getBrowserSessionContextIdentity()
  const api = normalizeGatewayApiBase()
  const timeline = useSWR(['activity-timeline', api, context, epoch] as const, () => fetchActivityTimeline(), { refreshInterval: 60_000, ...retryFailedRead })
  const buckets = timeline.data?.buckets ?? []
  const [selected, setSelected] = React.useState<number | null>(null)
  const index = selected ?? Math.max(0, buckets.length - 1)
  // No hour to slice until the timeline has one. A clock-based stand-in would
  // be a new key, and so a new request, on every render.
  const since = buckets[index]?.ts
  // The timeline slides with the clock, so each poll moves every hour's start a
  // little. The same hour keeps its last answer until the moved one is read;
  // another hour, or another session, never borrows it.
  const place = JSON.stringify([api, context, epoch, index])
  const read = useSWR(
    since === undefined ? null : ['activity-slice', place, since] as const,
    async ([, at, from]) => ({ at, slice: await fetchUsageSlice(from, from + HOUR) }),
    { shouldRetryOnError: false, keepPreviousData: true },
  )
  const hour = read.data?.at === place ? read.data.slice : undefined

  const data = React.useMemo<GatewayMapData>(() => {
    const rows = new Map((hour?.upstreams ?? []).map((row) => [row.name, row]))
    const servers = base.servers.map((server) => {
      const row = rows.get(server.name)
      // Once the hour is read its latency replaces the last hour's, also when it has none.
      return { ...server, calls: row?.calls ?? 0, ...(hour ? { avgMs: row?.avgMs, p50Ms: row?.p50Ms } : {}) }
    })
    const seen = new Set(base.clients.map((client) => client.name))
    const extra = (hour?.clients ?? []).filter((client) => !seen.has(client.name)).map((client) => ({ key: `slice:${client.name}`, name: client.name }))
    // This map's calls are the slice's: known once the timeline named an hour and that hour was read.
    const timelineRead = mapRead(timeline)
    const slice = { data: hour, error: read.error }
    const calls = since === undefined ? timelineRead : mapReadBoth(timelineRead, mapRead(slice))
    const total = hour?.total ?? hour?.upstreams.reduce((sum, row) => sum + row.calls, 0)
    return {
      ...base,
      servers,
      // Never carry the rolling Home total into an Activity hour.
      totalCalls: total,
      p50Ms: total ? hour?.p50Ms : undefined,
      clients: [...base.clients, ...extra],
      error: calls === 'failed' ? readError(timeline, slice) : base.error ?? readError(timeline, slice),
      reads: { ...(base.reads ?? ALL_READ), calls },
      staleReads: [
        ...(base.staleReads ?? []).filter((source) => source !== 'calls'),
        ...(calls === 'ready' && [timeline, slice].some((read) => read.error) ? ['calls' as const] : []),
      ],
      retry: () => {
        base.retry?.()
        if (timeline.error) void timeline.mutate()
        if (read.error) void read.mutate()
      },
    }
  }, [base, since, hour, read, timeline])
  const clientCounts = React.useMemo(() => new Map((hour?.clients ?? []).map((client) => [client.name, client.calls])), [hour])

  const shell = useOptionalConsoleShell()
  /** Scrub the map to an hour and inspect it, as the prototype does. */
  const scrub = (next: number) => {
    if (!buckets[next]) return
    setSelected(next)
    const at = buckets[next]?.ts
    if (typeof at === 'number') shell?.setInspector(<HourInspector key={at} since={at} onClose={() => shell.setInspector(null)} />)
  }
  const max = buckets.reduce((top, bucket) => Math.max(top, bucket.calls), 0)
  const paths = seriesPaths(buckets.map((bucket) => bucket.calls), max)
  const flag = flaggedServer(timeline.data?.servers ?? {}, base.servers)
  const flagSeries = flag ? timeline.data?.servers[flag] ?? [] : []
  const flagMax = flagSeries.reduce((top, value) => Math.max(top, value), 0)
  const flagPaths = seriesPaths(flagSeries, flagMax)
  const cursorX = buckets.length > 1 ? (index / (buckets.length - 1)) * 1000 : 0
  const cursorY = max > 0 ? 96 - ((buckets[index]?.calls ?? 0) / max) * 88 : 96

  return (
    <>
      <GatewayMap data={data} labels="rate" clientCounts={clientCounts} hero={false} hint={false} coreAt={ACTIVITY_CORE} reserveBottom={330} />
      <section className="orbit-glass orbit-timeline" aria-label="Calls over the last 24 hours" data-activity-timeline>
        <div className="orbit-timeline-head">
          <span className="orbit-timeline-total">{timeline.data ? timeline.data.total.toLocaleString() : '—'}</span>
          <span className="orbit-timeline-legend">calls · 24 h</span>
          {flag ? <span className="orbit-timeline-legend flag">- - {flag}</span> : null}
          <span className="orbit-timeline-hint">Click any hour to scrub the map through time</span>
        </div>
        <svg
          viewBox="0 0 1000 100"
          preserveAspectRatio="none"
          role="slider"
          aria-label="Hour shown on the map"
          aria-valuemin={0}
          aria-valuemax={Math.max(0, buckets.length - 1)}
          aria-valuenow={index}
          aria-valuetext={buckets[index] ? new Date(buckets[index].ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : 'now'}
          tabIndex={0}
          onClick={(event) => {
            const box = event.currentTarget.getBoundingClientRect()
            const ratio = box.width > 0 ? (event.clientX - box.left) / box.width : 1
            scrub(Math.min(buckets.length - 1, Math.max(0, Math.round(ratio * (buckets.length - 1)))))
          }}
          onKeyDown={(event) => {
            if (event.key === 'ArrowLeft') scrub(Math.max(0, index - 1))
            if (event.key === 'ArrowRight') scrub(Math.min(buckets.length - 1, index + 1))
          }}
        >
          <path className="area" d={paths.area} />
          <path className="line" d={paths.line} />
          {flagSeries.length ? <path className="flag-line" d={flagPaths.line} /> : null}
          {buckets.length ? (
            <>
              <line className="cursor" x1={cursorX} x2={cursorX} y1={0} y2={100} />
              <circle className="cursor-dot" cx={cursorX} cy={cursorY} r={4} />
            </>
          ) : null}
        </svg>
        <div className="orbit-timeline-axis">
          {[0, 6, 12, 18].map((offset) => (
            <span key={offset}>{buckets[offset] ? new Date(buckets[offset].ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }) : '—'}</span>
          ))}
          <span>now</span>
        </div>
      </section>
    </>
  )
}
