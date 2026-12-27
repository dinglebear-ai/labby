'use client'

import * as React from 'react'
import Link from 'next/link'
import { Bot, Server, Wrench } from 'lucide-react'
import { useBrowserSession } from '@/lib/auth/session'
import { authorityIdentity } from '@/lib/auth/authority'

import { GatewayApiError, gatewayAction, gatewayApi } from '@/lib/api/gateway-client'
import { isAbortError } from '@/lib/api/service-action-client'
import type { GatewayNotification } from '@/lib/notification-acknowledgements'
import { humanizeCapabilityError, type BackendGatewayMcpRuntimeView } from '@/lib/server/gateway-adapter'
import { describeGatewayOperationalState, type GatewayOperationalInput } from '@/lib/gateway-operational-state'

export function deriveConsoleAttention(
  runtime: readonly BackendGatewayMcpRuntimeView[],
  gateways: readonly (GatewayOperationalInput & { name: string })[] = [],
): string[] {
  const byName = new Map(gateways.map(gateway => [gateway.name, gateway]))
  return runtime.filter(row => {
    const gateway = byName.get(row.name)
    return describeGatewayOperationalState({
      enabled: row.enabled,
      warnings: gateway?.warnings,
      status: {
        ...gateway?.status,
        connected: row.connected === true,
        healthy: gateway?.status.healthy ?? row.connected === true,
        likely_stale_count: row.likely_stale_count,
        capability_observation: row.capability_observation,
      },
    }).kind === 'disconnected'
  }).map(row => row.name)
}

export function deriveConsoleCapabilityAlerts(runtime: readonly BackendGatewayMcpRuntimeView[]): GatewayNotification[] {
  return runtime.flatMap(row => {
    if (row.enabled === false || row.connected !== true) return []
    return (['tools', 'resources', 'prompts', 'skills'] as const).flatMap(kind => {
      const family = row.capability_observation?.[kind]
      if (family?.state !== 'failed' && !family?.error?.trim()) return []
      const error = family?.error?.trim()
      const message = error ? humanizeCapabilityError(error, { name: row.name, url: row.target }) : `${kind} capability discovery failed; refresh to retry.`
      return [{
        key: `gateway:${row.name}:capability:${kind}`,
        fingerprint: row.notification_incidents?.[kind] ?? error ?? message,
        gatewayName: row.name,
        message,
      }]
    })
  })
}

export interface GatewayClientView {
  subject?: string | null
  client_name?: string | null
  client_version?: string | null
  transport: string
  connected_at: string
}

export interface ConsoleStatusSnapshot {
  connected: number
  total: number
  sessions?: number
  /** Set when the client inventory request failed, so the sessions metric reads as unavailable rather than vanishing. */
  sessionsUnavailable?: string
  tools: number
}

export function deriveConsoleStatus(
  runtime: readonly BackendGatewayMcpRuntimeView[],
  clients?: readonly GatewayClientView[],
): ConsoleStatusSnapshot {
  const enabled = runtime.filter((row) => row.enabled !== false)
  return {
    connected: enabled.filter((row) => row.connected === true).length,
    total: enabled.length,
    sessions: clients?.length,
    tools: enabled.reduce((sum, row) => sum + (row.exposed_tool_count ?? 0), 0),
  }
}

/** Colour for the "up" metric: healthy only when every enabled upstream is connected. */
export function upstreamMetricColor(snapshot: Pick<ConsoleStatusSnapshot, 'connected' | 'total'>): string {
  if (snapshot.total === 0) return 'var(--aurora-text-muted)'
  return snapshot.connected === snapshot.total ? 'var(--aurora-success)' : 'var(--aurora-warn)'
}

export type ConsoleStatusState =
  | { kind: 'loading' }
  | { kind: 'ready'; snapshot: ConsoleStatusSnapshot; attention?: string[]; disconnectedOccurrences?: Record<string, string>; alerts?: GatewayNotification[]; runtimeAlerts?: GatewayNotification[] }
  /** The viewer lacks gateway admin scope: expected, so no chrome is shown. */
  | { kind: 'unauthorized' }
  | { kind: 'unavailable'; reason: string }

