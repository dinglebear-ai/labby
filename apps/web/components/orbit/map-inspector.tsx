'use client'

import * as React from 'react'
import { useRouter } from 'next/navigation'
import useSWR from 'swr'
import { toast } from 'sonner'
import { Bot, Clock, Copy, MonitorSmartphone, Package, Sparkles, RotateCcw, ScanSearch, Server, ServerCog, ShieldCheck, Trash2, WandSparkles, Zap, type LucideIcon } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { connectionAge, formatHostBytes, useOverviewRuntime } from '@/components/dashboard/runtime-panels'
import { removeGatewayDescription } from '@/components/gateway/gateway-confirmations'
import { GatewayFormDialog } from '@/components/gateway/gateway-form-dialog'
import { OrbitInspector, type InspectorAction, type OrbitTone } from '@/components/orbit/orbit-page'
import { setupTargetFor } from '@/components/orbit/pages/gateway/clients-page'
import { doctorApi } from '@/lib/api/doctor-client'
import { gatewayAction } from '@/lib/api/gateway-client'
import { fetchServerUsage, fetchUsageSlice } from '@/lib/api/metrics-client'
import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { artifactInstallCommand } from '@/components/depot/install-command'
import type { FederatedArtifact } from '@/lib/api/depot-client'
import { OPEN_PHOENIX_EVENT } from '@/lib/command-palette-events'
import { useDashboardMetrics } from '@/lib/hooks/use-dashboard-metrics'
import { useGatewayMutations } from '@/lib/hooks/use-gateways'
import { formatUiRelativeTime } from '@/lib/format-ui-time'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import { externalClientCommand } from '@/lib/settings/external-clients'
import type { Gateway, UpdateGatewayInput } from '@/lib/types/gateway'
import { getErrorMessage } from '@/lib/utils'
import { formatLatency } from './map-geometry'
import { useGatewayMapData } from './use-gateway-map-data'
import { useFleetMapData } from './use-fleet-map-data'

/** How a server authenticates upstream, from its config. */
export function serverAuthLabel(gateway: Pick<Gateway, 'transport' | 'config'>): { badge: string; field: string } {
  if (gateway.transport === 'in_process') return { badge: 'Built-in', field: 'Built into Labby' }
  if (gateway.config.oauth_enabled) return { badge: 'OAuth', field: 'OAuth' }
  if (gateway.config.bearer_token_env) return { badge: 'Bearer', field: `Bearer token · ${gateway.config.bearer_token_env}` }
  if (gateway.transport === 'stdio') return { badge: 'Local', field: 'Local process' }
  return { badge: 'None', field: 'No authentication' }
}

/** Where the server came from: an imported client config or the console. */
export function serverOriginLabel(gateway: Pick<Gateway, 'config' | 'source' | 'transport'>): string {
  if (gateway.transport === 'in_process') return 'Built into Labby'
  const imported = gateway.config.imported_from
  if (imported) return `Imported from ${imported.client}`
  return gateway.source && gateway.source !== 'config' ? gateway.source : 'Added in console'
}

/** Inspector for something the map no longer has. */
function Gone({ icon, title, detail, onClose }: { icon: LucideIcon; title: string; detail: string; onClose: () => void }) {
  return <OrbitInspector icon={icon} title={title} onClose={onClose}><p className="orbit-muted">{detail}</p></OrbitInspector>
}

