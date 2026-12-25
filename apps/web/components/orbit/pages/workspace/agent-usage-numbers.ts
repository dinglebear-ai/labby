import type { TokenUse, UsageBucket, UsageReport } from '@/lib/api/agent-usage-client'

/** The kinds of token the page tells apart, in the order they are stacked. */
export const TOKEN_KINDS = [
  { id: 'input', label: 'New input', color: 'var(--usage-input)' },
  { id: 'cached', label: 'Cached input', color: 'var(--usage-cached)' },
  { id: 'output', label: 'Output', color: 'var(--usage-output)' },
] as const

export type TokenKind = (typeof TOKEN_KINDS)[number]['id']

/** What is known of `a` and `b` together; null when nothing is. */
function add(a: number | null, b: number | null): number | null {
  return a === null ? b : b === null ? a : a + b
}

/** Input is new when it did not come from the cache, whether or not it was then written to it. */
export function tokensOf(use: TokenUse, kind: TokenKind): number | null {
  if (kind === 'cached') return use.cache_read_tokens
  if (kind === 'output') return use.output_tokens
  return add(use.input_tokens, use.cache_write_tokens)
}

const COMPACT = new Intl.NumberFormat(undefined, { notation: 'compact', maximumFractionDigits: 1 })

/** A count in short, such as 1.2M. */
export const shortCount = (count: number | null): string => (count === null ? 'unknown' : COMPACT.format(count))

/** A count in full, such as 1,234,567. */
export const fullCount = (count: number | null): string => (count === null ? 'unknown' : count.toLocaleString())

export function costText(cost: number | null): string {
  if (cost === null) return 'unknown'
  if (cost > 0 && cost < 0.01) return 'under $0.01'
  return '$' + cost.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 })
}

const turns = (count: number, one: string, more: string): string[] =>
  count === 0 ? [] : [count === 1 ? `1 turn ${one}` : `${count.toLocaleString()} turns ${more}`]

/** What the numbers of a report leave out, in words. */
export function gaps(report: UsageReport): string[] {
  const { totals } = report
  return [
    ...turns(totals.turns_unknown, 'is not in the token counts, because its agent did not say what it used.', 'are not in the token counts, because their agent did not say what they used.'),
    ...turns(totals.turns_partial, 'is counted only in part, because Labby stopped while it ran or one of its reports could not be read.', 'are counted only in part, because Labby stopped while they ran or one of their reports could not be read.'),
    ...turns(report.turns_lost, 'is missing, because its use could not be saved for too long.', 'are missing, because their use could not be saved for too long.'),
    ...turns(totals.turns_running, 'is still running and is counted as it reports.', 'are still running and are counted as they report.'),
  ]
}

/** When a bucket began, as the axis and the readout say it. */
export function bucketLabel(bucket: UsageBucket, size: UsageReport['bucket'], long = false): string {
  const start = new Date(bucket.start)
  if (size === 'day') return start.toLocaleDateString(undefined, { month: 'short', day: 'numeric', ...(long ? { weekday: 'short' } : {}) })
  return start.toLocaleTimeString(undefined, { hour: 'numeric', ...(long ? { minute: '2-digit', month: 'short', day: 'numeric' } : {}) })
}

/** The day this many days before `now`, where the reader is, such as 2026-12-25. */
export function dayBefore(now: Date, days: number): string {
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate() - days)
  const two = (part: number): string => String(part).padStart(2, '0')
  return `${day.getFullYear()}-${two(day.getMonth() + 1)}-${two(day.getDate())}`
}
