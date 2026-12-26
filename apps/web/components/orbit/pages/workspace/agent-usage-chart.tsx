'use client'

import type { UsageBucket, UsageReport } from '@/lib/api/agent-usage-client'
import { fullCount, TOKEN_KINDS, tokensOf, type TokenKind } from './agent-usage-numbers'
import { AgentReportChart } from './agent-report-chart'

/** Tokens over time, one bar for each hour or day. */
export function AgentUsageChart({ series, size, shown }: {
  series: UsageBucket[]
  size: UsageReport['bucket']
  shown: ReadonlySet<TokenKind>
}): React.ReactElement {
  const rows = series.map((bucket) => ({
    bucket, start: bucket.start, input: tokensOf(bucket, 'input'), cached: tokensOf(bucket, 'cached'), output: tokensOf(bucket, 'output'),
  }))
  return <AgentReportChart rows={rows} size={size} kinds={TOKEN_KINDS} shown={TOKEN_KINDS.filter((kind) => shown.has(kind.id))} stack="tokens"
    value={({ bucket }, kind) => fullCount(bucket.turns === 0 ? 0 : tokensOf(bucket, kind))}
    extra={({ bucket }) => bucket.turns_unknown > 0 ? <span className="text-aurora-warn">{bucket.turns_unknown} of {bucket.turns} turns unknown</span> : null}
  />
}