/** The gateway core: process health, host load, traffic and gateway-wide actions. */
export function CoreInspector({ onClose }: { onClose: () => void }) {
  const router = useRouter()
  const { health, host } = useOverviewRuntime()
  const day = useDashboardMetrics('24h')
  const data = useGatewayMapData()
  const [busy, setBusy] = React.useState<string>()
  const degraded = data.servers.filter((server) => server.connected && !server.healthy).length
  const offline = data.servers.filter((server) => !server.connected).length
  const metrics = host.data
  const serving = health.data?.status === 'ok' || health.data?.status === 'ready'
  const audit = async () => {
    setBusy('doctor.audit.full')
    try {
      const report = await doctorApi.auditFull()
      const warnings = report.findings.filter((finding) => finding.severity === 'warn').length
      const failures = report.findings.filter((finding) => finding.severity === 'fail' || finding.severity === 'error').length
      toast.success(failures ? `Audit found ${failures} failing ${failures === 1 ? 'check' : 'checks'}` : warnings ? `Audit passed with ${warnings} ${warnings === 1 ? 'warning' : 'warnings'}` : 'Audit passed', { description: 'doctor.audit.full' })
    } catch (error) {
      toast.error(getErrorMessage(error, 'The audit could not run'))
    } finally {
      setBusy(undefined)
    }
  }
  return (
    <OrbitInspector
      icon={ServerCog}
      title="labby-gateway"
      mono
      meta={[health.data?.mode, metrics?.hostname, metrics?.platform].filter(Boolean).join(' · ') || undefined}
      badges={[
        { tone: serving ? 'success' : 'warn', label: serving ? 'Serving' : health.error ? 'Unreachable' : 'Checking' },
        ...(degraded ? [{ tone: 'warn' as const, label: `${degraded} degraded` }] : []),
        ...(offline ? [{ tone: 'error' as const, label: `${offline} offline` }] : []),
      ]}
      big={day.data ? day.data.tool_calls.total.toLocaleString() : '—'}
      bigLabel="calls in 24 h"
      fields={[
        { label: 'Servers', value: `${data.servers.length - offline} of ${data.servers.length} connected` },
        { label: 'p50 / p95', value: day.data ? `${formatLatency(day.data.latency.p50)} / ${formatLatency(day.data.latency.p95)}` : '—' },
        { label: 'CPU / mem', value: metrics?.available ? `${metrics.cpu_percent === null ? '—' : `${Math.round(metrics.cpu_percent)}%`} · ${metrics.memory_used_bytes === null ? '—' : formatHostBytes(metrics.memory_used_bytes)}${metrics.memory_total_bytes ? ` of ${formatHostBytes(metrics.memory_total_bytes)}` : ''}` : '—' },
        { label: 'Uptime', value: typeof health.data?.uptime_s === 'number' ? connectionAge(health.data.uptime_s) : '—' },
        ...(health.data?.pid ? [{ label: 'PID', value: String(health.data.pid), mono: true }] : []),
      ]}
      actions={[
        { label: 'Run full audit', icon: ShieldCheck, action: 'doctor.audit.full', busy: busy === 'doctor.audit.full', run: () => void audit() },
        { label: 'Find local MCP configs', icon: ScanSearch, action: 'gateway.discover', run: () => router.push('/imports') },
      ]}
      secondary={{ label: 'Diagnostics', href: '/settings/doctor' }}
      primary={{ label: 'Host', href: '/host' }}
      onClose={onClose}
    />
  )
}

