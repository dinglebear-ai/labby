import type { Gateway } from '@/lib/types/gateway'

export function buildGatewayEndpointPreview(gateway: Gateway): string {
  if (gateway.transport === 'http') {
    return gateway.config.url ?? 'Not configured'
  }

  return [gateway.config.command, ...(gateway.config.args ?? [])].filter(Boolean).join(' ')
}
