'use client'

import useSWR from 'swr'

import type { SpaceId } from '@/components/console/nav-model'
import type { DepotArtifact } from '@/lib/api/depot-client'
import { gatewayAction } from '@/lib/api/gateway-client'
import { artifactNeedsReview } from '@/lib/depot/needs-review'

type Queues = {
  attention: number
  pairings?: ReadonlyArray<{ status: string }>
  pendingImports?: readonly unknown[]
  quarantined?: readonly unknown[]
  jobs?: ReadonlyArray<{ status: string }>
  artifacts?: ReadonlyArray<Pick<DepotArtifact, 'license'>>
}

/** Pill counts keyed by nav item id; a queue that has not loaded shows no count. */
export function pillCounts(queues: Queues): Partial<Record<string, number>> {
  return {
    Attention: queues.attention,
    ...(queues.pairings ? { Requests: queues.pairings.filter((pairing) => pairing.status === 'pending').length } : {}),
    ...(queues.pendingImports ? { Imports: queues.pendingImports.length } : {}),
    ...(queues.quarantined ? { Virtual: queues.quarantined.length } : {}),
    ...(queues.jobs ? { Jobs: queues.jobs.filter((job) => job.status === 'failed').length } : {}),
    ...(queues.artifacts ? { Publishing: queues.artifacts.filter(artifactNeedsReview).length } : {}),
  }
}

const POLL = { refreshInterval: 60_000, revalidateOnFocus: false, shouldRetryOnError: false }

/**
 * The prototype's queue counts on the page pills. Only the space whose pills
 * are showing is polled, once a minute.
 */
export function usePillCounts(space: SpaceId | null, attention: number): Partial<Record<string, number>> {
  // The browser and depot clients load only when their space is showing, keeping them out of every page's first load.
  const pairings = useSWR(space === 'home' ? 'orbit-pill-requests' : null, () => import('@/lib/api/browser-client').then(({ browserApi }) => browserApi.pairings()), POLL)
  const pendingImports = useSWR(space === 'gateway' ? 'orbit-pill-imports' : null, () => gatewayAction<unknown[]>('gateway.import_pending.list', {}), POLL)
  const quarantined = useSWR(space === 'gateway' ? 'orbit-pill-quarantine' : null, () => gatewayAction<unknown[]>('gateway.virtual_server.quarantine.list', {}), POLL)
  const jobs = useSWR(space === 'catalog' ? 'orbit-pill-jobs' : null, () => import('@/lib/api/depot-client').then(({ depotIngestJobs }) => depotIngestJobs(100)), POLL)
  const artifacts = useSWR(space === 'catalog' ? 'orbit-pill-publishing' : null, () => import('@/lib/api/depot-client').then(({ depotCall }) => depotCall<{ result: { artifacts: DepotArtifact[] } }>('depot.artifacts.list', { limit: 200 })), POLL)
  return pillCounts({
    attention,
    pairings: pairings.data,
    pendingImports: Array.isArray(pendingImports.data) ? pendingImports.data : undefined,
    quarantined: Array.isArray(quarantined.data) ? quarantined.data : undefined,
    jobs: jobs.data,
    artifacts: artifacts.data?.result.artifacts,
  })
}
