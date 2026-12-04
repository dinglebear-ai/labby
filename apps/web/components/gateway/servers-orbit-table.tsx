'use client'

import { ServerInspector } from '@/components/orbit/map-inspector'
import * as React from 'react'
import Link from 'next/link'
import { Eye, FileText, MoreHorizontal, Pencil, Play, RefreshCw, Search, Server, Trash2, TriangleAlert, Wrench } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitCellName, OrbitMeter, OrbitTable, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { connectionAge } from '@/components/dashboard/runtime-panels'
import { gatewayDetailHref } from '@/lib/api/gateway-config'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import type { Gateway } from '@/lib/types/gateway'
import type { UpstreamUsage } from '@/lib/types/metrics'
import { REMOVE_GATEWAY_CONFIRM_LABEL, REMOVE_GATEWAY_TITLE, removeGatewayDescription } from './gateway-confirmations'
import { canRemoveGateway } from './gateway-table'

export type ServerStatusChip = 'all' | 'connected' | 'degraded' | 'offline'

/** One label and tone per server, as the prototype's status column shows it. */
export function serverStatus(gateway: Gateway): { label: string; tone: OrbitTone } {
  const state = describeGatewayOperationalState(gateway)
  if (state.kind === 'disabled') return { label: 'Disabled', tone: 'neutral' }
  if (state.kind === 'disconnected') return { label: 'Offline', tone: 'error' }
  if (state.kind === 'healthy') return { label: 'Connected', tone: 'success' }
  if (state.kind === 'discovering') return { label: 'Discovering', tone: 'accent' }
  if (state.kind === 'idle') return { label: 'Idle', tone: 'neutral' }
  return { label: 'Degraded', tone: 'warn' }
}

type ServerRow = { gateway: Gateway; usage?: UpstreamUsage; status: ReturnType<typeof serverStatus> }

type CleanupSummary = { preview?: { label: string; occurredAt: string }; cleanup?: { label: string; occurredAt: string } }

/**
 * The Servers table from the Orbit prototype: name, transport, status, tools
 * exposed of discovered, calls over the last hour, median latency and process
 * age. Rows open the server; the trailing menu keeps every row action of the
 * detailed table, with the same disable and remove confirmations.
 */
