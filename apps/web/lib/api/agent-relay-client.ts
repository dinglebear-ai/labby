import { agentHostAction } from './agent-accounts-client.ts'

/** An account a machine has on loan. */
export interface AgentLoan {
  account_id: string
  label: string
  expires_at: string
}

/** One of the caller's machines that joined this Labby. */
export interface AgentMachine {
  /** The connected machine accepts Codex device approval from this gateway. */
  codex_sign_in?: boolean
  id: string
  name: string
  connected: boolean
  /** Whether it may borrow accounts and nothing else. */
  accounts_only: boolean
  joined_at: string
  /** When it last called. */
  seen_at: string
  loans: AgentLoan[]
}

/** The Labby this one joined. */
export interface JoinedLabby {
  labby: string
  url: string
  /** What this Labby is called there. */
  machine: string
  state: 'connecting' | 'connected' | 'waiting' | 'ended'
  reason: string | null
  retry_in_seconds: number | null
  loans: AgentLoan[]
  /** Whether this Labby takes its shared settings from that one, and what came of it. Missing on an older Labby. */
  settings?: {
    following: boolean
    taken_at: string | null
    problem: string | null
    /** Settings that count here only from the next start. */
    needs_restart: string[]
  }
}

export interface AgentRelayStatus {
  /** What this Labby's machines call it. */
  name: string
  machines: AgentMachine[]
  joined: JoinedLabby | null
}

export interface AgentJoinCode {
  /** Shown once, and worth an account login to whoever has it. */
  code: string
  machine: string
  expires_at: string
  /** Whether the code does not say this Labby's address. */
  needs_url: boolean
}

const mocked = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

const MOCK_STATUS: AgentRelayStatus = {
  name: 'main',
  machines: [
    { id: 'm1', name: 'workstation', connected: true, accounts_only: false, joined_at: '2026-12-20T09:00:00Z', seen_at: '2026-12-25T09:00:00Z', loans: [{ account_id: '0b9f3c52-0000-4000-8000-000000000001', label: 'personal', expires_at: '2026-12-25T21:00:00Z' }] },
  ],
  joined: null,
}

export async function readAgentRelay(signal?: AbortSignal): Promise<AgentRelayStatus> {
  if (mocked) return MOCK_STATUS
  return agentHostAction<AgentRelayStatus>('relay.status', {}, { signal })
}

/** Make a one-time code for a machine to join with. With `opensChats` it may also open chats here, which can run any command. */
export function inviteAgentMachine(machine: string, opensChats: boolean): Promise<AgentJoinCode> {
  return agentHostAction('relay.invite', { machine, accounts_only: !opensChats })
}

/** End a machine's access at once. */
export function removeAgentMachine(machine: string): Promise<unknown> {
  return agentHostAction('relay.remove', { machine })
}

/** Let the machines that joined use an account or a pool, or stop that. */
export function shareWithMachines(id: string, shared: boolean): Promise<unknown> {
  return agentHostAction('relay.share', { id, shared })
}

/** Join another Labby. With `opensChats` it may also open chats here, which can run any command. */
export function joinLabby(code: string, url: string | undefined, opensChats: boolean): Promise<AgentRelayStatus> {
  return agentHostAction('relay.join', { code, accounts_only: !opensChats, ...(url && { url }) })
}

/** The message says what is left to do when the other Labby could not be told. */
export function leaveLabby(): Promise<{ message: string }> {
  return agentHostAction('relay.leave', {})
}

export function retryLabby(): Promise<AgentRelayStatus> {
  return agentHostAction('relay.retry', {})
}

/** Take this Labby's shared settings from the one it joined, now and whenever they change there, or stop that. */
export function followSettings(follow: boolean): Promise<AgentRelayStatus> {
  return agentHostAction('relay.follow_settings', { follow })
}