/** One upstream server: health, latency, traffic and its actions, as in the prototype. */
export function ServerInspector({ id, onClose }: { id: string; onClose: () => void }) {
  const data = useGatewayMapData()
  const router = useRouter()
  const { testGateway, reloadGateway, removeGateway, updateGateway } = useGatewayMutations()
  const server = data.servers.find((candidate) => candidate.id === id)
  const gateway = data.gateways.find((candidate) => candidate.id === id)
  const usage = useSWR(server ? ['orbit-server-usage', server.name] : null, () => fetchServerUsage(server!.name), { refreshInterval: 60_000, revalidateOnFocus: false })
  const [busy, setBusy] = React.useState<string>()
  const [editing, setEditing] = React.useState(false)
  const [removing, setRemoving] = React.useState(false)
  if (!server || !gateway) return <Gone icon={Server} title="Not found" detail="This server is no longer configured." onClose={onClose} />

  const operational = describeGatewayOperationalState(gateway)
  const auth = serverAuthLabel(gateway)
  const status = gateway.status
  const u = usage.data
  const tone: OrbitTone = operational.kind === 'healthy' ? 'success' : operational.kind === 'disconnected' ? 'error' : operational.kind === 'disabled' ? 'neutral' : 'warn'
  const run = async (action: string, task: () => Promise<string>) => {
    setBusy(action)
    try {
      toast.success(await task(), { description: action })
    } catch (error) {
      toast.error(getErrorMessage(error, `${action} failed`), { description: action })
    } finally {
      setBusy(undefined)
    }
  }
  const actions: InspectorAction[] = [
    { label: 'Test connection', icon: Zap, action: 'gateway.test', busy: busy === 'gateway.test', run: () => void run('gateway.test', async () => {
      const result = await testGateway(gateway.id)
      return result.success ? `${gateway.name} answered${typeof result.latency_ms === 'number' ? ` in ${formatLatency(result.latency_ms)}` : ''}` : result.message
    }) },
    ...(gateway.transport === 'in_process' ? [] : [{ label: 'Restart process', icon: RotateCcw, action: 'gateway.mcp.restart', busy: busy === 'gateway.mcp.restart', run: () => void run('gateway.mcp.restart', async () => {
      await reloadGateway(gateway.id)
      return `Restarted ${gateway.name}`
    }) }]),
    { label: 'Enrich descriptions', icon: WandSparkles, action: 'gateway.enrich.preview', busy: busy === 'gateway.enrich.preview', run: () => void run('gateway.enrich.preview', async () => {
      const preview = await gatewayAction<{ proposals?: unknown[] }>('gateway.enrich.preview', { upstreams: [gateway.name] })
      const count = preview.proposals?.length ?? 0
      return count ? `${count} ${count === 1 ? 'description' : 'descriptions'} ready` : 'No descriptions to improve'
    }) },
    ...(gateway.transport === 'in_process' ? [] : [{ label: 'Remove server', icon: Trash2, action: 'gateway.remove', danger: true, run: () => setRemoving(true) }]),
  ]

  return (
    <>
      <OrbitInspector
        icon={Server}
        tone="protocol"
        title={gateway.name}
        mono
        meta={`${gateway.transport === 'in_process' ? 'built-in' : gateway.transport} · ${status.exposed_tool_count} of ${status.discovered_tool_count} tools exposed`}
        badges={[{ tone, label: operational.label === 'Healthy' ? 'Connected' : operational.label }, { tone: 'neutral', label: auth.badge }]}
        big={u && u.calls ? formatLatency(u.p95Ms) : '—'}
        bigTone={operational.kind === 'healthy' ? 'accent' : 'warn'}
        bigLabel={u ? `p95 · ${u.calls.toLocaleString()} calls in 24 h` : 'p95 · loading'}
        spark={u?.series}
        fields={[
          { label: 'Endpoint', value: gateway.config.url ?? ([gateway.config.command, ...(gateway.config.args ?? [])].filter(Boolean).join(' ') || '—'), mono: true },
          { label: 'Auth', value: auth.field },
          { label: 'p50 / p95', value: u && u.calls ? `${formatLatency(u.p50Ms)} / ${formatLatency(u.p95Ms)}` : 'No calls in 24 h' },
          { label: 'Last check', value: status.reconciled_at ? formatUiRelativeTime(status.reconciled_at) : '—' },
          { label: 'Origin', value: serverOriginLabel(gateway) },
          ...(status.last_error ? [{ label: 'Last error', value: status.last_error }] : []),
        ]}
        list={{ title: 'Most-called tools', rows: (u?.top ?? []).map((tool) => ({ a: tool.tool, b: tool.calls.toLocaleString() })), empty: 'No calls in 24 h.' }}
        actions={actions}
        secondary={gateway.transport === 'in_process' ? undefined : { label: 'Edit', run: () => setEditing(true) }}
        primary={{ label: 'Open server', href: `/gateway?id=${encodeURIComponent(gateway.id)}` }}
        onClose={onClose}
      />
      {editing ? <GatewayFormDialog open onOpenChange={setEditing} gateway={gateway} onSave={async (input) => { await updateGateway(gateway.id, input as UpdateGatewayInput) }} /> : null}
      <ActionConfirmationDialog
        open={removing}
        title={`Remove ${gateway.name}?`}
        description={removeGatewayDescription(gateway.name, gateway.config.imported_from?.client)}
        confirmLabel="Remove server"
        confirmPhrase={gateway.name}
        busy={busy === 'gateway.remove'}
        onOpenChange={setRemoving}
        onConfirm={() => void run('gateway.remove', async () => {
          await removeGateway(gateway.id)
          setRemoving(false)
          onClose()
          router.refresh()
          return gateway.config.imported_from ? `Removed ${gateway.name} · restore from Import queue` : `Removed ${gateway.name}`
        })}
      />
    </>
  )
}