function failureReason(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

/**
 * Missing admin scope is an expected outcome for ordinary viewers; an aborted
 * request (unmount or authority change) is not a failure; anything else is surfaced.
 */
export function classifyStatusFailure(error: unknown): ConsoleStatusState {
  if (isAbortError(error)) return { kind: 'loading' }
  if (error instanceof GatewayApiError && (error.status === 401 || error.status === 403)) return { kind: 'unauthorized' }
  return { kind: 'unavailable', reason: failureReason(error) }
}

export async function loadConsoleStatus(signal: AbortSignal): Promise<ConsoleStatusState> {
  const [runtimeResult, clientsResult, gatewayResult] = await Promise.allSettled([
    gatewayAction<BackendGatewayMcpRuntimeView[]>('gateway.mcp.list', {}, signal),
    gatewayAction<GatewayClientView[]>('gateway.clients.list', {}, signal),
    gatewayApi.list(signal),
  ])
  if (runtimeResult.status !== 'fulfilled') return classifyStatusFailure(runtimeResult.reason)
  const snapshot = deriveConsoleStatus(runtimeResult.value, clientsResult.status === 'fulfilled' ? clientsResult.value : undefined)
  if (clientsResult.status === 'rejected' && !isAbortError(clientsResult.reason)) snapshot.sessionsUnavailable = failureReason(clientsResult.reason)
  const alerts = gatewayResult.status === 'fulfilled' ? gatewayResult.value.flatMap(gateway => (gateway.warnings ?? []).map(warning => ({ key: `gateway:${gateway.name}:warning:${warning.code}`, fingerprint: warning.occurrence_id ?? `${warning.code}:${warning.message}`, gatewayName: gateway.name, message: warning.message }))) : undefined
  const runtimeAlerts = deriveConsoleCapabilityAlerts(runtimeResult.value)
  for (const runtime of runtimeResult.value) if ((runtime.likely_stale_count ?? 0) > 0) runtimeAlerts.push({ key: `gateway:${runtime.name}:stale`, fingerprint: runtime.notification_incidents?.stale ?? String(runtime.likely_stale_count), gatewayName: runtime.name, message: `${runtime.likely_stale_count} likely stale processes` })
  return { kind: 'ready', snapshot, alerts, runtimeAlerts, disconnectedOccurrences: Object.fromEntries(runtimeResult.value.flatMap(row => row.notification_incidents?.tools ? [[row.name, row.notification_incidents.tools]] : [])), attention: deriveConsoleAttention(runtimeResult.value, gatewayResult.status === 'fulfilled' ? gatewayResult.value : undefined) }
}

function Metric({
  value,
  label,
  color,
  title,
  href,
  icon: Icon,
}: {
  value: React.ReactNode
  label: string
  color: string
  /** Explains an unavailable value; also exposed as the accessible name. */
  title?: string
  href: string
  icon: React.ComponentType<{ size?: number; strokeWidth?: number }>
}) {
  return (
    <Link
      href={href}
      data-menurow="1"
      title={title}
      aria-label={title ?? `${value} ${label}`}
      style={{
        display: 'inline-flex',
        alignItems: 'center',
        height: 26,
        padding: '0 9px',
        border: '1px solid transparent',
        borderRadius: 8,
        textDecoration: 'none',
        gap: 5,
        color: 'var(--aurora-text-muted)',
        fontSize: 12.5,
        lineHeight: 'normal',
        fontWeight: 600,
        whiteSpace: 'nowrap',
      }}
    >
      <span aria-hidden="true" style={{ color }}><Icon size={13} strokeWidth={1.8} /></span>
      <span style={{ color, fontWeight: 700, fontVariantNumeric: 'tabular-nums' }}>{value}</span>
    </Link>
  )
}

// Status chrome is best-effort: the console stays fully usable when the
// snapshot is unavailable (for example when the viewer lacks admin scope),
// but the failure is still shown rather than rendered as "nothing to report".
export function ConsoleStatusContent({ state }: { state: ConsoleStatusState }): React.ReactElement | null {
  switch (state.kind) {
    case 'loading':
    case 'unauthorized':
      return null
    case 'unavailable':
      return (
        <span
          data-console-status-unavailable="1"
          role="status"
          aria-label={`Gateway status is unavailable: ${state.reason}`}
          title={`Gateway status is unavailable: ${state.reason}`}
          style={{ color: 'var(--aurora-text-muted)', fontSize: 11.5, lineHeight: 'normal', whiteSpace: 'nowrap' }}
        >
          status unavailable
        </span>
      )
    case 'ready':
      return (
        <>
          <Metric
            value={`${state.snapshot.connected}/${state.snapshot.total}`}
            href="/gateways"
            label="up"
            color={upstreamMetricColor(state.snapshot)}
            icon={Server}
          />
          {state.snapshot.sessions !== undefined ? (
            <Metric
              value={state.snapshot.sessions}
              href="/agents"
              label="sessions"
              color="var(--aurora-accent-pink)"
              icon={Bot}
            />
          ) : state.snapshot.sessionsUnavailable ? (
            <Metric
              value="—"
              href="/agents"
              label="sessions"
              color="var(--aurora-text-muted)"
              title={`Session count is unavailable: ${state.snapshot.sessionsUnavailable}`}
              icon={Bot}
            />
          ) : null}
          <Metric
            value={state.snapshot.tools}
            href="/tools"
            label="tools"
            color="var(--aurora-accent-strong)"
            icon={Wrench}
          />
        </>
      )
  }
}

export function useConsoleStatus(enabled = true): ConsoleStatusState {
  const session = useBrowserSession()
  const identity = session.status === 'authenticated' ? authorityIdentity(session.authority) : session.status
  const [result, setResult] = React.useState<{ identity: string; state: ConsoleStatusState }>({ identity, state: { kind: 'loading' } })

  React.useEffect(() => {
    if (!enabled) return
    const controller = new AbortController()
    let timer: ReturnType<typeof setTimeout> | undefined
    const refresh = async () => {
      try {
        const state = await loadConsoleStatus(controller.signal)
        if (!controller.signal.aborted) setResult({ identity, state })
      } catch (error: unknown) {
        if (!controller.signal.aborted) setResult({ identity, state: classifyStatusFailure(error) })
      } finally {
        if (!controller.signal.aborted) timer = setTimeout(() => { void refresh() }, 30_000)
      }
    }
    void refresh()
    return () => { controller.abort(); clearTimeout(timer) }
  }, [enabled, identity])

  if (!enabled) return { kind: 'unauthorized' }
  return result.identity === identity ? result.state : { kind: 'loading' } as ConsoleStatusState
}

export function ConsoleStatusStrip({ state }: { state: ConsoleStatusState }) {

  return (
    <div
      data-console-status-strip="1"
      className="max-[1040px]:!hidden"
      style={{
        display: 'flex',
        alignItems: 'center',
        gap: 0,
        minWidth: 0,
        marginLeft: 14,
        paddingLeft: 8,
        borderLeft: '1px solid color-mix(in srgb, var(--aurora-border-default) 70%, transparent)',
        flexShrink: 0,
      }}
    >
      <ConsoleStatusContent state={state} />
    </div>
  )
}
