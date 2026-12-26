import { Bar, BarChart, CartesianGrid, XAxis, YAxis } from 'recharts'

import { ChartContainer, ChartTooltip } from '@/components/ui/chart'
import { bucketLabel, shortCount } from './agent-usage-numbers'

type Kind<Key extends string> = { id: Key; label: string; color: string }
type Size = 'hour' | 'day'

function Readout<Key extends string, Row extends { start: string }>({ active, payload, size, kinds, value, extra, turns }: {
  active?: boolean
  payload?: Array<{ payload: Row }>
  size: Size
  kinds: readonly Kind<Key>[]
  value: (row: Row, kind: Key) => string
  extra: (row: Row) => React.ReactNode
  turns: boolean
}): React.ReactElement | null {
  const row = active ? payload?.[0]?.payload : undefined
  if (!row) return null
  return (
    <div className={`grid min-w-40 gap-1.5 rounded-lg border border-aurora-border-strong bg-aurora-panel-strong px-3 py-2 text-xs shadow-xl${turns ? ' backdrop-blur-md' : ''}`}>
      <span className="text-aurora-text-muted">{bucketLabel(row, size, true)}</span>
      {[...kinds].reverse().map((kind) => (
        <span key={kind.id} className="flex items-center gap-2">
          <span aria-hidden="true" className="h-[3px] w-3 rounded-full" style={{ background: kind.color }} />
          <b className="tabular-nums text-aurora-text-primary">{value(row, kind.id)}</b>
          <span className="text-aurora-text-muted">{kind.label}</span>
        </span>
      ))}
      {extra(row)}
    </div>
  )
}

/** Chart presentation shared by the two reports. Callers own counts, unknown values and the meaning of a bucket. */
export function AgentReportChart<Key extends string, Row extends { start: string } & Record<Key, number | null>>({ rows, size, kinds, shown = kinds, stack, value, extra, onPick }: {
  rows: Row[]
  size: Size
  kinds: readonly Kind<Key>[]
  shown?: readonly Kind<Key>[]
  stack: 'turns' | 'tokens'
  value: (row: Row, kind: Key) => string
  extra: (row: Row) => React.ReactNode
  onPick?: (index: number) => void
}): React.ReactElement {
  const turns = stack === 'turns'
  return (
    <ChartContainer config={Object.fromEntries(kinds.map((kind) => [kind.id, { label: kind.label, color: kind.color }]))} className={turns ? 'aspect-auto h-[220px] w-full' : 'aspect-auto h-[240px] w-full'}>
      <BarChart data={rows} margin={{ left: 0, right: 0, top: 6, bottom: 0 }} maxBarSize={turns ? 24 : 48} accessibilityLayer={turns ? false : undefined}>
        <CartesianGrid vertical={false} stroke="var(--aurora-border-default)" />
        <XAxis dataKey="start" tickFormatter={(start: string) => bucketLabel({ start }, size)} tickLine={false} axisLine={false} minTickGap={28} />
        <YAxis width={44} tickFormatter={shortCount} tickLine={false} axisLine={false} tickCount={4} allowDecimals={turns ? false : undefined} />
        <ChartTooltip cursor={{ fill: 'var(--aurora-hover-bg)', opacity: 0.5 }} content={<Readout size={size} kinds={shown} value={value} extra={extra} turns={turns} />} />
        {shown.map((kind, index) => (
          <Bar key={kind.id} dataKey={kind.id} stackId={stack} fill={kind.color}
            stroke="var(--aurora-panel-medium)" strokeWidth={1}
            radius={index === shown.length - 1 ? [4, 4, 0, 0] : undefined} isAnimationActive={false}
            {...(onPick ? { cursor: 'pointer', onClick: (_, at: number) => onPick(at) } : {})}
          />
        ))}
      </BarChart>
    </ChartContainer>
  )
}
