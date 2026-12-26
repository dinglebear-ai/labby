import { bucketLabel } from './agent-usage-numbers'

/** One choice of a few, as chips. */
export function Choices<Id extends string | number>({ label, options, value, onChange }: {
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

/** One headline number. With `onOpen` it leads to the sessions behind it. */
export function Tile({ label, value, title, note, onOpen, openLabel }: {
  label: string
  value: string
  title?: string
  note?: string
  onOpen?: () => void
  openLabel?: string
}): React.ReactElement {
  return (
    <div className="orbit-card grid content-start gap-1 px-4 py-3.5">
      <dt className="text-xs font-medium text-aurora-text-muted">{label}</dt>
      <dd className="m-0 grid gap-0.5">
        <span className="text-xl font-bold text-aurora-text-primary" title={title}>
          {onOpen ? <button type="button" className="cursor-pointer text-left underline decoration-aurora-border-strong decoration-1 underline-offset-4 hover:decoration-current" aria-label={openLabel} onClick={onOpen}>{value}</button> : value}
        </span>
        {note ? <span className="text-xs text-aurora-text-muted">{note}</span> : null}
      </dd>
    </div>
  )
}

export const PERIODS = [
  { days: 0, label: 'Today' },
  { days: 6, label: '7 days' },
  { days: 29, label: '30 days' },
  { days: 89, label: '90 days' },
] as const

/** Coming back to a page reads it again once it is this old. */
export const FRESH_MS = 60_000

/** The native numbers table stays accessible, with every original bucket index available for drilldown. */
export function ReportNumbers<Key extends string, Bucket extends { start: string; turns: number }>({ series, size, kinds, value, lastLabel, lastValue, onPick }: {
  series: Bucket[]
  size: 'hour' | 'day'
  kinds: readonly { id: Key; label: string }[]
  value: (bucket: Bucket, kind: Key) => string
  lastLabel: string
  lastValue: (bucket: Bucket) => string
  onPick?: (index: number) => void
}): React.ReactElement {
  return (
    <div className="max-h-[300px] overflow-auto">
      <table className="w-full text-right text-xs tabular-nums">
        <thead className="text-aurora-text-muted"><tr>
          <th scope="col" className="py-1.5 text-left font-medium">{size === 'day' ? 'Day' : 'Hour'}</th>
          {kinds.map((kind) => <th key={kind.id} scope="col" className="font-medium">{kind.label}</th>)}
          <th scope="col" className="font-medium">{lastLabel}</th>
        </tr></thead>
        <tbody>{series.map((bucket, index) => bucket.turns > 0 ? (
          <tr key={bucket.start} className="border-t border-aurora-border-default">
            <th scope="row" className="py-1.5 text-left font-medium">{onPick ? <button type="button" className="cursor-pointer underline underline-offset-2" onClick={() => onPick(index)}>{bucketLabel(bucket, size, true)}</button> : bucketLabel(bucket, size, true)}</th>
            {kinds.map((kind) => <td key={kind.id}>{value(bucket, kind.id)}</td>)}
            <td>{lastValue(bucket)}</td>
          </tr>
        ) : null)}</tbody>
      </table>
    </div>
  )
}
