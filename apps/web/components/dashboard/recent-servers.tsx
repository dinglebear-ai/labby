'use client'

import { capabilityLabel } from '@/lib/gateway-capabilities'
import Link from 'next/link'
import { ArrowRight, Server } from 'lucide-react'
import { useMayOpenPage } from '@/components/auth/page-access'
import { Skeleton } from '@/components/ui/skeleton'
import { gatewayDetailHref } from '@/lib/api/gateway-config'
import { describeGatewayOperationalState } from '@/lib/gateway-operational-state'
import type { Gateway } from '@/lib/types/gateway'

export type RecentServer = Pick<Gateway, 'id' | 'name' | 'transport' | 'enabled' | 'warnings'> & {
  status: Pick<Gateway['status'], 'healthy' | 'connected' | 'exposed_tool_count' | 'catalog_warming' | 'last_error' | 'likely_stale_count' | 'capability_observation'>
}

export function RecentServers({ gateways, loading = false, error = false }: { gateways: RecentServer[]; loading?: boolean; error?: boolean }) {
  const mayOpen = useMayOpenPage()
  const mayManage = mayOpen('/gateways')
  return <section aria-label="Recent servers" className="overflow-hidden rounded-aurora-2 border border-aurora-border-subtle bg-aurora-panel-medium shadow-[var(--aurora-shadow-medium)]">
    <header className="flex items-center justify-between border-b border-aurora-border-subtle px-[14px] py-[10px]">
      <div className="flex items-center gap-2">
        <span aria-hidden="true" className="grid size-[22px] shrink-0 place-items-center rounded-[7px] border text-aurora-accent-primary" style={{ borderColor: 'color-mix(in srgb, var(--aurora-accent-primary) var(--aurora-tint-medium), transparent)', background: 'color-mix(in srgb, var(--aurora-accent-primary) var(--aurora-tint-subtle), transparent)' }}><Server className="size-3" /></span>
        <h2 className="text-[10px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">Recent Servers</h2>
      </div>
      {mayManage ? <Link href="/gateways" className="inline-flex items-center gap-1 rounded-lg px-1.5 py-0.5 text-[11px] font-semibold text-aurora-text-muted hover:bg-aurora-hover-bg hover:text-aurora-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">View All<ArrowRight aria-hidden="true" className="size-[11px]"/></Link> : null}
    </header>
    {loading ? <div role="status" aria-label="Loading recent servers" className="space-y-2 px-[14px] py-2">{[0, 1, 2].map(index => <Skeleton key={index} className="h-5 w-full"/>)}</div>
      : error ? <p role="status" className="px-[14px] py-3 text-xs text-aurora-text-muted">Recent servers are unavailable.</p>
      : gateways.length === 0 ? <div className="px-[14px] py-3 text-xs text-aurora-text-muted"><p>No servers configured.</p>{mayManage ? <Link href="/gateways" className="mt-2 inline-block text-aurora-accent-strong underline">Add server</Link> : null}</div>
      : <ul>{gateways.slice(0, 5).map(gateway => {
        const operational = describeGatewayOperationalState(gateway)
        const color = (operational.kind === 'disabled' || operational.kind === 'idle')
          ? 'bg-aurora-text-muted'
          : operational.kind === 'disconnected'
            ? 'bg-aurora-error'
            : operational.kind === 'degraded'
              ? 'bg-aurora-warn'
              : operational.kind === 'discovering'
                ? 'bg-aurora-accent-primary'
                : 'bg-aurora-success'
        const href = gatewayDetailHref(gateway.id)
        const row = <>
          <span title={operational.reason} aria-label={operational.label} className={`size-1.5 shrink-0 rounded-full ${color}`}/>
          <span className="min-w-0 flex-1 truncate font-display text-[12.5px] font-bold text-aurora-text-primary">{gateway.name}</span>
          <span className="shrink-0 text-[9.5px] font-semibold uppercase tracking-[.1em] text-aurora-text-muted">{gateway.transport}</span>
          <span title={gateway.status.capability_observation ? `${capabilityLabel(gateway.status as Gateway['status'], 'tools')} exposed/discovered tools` : 'Exposed downstream tools'} aria-label={gateway.status.capability_observation ? `${capabilityLabel(gateway.status as Gateway['status'], 'tools')} exposed/discovered tools` : `${gateway.status.exposed_tool_count} exposed downstream tools`} className="max-w-[140px] shrink-0 break-words text-right text-[11.5px] font-semibold tabular-nums text-aurora-text-primary">{gateway.status.capability_observation ? capabilityLabel(gateway.status as Gateway['status'], 'tools') : gateway.status.exposed_tool_count}</span>
        </>
        return <li key={gateway.id} className="border-t border-aurora-border-subtle/70 first:border-t-0">{mayOpen(href) ? <Link href={href} className="flex min-w-0 items-center gap-[9px] px-[14px] py-2 hover:bg-aurora-hover-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-aurora-accent-primary">{row}</Link> : <div className="flex min-w-0 items-center gap-[9px] px-[14px] py-2">{row}</div>}</li>
      })}</ul>}
  </section>
}
