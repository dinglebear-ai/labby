'use client'

import { useState } from 'react'
import { useRouter } from 'next/navigation'
import { Cpu, Download, HardDrive, MemoryStick, ServerCog, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { connectionAge, formatHostBytes, useOverviewRuntime } from '@/components/dashboard/runtime-panels'
import { useGatewayMutations, useGateways } from '@/lib/hooks/use-gateways'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import type { Gateway } from '@/lib/types/gateway'
import { getErrorMessage } from '@/lib/utils'

type ProcessRow = {
  id: string
  name: string
  command?: string
  pid?: number
  uptimeSeconds?: number
  stale?: number
  state: { label: string; tone: OrbitTone }
  gateway?: Gateway
}

function percent(used: number | null | undefined, total: number | null | undefined): number | null {
  return used != null && total ? (used / total) * 100 : null
}

/** One state per supervised stdio process, in the prototype's vocabulary. */
export function processState(gateway: Gateway): { label: string; tone: OrbitTone } {
  if ((gateway.status.likely_stale_count ?? 0) > 0) return { label: 'Stale', tone: 'warn' }
  const state = describeGatewayOperationalState(gateway)
  if (state.kind === 'disabled') return { label: 'Stopped', tone: 'neutral' }
  if (state.kind === 'disconnected') return { label: 'Offline', tone: 'error' }
  if (state.kind === 'healthy') return { label: 'Running', tone: 'success' }
  if (state.kind === 'idle' || state.kind === 'discovering') return { label: 'Starting', tone: 'accent' }
  return { label: 'Degraded', tone: 'warn' }
}

function commandLine(gateway: Gateway): string {
  const command = gateway.config.command?.split('/').pop()
  return command ? [command, ...(gateway.config.args ?? [])].join(' ') : gateway.name
}

/**
 * The Host page from the Orbit prototype: gauges for the gateway machine, then
 * the gateway daemon and every stdio process it supervises. Stale processes
 * can be cleaned up through the gateway's own cleanup action.
 */
export function HostPage() {
  const router = useRouter()
  const { health, host } = useOverviewRuntime()
  const { data: gateways, error: gatewaysError, mutate: reloadGateways } = useGateways(true, false, false)
  const { cleanupGateway } = useGatewayMutations()
  const [confirmCleanup, setConfirmCleanup] = useState(false)
  const [cleaning, setCleaning] = useState(false)
  const metrics = host.data
  const sampling = host.isLoading && !metrics

  const stdio = (gateways ?? []).filter((gateway) => gateway.transport === 'stdio')
  const staleGateways = stdio.filter((gateway) => (gateway.status.likely_stale_count ?? 0) > 0)
  const staleCount = staleGateways.reduce((total, gateway) => total + (gateway.status.likely_stale_count ?? 0), 0)
  const degradedCount = stdio.filter((gateway) => ['Degraded', 'Offline'].includes(processState(gateway).label)).length

  const rows: ProcessRow[] = [
    {
      id: 'labby',
      name: metrics?.hostname ? `labby (${metrics.hostname})` : 'labby',
      pid: health.data?.pid,
      uptimeSeconds: health.data?.uptime_s,
      state: health.error ? { label: 'Unreachable', tone: 'error' } : health.data ? { label: health.data.status === 'ok' ? 'Running' : health.data.status, tone: health.data.status === 'ok' ? 'success' : 'warn' } : { label: 'Checking', tone: 'neutral' },
    },
    ...stdio.map((gateway) => ({
      id: gateway.id,
      name: gateway.display_name || gateway.name,
      command: commandLine(gateway),
      pid: gateway.status.pid,
      uptimeSeconds: gateway.status.age_seconds,
      stale: gateway.status.likely_stale_count ?? 0,
      state: processState(gateway),
      gateway,
    })),
  ]

  const memory = percent(metrics?.memory_used_bytes, metrics?.memory_total_bytes)
  const disk = percent(metrics?.disk_used_bytes, metrics?.disk_total_bytes)
  const unavailable = sampling ? 'Sampling…' : 'Unavailable'
  const gauges = [
    {
      label: 'CPU',
      icon: <Cpu />,
      value: metrics?.cpu_percent == null ? '—' : `${Math.round(metrics.cpu_percent)}%`,
      fill: metrics?.cpu_percent ?? 0,
      detail: metrics?.cpu_percent == null ? unavailable : `${metrics.cpu_cores ? `${metrics.cpu_cores} cores · ` : ''}${metrics.scope}`,
    },
    {
      label: 'Memory',
      icon: <MemoryStick />,
      value: memory == null ? '—' : `${Math.round(memory)}%`,
      fill: memory ?? 0,
      detail: metrics?.memory_used_bytes == null ? unavailable : `${formatHostBytes(metrics.memory_used_bytes)}${metrics.memory_total_bytes == null ? '' : ` of ${formatHostBytes(metrics.memory_total_bytes)}`}${metrics.memory_limit_is_cgroup ? ' · cgroup limit' : ''}`,
    },
    {
      label: 'Disk',
      icon: <HardDrive />,
      value: disk == null ? '—' : `${Math.round(disk)}%`,
      fill: disk ?? 0,
      detail: metrics?.disk_used_bytes == null ? unavailable : `${formatHostBytes(metrics.disk_used_bytes)}${metrics.disk_total_bytes == null ? '' : ` of ${formatHostBytes(metrics.disk_total_bytes)}`} · data directory`,
    },
    {
      label: 'Processes',
      icon: <ServerCog />,
      value: metrics?.child_process_count == null ? (gateways ? String(stdio.length) : '—') : String(metrics.child_process_count),
      fill: 100,
      warn: staleCount + degradedCount > 0,
      detail: `${gateways ? `${staleCount} stale · ${degradedCount} degraded` : gatewaysError ? 'Server list unavailable' : 'Loading servers…'}${metrics?.child_rss_bytes != null ? ` · ${formatHostBytes(metrics.child_rss_bytes)} RSS` : ''}`,
    },
  ]

  const columns: OrbitColumn<ProcessRow>[] = [
    { id: 'process', label: 'Process', width: 'minmax(0, 1.4fr)', render: (row) => <OrbitCellName icon={<Cpu />} tone="protocol" mono>{row.name}{row.command && row.command !== row.name ? <span className="orbit-muted" title={row.command}> · {row.command}</span> : null}</OrbitCellName> },
    { id: 'pid', label: 'PID', width: '.7fr', render: (row) => <span className="orbit-mono">{row.pid ?? '—'}</span> },
    { id: 'uptime', label: 'Uptime', width: '.8fr', render: (row) => <span className="orbit-muted">{row.uptimeSeconds == null ? '—' : connectionAge(row.uptimeSeconds)}</span> },
    // Per-process CPU is not sampled; the gateway reports likely-stale processes per server instead.
    { id: 'stale', label: 'Stale', width: '.7fr', render: (row) => row.stale === undefined ? <span className="orbit-muted">—</span> : row.stale },
    { id: 'state', label: 'State', width: '.8fr', render: (row) => <OrbitBadge tone={row.state.tone}>{row.state.label}</OrbitBadge> },
  ]

  const downloadSnapshot = () => {
    const snapshot = { captured_at: new Date().toISOString(), health: health.data ?? null, host: metrics ?? null, server_processes: gateways ? 'read' : 'unavailable', processes: rows.map((row) => ({ id: row.id, name: row.name, command: row.command ?? null, pid: row.pid ?? null, uptime_s: row.uptimeSeconds ?? null, likely_stale: row.stale ?? null, state: row.state.label })) }
    const blob = new Blob([JSON.stringify(snapshot, null, 2)], { type: 'application/json' })
    const href = URL.createObjectURL(blob)
    const anchor = document.createElement('a')
    anchor.href = href
    anchor.download = 'labby-host-diagnostics.json'
    anchor.click()
    URL.revokeObjectURL(href)
  }

  const cleanUpStale = async () => {
    setCleaning(true)
    let killed = 0
    const failed: string[] = []
    for (const gateway of staleGateways) {
      try {
        const result = await cleanupGateway(gateway.id, false, false)
        killed += result.gateway_killed + result.local_killed + result.aggressive_killed
      } catch (error) {
        failed.push(`${gateway.name}: ${getErrorMessage(error, 'cleanup failed')}`)
      }
    }
    setCleaning(false)
    setConfirmCleanup(false)
    if (failed.length) toast.error('Some stale processes were not cleaned up', { description: failed.join('\n') })
    else toast.success(`Cleaned up ${killed} stale process${killed === 1 ? '' : 'es'}`)
  }

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Host' }]} />
      <div className="orbit-page" data-observe-page="host">
        <OrbitPageHead
          eyebrow="Observe"
          title="Host"
          sub="The gateway machine and every stdio process it supervises. Clean up stale ones."
          actions={
            <>
              <OrbitButton icon={<Download />} onClick={downloadSnapshot}>Diagnostics snapshot</OrbitButton>
              <OrbitButton icon={<Trash2 />} disabled={staleGateways.length === 0 || cleaning} title={!gateways ? 'The server list has not been read' : staleGateways.length === 0 ? 'No stale processes reported' : undefined} onClick={() => setConfirmCleanup(true)}>Clean up stale</OrbitButton>
            </>
          }
        />

        {gatewaysError && !gateways ? (
          <OrbitBanner title="The server list could not be read." action={<OrbitButton onClick={() => void reloadGateways()}>Retry</OrbitButton>}>
            The processes Labby supervises are not shown until it loads. {getErrorMessage(gatewaysError, '')}
          </OrbitBanner>
        ) : null}

        <div className="observe-gauges" role="group" aria-label="Host resource metrics">
          {gauges.map((gauge) => (
            <div key={gauge.label} className="observe-gauge">
              <div className="observe-tile-top"><span className="orbit-page-eyebrow">{gauge.label}</span>{gauge.icon}</div>
              <span className="observe-tile-value">{gauge.value}</span>
              <span className={`observe-gauge-meter${gauge.warn ? ' observe-gauge-meter-warn' : ''}`} aria-hidden="true"><span style={{ width: `${Math.min(100, Math.max(0, gauge.fill))}%` }} /></span>
              <span className="orbit-muted" style={{ fontSize: 11 }}>{gauge.detail}</span>
            </div>
          ))}
        </div>

        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={(row) => row.id}
          rowLabel={(row) => `${row.name}, ${row.state.label}`}
          onOpen={(row) => { if (row.gateway) router.push(`/gateway?id=${encodeURIComponent(row.gateway.id)}`) }}
          minWidth={640}
        />
      </div>

      <AlertDialog open={confirmCleanup} onOpenChange={(open) => { if (!cleaning) setConfirmCleanup(open) }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Clean up stale processes?</AlertDialogTitle>
            <AlertDialogDescription>
              {staleCount} likely-stale process{staleCount === 1 ? '' : 'es'} reported for {staleGateways.map((gateway) => gateway.name).join(', ')}. Labby kills the processes it associates with {staleGateways.length === 1 ? 'that server' : 'those servers'}, then reconnects {staleGateways.length === 1 ? 'it' : 'them'}.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={cleaning}>Cancel</AlertDialogCancel>
            <AlertDialogAction disabled={cleaning} onClick={(event) => { event.preventDefault(); void cleanUpStale() }}>{cleaning ? 'Cleaning up…' : 'Clean up'}</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
