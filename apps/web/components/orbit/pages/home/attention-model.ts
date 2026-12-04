import { describeGatewayOperationalState, type GatewayOperationalState } from '@/lib/gateway-operational-state'
import type { Gateway } from '@/lib/types/gateway'

export type GatewayAttention = { gateway: Gateway; operational: GatewayOperationalState }

/**
 * Enabled servers that need attention and still have an unacknowledged
 * incident (a disconnect, warning or stale process the operator has not
 * dismissed). A server needing attention without a concrete incident always
 * counts.
 */
export function gatewaysNeedingAttention(gateways: readonly Gateway[], isDismissed: (key: string) => boolean): GatewayAttention[] {
  return gateways
    .filter((gateway) => gateway.enabled !== false)
    .map((gateway) => ({ gateway, operational: describeGatewayOperationalState(gateway) }))
    .filter(({ gateway, operational }) => {
      if (!operational.needsAttention) return false
      const prefix = `gateway:${gateway.name}:`
      const staleCount = gateway.status.likely_stale_count ?? 0
      const hasConcreteIncident = operational.kind === 'disconnected' || gateway.warnings.length > 0 || staleCount > 0
      if (!hasConcreteIncident) return true
      return (operational.kind === 'disconnected' && !isDismissed(`${prefix}disconnected`))
        || gateway.warnings.some((warning) => !isDismissed(`${prefix}warning:${warning.code}`))
        || (staleCount > 0 && !isDismissed(`${prefix}stale`))
    })
}
