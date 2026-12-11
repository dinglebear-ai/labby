'use client'

import useSWR from 'swr'
import { useSyncExternalStore } from 'react'

import { fetchConnectedClients } from '@/lib/api/metrics-client'
import { normalizeGatewayApiBase } from '@/lib/api/gateway-config'
import { getBrowserSessionContextIdentity, getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'
import type { ConnectedClient } from '@/lib/types/gateway'

/** SWR key shared by every consumer, so the Overview panel and the maps make one request. */
export function connectedClientsKey(base: string, context: string, epoch: number) {
  return ['overview-connected-clients', base, context, epoch] as const
}

/** `gateway.clients.list`, refreshed every 10 s and scoped to the browser authority and API target. */
export function useConnectedClients() {
  const epoch = useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const context = getBrowserSessionContextIdentity()
  const base = normalizeGatewayApiBase()
  return useSWR<ConnectedClient[]>(connectedClientsKey(base, context, epoch), () => fetchConnectedClients(), {
    revalidateOnFocus: true,
    focusThrottleInterval: 15_000,
    refreshWhenHidden: false,
    refreshWhenOffline: false,
    shouldRetryOnError: false,
    refreshInterval: 10_000,
  })
}
