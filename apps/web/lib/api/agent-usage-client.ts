import { AgentAccountsApiError } from './agent-accounts-client.ts'
import { agentHostActionUrl } from './gateway-config.ts'
import { performServiceAction } from './service-action-client.ts'

/** What use can be split by. */
export type UsageDimension = 'person' | 'machine' | 'account' | 'pool' | 'agent' | 'model' | 'chat'

/** Use added up. Null is a number nobody knows, never zero. */
export interface TokenUse {
  /** Input that came from no cache. */
  input_tokens: number | null
  cache_read_tokens: number | null
  cache_write_tokens: number | null
  /** Reasoning included. */
  output_tokens: number | null
  total_tokens: number | null
  turns: number
  /** Turns that run now and have not told their use yet. */
  turns_running: number
  /** Turns that ended without telling what they used. */
  turns_unknown: number
  /** Turns whose use is known only in part. */
  turns_partial: number
  /** The agent's own estimate at API prices. */
  cost_usd: number | null
  turns_without_cost: number
}

export interface UsageGroup extends TokenUse {
  /** Null for turns without one, such as an account in no pool. */
  key: string | null
  name: string
  yours: boolean
}

export interface UsageBucket extends TokenUse {
  start: string
}

export interface UsageReport {
  since: string
  until: string
  by: UsageDimension
  bucket: 'hour' | 'day'
  totals: TokenUse
  /** The largest first. */
  groups: UsageGroup[]
  /** Smaller groups that are not in the list. */
  more_groups: number
  series: UsageBucket[]
  /** When the first turn on record started. */
  recorded_from?: string | null
  /** Turns whose use could not be saved for so long that it was given up. */
  turns_lost: number
  recording: { ok: boolean; waiting: number; failing_since?: string | null; message?: string | null }
  everyone: boolean
}

export interface UsageQuery {
  /** A day such as 2026-12-25, or a time. */
  since: string
  by: UsageDimension
  only: Partial<Record<UsageDimension, string | null>>
  everyone: boolean
  /** Where days begin. */
  time_zone: string
}

/** Who used how many tokens in agent chats. */
export async function readUsageReport(query: UsageQuery, signal?: AbortSignal): Promise<UsageReport> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') return (await import('./agent-usage-mock.ts')).mockUsageReport(query)
  return performServiceAction<UsageReport, AgentAccountsApiError>({
    action: 'agent_host.usage.report',
    params: query,
    signal,
    serviceLabel: 'Agent usage',
    url: agentHostActionUrl(),
    createError: (message, status, code, param) => new AgentAccountsApiError(message, status, code, param),
  })
}
