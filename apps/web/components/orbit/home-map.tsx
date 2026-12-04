'use client'

import { GatewayMap } from './gateway-map'
import { useGatewayMapData } from './use-gateway-map-data'

/** Home's live map, mounted by the shell behind the sheet. */
export default function HomeMap() {
  const data = useGatewayMapData()
  return <GatewayMap data={data} />
}
