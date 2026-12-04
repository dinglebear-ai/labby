'use client'

import type { MapKind } from '@/components/console/nav-model'

import { ActivityMap } from './activity-map'
import { DiscoverGalaxy } from './discover-galaxy'
import { FleetMap } from './fleet-map'
import { GatewayMap } from './gateway-map'
import { useFleetMapData } from './use-fleet-map-data'
import { useGatewayMapData } from './use-gateway-map-data'

function GatewayMode() {
  return <GatewayMap data={useGatewayMapData()} />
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
