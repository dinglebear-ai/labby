import { agentHostAction } from './agent-accounts-client.ts'

/** What an agent may do without asking: a command, or an MCP tool. */
export interface ApprovalRule {
  id: string
  /** `Bash`, or an MCP tool as the agent names it. */
  tool: string
  /** The command, and empty for an MCP tool. */
  match: string
  on: boolean
  agent: string
  /** In milliseconds since 1970. */
  made_at: number
  /** It covers only that very command, and not its usual options. */
  exact?: boolean
  /** The app it was made in. */
  made_in?: string
  /** It comes from the Labby this one follows, and is changed there. */
  followed?: boolean
}

/** A folder on the gateway whose files agents read and change without asking. */
export interface TrustedFolder {
  path: string
  on: boolean
  made_at: number
}

export interface Approvals {
  rules: ApprovalRule[]
  folders: TrustedFolder[]
  /** The agents whose questions rules answer. */
  agents: string[]
  /** The Labby that the followed rules come from. */
  from?: string
}

/** Either kind of entry, as the server tells them apart. */
export type ApprovalTarget = { id: string } | { folder: string }

const mocked = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

const MOCK_APPROVALS: Approvals = {
  rules: [
    { id: 'r1', tool: 'Bash', match: 'git status', on: true, agent: 'claude', made_at: Date.parse('2026-12-28T09:00:00Z'), made_in: 'Labby web' },
    { id: 'r2', tool: 'Bash', match: 'just lint --fast', exact: true, on: false, agent: 'claude', made_at: Date.parse('2026-12-29T09:00:00Z') },
    { id: 'r3', tool: 'mcp__docs__search', match: '', on: true, agent: 'claude', made_at: Date.parse('2026-12-30T09:00:00Z'), made_in: 'Labby web' },
    { id: 'r4', tool: 'Bash', match: 'gh pr view', on: true, agent: 'claude', made_at: Date.parse('2026-12-30T10:00:00Z'), followed: true },
  ],
  folders: [{ path: '/home/user/projects/example', on: true, made_at: Date.parse('2026-12-28T09:00:00Z') }],
  agents: ['claude'],
  from: 'main',
}

export async function readApprovals(signal?: AbortSignal): Promise<Approvals> {
  if (mocked) return MOCK_APPROVALS
  return agentHostAction<Approvals>('approvals.list', {}, { signal })
}

/** Let Claude run a command from now on. */
export function allowCommand(match: string): Promise<ApprovalRule> {
  return agentHostAction('approvals.add', { tool: 'Bash', match, made_in: 'Labby web' })
}

export function trustFolder(folder: string): Promise<TrustedFolder> {
  return agentHostAction('approvals.add', { folder })
}

export function switchApproval(target: ApprovalTarget, on: boolean): Promise<unknown> {
  return agentHostAction('approvals.set', { ...target, on })
}

export function removeApproval(target: ApprovalTarget): Promise<unknown> {
  return agentHostAction('approvals.remove', { ...target })
}
