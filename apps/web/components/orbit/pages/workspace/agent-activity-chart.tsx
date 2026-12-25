'use client'

import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from 'recharts'

import { ChartContainer, ChartTooltip, type ChartConfig } from '@/components/ui/chart'
import type { ActivityBucket, ActivityReport } from '@/lib/api/agent-activity-client'
import { bucketLabel, shortCount } from './agent-usage-numbers'
import { ENDS, endsOf, type End } from './agent-activity-words'

const CONFIG: ChartConfig = Object.fromEntries(ENDS.map((end) => [end.id, { label: end.label, color: end.color }]))

type Row = Record<End, number> & { start: string; bucket: ActivityBucket }

function Readout({ active, payload, size }: {
  active?: boolean
  payload?: Array<{ payload: Row }>
  size: ActivityReport['bucket']
}): React.ReactElement | null {
  const row = active ? payload?.[0]?.payload : undefined
  if (!row) return null
  return (
    <div className="grid min-w-40 gap-1.5 rounded-lg border border-aurora-border-strong bg-aurora-panel-strong px-3 py-2 text-xs shadow-xl backdrop-blur-md">
      <span className="text-aurora-text-muted">{bucketLabel(row, size, true)}</span>
      {[...ENDS].reverse().map((end) => (
        <span key={end.id} className="flex items-center gap-2">
          <span aria-hidden="true" className="h-[3px] w-3 rounded-full" style={{ background: end.color }} />
          <b className="tabular-nums text-aurora-text-primary">{row[end.id].toLocaleString()}</b>
          <span className="text-aurora-text-muted">{end.label}</span>
        </span>
      ))}
      {row.bucket.running ? <span className="text-aurora-text-muted">{row.bucket.running.toLocaleString()} still run</span> : null}
    </div>
  )
}

/** Turns over time by how they ended, one bar for each hour or day. */
export function AgentActivityChart({ series, size, onPick }: {
  series: ActivityBucket[]
  size: ActivityReport['bucket']
  onPick: (index: number) => void
}): React.ReactElement {
  const rows: Row[] = series.map((bucket) => ({
    bucket, start: bucket.start, finished: endsOf(bucket, 'finished'), stopped: endsOf(bucket, 'stopped'), failed: endsOf(bucket, 'failed'),
  }))
  return (
    <ChartContainer config={CONFIG} className="aspect-auto h-[220px] w-full">
      <BarChart data={rows} margin={{ left: 0, right: 0, top: 6, bottom: 0 }} maxBarSize={24} accessibilityLayer={false}>
        <CartesianGrid vertical={false} stroke="var(--aurora-border-default)" />
        <XAxis dataKey="start" tickFormatter={(start: string) => bucketLabel({ start }, size)} tickLine={false} axisLine={false} minTickGap={28} />
        <YAxis width={44} tickFormatter={shortCount} tickLine={false} axisLine={false} tickCount={4} allowDecimals={false} />
        <ChartTooltip cursor={{ fill: 'var(--aurora-hover-bg)', opacity: 0.5 }} content={<Readout size={size} />} />
        {ENDS.map((end, index) => (
          <Bar
            key={end.id}
            dataKey={end.id}
            stackId="turns"
            fill={end.color}
            // The gap between two parts of a bar.
            stroke="var(--aurora-panel-medium)"
            strokeWidth={1}
            radius={index === ENDS.length - 1 ? [4, 4, 0, 0] : undefined}
            isAnimationActive={false}
            cursor="pointer"
            onClick={(_, at: number) => onPick(at)}
          />
        ))}
      </BarChart>
    </ChartContainer>
  )
}
