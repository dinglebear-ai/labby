'use client'

import { useMemo, useState, type ReactNode } from 'react'
import Link from 'next/link'
import useSWR from 'swr'
import { z } from 'zod'
import { assertGatewayAuthorityCurrent } from '@/lib/api/gateway-request'
import { getBrowserSessionEpoch } from '@/lib/auth/session-store'
import { Input } from '@/components/ui/input'
import { gatewayApi } from '@/lib/api/gateway-client'
import { gatewayDetailHref } from '@/lib/api/gateway-config'
import { useUpstreamOauthStatus } from '@/lib/hooks/use-upstream-oauth'
import { Boxes, Clipboard, Download, Layers, Loader2, MoreHorizontal, Pencil, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import { useCollectionView } from '@/hooks/use-collection-view'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { AppHeader } from '@/components/app-header'
import { CollectionViewToggle } from '@/components/console/collection-view-toggle'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCard, OrbitPageHead, OrbitToolbar } from '@/components/orbit/orbit-page'
import { DashboardPanel } from '@/components/dashboard/panel'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { AURORA_DENSE_META, AURORA_MUTED_LABEL } from '@/components/aurora/tokens'
import { useGatewaySnapshots, useGatewayMutations, useLoadouts, useProtectedMcpRoutes, useSupportedServices } from '@/lib/hooks/use-gateways'
import type { Gateway, GatewayLoadout, LoadoutApp, LoadoutServer, LoadoutPreview } from '@/lib/types/gateway'
import { cn, getErrorMessage } from '@/lib/utils'
import { emptyLoadout, LOADOUT_CAPABILITIES, LoadoutFormDialog } from '@/components/loadouts/loadout-form-dialog'
import { OpenLoadout } from '@/components/loadouts/open-loadout'
import { LoadoutProfileLayout } from '@/components/loadouts/loadout-profile-row'
import { portableLoadoutFilename, portableLoadoutSource, type LoadoutExportTarget } from '@/components/loadouts/loadout-portability'
import { useMayOpenPage } from '@/components/auth/page-access'
import { useBrowserSession } from '@/lib/auth/session'

export function filterLoadouts(loadouts: GatewayLoadout[], query: string): GatewayLoadout[] {
  const needle = query.trim().toLocaleLowerCase()
  if (!needle) return loadouts
  return loadouts.filter((loadout) => [
    loadout.name,
    loadout.description ?? '',
    ...loadout.upstreams,
    ...loadout.app?.servers.map(server => server.id) ?? [],
    ...loadout.services,
  ].some((value) => value.toLocaleLowerCase().includes(needle)))
}

const EXPORT_TARGETS: Array<[LoadoutExportTarget, string]> = [
  ['apm', 'APM portable bundle'],
  ['claude-code', 'Claude Code target'],
  ['codex', 'Codex target'],
  ['gemini-cli', 'Gemini CLI target'],
]

function downloadLoadout(loadout: GatewayLoadout, target: LoadoutExportTarget) {
  downloadJson(portableLoadoutFilename(loadout, target), portableLoadoutSource(loadout, target))
}

function downloadJson(filename: string, source: string) {
  const url = URL.createObjectURL(new Blob([source], { type: 'application/json' }))
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = filename
  anchor.click()
  URL.revokeObjectURL(url)
}

// Newer clients may save components or bindings this static reader cannot show.
const staticPage = z.strictObject({
  tools: z.array(z.string()),
  a2ui: z.tuple([z.strictObject({
    version: z.literal('1.0'),
    createSurface: z.strictObject({
      surfaceId: z.string(), catalogId: z.literal('urn:labby:desktop:v1'),
      components: z.array(z.union([
        z.strictObject({ id: z.string(), component: z.literal('Text'), text: z.string() }),
        z.strictObject({ id: z.string(), component: z.enum(['Row', 'Stack']), children: z.array(z.string()) }),
      ])).max(256),
    }),
  })]),
})

