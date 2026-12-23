'use client'

import useSWR from 'swr'

import type { SpaceId } from '@/components/console/nav-model'
import { gatewayAction } from '@/lib/api/gateway-client'

type Queues = {
  attention: number
  pairings?: ReadonlyArray<{ status: string }>
  pendingImports?: readonly unknown[]
  quarantined?: readonly unknown[]
}

/** Pill counts keyed by nav item id; a queue that has not loaded shows no count. */
export function pillCounts(queues: Queues): Partial<Record<string, number>> {
  return {
    Attention: queues.attention,
    ...(queues.pairings ? { Requests: queues.pairings.filter((pairing) => pairing.status === 'pending').length } : {}),
    ...(queues.pendingImports ? { Imports: queues.pendingImports.length } : {}),
    ...(queues.quarantined ? { Virtual: queues.quarantined.length } : {}),
  }
}

const POLL = { refreshInterval: 60_000, revalidateOnFocus: false, shouldRetryOnError: false }

/**
 * The prototype's queue counts on the page pills. Only the space whose pills
 * are showing is polled, once a minute.
 */
export function usePillCounts(space: SpaceId | null, attention: number): Partial<Record<string, number>> {
  // The browser client loads only when its space is showing, keeping it out of every page's first load.
  const pairings = useSWR(space === 'home' ? 'orbit-pill-requests' : null, () => import('@/lib/api/browser-client').then(({ browserApi }) => browserApi.pairings()), POLL)
  const pendingImports = useSWR(space === 'gateway' ? 'orbit-pill-imports' : null, () => gatewayAction<unknown[]>('gateway.import_pending.list', {}), POLL)
  const quarantined = useSWR(space === 'gateway' ? 'orbit-pill-quarantine' : null, () => gatewayAction<unknown[]>('gateway.virtual_server.quarantine.list', {}), POLL)
  return pillCounts({
    attention,
    pairings: pairings.data,
    pendingImports: Array.isArray(pendingImports.data) ? pendingImports.data : undefined,
    quarantined: Array.isArray(quarantined.data) ? quarantined.data : undefined,
  })
}
