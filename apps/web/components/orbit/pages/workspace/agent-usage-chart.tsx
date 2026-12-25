'use client'

import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from 'recharts'

import { ChartContainer, ChartTooltip, type ChartConfig } from '@/components/ui/chart'
import type { UsageBucket, UsageReport } from '@/lib/api/agent-usage-client'
import { bucketLabel, fullCount, shortCount, TOKEN_KINDS, tokensOf, type TokenKind } from './agent-usage-numbers'

const CONFIG: ChartConfig = Object.fromEntries(TOKEN_KINDS.map((kind) => [kind.id, { label: kind.label, color: kind.color }]))

type Row = Record<TokenKind, number | null> & { start: string; bucket: UsageBucket }

function Readout({ active, payload, size, shown }: {
  active?: boolean
  payload?: Array<{ payload: Row }>
  size: UsageReport['bucket']
  shown: ReadonlySet<TokenKind>
}): React.ReactElement | null {
  const bucket = active ? payload?.[0]?.payload.bucket : undefined
  if (!bucket) return null
  return (
    <div className="grid min-w-40 gap-1.5 rounded-lg border border-aurora-border-strong bg-aurora-panel-strong px-3 py-2 text-xs shadow-xl">
      <span className="text-aurora-text-muted">{bucketLabel(bucket, size, true)}</span>
      {[...TOKEN_KINDS].reverse().filter((kind) => shown.has(kind.id)).map((kind) => (
        <span key={kind.id} className="flex items-center gap-2">
          <span aria-hidden="true" className="h-[3px] w-3 rounded-full" style={{ background: kind.color }} />
          <b className="tabular-nums text-aurora-text-primary">{fullCount(bucket.turns === 0 ? 0 : tokensOf(bucket, kind.id))}</b>
          <span className="text-aurora-text-muted">{kind.label}</span>
        </span>
      ))}
      {bucket.turns_unknown > 0 ? <span className="text-aurora-warn">{bucket.turns_unknown} of {bucket.turns} turns unknown</span> : null}
    </div>
  )
}

/** Tokens over time, one bar for each hour or day. */
export function AgentUsageChart({ series, size, shown }: {
  series: UsageBucket[]
  size: UsageReport['bucket']
  shown: ReadonlySet<TokenKind>
}): React.ReactElement {
  const rows: Row[] = series.map((bucket) => ({
    bucket,
    start: bucket.start,
    input: tokensOf(bucket, 'input'),
    cached: tokensOf(bucket, 'cached'),
    output: tokensOf(bucket, 'output'),
  }))
  const kinds = TOKEN_KINDS.filter((kind) => shown.has(kind.id))
  return (
    <ChartContainer config={CONFIG} className="aspect-auto h-[240px] w-full">
      <BarChart data={rows} margin={{ left: 0, right: 0, top: 6, bottom: 0 }} maxBarSize={48}>
        <CartesianGrid vertical={false} stroke="var(--aurora-border-default)" />
        <XAxis
          dataKey="start"
          tickFormatter={(start: string) => bucketLabel({ start } as UsageBucket, size)}
          tickLine={false}
          axisLine={false}
          minTickGap={28}
        />
        <YAxis width={44} tickFormatter={shortCount} tickLine={false} axisLine={false} tickCount={4} />
        <ChartTooltip cursor={{ fill: 'var(--aurora-hover-bg)', opacity: 0.5 }} content={<Readout size={size} shown={shown} />} />
        {kinds.map((kind, index) => (
          <Bar
            key={kind.id}
            dataKey={kind.id}
            stackId="tokens"
            fill={kind.color}
            // The gap between two parts of a bar.
            stroke="var(--aurora-panel-medium)"
            strokeWidth={1}
            radius={index === kinds.length - 1 ? [4, 4, 0, 0] : undefined}
            isAnimationActive={false}
          />
        ))}
      </BarChart>
    </ChartContainer>
  )
}
