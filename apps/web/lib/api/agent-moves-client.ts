import { AgentAccountsApiError, agentHostAction, isDroppedCall } from './agent-accounts-client.ts'
import { listAgentDevices } from './agent-devices-client.ts'
import { readAgentRelay } from './agent-relay-client.ts'
import { gatewayAction } from './gateway-client.ts'

/** A session on its way between this Labby and another machine's. */
export interface AgentSessionMove {
  /** Of this try. */
  id: string
  /** The `ahp-session:` URI, the same on both machines. */
  session: string
  title: string | null
  /** The other machine: `to` when the session leaves this one. */
  to?: string
  from?: string
  /** `failed`: it stayed where it was. `unfinished`: it was given up, and may be on neither machine until the same move is asked for again. */
  state: 'moving' | 'done' | 'failed' | 'unfinished'
  step: 'stopping' | 'copying' | 'finishing'
  copied_bytes: number
  total_bytes: number
  error?: { kind: string; message: string } & Partial<AccountToPick>
}

/** What a move that did not begin, or did not end, needs to know: the account a chat goes on with, because the other machine does not have the one it runs on or cannot use it. */
export interface AccountToPick {
  /** The agent whose chats need one. */
  provider: string
  account: { id: string | null; label: string | null }
  /** `about` says for example that it is at its limit. */
  choices: { id: string; label: string; about?: string }[]
}

export function accountToPick(reason: unknown): AccountToPick | undefined {
  if (!(reason instanceof AgentAccountsApiError) || reason.code !== 'agent_host_move_account') return undefined
  return accountChoices(reason.body)
}

/** The accounts to pick from that an ERROR of a move has. */
export function accountChoices(error: unknown): AccountToPick | undefined {
  const { provider, account, choices } = (error ?? {}) as Partial<AccountToPick>
  return provider && account && choices?.length ? { provider, account, choices } : undefined
}

/** What to ask for. `accounts` names one on the other machine by agent, for the chats that cannot keep their own there. */
export interface WantedMove {
  session: string
  to?: string
  from?: string
  working_directory?: string
  accounts?: Record<string, string>
}

/** The caller's moves under way, unfinished, or over a few minutes ago. The newest is first. */
export function listAgentSessionMoves(signal?: AbortSignal): Promise<AgentSessionMove[]> {
  return agentHostAction('sessions.moves', {}, { signal })
}

/** Take a move that is over or unfinished off the list. The rest of the list is the answer. */
export function forgetAgentSessionMove(session: string): Promise<AgentSessionMove[]> {
  return agentHostAction('sessions.moves', { forget: session })
}

/** The machines a session can move to: the caller's devices that are set up, linked Labbys, and machines that joined this Labby. */
export async function listMoveMachines(signal?: AbortSignal): Promise<string[]> {
  const [devices, relay, links] = await Promise.allSettled([
    listAgentDevices(signal),
    readAgentRelay(signal),
    gatewayAction<{ name: string; server_name?: string | null }[]>('gateway.status', {}, signal),
  ])
  // One that only borrows accounts opens no chats.
  const joined = relay.status === 'fulfilled' ? (relay.value.machines ?? []).filter((machine) => machine.connected && !machine.accounts_only) : []
  const names = [
    ...joined.map((machine) => machine.name),
    ...(devices.status === 'fulfilled' ? devices.value.filter((device) => device.state === 'ready').map((device) => device.name) : []),
    ...(links.status === 'fulfilled' ? links.value.filter((link) => link.server_name === 'labby').map((link) => link.name) : []),
  ]
  // Each list is of use without the others, but an empty one can be for want of another.
  const failed = [devices, relay, links].find((list) => list.status === 'rejected')
  if (!names.length && failed) throw failed.reason
  return [...new Set(names)]
}

/** Start the caller's own sign-in to a linked Labby, whose agent host then opens their chats there. Returns the address to approve it on. */
export async function signInToLinkedLabby(name: string): Promise<string> {
  const { authorization_url: address } = await agentHostAction<{ authorization_url: string }>('peers.sign_in', { upstream: name })
  if (!URL.canParse(address) || !['https:', 'http:'].includes(new URL(address).protocol)) throw new Error('This Labby gave no web address to sign in on.')
  return address
}

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))

/**
 * Move a session, or finish a move that broke off, and resolve once the session
 * is on the other machine. A long move can outlive the call that asked for it,
 * so when that drops, the server's list says how it went.
 */
export async function moveAgentSession(wanted: WantedMove, pollMs = 1_000): Promise<void> {
  const latest = (moves?: AgentSessionMove[]) => moves?.find((entry) => entry.session === wanted.session)
  // An earlier move of the session can still be listed.
  const earlier = latest(await listAgentSessionMoves().catch(() => undefined))?.id
  try {
    await agentHostAction('sessions.move', wanted)
    return
  } catch (reason) {
    if (!isDroppedCall(reason)) throw reason
    for (let misses = 0; misses < 30;) {
      await wait(pollMs)
      const moves = await listAgentSessionMoves().catch(() => undefined)
      if (!moves) { misses += 1; continue }
      const move = latest(moves)
      // It never reached the server.
      if (!move || move.id === earlier) throw reason
      if (move.state === 'moving') { misses = 0; continue }
      if (move.state === 'done') return
      throw move.error ? new AgentAccountsApiError(move.error.message, 409, move.error.kind, undefined, move.error) : reason
    }
    throw reason
  }
}