export function LoadoutPages({ app }: { app: LoadoutApp }) {
  return app.pages.map((page, index) => {
    const unsupported = <p role="alert" key={index}>Unsupported page {index + 1}. Only static Text, Row and Stack are supported.</p>
    const parsed = staticPage.safeParse(page)
    if (!parsed.success) return unsupported
    const { tools, a2ui } = parsed.data
    const { surfaceId, components } = a2ui[0].createSurface
    const nodes = new Map(components.map(node => [node.id, node]))
    function render(id: string): ReactNode {
      const node = nodes.get(id)
      if (!node) return null
      nodes.delete(id)
      if (node.component === 'Text') return <span key={id}>{node.text}</span>
      const children = node.children.map(render)
      if (children.includes(null)) return null
      return <div key={id} className={node.component === 'Row' ? 'flex flex-wrap gap-2' : 'grid gap-2'}>{children}</div>
    }
    if (nodes.size !== components.length) return unsupported
    const root = render('root')
    if (!root || nodes.size) return unsupported
    return <section className="grid gap-2" key={surfaceId} aria-label={surfaceId}>
      {root}
      {tools.length > 0 && <p className="gw-meta">Tools · {tools.join(' · ')}</p>}
    </section>
  })
}

function ServerRequirement({ server, plan, local }: {
  server: LoadoutServer; plan: LoadoutPreview; local?: Gateway
}) {
  const { id, connect } = server
  const oauth = connect === 'oauth' && plan.local.includes(id)
  const status = useUpstreamOauthStatus(oauth ? id : null)
  const mayOpen = useMayOpenPage()
  const missing = plan.missing.includes(id)
  const signedOut = status.data?.authenticated === false ||
    (plan.local.includes(id) && local?.warnings.some(w => w.code === 'auth_failed' || w.code === 'auth_required'))
  const href = missing ? (connect === 'plugin' ? '/plugins/' : '/gateways/')
    : signedOut ? gatewayDetailHref(local?.id ?? id) : null
  const state = missing ? 'Missing' : signedOut ? 'Signed out'
    : Object.hasOwn(plan.linked, id) ? 'Linked'
    : status.error || !local ? 'Status unavailable' : status.isLoading ? 'Checking…' : 'Configured'
  return <div className="flex flex-wrap items-center gap-2">
    <OrbitBadge tone={href ? 'warn' : 'neutral'}>{id} · {state}</OrbitBadge>
    {href && mayOpen(href) && <Link prefetch={false} className="underline" href={href}>
      {missing ? (connect === 'plugin' ? 'Open plugins' : 'Open servers') : 'Review sign-in for ' + id}
    </Link>}
  </div>
}

