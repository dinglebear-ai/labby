'use client'

import * as React from 'react'
import { Loader2, MoreHorizontal, Plus, Route as RouteIcon, Zap } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { ProtectedMcpRoutesPanel, type ProtectedMcpRoutesView } from '@/components/gateway/protected-mcp-routes-panel'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCard, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { doctorApi, isBlockingDoctorSeverity } from '@/lib/api/doctor-client'
import type { ProtectedMcpRoute } from '@/lib/types/gateway'
import { getErrorMessage } from '@/lib/utils'
import { smokeRoutePlan, smokeRouteSummary } from './route-smoke-summary'

/** What the route serves: a Loadout, one upstream, or a backend MCP URL. */
export function routeTarget(route: ProtectedMcpRoute): string {
  if (route.target?.kind === 'gateway_subset' && route.target.loadout) return `Loadout ${route.target.loadout}`
  if (route.upstream) return `Server ${route.upstream}`
  return route.backend_url ?? '—'
}

function RouteState({ route }: { route: ProtectedMcpRoute }) {
  if (route.restart_required) return <OrbitBadge tone="warn">Restart · {route.pending_operation ?? 'update'}</OrbitBadge>
  return route.enabled ? <OrbitBadge tone="success">On</OrbitBadge> : <OrbitBadge tone="neutral">Off</OrbitBadge>
}

/** The prototype's Protected routes page around the existing route editor and handlers. */
export function RoutesPage() {
  return <ProtectedMcpRoutesPanel renderPage={(view) => <RoutesPageView {...view} />} />
}

function RoutesPageView({ routes, isLoading, error, pendingRestartCount, pendingAction, startCreate, startEdit, remove, editorDialog }: ProtectedMcpRoutesView) {
  const [filter, setFilter] = React.useState('')
  const [smoking, setSmoking] = React.useState(false)
  const needle = filter.trim().toLowerCase()
  const unread = Boolean(error) && routes.length === 0
  const visible = routes.filter((route) => !needle || [route.name, route.public_host, route.public_path, routeTarget(route), route.scopes.join(' ')].some((value) => value.toLowerCase().includes(needle)))

  /** Runs the doctor's reverse-proxy check for routes that are not explicitly disabled. */
  const smokeAll = async () => {
    setSmoking(true)
    let failed = 0
    const { checked, skipped } = smokeRoutePlan(routes)
    try {
      for (const route of checked) {
        try {
          const report = await doctorApi.proxyCheck({ app_url: window.location.origin, mcp_url: `https://${route.public_host}`, route: route.public_path })
          if (report.findings.some((finding) => isBlockingDoctorSeverity(finding.severity))) failed += 1
        } catch (cause) {
          failed += 1
          toast.error(`${route.name}: ${getErrorMessage(cause, 'proxy smoke failed')}`)
        }
      }
      const summary = smokeRouteSummary(checked.length, failed, skipped)
      toast[summary.tone](summary.message)
    } finally {
      setSmoking(false)
    }
  }

  const columns: OrbitColumn<ProtectedMcpRoute>[] = [
    { id: 'route', label: 'Route', width: '1.2fr', render: (route) => <OrbitCellName icon={<RouteIcon />} tone="accent">{route.name}</OrbitCellName> },
    { id: 'path', label: 'Public path', width: '1.4fr', render: (route) => <span className="orbit-mono" title={`https://${route.public_host}${route.public_path}`}>{route.public_host}{route.public_path}</span> },
    { id: 'target', label: 'Target', width: '1fr', render: (route) => <span className="orbit-muted" title={routeTarget(route)}>{routeTarget(route)}</span> },
    { id: 'scope', label: 'Permission', width: '.8fr', render: (route) => <span className="orbit-mono orbit-muted">{route.scopes.join(', ') || '—'}</span> },
    { id: 'state', label: 'State', width: '1fr', render: (route) => <RouteState route={route} /> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Protected addresses' }]} />
      <div className="orbit-page" data-orbit-gateway data-routes-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Protected addresses"
          sub="Public addresses that ask people to sign in. Each leads to a Loadout, one server or another MCP address."
          actions={<>
            <OrbitButton icon={smoking ? <Loader2 className="animate-spin" /> : <Zap />} disabled={smoking || routes.length === 0} onClick={() => void smokeAll()}>Smoke test all</OrbitButton>
            <OrbitButton tone="primary" icon={<Plus />} onClick={startCreate}>Add address</OrbitButton>
          </>}
        />
        {pendingRestartCount > 0 ? <OrbitBanner title={`${pendingRestartCount} protected address change${pendingRestartCount === 1 ? ' is' : 's are'} saved for restart.`}>Labby still uses the addresses it started with. Restart it to use the changes.</OrbitBanner> : null}
        {error ? <OrbitBanner title="Protected addresses could not be loaded.">{getErrorMessage(error, 'The protected addresses could not be loaded')}</OrbitBanner> : null}
        <OrbitToolbar search={filter} onSearch={setFilter} placeholder="Find an address" chips={[{ id: 'all', label: 'All', count: isLoading || unread ? undefined : routes.length }]} active="all" />
        {isLoading ? <OrbitCard><p className="orbit-empty">Loading protected addresses…</p></OrbitCard> : (
          <OrbitTable
            columns={columns}
            rows={visible}
            rowKey={(route) => route.name}
            rowLabel={(route) => `${route.name}, ${route.enabled ? 'enabled' : 'disabled'}`}
            onOpen={(route) => { if (route.pending_operation !== 'remove') startEdit(route) }}
            trailing={(route) => (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${route.name}`}><MoreHorizontal size={16} aria-hidden="true" /></button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  <DropdownMenuItem disabled={route.pending_operation === 'remove'} onClick={() => startEdit(route)}>Edit</DropdownMenuItem>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem variant="destructive" disabled={pendingAction === `remove:${route.name}` || route.pending_operation === 'remove'} onClick={() => remove(route)}>Remove protected address</DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            )}
            empty={unread ? 'Protected addresses could not be read.' : routes.length === 0 ? 'No protected addresses yet.' : undefined}
          />
        )}
        {editorDialog}
      </div>
    </>
  )
}
