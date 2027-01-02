import { oauthRelayActionUrl } from './gateway-config.ts'
import { performServiceAction, type ServiceActionError } from './service-action-client.ts'

/** `registry`: the public relay, changed here. `config`: `[oauth.machines]` in config.toml. */
export type RelaySource = 'registry' | 'config'

/** One machine that sign-in callbacks are passed on to, as `oauth_relay.list` reports it. */
export interface RelayMachine {
  machine_id: string
  source: RelaySource
  /** `name@host`, for a short label. */
  target: string
  /** Where the callback goes. Absent when the stored target cannot be used. */
  target_url?: string
  /** The redirect address to give a client. Absent for `config`, and when Labby does not know its public address. */
  callback_url?: string
  disabled: boolean
  description?: string | null
}

export interface RelayList {
  machines: RelayMachine[]
  /** config.toml could not be read, so its machines are missing. */
  config_unreadable?: boolean
  /** After a change: the running server uses it only once it is restarted. */
  restart_required?: boolean
}

export interface RelayCheck {
  machine_id: string
  source: RelaySource
  /** `not_listening`: the machine is up, but no sign-in is waiting there. */
  status: 'answering' | 'not_listening' | 'unreachable'
  message: string
}

export class OauthRelayApiError extends Error implements ServiceActionError {
  status: number
  code?: string
  param?: string

  constructor(message: string, status: number, code?: string, param?: string) {
    super(message)
    this.name = 'OauthRelayApiError'
    this.status = status
    this.code = code
    this.param = param
  }
}

const mocked = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

const MOCK_LIST: RelayList = {
  machines: [
    { machine_id: 'devhost', source: 'registry', target: 'devhost@100.99.0.1', target_url: 'http://100.99.0.1:38935/callback/devhost', callback_url: 'https://labby.example.com/callback/devhost', disabled: false, description: 'Headless build box' },
    { machine_id: 'laptop', source: 'config', target: 'laptop@100.99.0.9', target_url: 'http://100.99.0.9:38935/callback/laptop', disabled: false },
  ],
}

function call<T>(action: string, params: object = {}, signal?: AbortSignal): Promise<T> {
  return performServiceAction<T, OauthRelayApiError>({
    action,
    params,
    signal,
    serviceLabel: 'Sign-in helper',
    url: oauthRelayActionUrl(),
    createError: (message, status, code, param) => new OauthRelayApiError(message, status, code, param),
  })
}

export async function listRelays(signal?: AbortSignal): Promise<RelayList> {
  return mocked ? MOCK_LIST : call('oauth_relay.list', {}, signal)
}

/** Try to connect to the machine. Nothing is sent to it. */
export function checkRelay(relay: Pick<RelayMachine, 'machine_id' | 'source'>): Promise<RelayCheck> {
  if (mocked) return Promise.resolve({ machine_id: relay.machine_id, source: relay.source, status: 'answering', message: 'It answers. A sign-in there can receive its callback.' })
  return call('oauth_relay.check', { machine_id: relay.machine_id, source: relay.source })
}

/** `target` is the machine's Tailscale IP; Labby makes the callback address from it. */
export function addRelay(machine_id: string, target: string, description?: string): Promise<RelayList> {
  return call('oauth_relay.add', { machine_id, target, ...(description ? { description } : {}) })
}

/** Leaves whether it is on as it is. An empty description clears it. */
export function updateRelay(machine_id: string, change: { target?: string; description?: string }): Promise<RelayList> {
  return call('oauth_relay.update', { machine_id, ...change })
}

export function turnRelay(machine_id: string, on: boolean): Promise<RelayList> {
  return on ? call('oauth_relay.enable', { machine_id }) : call('oauth_relay.disable', { machine_id })
}

export function removeRelay(machine_id: string): Promise<RelayList> {
  return call('oauth_relay.remove', { machine_id })
}
