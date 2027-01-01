import { CircleCheck, CircleDashed, CircleMinus, CircleX, TriangleAlert, type LucideIcon } from 'lucide-react'

import type { OrbitTone } from '@/components/orbit/orbit-page'
import { describeGatewayOperationalState, type GatewayOperationalInput, type ServerStateLabel } from '@/lib/gateway-operational-state'

export type ServerStatus = { label: ServerStateLabel; tone: OrbitTone; icon: LucideIcon; pulse?: boolean }

/**
 * How a server's state looks, everywhere: one word, one color and one icon.
 * "Not checked" is for a server nobody has asked yet, so its state is unknown.
 */
export const SERVER_STATES: Record<ServerStateLabel, { tone: OrbitTone; color: string; icon: LucideIcon }> = {
  Connected: { tone: 'success', color: 'var(--aurora-success)', icon: CircleCheck },
  'Needs attention': { tone: 'warn', color: 'var(--aurora-warn)', icon: TriangleAlert },
  Offline: { tone: 'error', color: 'var(--aurora-error)', icon: CircleX },
  Off: { tone: 'neutral', color: 'var(--aurora-text-muted)', icon: CircleMinus },
  'Not checked': { tone: 'neutral', color: 'var(--aurora-text-muted)', icon: CircleDashed },
}

/** A server's state as a badge. It pulses while a connected server still reads its tools. */
export function serverStatus(gateway: GatewayOperationalInput): ServerStatus {
  const { label, kind } = describeGatewayOperationalState(gateway)
  const { tone, icon } = SERVER_STATES[label]
  return { label, tone, icon, ...(kind === 'discovering' ? { pulse: true } : {}) }
}

/** A server's state as a colored dot with its word, for charts and lists. */
export function serverStateDot(gateway: GatewayOperationalInput): { color: string; state: ServerStateLabel } {
  const { label } = describeGatewayOperationalState(gateway)
  return { color: SERVER_STATES[label].color, state: label }
}