/** One MCP client identity talking to this gateway. */
export function ClientInspector({ clientKey, onClose }: { clientKey: string; onClose: () => void }) {
  const data = useGatewayMapData()
  const client = data.clients.find((candidate) => candidate.key === clientKey)
  if (!client) return <Gone icon={Bot} title="No longer connected" detail="This client is not in the client registry any more." onClose={onClose} />
  const sessions = client.sessions ?? 1
  const target = client.raw ? setupTargetFor(client.raw) : undefined
  const command = target ? externalClientCommand([target], 'saved-cli') : undefined
  const copy = async () => {
    if (!command) return
    try {
      await navigator.clipboard.writeText(command)
      toast.success(`Copied the ${client.name} setup command`)
    } catch {
      toast.error('Could not copy. Open Clients to copy the command.')
    }
  }
  return (
    <OrbitInspector
      icon={Bot}
      tone="pink"
      title={client.name}
      meta={`${sessions} ${sessions === 1 ? 'session' : 'sessions'}`}
      badges={[{ tone: 'accent', label: 'Connected' }]}
      fields={[
        { label: 'Sessions', value: String(sessions) },
        ...(client.raw?.client_version ? [{ label: 'Version', value: client.raw.client_version, mono: true }] : []),
        ...(client.raw?.transport ? [{ label: 'Transport', value: client.raw.transport }] : []),
        ...(client.raw?.authorized_client_id ? [{ label: 'OAuth client', value: client.raw.authorized_client_id, mono: true }] : []),
        ...(client.raw?.network_origin ? [{ label: 'Origin', value: client.raw.network_origin, mono: true }] : []),
        ...(client.lastSeenAt ? [{ label: 'Last seen', value: formatUiRelativeTime(client.lastSeenAt) }] : []),
      ]}
      secondary={command ? { label: 'Copy config', run: () => void copy() } : { label: 'Connect clients', href: '/clients' }}
      primary={{ label: 'Show devices', href: '/devices' }}
      onClose={onClose}
    />
  )
}

