import { agentHostAction, isDroppedCall } from './agent-accounts-client.ts'
import { listAgentDevices } from './agent-devices-client.ts'
import { gatewayAction } from './gateway-client.ts'

/** A session on its way between this Labby and another machine's. */
export interface AgentSessionMove {
  /** The `ahp-session:` URI, the same on both machines. */
  session: string
  title: string | null
  /** The other machine: `to` when the session leaves this one. */
  to?: string
  from?: string
  /** `failed`: it stayed where it was. `unfinished`: it is on neither machine until the same move is asked for again. */
  state: 'moving' | 'done' | 'failed' | 'unfinished'
  step: 'stopping' | 'copying' | 'finishing'
  copied_bytes: number
  total_bytes: number
  error?: { kind: string; message: string }
}

/** The caller's moves under way, unfinished, or over a few minutes ago. The newest is first. */
export function listAgentSessionMoves(signal?: AbortSignal): Promise<AgentSessionMove[]> {
  return agentHostAction('sessions.moves', {}, { signal })
}

/** The machines a session can move to: the caller's devices that are set up, and linked Labbys. */
export async function listMoveMachines(signal?: AbortSignal): Promise<string[]> {
  const [devices, links] = await Promise.allSettled([
    listAgentDevices(signal),
    gatewayAction<{ name: string; server_name?: string | null; connected?: boolean }[]>('gateway.status', {}, signal),
  ])
  // Either list is of use without the other.
  if (devices.status === 'rejected' && links.status === 'rejected') throw devices.reason
  const names = [
    ...(devices.status === 'fulfilled' ? devices.value.filter((device) => device.state === 'ready').map((device) => device.name) : []),
    ...(links.status === 'fulfilled' ? links.value.filter((link) => link.server_name === 'labby').map((link) => link.name) : []),
  ]
  return [...new Set(names)]
}

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))

/**
 * Move a session, or finish a move that broke off, and resolve once the session
 * is on the other machine. A long move can outlive the call that asked for it,
 * so when that drops, the server's list says how it went.
 */
export async function moveAgentSession(wanted: { session: string; to?: string; from?: string; working_directory?: string }, pollMs = 1_000): Promise<void> {
  try {
    await agentHostAction('sessions.move', wanted)
    return
  } catch (reason) {
    if (!isDroppedCall(reason)) throw reason
    for (let misses = 0; misses < 30;) {
      await wait(pollMs)
      const moves = await listAgentSessionMoves().catch(() => undefined)
      if (!moves) { misses += 1; continue }
      const move = moves.find((entry) => entry.session === wanted.session)
      if (move?.state === 'moving') { misses = 0; continue }
      if (move?.state === 'done') return
      throw move?.error ? new Error(move.error.message) : reason
    }
    throw reason
  }
}
