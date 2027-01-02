import { agentHostActionUrl, agentHostPeerActionUrl } from './gateway-config.ts'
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
  /** A Codex account whose ChatGPT login Labby keeps, so no other machine signs in to it. */
  chatgpt?: boolean
  created_at: string
  /** The Labby it belongs to, when it is borrowed. */
  borrowed?: { labby: string; name: string; withdrawn: boolean }
  /** Whether the machines that joined this Labby can use it. */
  shared?: boolean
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
  /** The one-time code to type on that page (Codex's own login). */
  user_code?: string
  /** Whether that page ends with something to bring back: Claude's code, or the address ChatGPT's page ends on. */
  needs_code: boolean
  /** When the server stops waiting. */
  expires_at: string
}

/** `chatgpt` signs a Codex account in once for every machine it is shared with. */
export type AgentSignInFor = { provider: AgentProvider; label: string; method?: 'chatgpt' } | { account_id: string }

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
  /** All that the server said. */
  body?: object

  constructor(message: string, status: number, code?: string, param?: string, body?: object) {
    super(message)
    this.name = 'AgentAccountsApiError'
    this.status = status
    this.code = code
    this.param = param
    this.body = body
  }
}

/** Whether the connection, a proxy on the way or the way to a device dropped a call the server may still be answering. */
export function isDroppedCall(reason: unknown): boolean {
  if (!(reason instanceof AgentAccountsApiError)) return false
  return reason.code === 'backend_unreachable' || reason.code === 'device_unreachable' || (reason.code === undefined && [502, 503, 504].includes(reason.status))
}

const MOCK_ACCOUNTS: AgentAccount[] = [
  { id: '0b9f3c52-0000-4000-8000-000000000001', provider: 'claude', label: 'personal', is_default: true, created_at: '2026-12-01T09:00:00Z' },
  { id: '0b9f3c52-0000-4000-8000-000000000002', provider: 'codex', label: 'work', is_default: true, created_at: '2026-12-02T09:00:00Z' },
]

/** Accounts of one agent under one name. A session can ask for its id in an account's place. */
export interface AgentPool {
  id: string
  provider: AgentProvider
  label: string
  /** In the owner's order. An account is in one pool at most. */
  accounts: string[]
  /** The account new sessions run under; null when none is left. */
  active: string | null
  /** Whether a chat whose account reaches its limit moves to another account of the pool. */
  switch_at_limit: boolean
  /** The name of the Labby it is borrowed from, which is where it is changed. */
  borrowed_from?: string
  /** Whether the machines that joined this Labby can use it. */
  shared?: boolean
}

/** SSH devices use a name. Relay sign-ins also bind every step to a shared account. */
export type SignInTarget = string | { machine: string; account_id: string }

/** An agent host action, on this gateway or on one of the caller's `device`s. */
export function agentHostAction<T>(action: string, params: object, { device, signal }: { device?: SignInTarget; signal?: AbortSignal } = {}): Promise<T> {
  return performServiceAction<T, AgentAccountsApiError>({
    action: `agent_host.${action}`,
    params: typeof device === 'object' ? { ...params, relay: true, account_id: device.account_id } : params,
    signal,
    serviceLabel: 'Agent service',
    url: device === undefined ? agentHostActionUrl() : agentHostPeerActionUrl(typeof device === 'string' ? device : device.machine),
    createError: (message, status, code, param, body) => new AgentAccountsApiError(message, status, code, param, body),
  })
}

/** The caller's accounts, defaults first. Every call here takes a `device` whose accounts to use instead of this gateway's. */
export async function listAgentAccounts(signal?: AbortSignal, device?: string): Promise<AgentAccount[]> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') return MOCK_ACCOUNTS
  return agentHostAction<AgentAccount[]>('accounts.list', {}, { device, signal })
}

/** Start the agent's own login on the server. It replaces one that was still waiting. */
export function startAgentSignIn(wanted: AgentSignInFor, device?: SignInTarget): Promise<AgentSignIn> {
  return agentHostAction('accounts.sign_in', wanted, { device })
}

/** Hand over what the page ended with, or wait up to 20 seconds for approval. */
export function finishAgentSignIn(id: string, code?: string, signal?: AbortSignal, device?: SignInTarget): Promise<AgentSignInStatus> {
  return agentHostAction('accounts.sign_in_finish', code === undefined ? { sign_in_id: id } : { sign_in_id: id, code }, { device, signal })
}

/** Stop a sign-in that is still waiting. */
export function cancelAgentSignIn(id: string, device?: SignInTarget): Promise<unknown> {
  return agentHostAction('accounts.sign_in_cancel', { sign_in_id: id }, { device })
}

/** Add an account without the sign-in. The token is sent once, sealed by the server and never returned. */
export function addAgentAccount(account: NewAgentAccount, device?: string): Promise<AddedAgentAccount> {
  return agentHostAction('accounts.add', account, { device })
}

/** Remove an account with its stored token or Codex login. */
export function removeAgentAccount(id: string, device?: string): Promise<AgentAccount> {
  return agentHostAction('accounts.remove', { account_id: id }, { device })
}

/** Use this account for its provider's sessions that name none. */
export function setDefaultAgentAccount(id: string, device?: string): Promise<AgentAccount> {
  return agentHostAction('accounts.set_default', { account_id: id }, { device })
}

/** Whether a session can start under the account now. */
export function checkAgentAccount(id: string, device?: SignInTarget): Promise<AgentAccountHealth> {
  return agentHostAction('accounts.check', { account_id: id }, { device })
}

/** How much of its plan the account has used. Asking Codex takes a moment. */
export function readAgentAccountUsage(id: string, device?: string): Promise<AgentAccountUsage> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') {
    return Promise.resolve({ account_id: id, windows: [{ name: 'Weekly', used_percent: 42, limit_reached: false, resets_at: '2027-01-04T09:00:00Z', read_at: '2026-12-31T09:00:00Z' }] })
  }
  return agentHostAction('accounts.usage', { account_id: id }, { device })
}

/** The caller's pools. */
export async function listAgentPools(signal?: AbortSignal): Promise<AgentPool[]> {
  if (process.env.NEXT_PUBLIC_MOCK_DATA === 'true') return []
  return agentHostAction<AgentPool[]>('pools.list', {}, { signal })
}

/** Group accounts of one agent. The first is the active one. */
export function createAgentPool(label: string, accountIds: string[]): Promise<AgentPool> {
  return agentHostAction('pools.create', { label, account_ids: accountIds })
}

/** Change a pool. Sessions that already run keep their account, unless it moves them at a limit. */
export function updateAgentPool(id: string, change: { label?: string; account_ids?: string[]; active?: string; switch_at_limit?: boolean }): Promise<AgentPool> {
  return agentHostAction('pools.update', { pool_id: id, ...change })
}

/** Remove a pool. Its accounts stay. */
export function removeAgentPool(id: string): Promise<AgentPool> {
  return agentHostAction('pools.remove', { pool_id: id })
}
