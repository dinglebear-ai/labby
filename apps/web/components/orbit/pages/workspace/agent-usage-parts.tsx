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
