'use client'

import { usePathname, useRouter, useSearchParams } from 'next/navigation'

import { FleetMap } from './fleet-map'
import { GatewayMap } from './gateway-map'
import { useFleetMapData } from './use-fleet-map-data'
import { useGatewayMapData } from './use-gateway-map-data'

export type HomeMapMode = 'gateway' | 'fleet'

export function mapModeFromSearch(search: { get(name: string): string | null } | null): HomeMapMode {
  return search?.get('map') === 'fleet' ? 'fleet' : 'gateway'
}

function GatewayMode() {
  return <GatewayMap data={useGatewayMapData()} />
}

function FleetMode() {
  return <FleetMap data={useFleetMapData()} />
}

/** Home's live map, mounted by the shell behind the sheet; `?map=fleet` selects fleet mode. */
export default function HomeMap() {
  const router = useRouter()
  const pathname = usePathname() ?? '/'
  const mode = mapModeFromSearch(useSearchParams())
  const choose = (next: HomeMapMode) => router.replace(next === 'fleet' ? `${pathname}?map=fleet` : pathname)

  return (
    <>
      {mode === 'fleet' ? <FleetMode /> : <GatewayMode />}
      <div className="orbit-map-modes" role="group" aria-label="Map mode">
        {(['gateway', 'fleet'] as const).map((value) => (
          <button key={value} type="button" className="orbit-chip" data-map-mode={value} aria-pressed={mode === value} onClick={() => choose(value)}>
            {value === 'gateway' ? 'Gateway' : 'Fleet'}
          </button>
        ))}
      </div>
    </>
  )
}