function AppView({ name, app, canInspect, save }: {
  name: string; app: LoadoutApp; canInspect: boolean
  save?: (draft: GatewayLoadout) => Promise<GatewayLoadout>
}) {
  const [saving, setSaving] = useState(false)
  const { data: plan, error } = useSWR(canInspect ? ['loadout-preview', name, app] : null,
    () => gatewayApi.previewLoadout(new Blob([JSON.stringify({ name, app })])), { shouldRetryOnError: false })
  const { data: gateways } = useGatewaySnapshots(Boolean(plan?.local.length))
  // Only the server-validated portable file can leave this view. Never serialize
  // the local policy, the server snapshots or the rest of the connection plan.
  const source = plan && !error ? JSON.stringify(plan.file, null, 2) : null
  async function saveCopy(copyName: string) {
    if (!save || saving) return
    const epoch = getBrowserSessionEpoch()
    setSaving(true)
    try {
      const { file } = await gatewayApi.previewLoadout(new Blob([JSON.stringify({ name: copyName, app })]))
      assertGatewayAuthorityCurrent(epoch)
      await save({ ...emptyLoadout(), name: file.name, app: file.app })
      toast.success('Saved ' + file.name + ' in this workspace.')
    } catch {
      toast.error('Could not save. Use a unique public name and check your workspace.')
    } finally {
      setSaving(false)
    }
  }
  return <div className="grid gap-4 p-4">
    <div className="flex flex-wrap gap-3 text-sm">
      <span>Skills · {app.skills.join(' · ') || 'None'}</span>
      <span>Agents · {app.agents.join(' · ') || 'None'}</span>
      <span>Theme · {app.theme}{!['light', 'dark'].includes(app.theme) && ' (using console theme)'}</span>
    </div>
    {app.servers.length > 0 && <div className="flex flex-wrap gap-3">
      {plan && !error ? app.servers.map(server => <ServerRequirement key={server.id} server={server} plan={plan}
        local={gateways?.find(g => g.name === server.id)} />)
        : <p className="gw-meta">Requires {app.servers.map(s => s.id).join(' · ')}
          {canInspect && (error ? ' · Status unavailable' : ' · Checking…')}</p>}
    </div>}
    <LoadoutPages app={app} />
    {source && <div className="grid gap-2 border-t border-aurora-border-subtle pt-3">
      <div className="flex flex-wrap gap-2">
        <OrbitButton icon={<Download />} onClick={() => downloadJson(portableLoadoutFilename({ name }), source)}>Export app</OrbitButton>
        <OrbitButton icon={<Clipboard />} onClick={async () => {
          try {
            await navigator.clipboard.writeText(source)
            toast.success('Copied the portable loadout.')
          } catch {
            toast.error('Clipboard unavailable. Use Export app.')
          }
        }}>Copy to share</OrbitButton>
        {save && <form className="flex flex-wrap gap-2" onSubmit={event => {
          event.preventDefault()
          void saveCopy(String(new FormData(event.currentTarget).get('name')).trim())
        }}>
          <Input className="w-44 dark:bg-transparent placeholder:text-aurora-text-muted" name="name" required maxLength={128} aria-label="New public name" placeholder="New public name" />
          <OrbitButton type="submit" disabled={saving}>Save a copy</OrbitButton>
        </form>}
      </div>
      <p className="gw-meta">Share the JSON file. Recipients supply their own endpoints and sign-ins. Access stays unchanged.</p>
    </div>}
    {error && <p role="alert">Could not verify this file for sharing.</p>}
  </div>
}

