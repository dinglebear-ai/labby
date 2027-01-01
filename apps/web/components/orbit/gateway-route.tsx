'use client'

import Link from 'next/link'
import { ChevronRight } from 'lucide-react'

import { useMayOpenPage } from '@/components/auth/page-access'
import { LabbyIcon } from '@/components/labby-icon'
import { ClientLogo } from './client-logo'
import { clientLogoSlug } from './client-logo-slug'
import { MapReadNotice, callsPerMinute, serverLatency, serverTone } from './gateway-map'
import { formatLatency } from './map-geometry'
import { ALL_READ, useGatewayMapData, type GatewayMapData } from './use-gateway-map-data'

/** Servers listed before the rest fold into one link. */
const MAX_SERVERS = 8

const STATE = { ok: 'Connected', warn: 'Needs attention', off: 'Offline' } as const
const ORDER = { off: 0, warn: 1, ok: 2 } as const

/**
 * The gateway map for a phone, where the round one has no room: the same
 * clients, gateway and servers as one line from top to bottom. What needs a
 * look comes first, then the busiest.
 */
export function GatewayRoute({ data }: { data: GatewayMapData }) {
  const mayOpen = useMayOpenPage()
  const reads = data.reads ?? ALL_READ
  const callsKnown = reads.servers === 'ready' && reads.calls === 'ready'
  const totalKnown = reads.calls === 'ready' && (data.totalCalls !== undefined || reads.servers === 'ready')
  const total = data.totalCalls ?? data.servers.reduce((sum, server) => sum + server.calls, 0)
  const servers = [...data.servers].sort((a, b) => ORDER[serverTone(a)] - ORDER[serverTone(b)] || b.calls - a.calls || a.name.localeCompare(b.name))
  const shown = servers.slice(0, MAX_SERVERS)
  const hidden = servers.length - shown.length

  return (
    <section className="orbit-route" data-route-map aria-label="Gateway map">
      {data.clients.length ? (
        <ul className="orbit-route-clients" aria-label="Connected apps">
          {data.clients.map((client) => (
            <li key={client.key}>
              {clientLogoSlug(client.name) ? <ClientLogo name={client.name} size={14} /> : <span className="orbit-route-dot client" aria-hidden="true" />}
              {client.name}
            </li>
          ))}
        </ul>
      ) : reads.clients === 'ready' ? <p className="orbit-route-none">No app is connected</p> : null}

      <div className="orbit-route-core" data-linked={data.clients.length ? '1' : undefined}>
        <LabbyIcon size={40} />
        <span><b>labby-gateway</b><small>{totalKnown ? callsPerMinute(total) : '—'} calls/min{typeof data.p50Ms === 'number' ? ` · p50 ${formatLatency(data.p50Ms)}` : ''}</small></span>
      </div>

      {shown.length ? (
        <ol className="orbit-route-servers" aria-label="Servers">
          {shown.map((server) => {
            const tone = serverTone(server)
            const latency = serverLatency(server)
            const detail = tone === 'off' || !callsKnown ? STATE[tone] : `${tone === 'warn' ? `${STATE.warn} · ` : ''}${server.calls} ${server.calls === 1 ? 'call' : 'calls'}${typeof latency === 'number' ? ` · ${formatLatency(latency)}` : ''}`
            const href = `/gateway?id=${encodeURIComponent(server.id)}`
            const body = <><span className={`orbit-route-dot ${tone}`} aria-hidden="true" /><b>{server.name}</b><small>{detail}</small></>
            return (
              <li key={server.id} data-tone={tone}>
                {mayOpen('/gateway') ? <Link href={href} className="orbit-route-server">{body}<ChevronRight aria-hidden="true" /></Link> : <span className="orbit-route-server">{body}</span>}
              </li>
            )
          })}
        </ol>
      ) : null}
      {hidden > 0 && mayOpen('/gateways') ? <Link href="/gateways" className="orbit-route-rest">All {servers.length} servers</Link> : null}

      {!data.loading && reads.servers === 'ready' && !servers.length ? (
        <p className="orbit-route-none">No servers yet.{mayOpen('/gateways') ? <> <Link href="/gateways">Add a server</Link></> : null}</p>
      ) : null}
      <MapReadNotice reads={reads} error={data.error} onRetry={data.retry} stale={data.staleReads} corner={false} />
    </section>
  )
}

export default function LiveGatewayRoute() {
  return <GatewayRoute data={useGatewayMapData()} />
}
