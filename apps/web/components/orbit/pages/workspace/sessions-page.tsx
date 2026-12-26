'use client'

import { useState } from 'react'
import { Radio } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitMeter, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { useFleetMapData } from '@/components/orbit/use-fleet-map-data'
import { ALL_READ, unreadTitle } from '@/components/orbit/use-gateway-map-data'
import { deviceLabel, type FleetAgent } from '@/lib/fleet/fleet-model'

/** A client seen within this window counts as live. */
const LIVE_WINDOW_MS = 5 * 60_000

type SessionChip = 'all' | 'live'

export function isLiveSession(agent: FleetAgent, now = Date.now()): boolean {
  if (!agent.lastSeenAt) return false
  const seen = Date.parse(agent.lastSeenAt)
  return Number.isFinite(seen) && now - seen <= LIVE_WINDOW_MS
}

function seenLabel(lastSeenAt: string | undefined, now: number): string {
  if (!lastSeenAt) return 'Not seen'
  const minutes = Math.round((now - Date.parse(lastSeenAt)) / 60_000)
  if (!Number.isFinite(minutes)) return 'Not seen'
  if (minutes < 60) return `Seen ${Math.max(minutes, 1)} min ago`
  return `Seen ${Math.round(minutes / 60)} h ago`
}

/**
 * The prototype's Workspace › Sessions table, from the gateway's connected
 * client registry joined with the last hour of usage. MCP over HTTP is
 * stateless, so a session row is one client identity on one origin; the
 * gateway reports no loadout or steer/cancel control for it.
 */
export function SessionsPage() {
  const { model, truncated, loading, error, reads = ALL_READ, stale, retry } = useFleetMapData()
  const unread = unreadTitle(reads)
  const problem = unread ?? (stale ? 'Sessions could not be refreshed' : null)
  const callsKnown = reads.calls === 'ready'
  // Sessions join the client registry with usage; missing either, their number is not known.
  const sessionsKnown = callsKnown && reads.clients === 'ready'
  const sessionsFailed = reads.calls === 'failed' || reads.clients === 'failed'
  const [search, setSearch] = useState('')
  const [chip, setChip] = useState<SessionChip>('all')
  const now = Date.now()
  const live = model.agents.filter((agent) => isLiveSession(agent, now))
  const needle = search.trim().toLowerCase()
  const shown = (chip === 'live' ? live : model.agents).filter((agent) => !needle || `${agent.label} ${agent.version ?? ''} ${deviceLabel(agent.deviceId)}`.toLowerCase().includes(needle))
  const maxCalls = model.agents.reduce((max, agent) => Math.max(max, agent.calls), 0)

  const columns: OrbitColumn<FleetAgent>[] = [
    { id: 'session', label: 'Session', width: '1.4fr', render: (agent) => <OrbitCellName icon={<Radio />} tone="pink">{agent.label}{agent.version ? <span className="orbit-muted" style={{ fontWeight: 500 }}> {agent.version}</span> : null}</OrbitCellName> },
    { id: 'origin', label: 'Origin', width: '1fr', render: (agent) => <span className="orbit-muted">{deviceLabel(agent.deviceId)}</span> },
    { id: 'servers', label: 'Servers', width: '1fr', render: (agent) => agent.servers.length ? <span className="orbit-mono" title={agent.servers.map((server) => `${server.upstream} · ${server.calls}`).join('\n')}>{agent.servers.map((server) => server.upstream).join(', ')}</span> : <span className="orbit-muted">—</span> },
    { id: 'calls', label: 'Calls 1h', width: '.7fr', render: (agent) => (callsKnown ? agent.calls : '—') },
    { id: 'activity', label: 'Activity', width: '100px', render: (agent) => <OrbitMeter value={agent.calls} max={maxCalls} tone="pink" /> },
    { id: 'status', label: 'Status', width: '.8fr', render: (agent) => isLiveSession(agent, now) ? <OrbitBadge tone="accent" pulse>Live</OrbitBadge> : <span className="orbit-muted" title={agent.lastSeenAt}>{seenLabel(agent.lastSeenAt, now)}</span> },
  ]

  return <>
    <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Sessions' }]} />
    <div className="orbit-page" data-workspace-page="sessions">
      <OrbitPageHead
        eyebrow="Workspace"
        title="Sessions"
        sub="Agents talking to the gateway right now, one row per client and origin, with the servers they call."
        badge={{ tone: 'accent', label: reads.clients === 'ready' ? `${live.length} live` : '— live', pulse: live.length > 0 }}
      />
      {problem ? <div role="alert" className="orbit-banner ws-alert"><span><b>{sessionsFailed && !model.agents.length ? 'Sessions unavailable' : problem}.</b> <span className="orbit-muted">{(unread ? error : stale)?.message}</span></span><span className="orbit-banner-action"><OrbitButton onClick={retry}>Retry</OrbitButton></span></div> : null}
      {truncated ? <OrbitBanner title="Usage is truncated.">Call counts cover the busiest clients only.</OrbitBanner> : null}
      <OrbitToolbar
        search={search}
        onSearch={setSearch}
        placeholder="Filter sessions"
        chips={[{ id: 'all', label: 'All', count: sessionsKnown ? model.agents.length : undefined }, { id: 'live', label: 'Live', count: reads.clients === 'ready' ? live.length : undefined }]}
        active={chip}
        onChip={(id) => setChip(id as SessionChip)}
      />
      <OrbitTable
        columns={columns}
        rows={shown}
        rowKey={(agent) => agent.id}
        rowLabel={(agent) => `${agent.label}, ${isLiveSession(agent, now) ? 'live' : seenLabel(agent.lastSeenAt, now)}`}
        minWidth={760}
        empty={sessionsFailed && !model.agents.length ? 'Sessions could not be read.' : loading ? 'Loading sessions…' : model.agents.length ? 'Nothing matches. Clear the filter to see everything.' : 'No agent has called the gateway in the last hour.'}
      />
    </div>
  </>
}
