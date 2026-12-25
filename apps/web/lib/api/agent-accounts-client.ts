import { agentHostActionUrl } from './gateway-config.ts'
import { performServiceAction, type ServiceActionError } from './service-action-client.ts'

export type AgentProvider = 'claude' | 'codex'

/** One of the caller's logins for agent sessions. The server never returns its token. */
export interface AgentAccount {
  id: string
  provider: AgentProvider
  label: string
  is_default: boolean
  /** It is the login the server's machine already has, not one of its own. */
  machine_login?: boolean
  created_at: string
}

/** How to sign a Codex account in, run on the Labby host. */
export interface CodexLogin {
  command: string
}

/** What to do in the browser to sign an account in. */
export interface AgentSignIn {
  sign_in_id: string
  provider: AgentProvider
  url: string
  /** The one-time code to type on that page (Codex). */
  user_code?: string
  /** Whether that page ends with a code to bring back (Claude). */
  needs_code: boolean
  /** When the server stops waiting. */
  expires_at: string
}

export type AgentSignInFor = { provider: AgentProvider; label: string } | { account_id: string }

export type AgentSignInStatus = { status: 'waiting' } | { status: 'done'; account: AgentAccount }

export interface AddedAgentAccount {
  account: AgentAccount
  login?: CodexLogin
}

export interface AgentAccountHealth {
  account_id: string
  ready: boolean
  message: string
}

/** One limit of an account's plan, such as the weekly one. */
export interface AgentUsageWindow {
  name: string
  /** Missing when the provider did not say. */
  used_percent: number | null
  limit_reached: boolean
  resets_at: string | null
  /** When the provider said this. */
  read_at: string
}

export interface AgentAccountUsage {
  account_id: string
  /** Empty when the limits are not known; `message` then says why. */
  windows: AgentUsageWindow[]
  message?: string
}

export type NewAgentAccount =
  | { provider: 'claude'; label: string; token: string }
  | { provider: 'codex'; label: string }
  | { provider: AgentProvider; label: string; machine_login: true }

export class AgentAccountsApiError extends Error implements ServiceActionError {
  status: number
  code?: string
  param?: string

  constructor(message: string, status: number, code?: string, param?: string) {
    super(message)
    this.name = 'AgentAccountsApiError'
    this.status = status
    this.code = code
    this.param = param
  }
}

/** Whether the connection, or a proxy on the way, dropped a call the server may still be answering. */
export function isDroppedCall(reason: unknown): boolean {
  if (!(reason instanceof AgentAccountsApiError)) return false
  return reason.code === 'backend_unreachable' || (reason.code === undefined && [502, 503, 504].includes(reason.status))
}

const MOCK_ACCOUNTS: AgentAccount[] = [
  { id: '0b9f3c52-0000-4000-8000-000000000001', provider: 'claude', label: 'personal', is_default: true, created_at: '2026-12-01T09:00:00Z' },
  { id: '0b9f3c52-0000-4000-8000-000000000002', provider: 'codex', label: 'work', is_default: true, created_at: '2026-12-02T09:00:00Z' },
]

function call<T>(action: string, params: object, signal?: AbortSignal): Promise<T> {
  return performServiceAction<T, AgentAccountsApiError>({
    action: `agent_host.accounts.${action}`,
    params,
    signal,
    serviceLabel: 'Agent accounts',
    url: agentHostActionUrl(),
    createError: (message, status, code, param) => new AgentAccountsApiError(message, status, code, param),
  })
}

/** The caller's accounts, defaults first. */
export async function listAgentAccounts(signal?: AbortSignal): Promise<AgentAccount[]> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') return MOCK_ACCOUNTS
  return call<AgentAccount[]>('list', {}, signal)
}

/** Start the agent's own login on the server. It replaces one that was still waiting. */
export function startAgentSignIn(wanted: AgentSignInFor): Promise<AgentSignIn> {
  return call('sign_in', wanted)
}

/** Hand over the code Claude's page showed, or wait up to 20 seconds for approval. */
export function finishAgentSignIn(id: string, code?: string, signal?: AbortSignal): Promise<AgentSignInStatus> {
  return call('sign_in_finish', code === undefined ? { sign_in_id: id } : { sign_in_id: id, code }, signal)
}

/** Stop a sign-in that is still waiting. */
export function cancelAgentSignIn(id: string): Promise<unknown> {
  return call('sign_in_cancel', { sign_in_id: id })
}

/** Add an account without the sign-in. The token is sent once, sealed by the server and never returned. */
export function addAgentAccount(account: NewAgentAccount): Promise<AddedAgentAccount> {
  return call('add', account)
}

/** Remove an account with its stored token or Codex login. */
export function removeAgentAccount(id: string): Promise<AgentAccount> {
  return call('remove', { account_id: id })
}

/** Use this account for its provider's sessions that name none. */
export function setDefaultAgentAccount(id: string): Promise<AgentAccount> {
  return call('set_default', { account_id: id })
}

/** Whether a session can start under the account now. */
export function checkAgentAccount(id: string): Promise<AgentAccountHealth> {
  return call('check', { account_id: id })
}

/** How much of its plan the account has used. Asking Codex takes a moment. */
export function readAgentAccountUsage(id: string): Promise<AgentAccountUsage> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') {
    return Promise.resolve({ account_id: id, windows: [{ name: 'Weekly', used_percent: 42, limit_reached: false, resets_at: '2027-01-04T09:00:00Z', read_at: '2026-12-31T09:00:00Z' }] })
  }
  return call('usage', { account_id: id })
}