/** A network origin and the agents seen from it. */
export function DeviceInspector({ id, onClose }: { id: string; onClose: () => void }) {
  const { model } = useFleetMapData()
  const device = model.devices.find((candidate) => candidate.id === id)
  if (!device) return <Gone icon={MonitorSmartphone} title="No longer seen" detail="No client from this origin is in the last hour or the client registry." onClose={onClose} />
  const agents = model.agents.filter((agent) => agent.deviceId === device.id)
  const reaching = [...new Set(agents.flatMap((agent) => agent.servers.map((server) => server.upstream)))]
  const oauth = [...new Set(agents.map((agent) => agent.authorizedClientId).filter(Boolean))]
  const copyId = async () => {
    try {
      await navigator.clipboard.writeText(device.origin)
      toast.success(`Copied ${device.origin}`)
    } catch {
      toast.error('Could not copy the origin.')
    }
  }
  return (
    <OrbitInspector
      icon={MonitorSmartphone}
      title={device.label}
      meta={[device.userAgents[0], 'seen in the last hour'].filter(Boolean).join(' · ')}
      badges={[{ tone: 'success', label: 'Connected' }]}
      big={device.calls.toLocaleString()}
      bigLabel="calls this hour"
      fields={[
        { label: 'Network origin', value: device.origin, mono: true },
        ...(oauth.length ? [{ label: 'OAuth clients', value: oauth.join(', '), mono: true }] : []),
        { label: 'Reaching', value: reaching.length ? reaching.join(', ') : 'No calls', mono: true },
      ]}
      list={{ title: 'Agents on this device', rows: agents.map((agent) => ({ a: `${agent.label}${agent.version ? ` ${agent.version}` : ''}`, b: String(agent.calls) })) }}
      secondary={{ label: 'Copy ID', run: () => void copyId() }}
      primary={{ label: 'Sessions', href: '/agents' }}
      onClose={onClose}
    />
  )
}

/** One client identity on one origin and the servers it calls. */
export function AgentInspector({ id, onClose }: { id: string; onClose: () => void }) {
  const { model } = useFleetMapData()
  const agent = model.agents.find((candidate) => candidate.id === id)
  if (!agent) return <Gone icon={Bot} title="No longer seen" detail="This client is not in the last hour or the client registry." onClose={onClose} />
  const device = model.devices.find((candidate) => candidate.id === agent.deviceId)
  const live = agent.lastSeenAt ? Date.now() - Date.parse(agent.lastSeenAt) < 5 * 60_000 : agent.calls > 0
  return (
    <OrbitInspector
      icon={Bot}
      tone="pink"
      title={agent.label}
      meta={`on ${device?.label ?? agent.deviceId}${agent.version ? ` · ${agent.version}` : ''}`}
      badges={[{ tone: live ? 'accent' : 'neutral', label: live ? 'Live' : 'Idle' }]}
      big={agent.calls.toLocaleString()}
      bigLabel="calls this hour"
      fields={[
        ...(agent.subjectTag ? [{ label: 'Subject', value: agent.subjectTag, mono: true }] : []),
        ...(agent.authorizedClientId ? [{ label: 'OAuth client', value: agent.authorizedClientId, mono: true }] : []),
        ...(agent.lastSeenAt ? [{ label: 'Last seen', value: formatUiRelativeTime(agent.lastSeenAt) }] : []),
      ]}
      list={{ title: 'Calling', rows: agent.servers.map((server) => ({ a: server.upstream, b: `${server.calls}/h` })), empty: 'No calls in the last hour.' }}
      secondary={{ label: 'Activity', href: '/usage' }}
      primary={{ label: 'Sessions', href: '/agents' }}
      onClose={onClose}
    />
  )
}

const HOUR_MS = 3_600_000