export function LoadoutsPage() {
  const session = useBrowserSession()
  const mayOpen = useMayOpenPage()
  const canManage = session.status === 'authenticated'
    && Boolean(session.authority?.capabilities.includes('scope.manage'))
  const canInspect = session.status === 'authenticated' && Boolean(session.authority?.capabilities.includes('platform.manage'))
  // AuthBootstrap scopes this in-memory cache to the current workspace.
  // Keep names only. Back always resolves against the latest permitted rows.
  const { data: history = [], mutate: select } = useSWR<string[]>('active-loadouts', null)
  const [formOpen, setFormOpen] = useState(false)
  const [editing, setEditing] = useState<GatewayLoadout | null>(null)
  const [deleting, setDeleting] = useState<GatewayLoadout | null>(null)
  const [deleteBusy, setDeleteBusy] = useState(false)
  const [query, setQuery] = useState('')
  const [view, selectView] = useCollectionView('labby.loadouts.layout', 'cards')
  const { data: loadouts = [], isLoading, error, mutate: refreshLoadouts, isValidating } = useLoadouts()
  // Populate the editor only when needed. A full
  // gateway list can cold-connect many stdio upstreams, so do not hydrate the
  // fleet merely to render the Loadouts overview.
  const {
    data: gateways = [],
    isLoading: gatewaysLoading,
    error: gatewaysError,
  } = useGatewaySnapshots(formOpen)
  const { data: services = [] } = useSupportedServices()
  const {
    data: protectedRoutes = [],
    isLoading: protectedRoutesLoading,
    error: protectedRoutesError,
  } = useProtectedMcpRoutes()
  const { addLoadout, patchLoadout, removeLoadout, stageLoadoutUpdate, stageLoadoutRemove } = useGatewayMutations()


  const gatewayOptions = useMemo(() => gateways.map(g => ({ value: g.name, label: g.name, meta: g.config.url ?? g.config.command ?? g.transport })), [gateways])
  const serviceOptions = useMemo(() => services.map(s => ({ value: s.key, label: s.display_name, meta: s.description })), [services])
  const mountedBy = useMemo(() => {
    const map = new Map<string, string[]>()
    for (const route of protectedRoutes) {
      const name = route.target?.kind === 'gateway_subset' ? route.target.loadout : undefined
      if (name) map.set(name, [...(map.get(name) ?? []), route.name])
    }
    return map
  }, [protectedRoutes])
  const available = history.filter(name => loadouts.some(row => row.name === name && row.app && row.pending_operation !== 'remove'))
  const active = loadouts.find(row => row.name === available[0])
  const switchTo = (name: string) => select([name, ...available.filter(previous => previous !== name)], false)
  const openButton = (row: GatewayLoadout) => <OrbitButton disabled={row.pending_operation === 'remove' || active === row}
    onClick={() => void switchTo(row.name)}>{active === row ? 'Viewing' : 'Open'} {row.name}</OrbitButton>
  const pendingRestartCount = loadouts.filter((loadout) => loadout.restart_required).length
  const visibleLoadouts = useMemo(() => filterLoadouts(loadouts, query), [loadouts, query])
  const routeStateUnavailable = !canManage || protectedRoutesLoading || Boolean(protectedRoutesError)
  const loadoutActions = (loadout: GatewayLoadout) => <LoadoutActions
    loadout={loadout}
    editDisabled={routeStateUnavailable || loadout.pending_operation === 'remove'}
    onEdit={() => { setEditing(loadout); setFormOpen(true) }}
    onRemove={() => setDeleting(loadout)}
  />

  return <>
    <AppHeader breadcrumbs={[{ label: 'Labby' }, { label: 'Library' }, { label: 'Loadouts' }]} />
    <div className="orbit-page" data-orbit-gateway data-loadouts-page>
      <OrbitPageHead
        eyebrow="Gateway"
        title="Loadouts"
        sub="Open an app or choose which tools a caller can use. Export tool sets to Claude Code, Codex, Gemini or APM."
        badge={loadouts.length ? { tone: 'success', label: loadouts.length + ' configured' } : undefined}
        actions={canManage ? <>
          {canInspect && !isLoading && !error &&
            <OpenLoadout loadouts={loadouts} onSave={async draft => {
              const saved = await addLoadout(draft)
              await switchTo(saved.name)
            }} />}
          <OrbitButton tone="primary" icon={<Plus />} aria-label="New loadout" onClick={() => { setEditing(null); setFormOpen(true) }}>New loadout</OrbitButton>
        </> : null}
      />
      {protectedRoutesError ? <OrbitBanner title="Could not verify protected route mounts.">Editing and removal are disabled to prevent applying the wrong update mode. {getErrorMessage(protectedRoutesError, 'Protected routes failed to load')}</OrbitBanner> : null}
      {pendingRestartCount > 0 ? <OrbitBanner title={`${pendingRestartCount} Loadout change${pendingRestartCount === 1 ? ' is' : 's are'} saved for restart.`}>Running protected routes still use their startup projections.</OrbitBanner> : null}
      {active?.app && !error && <OrbitCard
        className={cn('text-aurora-text-primary', ['light', 'dark'].includes(active.app.theme) && active.app.theme)}
        title={active.name}
        actions={<OrbitButton onClick={() => void select(available.slice(1), false)}>Back to {available[1] ?? 'Labby'}</OrbitButton>}>
        <AppView key={active.name} name={active.name} app={active.app} canInspect={canInspect} save={canManage ? addLoadout : undefined} />
      </OrbitCard>}
      <OrbitToolbar search={query} onSearch={setQuery} placeholder="Filter loadouts">
        <OrbitButton tone="ghost" icon={<RefreshCw className={cn(isValidating && 'animate-spin')} />} aria-label="Refresh loadouts" title="Refresh loadouts" disabled={isValidating} onClick={() => void refreshLoadouts()} />
        <CollectionViewToggle value={view} onChange={selectView} ariaLabel="Loadout view" />
      </OrbitToolbar>
      {isLoading ? <OrbitCard><p className="orbit-empty"><Loader2 className="mr-2 inline size-4 animate-spin" />Loading Loadouts…</p></OrbitCard>
      : error ? <OrbitCard title="Could not load Loadouts"><p className="gw-card-body gw-meta">{getErrorMessage(error, 'Gateway Loadout request failed')}</p></OrbitCard>
      : loadouts.length === 0 ? <OrbitCard title="No Loadouts configured"><p className="gw-card-body gw-meta">Add a Loadout to create a reusable gateway capability projection for protected MCP routes.</p></OrbitCard>
      : visibleLoadouts.length === 0 ? <OrbitCard title="No matching Loadouts"><p className="gw-card-body gw-meta">No names, descriptions, upstreams, or services match “{query.trim()}”.</p></OrbitCard>
      : view === 'cards' ? <div className="gw-tiles">{visibleLoadouts.map((loadout) => {
        const mounts = mountedBy.get(loadout.name) ?? []
        const caps = LOADOUT_CAPABILITIES.filter(([key]) => loadout[key])
        return <article key={loadout.name} className="gw-tile" aria-label={loadout.name}>
          <span className="gw-tile-top">
            <span className="orbit-icon-box gw-icon-lg orbit-tone-pink" aria-hidden="true"><Layers /></span>
            <span className="flex items-center gap-1">
              {loadout.restart_required ? <OrbitBadge tone="warn">Restart · {loadout.pending_operation ?? 'update'}</OrbitBadge> : <OrbitBadge tone="neutral">{loadout.upstreams.length + loadout.services.length} references</OrbitBadge>}
              <LoadoutMenu
                loadout={loadout}
                editDisabled={routeStateUnavailable || loadout.pending_operation === 'remove'}
                onEdit={() => { setEditing(loadout); setFormOpen(true) }}
                onRemove={() => setDeleting(loadout)}
              />
            </span>
          </span>
          <h2 className="gw-tile-title">{loadout.name}</h2>
          {loadout.description ? <p>{loadout.description}</p> : null}
          {caps.length ? <div className="gw-tags">{caps.map(([key, label]) => <OrbitBadge key={key} tone="accent">{label}</OrbitBadge>)}</div> : null}
          {loadout.app ? openButton(loadout) : <p className="gw-meta">{loadout.upstreams.length ? loadout.upstreams.join(' · ') : 'No MCP servers'}{loadout.services.length ? ` · plugins: ${loadout.services.join(' · ')}` : ''}</p>}
          <span className="gw-tile-foot">
            <span title={mounts.join(', ') || undefined}>{protectedRoutesLoading || protectedRoutesError ? 'Route state unavailable' : mounts.length ? `Route ${mounts.join(', ')}` : 'Not hosted'}</span>
            <span>{loadout.app ? 'Servers · ' + loadout.app.servers.length + ' / Pages · ' + loadout.app.pages.length : loadout.upstreams.length + ' servers · ' + loadout.services.length + ' plugins'}</span>
          </span>
        </article>
      })}</div>
      : <LoadoutProfileLayout view={view} loadouts={visibleLoadouts} routes={protectedRoutes} routeStateUnavailable={protectedRoutesLoading || Boolean(protectedRoutesError)}>{visibleLoadouts.map(loadout => {
        const mounts = mountedBy.get(loadout.name) ?? []
        const caps = LOADOUT_CAPABILITIES.filter(([key]) => loadout[key])
        return <DashboardPanel variant={view === 'table' ? 'inline' : 'card'} key={loadout.name} title={loadout.name} icon={<Boxes className="size-4" />} meta={loadout.restart_required ? 'restart required' : `${loadout.upstreams.length + loadout.services.length} portable references`} action={loadoutActions(loadout)}>
          {loadout.description && <p className={cn(AURORA_DENSE_META, 'text-aurora-text-muted')}>{loadout.description}</p>}
          <div className="flex flex-wrap gap-2">{loadout.restart_required && <Badge variant="outline" className="border-aurora-warn/50 text-aurora-warn">Restart · {loadout.pending_operation ?? 'update'}</Badge>}{caps.map(([key, label, , Icon]) => <Badge key={key} variant="secondary" className="gap-1"><Icon className="size-3" />{label}</Badge>)}</div>
          {loadout.app && openButton(loadout)}
          <div className="grid gap-3 sm:grid-cols-2"><div><p className={AURORA_MUTED_LABEL}>MCP servers and their tools</p><div className="mt-1 flex flex-wrap gap-1.5">{loadout.upstreams.length ? loadout.upstreams.map(name => <Badge key={name} variant="outline">{name}</Badge>) : <span className={AURORA_DENSE_META}>None</span>}</div></div><div><p className={AURORA_MUTED_LABEL}>Lab plugins</p><div className="mt-1 flex flex-wrap gap-1.5">{loadout.services.length ? loadout.services.map(name => <Badge key={name} variant="outline">{name}</Badge>) : <span className={AURORA_DENSE_META}>None</span>}</div></div></div>
          <div className="flex items-center justify-between gap-3 border-t border-aurora-border-subtle pt-2"><span className={AURORA_DENSE_META}>APM portable · Claude Code · Codex · Gemini CLI</span>{mounts.length > 0 ? <span className={AURORA_DENSE_META}>Also mounted on {mounts.length} route{mounts.length === 1 ? '' : 's'}</span> : null}</div>
        </DashboardPanel>
      })}</LoadoutProfileLayout>}
      <details className="text-xs text-aurora-text-muted">
        <summary className="w-fit cursor-pointer rounded px-1 py-1.5 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">Publishing and hosted routes</summary>
        <div className="orbit-card mt-2 grid gap-3 p-4">
          <p>Bundle MCP servers and tools, plugins, prompts, resources, Skills, and Code Mode into one portable unit. Export its APM source or a target request for Claude Code, Codex, or Gemini CLI.</p>
          <p>A Loadout can also back a protected Labby route. Hosting is optional; it is not required for composing, sharing, or exporting a Loadout.</p>
          <div className="flex gap-3">{mayOpen('/create') ? <Link className="text-aurora-accent-strong hover:underline" href="/create">Publish in Labby</Link> : null}{mayOpen('/routes') ? <Link className="text-aurora-accent-strong hover:underline" href="/routes">Manage routes</Link> : null}</div>
        </div>
      </details>
    </div>
    <LoadoutFormDialog open={formOpen} loadout={editing} gatewayOptions={gatewayOptions} gatewayOptionsLoading={gatewaysLoading} gatewayOptionsError={gatewaysError ? getErrorMessage(gatewaysError, 'Gateway options failed to load') : null} serviceOptions={serviceOptions} onOpenChange={setFormOpen} onSave={async (original, draft) => { if (original) { const current = loadouts.find((loadout) => loadout.name === original); const mounted = (mountedBy.get(original)?.length ?? 0) > 0; if (mounted || current?.restart_required) { await stageLoadoutUpdate(original, { ...draft, app: current?.app }); toast.success('Loadout ' + draft.name + ' saved. Restart Labby to apply it to mounted routes.') } else { await patchLoadout(original, draft); toast.success('Loadout ' + draft.name + ' updated.') } } else { await addLoadout(draft); toast.success('Loadout ' + draft.name + ' added.') } }} />
    <ActionConfirmationDialog open={deleting !== null} title="Remove Loadout?" description={deleting ? 'Remove ' + deleting.name + '? If a running protected route still uses it, first stage that route away from this Loadout; the Loadout removal can then be staged for the same restart.' : ''} confirmLabel="Remove Loadout" busy={deleteBusy} onOpenChange={open => !open && setDeleting(null)} onConfirm={async () => { if (!deleting) return; setDeleteBusy(true); try { const mounted = (mountedBy.get(deleting.name)?.length ?? 0) > 0; if (mounted || deleting.restart_required) { await stageLoadoutRemove(deleting.name); toast.success('Loadout removal saved. Restart Labby to apply it.') } else { await removeLoadout(deleting.name); toast.success('Loadout ' + deleting.name + ' removed.') } setDeleting(null) } catch (e) { toast.error(getErrorMessage(e, 'Failed to remove Loadout')) } finally { setDeleteBusy(false) } }} />
  </>
}