export function ServersOrbitTable({
  gateways,
  cleanupSummaryByGatewayId = {},
  onEdit,
  onTest,
  onReload,
  onCleanup,
  onClearCleanupHistory,
  onToggleEnabled,
  onDelete,
}: {
  gateways: Gateway[]
  cleanupSummaryByGatewayId?: Record<string, CleanupSummary>
  onEdit: (gateway: Gateway) => void
  onTest: (gateway: Gateway) => void
  onReload: (gateway: Gateway) => void
  onCleanup: (gateway: Gateway, aggressive: boolean, dryRun: boolean) => void
  onClearCleanupHistory: (gateway: Gateway) => void
  onToggleEnabled: (gateway: Gateway) => void
  onDelete: (gateway: Gateway) => void
}) {
  const metrics = useDashboardMetrics('1h')
  const usage = React.useMemo(() => new Map((metrics.data?.upstreams ?? []).map((row) => [row.name, row])), [metrics.data?.upstreams])
  const rows: ServerRow[] = gateways.map((gateway) => ({ gateway, usage: usage.get(gateway.name), status: serverStatus(gateway) }))
  const maxCalls = rows.reduce((max, row) => Math.max(max, row.usage?.calls ?? 0), 0)

  const [disableTarget, setDisableTarget] = React.useState<Gateway | null>(null)
  const [removeTarget, setRemoveTarget] = React.useState<Gateway | null>(null)
  const requestToggleEnabled = (gateway: Gateway) => {
    if (gateway.enabled ?? true) setDisableTarget(gateway)
    else onToggleEnabled(gateway)
  }
  // gateway.remove is destructive; stale in-process services only clear derived
  // bookkeeping and are non-destructive in the action catalog, as in GatewayTable.
  const requestRemove = (gateway: Gateway) => {
    if (gateway.source === 'in_process') onDelete(gateway)
    else setRemoveTarget(gateway)
  }

  const columns: OrbitColumn<ServerRow>[] = [
    { id: 'server', label: 'Server', width: '1.5fr', render: (row) => <OrbitCellName icon={<Server />} tone="warn" mono>{serverName(row.gateway)}</OrbitCellName> },
    { id: 'transport', label: 'Transport', width: '.7fr', render: (row) => <span className="orbit-muted">{row.gateway.transport === 'in_process' ? 'built-in' : row.gateway.transport}</span> },
    { id: 'status', label: 'Status', width: '1fr', render: (row) => <OrbitBadge tone={row.status.tone} pulse={row.status.label === 'Discovering'}>{row.status.label}</OrbitBadge> },
    { id: 'tools', label: 'Tools', width: '.7fr', render: (row) => `${row.gateway.status?.exposed_tool_count ?? 0} / ${row.gateway.status?.discovered_tool_count ?? 0}` },
    { id: 'traffic', label: 'Calls 1h', width: '1fr', render: (row) => (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 10 }}>
        <OrbitMeter value={row.usage?.calls ?? 0} max={maxCalls} tone={row.status.tone === 'warn' ? 'warn' : 'accent'} />
        <span className="orbit-muted">{row.usage?.calls ?? 0}</span>
      </span>
    ) },
    { id: 'latency', label: 'p50', width: '.7fr', render: (row) => (row.usage?.calls && typeof row.usage.p50Ms === 'number' ? formatMs(row.usage.p50Ms) : <span className="orbit-muted">—</span>) },
    { id: 'age', label: 'Up', width: '.7fr', render: (row) => (typeof row.gateway.status?.age_seconds === 'number' ? connectionAge(row.gateway.status.age_seconds) : <span className="orbit-muted">—</span>) },
  ]

  return (
    <>
      <OrbitTable
        columns={columns}
        rows={rows}
        rowKey={(row) => row.gateway.id}
        rowLabel={(row) => `Open ${serverName(row.gateway)}, ${row.status.label}`}
        rowHref={(row) => gatewayDetailHref(row.gateway.id)}
        trailingWidth="90px"
        inspect={(row, close) => <ServerInspector id={row.gateway.id} onClose={close} />}
        trailing={(row) => {
          const gateway = row.gateway
          const probes = gateway.source !== 'in_process'
          const cleanupSummary = cleanupSummaryByGatewayId[gateway.id]
          return (
            <span style={{ display: 'inline-flex', gap: 2 }}>
              <Link href={`${gatewayDetailHref(gateway.id)}&tab=logs`} className="orbit-icon-btn" title="View server logs" aria-label={`View logs for ${gateway.name}`}>
                <FileText size={14} aria-hidden="true" />
              </Link>
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button type="button" data-visible-label className="orbit-icon-btn" title={`More actions for ${gateway.name}`}>
                    <MoreHorizontal size={16} aria-hidden="true" />
                    <span className="sr-only">More actions</span>
                  </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  <DropdownMenuItem asChild><Link href={gatewayDetailHref(gateway.id)}><Eye className="mr-2 size-4" />View details</Link></DropdownMenuItem>
                  <DropdownMenuItem onClick={() => onEdit(gateway)}><Pencil className="mr-2 size-4" />Edit server</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => requestToggleEnabled(gateway)}>
                    {gateway.enabled ?? true ? <><Trash2 className="mr-2 size-4" />Disable server</> : <><Play className="mr-2 size-4" />Enable server</>}
                  </DropdownMenuItem>
                  {probes ? (
                    <>
                      <DropdownMenuSeparator />
                      <DropdownMenuItem onClick={() => onTest(gateway)}><Play className="mr-2 size-4" />Test connection</DropdownMenuItem>
                      <DropdownMenuItem onClick={() => onReload(gateway)}><RefreshCw className="mr-2 size-4" />Reload server</DropdownMenuItem>
                      <DropdownMenuItem onClick={() => onCleanup(gateway, false, true)}><Search className="mr-2 size-4" />Preview cleanup</DropdownMenuItem>
                      <DropdownMenuItem onClick={() => onCleanup(gateway, false, false)}><Wrench className="mr-2 size-4" />Cleanup runtime</DropdownMenuItem>
                      <DropdownMenuItem onClick={() => onCleanup(gateway, true, true)}><Search className="mr-2 size-4" />Preview aggressive cleanup</DropdownMenuItem>
                      <DropdownMenuItem onClick={() => onCleanup(gateway, true, false)}><TriangleAlert className="mr-2 size-4" />Aggressive cleanup</DropdownMenuItem>
                      {cleanupSummary ? (
                        <>
                          <DropdownMenuSeparator />
                          <DropdownMenuItem onClick={() => onClearCleanupHistory(gateway)}><Trash2 className="mr-2 size-4" />Clear cleanup history</DropdownMenuItem>
                        </>
                      ) : null}
                    </>
                  ) : null}
                  {canRemoveGateway(gateway) ? (
                    <>
                      <DropdownMenuSeparator />
                      <DropdownMenuItem onClick={() => requestRemove(gateway)} className="text-destructive focus:text-destructive">
                        <Trash2 className="mr-2 size-4" />
                        {gateway.source === 'in_process' ? 'Remove stale service' : 'Remove server'}
                      </DropdownMenuItem>
                    </>
                  ) : null}
                </DropdownMenuContent>
              </DropdownMenu>
            </span>
          )
        }}
      />
      <ActionConfirmationDialog
        open={disableTarget !== null}
        title="Disable server?"
        description="Connected clients should no longer have access to this server. Existing sessions may fail until the gateway is enabled again."
        confirmLabel="Disable server"
        onOpenChange={(open) => { if (!open) setDisableTarget(null) }}
        onConfirm={() => {
          const gateway = disableTarget
          setDisableTarget(null)
          if (gateway && (gateway.enabled ?? true)) onToggleEnabled(gateway)
        }}
      />
      {removeTarget !== null ? (
        <ActionConfirmationDialog
          open
          title={REMOVE_GATEWAY_TITLE}
          description={removeGatewayDescription(removeTarget.name, removeTarget.config.imported_from?.client)}
          confirmLabel={REMOVE_GATEWAY_CONFIRM_LABEL}
          confirmPhrase={removeTarget.name}
          onOpenChange={(open) => { if (!open) setRemoveTarget(null) }}
          onConfirm={() => {
            const gateway = removeTarget
            setRemoveTarget(null)
            onDelete(gateway)
          }}
        />
      ) : null}
    </>
  )
}

/** The prototype lists servers by their configured identifier, in mono. */
function serverName(gateway: Gateway): string {
  return gateway.display_name || gateway.name
}

function formatMs(ms: number): string {
  return ms >= 1000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms)} ms`
}
