'use client'

import type { ActivityBucket, ActivityReport } from '@/lib/api/agent-activity-client'
import { ENDS, endsOf } from './agent-activity-words'
import { AgentReportChart } from './agent-report-chart'

/** Turns over time by how they ended, one bar for each hour or day. */
export function AgentActivityChart({ series, size, onPick }: {
  series: ActivityBucket[]
  size: ActivityReport['bucket']
  onPick: (index: number) => void
}): React.ReactElement {
  const rows = series.map((bucket) => ({
    bucket, start: bucket.start, finished: endsOf(bucket, 'finished'), stopped: endsOf(bucket, 'stopped'), failed: endsOf(bucket, 'failed'),
  }))
  return <AgentReportChart rows={rows} size={size} kinds={ENDS} stack="turns" onPick={onPick}
    value={(row, kind) => row[kind].toLocaleString()}
    extra={({ bucket }) => bucket.running ? <span className="text-aurora-text-muted">{bucket.running.toLocaleString()} still run</span> : null}
  />
}