async function copyLoadoutSource(loadout: GatewayLoadout) {
  try { await navigator.clipboard.writeText(portableLoadoutSource(loadout)); toast.success('Copied ' + loadout.name + ' APM source.') } catch (e) { toast.error(getErrorMessage(e, 'Could not copy Loadout source')) }
}

/** The card's "…" menu: every per-Loadout action, as servers-orbit-table does for rows. */
function LoadoutMenu({ loadout, editDisabled, onEdit, onRemove }: { loadout: GatewayLoadout; editDisabled: boolean; onEdit: () => void; onRemove: () => void }) {
  return <DropdownMenu>
    <DropdownMenuTrigger asChild>
      <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${loadout.name}`}><MoreHorizontal size={16} aria-hidden="true" /></button>
    </DropdownMenuTrigger>
    <DropdownMenuContent align="end">
      <DropdownMenuItem onSelect={() => void copyLoadoutSource(loadout)}><Clipboard />Copy APM source</DropdownMenuItem>
      {EXPORT_TARGETS.map(([target, label]) => <DropdownMenuItem key={target} onSelect={() => downloadLoadout(loadout, target)}><Download />Export {label}</DropdownMenuItem>)}
      <DropdownMenuSeparator />
      <DropdownMenuItem disabled={editDisabled} onSelect={onEdit}><Pencil />Edit</DropdownMenuItem>
      <DropdownMenuItem variant="destructive" disabled={editDisabled} onSelect={onRemove}><Trash2 />Remove</DropdownMenuItem>
    </DropdownMenuContent>
  </DropdownMenu>
}

/** Inline per-Loadout actions for the table and list rows. */
function LoadoutActions({ loadout, editDisabled, onEdit, onRemove }: { loadout: GatewayLoadout; editDisabled: boolean; onEdit: () => void; onRemove: () => void }) {
  return <div className="flex gap-1">
    <Button variant="ghost" size="icon-sm" aria-label={'Copy ' + loadout.name + ' APM source'} onClick={() => void copyLoadoutSource(loadout)}><Clipboard className="size-3.5" /></Button>
    <DropdownMenu><DropdownMenuTrigger asChild><Button variant="ghost" size="icon-sm" aria-label={'Export ' + loadout.name} title="Export"><Download className="size-3.5" /></Button></DropdownMenuTrigger><DropdownMenuContent align="end">{EXPORT_TARGETS.map(([target, label]) => <DropdownMenuItem key={target} onSelect={() => downloadLoadout(loadout, target)}><Download />{label}</DropdownMenuItem>)}</DropdownMenuContent></DropdownMenu>
    <Button variant="ghost" size="icon-sm" aria-label={'Edit ' + loadout.name} disabled={editDisabled} onClick={onEdit}><Pencil className="size-3.5" /></Button>
    <Button variant="ghost" size="icon-sm" aria-label={'Remove ' + loadout.name} disabled={editDisabled} onClick={onRemove}><Trash2 className="size-3.5" /></Button>
  </div>
}
