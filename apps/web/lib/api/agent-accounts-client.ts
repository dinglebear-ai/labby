import { agentHostActionUrl } from './gateway-config.ts'
import { performServiceAction, type ServiceActionError } from './service-action-client.ts'

export type AgentProvider = 'claude' | 'codex'

/** One of the caller's logins for agent sessions. The server never returns its token. */
export interface AgentAccount {
  id: string
  provider: AgentProvider
  label: string
  is_default: boolean
  created_at: string
}

/** How to sign a Codex account in, run on the Labby host. */
export interface CodexLogin {
  command: string
}

export interface AddedAgentAccount {
  account: AgentAccount
  login?: CodexLogin
}

export interface AgentAccountHealth {
  account_id: string
  ready: boolean
  message: string
}

export type NewAgentAccount =
  | { provider: 'claude'; label: string; token: string }
  | { provider: 'codex'; label: string }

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

/** Add an account. The token is sent once, sealed by the server and never returned. */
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
