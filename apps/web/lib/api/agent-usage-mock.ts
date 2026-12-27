import type { TokenUse, UsageGroup, UsageQuery, UsageReport } from './agent-usage-client.ts'

/** Made-up use for the mock build. */
const NAMES: Record<UsageQuery['by'], string[]> = {
  person: ['ann@example.com', 'bob@example.com'],
  machine: ['This Labby', 'Linked Labby 4f1c02aa'],
  account: ['personal (Claude)', 'work (Codex)', 'No account'],
  pool: ['Claude accounts', 'No pool'],
  agent: ['Claude', 'Codex'],
  model: ['claude-opus-5-6', 'claude-haiku-5-5', 'Model not given'],
  chat: ['Fix the export button', 'Plan the release', 'Chat with no title (9c1d20ee)', 'Review the login page'],
}

const NOTHING: TokenUse = {
  input_tokens: null, cache_read_tokens: null, cache_write_tokens: null, output_tokens: null, total_tokens: null,
  turns: 0, turns_running: 0, turns_unknown: 0, turns_partial: 0, cost_usd: null, turns_without_cost: 0,
}

function used(size: number): TokenUse {
  const [input, read, write, output] = [size * 900, size * 21_000, size * 2_600, size * 1_300].map(Math.round)
  return {
    ...NOTHING,
    input_tokens: input, cache_read_tokens: read, cache_write_tokens: write, output_tokens: output,
    total_tokens: input + read + write + output, turns: Math.ceil(size), cost_usd: size * 0.047,
  }
}

export function mockUsageReport(query: UsageQuery): UsageReport {
  const now = new Date()
  const first = new Date(`${query.since}T00:00:00`)
  const days = Math.round((now.getTime() - first.getTime()) / 86_400_000)
  const hourly = days < 2
  const step = hourly ? 3_600_000 : 86_400_000
  const series = Array.from({ length: Math.ceil((now.getTime() - first.getTime()) / step) }, (_, index) => {
    const size = [0, 14, 22, 9, 31, 26, 4][(index * 5 + 3) % 7]
    return { start: new Date(first.getTime() + index * step).toISOString(), ...(size ? used(size) : NOTHING) }
  })
  const all = used(series.reduce((sum, bucket) => sum + bucket.turns, 0))
  const names = NAMES[query.by]
  const groups = names.map((name, index): UsageGroup => {
    const none = name.startsWith('No ') || name === 'Model not given'
    const use = none ? { ...NOTHING, turns: 2, turns_unknown: 2, turns_without_cost: 2 } : used(all.turns / 2 ** (index + 1))
    return { ...use, key: none ? null : name, name, yours: query.by !== 'person' || index === 0 }
  })
  return {
    since: first.toISOString(), until: now.toISOString(), by: query.by, bucket: hourly ? 'hour' : 'day',
    totals: { ...all, turns_unknown: 2, turns_without_cost: 2 }, groups, more_groups: 0, series,
    recorded_from: '2026-12-01T09:00:00Z', turns_lost: 0, recording: { ok: true, waiting: 0 }, everyone: query.everyone,
  }
}
