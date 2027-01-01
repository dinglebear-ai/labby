'use client'

import { ServerInspector } from '@/components/orbit/map-inspector'
import * as React from 'react'
import Link from 'next/link'
import { Eye, FileText, MoreHorizontal, Pencil, Play, RefreshCw, Search, Server, Trash2, TriangleAlert, Wrench } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBadge, OrbitCellName, OrbitMeter, OrbitTable, type OrbitColumn } from '@/components/orbit/orbit-page'
import { useMayOpenPage } from '@/components/auth/page-access'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { connectionAge } from '@/components/dashboard/runtime-panels'
import { gatewayDetailHref } from '@/lib/api/gateway-config'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { serverStatus } from './server-state'
import type { Gateway } from '@/lib/types/gateway'
import type { UpstreamUsage } from '@/lib/types/metrics'
import { REMOVE_GATEWAY_CONFIRM_LABEL, REMOVE_GATEWAY_TITLE, removeGatewayDescription } from './gateway-confirmations'

export type ServerStatusChip = 'all' | 'connected' | 'degraded' | 'offline'

type ServerRow = { gateway: Gateway; usage?: UpstreamUsage; status: ReturnType<typeof serverStatus> }

type CleanupSummary = { preview?: { label: string; occurredAt: string }; cleanup?: { label: string; occurredAt: string } }

/**
 * The Servers table from the Orbit prototype: name, type, status, tools
 * exposed of discovered, calls over the last hour, median latency and process
 * age. Rows open the server, or only select it when the session may not open
 * its page; the trailing menu keeps every row action of the detailed table,
 * with the same disable and remove confirmations.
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
  // The access rule is per page, not per server.
  const canOpenDetails = useMayOpenPage()(gatewayDetailHref(''))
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

  const columns: OrbitColumn<ServerRow>[] = [
    { id: 'server', label: 'Server', width: '1.5fr', render: (row) => <OrbitCellName icon={<Server />} tone="warn" mono>{serverName(row.gateway)}</OrbitCellName> },
    { id: 'transport', label: 'Type', width: '.7fr', render: (row) => <span className="orbit-muted" title={row.gateway.transport}>{row.gateway.transport === 'stdio' ? 'Command' : 'Web'}</span> },
    { id: 'status', label: 'Status', width: '1.3fr', render: (row) => <OrbitBadge tone={row.status.tone} icon={row.status.icon} pulse={row.status.pulse}>{row.status.label}</OrbitBadge> },
    { id: 'tools', label: 'Tools', width: '.7fr', render: (row) => `${row.gateway.status?.exposed_tool_count ?? 0} / ${row.gateway.status?.discovered_tool_count ?? 0}` },
    { id: 'traffic', label: 'Calls, 1 hour', width: '1fr', render: (row) => (
      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 10 }}>
        <OrbitMeter value={row.usage?.calls ?? 0} max={maxCalls} tone={row.status.tone === 'warn' ? 'warn' : 'accent'} />
        <span className="orbit-muted">{row.usage?.calls ?? 0}</span>
      </span>
    ) },
    { id: 'latency', label: 'Usual time', width: '.8fr', render: (row) => (row.usage?.calls && typeof row.usage.p50Ms === 'number' ? formatMs(row.usage.p50Ms) : <span className="orbit-muted">—</span>) },
    { id: 'age', label: 'Running for', width: '.8fr', render: (row) => (typeof row.gateway.status?.age_seconds === 'number' ? connectionAge(row.gateway.status.age_seconds) : <span className="orbit-muted">—</span>) },
  ]

  return (
    <>
      <OrbitTable
        columns={columns}
        rows={rows}
        rowKey={(row) => row.gateway.id}
        rowLabel={(row) => `${canOpenDetails ? 'Open ' : ''}${serverName(row.gateway)}, ${row.status.label}`}
        {...(canOpenDetails ? { rowHref: (row: ServerRow) => gatewayDetailHref(row.gateway.id) } : { onOpen: () => {}, canOpen: () => false })}
        trailingWidth="90px"
        inspect={(row, close) => <ServerInspector id={row.gateway.id} onClose={close} />}
        trailing={(row) => {
          const gateway = row.gateway
          const cleanupSummary = cleanupSummaryByGatewayId[gateway.id]
          return (
            <span style={{ display: 'inline-flex', gap: 2 }}>
              {canOpenDetails ? (
                <Link href={`${gatewayDetailHref(gateway.id)}&tab=logs`} className="orbit-icon-btn" title="View server logs" aria-label={`View logs for ${gateway.name}`}>
                  <FileText size={14} aria-hidden="true" />
                </Link>
              ) : null}
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button type="button" data-visible-label className="orbit-icon-btn" title={`More actions for ${gateway.name}`}>
                    <MoreHorizontal size={16} aria-hidden="true" />
                    <span className="sr-only">More actions</span>
                  </button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  {canOpenDetails ? <DropdownMenuItem asChild><Link href={gatewayDetailHref(gateway.id)}><Eye className="mr-2 size-4" />View details</Link></DropdownMenuItem> : null}
                  <DropdownMenuItem onClick={() => onEdit(gateway)}><Pencil className="mr-2 size-4" />Edit server</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => requestToggleEnabled(gateway)}>
                    {gateway.enabled ?? true ? <><Trash2 className="mr-2 size-4" />Turn off server</> : <><Play className="mr-2 size-4" />Turn on server</>}
                  </DropdownMenuItem>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem onClick={() => onTest(gateway)}><Play className="mr-2 size-4" />Test connection</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => onReload(gateway)}><RefreshCw className="mr-2 size-4" />Reload server</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => onCleanup(gateway, false, true)}><Search className="mr-2 size-4" />See what a clean-up would stop</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => onCleanup(gateway, false, false)}><Wrench className="mr-2 size-4" />Clean up processes</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => onCleanup(gateway, true, true)}><Search className="mr-2 size-4" />See what a full clean-up would stop</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => onCleanup(gateway, true, false)}><TriangleAlert className="mr-2 size-4" />Full clean-up</DropdownMenuItem>
                  {cleanupSummary ? (
                    <>
                      <DropdownMenuSeparator />
                      <DropdownMenuItem onClick={() => onClearCleanupHistory(gateway)}><Trash2 className="mr-2 size-4" />Clear clean-up history</DropdownMenuItem>
                    </>
                  ) : null}
                  <DropdownMenuSeparator />
                  <DropdownMenuItem onClick={() => setRemoveTarget(gateway)} className="text-destructive focus:text-destructive">
                    <Trash2 className="mr-2 size-4" />
                    Remove server
                  </DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            </span>
          )
        }}
      />
      <ActionConfirmationDialog
        open={disableTarget !== null}
        title="Turn off server?"
        description="Your apps can no longer use this server. Chats that were using it may fail until you turn it on again."
        confirmLabel="Turn off server"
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