/** One scrubbed hour on Activity: its rate, p95, what happened and the busiest tools. */
export function HourInspector({ since, onClose }: { since: number; onClose: () => void }) {
  const shell = useOptionalConsoleShell()
  const slice = useSWR(['orbit-hour', since], () => fetchUsageSlice(since, since + HOUR_MS), { revalidateOnFocus: false, shouldRetryOnError: false })
  const hour = new Date(since).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
  const today = new Date(since).toDateString() === new Date().toDateString()
  const s = slice.data
  const total = s?.total ?? s?.upstreams.reduce((sum, row) => sum + row.calls, 0) ?? 0
  const failed = s?.failed ?? 0
  const busiest = s ? [...s.upstreams].sort((a, b) => b.calls - a.calls)[0] : undefined
  const perMinute = total / 60
  return (
    <OrbitInspector
      icon={Clock}
      title={`At ${hour}`}
      meta={`Scrubbed · ${today ? 'today' : 'yesterday'}`}
      badges={[failed ? { tone: 'warn', label: `${failed} failed` } : { tone: 'success', label: 'Steady' }]}
      big={s ? (perMinute < 10 ? String(Number(perMinute.toFixed(1))) : String(Math.round(perMinute))) : '—'}
      bigLabel={`calls / min${s?.p95Ms ? ` · p95 ${formatLatency(s.p95Ms)}` : ''}`}
      fields={[{ label: 'What happened', value: s ? `${total.toLocaleString()} calls${busiest && busiest.calls ? `, busiest ${busiest.name} (${busiest.calls.toLocaleString()})` : ''}${failed ? `, ${failed} failed` : ''}` : slice.error ? 'Usage for this hour is unavailable.' : 'Loading…' }]}
      list={{ title: 'Top tools this hour', rows: (s?.top ?? []).map((tool) => ({ a: tool.tool.split('::').pop() ?? tool.tool, b: tool.calls.toLocaleString() })), empty: 'No calls this hour.' }}
      secondary={{ label: 'Ask Phoenix', run: () => window.dispatchEvent(new Event(OPEN_PHOENIX_EVENT)) }}
      primary={{ label: 'Open Logs', run: () => shell?.setLogsOpen(true) }}
      onClose={onClose}
    />
  )
}

/** A catalog artifact picked in the Discover galaxy. */
export function GalaxyInspector({ artifact, providerName, onClose }: { artifact: FederatedArtifact; providerName: string; onClose: () => void }) {
  const kind = artifact.kind ?? artifact.descriptor?.kind ?? 'artifact'
  const name = artifact.title ?? artifact.descriptor?.title ?? artifact.name ?? artifact.descriptor?.name ?? artifact.artifactId
  const namespace = artifact.namespace ?? artifact.descriptor?.namespace
  const install = artifactInstallCommand(artifact)
  const behind = artifact.upstreamBehind ?? 0
  const copy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text)
      toast.success(`Copied ${label}`)
    } catch {
      toast.error(`Could not copy the ${label}.`)
    }
  }
  return (
    <OrbitInspector
      icon={/mcp/i.test(kind) ? Package : Sparkles}
      tone={/mcp/i.test(kind) ? 'protocol' : 'pink'}
      title={name}
      mono
      meta={`${kind} · ${providerName}`}
      badges={[
        ...(behind ? [{ tone: 'accent' as const, label: 'Update available' }] : []),
        ...(artifact.publisherVerified ? [{ tone: 'success' as const, label: 'Verified publisher' }] : []),
        ...(artifact.publication?.visibility ? [{ tone: 'neutral' as const, label: artifact.publication.visibility }] : []),
      ]}
      fields={[
        { label: 'Kind', value: kind },
        { label: 'Where', value: providerName },
        ...(namespace ? [{ label: 'Publisher', value: namespace, mono: true }] : []),
        ...(artifact.updatedLabel ? [{ label: 'Updated', value: artifact.updatedLabel }] : []),
        ...(artifact.metrics?.installs !== undefined ? [{ label: 'Installs', value: artifact.metrics.installs.toLocaleString() }] : []),
        ...(artifact.description ?? artifact.descriptor?.description ? [{ label: 'About', value: artifact.description ?? artifact.descriptor?.description }] : []),
      ]}
      actions={install ? [{ label: 'Copy install command', icon: Copy, action: 'depot add', run: () => void copy(install, 'install command') }] : []}
      secondary={{ label: 'Copy ID', run: () => void copy(artifact.artifactId, 'artifact ID') }}
      primary={{ label: behind ? 'Update' : 'Open', href: `/depot?artifactProvider=${encodeURIComponent(artifact.providerId)}&artifact=${encodeURIComponent(artifact.artifactId)}` }}
      onClose={onClose}
    />
  )
}
