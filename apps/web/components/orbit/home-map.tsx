'use client'

import type { MapKind } from '@/components/console/nav-model'
import { useGatewayNotifications } from '@/lib/notification-acknowledgements'

import { ActivityMap } from './activity-map'
import { DiscoverGalaxy } from './discover-galaxy'
import { FleetMap } from './fleet-map'
import { GatewayMap, type MapNote } from './gateway-map'
import { gatewaysNeedingAttention } from './pages/home/attention-model'
import { useFleetMapData } from './use-fleet-map-data'
import { useGatewayMapData } from './use-gateway-map-data'

/** Up to three servers that need a look, as the prototype's Home cards. */
const MAX_NOTES = 3

function GatewayMode() {
  const data = useGatewayMapData()
  const { isDismissed } = useGatewayNotifications()
  const notes: MapNote[] = gatewaysNeedingAttention(data.gateways, isDismissed).slice(0, MAX_NOTES).map(({ gateway, operational }) => ({
    id: gateway.id,
    title: `${gateway.name} ${operational.kind === 'disconnected' ? 'is offline' : 'needs attention'}`,
    meta: operational.reason,
    tone: operational.kind === 'disconnected' ? 'error' : 'warn',
    href: `/gateway?id=${encodeURIComponent(gateway.id)}`,
  }))
  return <GatewayMap data={data} notes={notes} />
}

function FleetMode() {
  return <FleetMap data={useFleetMapData()} />
}

/**
 * The live map behind a space's map page: Home shows the gateway map,
 * Workspace the fleet, Observe the gateway map with its 24-hour scrubber,
 * and Catalog the Discover galaxy. Mounted by the shell behind the sheet.
 */
export default function MapHost({ kind, activity }: { kind: MapKind; activity: boolean }) {
  if (kind === 'fleet') return <FleetMode />
  if (kind === 'galaxy') return <DiscoverGalaxy />
  if (activity) return <ActivityMap />
  return <GatewayMode />
}
