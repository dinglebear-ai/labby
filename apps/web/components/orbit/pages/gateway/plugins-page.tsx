'use client'

import * as React from 'react'
import { toast } from 'sonner'
import { Bot, Brain, Check, Loader2, Package, Plus, RefreshCw } from 'lucide-react'

import { useIsMobile } from '@/hooks/use-mobile'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { Switch } from '@/components/ui/switch'
import { addSkillSource, exposeSkillSource, listSkillSources, syncSkillSources, type PluginServer, type SkillSource } from '@/lib/api/skill-sources-client'
import { gatewayAction, gatewayApi } from '@/lib/api/gateway-client'
import { confirmGatewayParams } from '@/lib/api/gateway-request'
import { catalogPlugins, exposeList, remotePlugins, serverParams, sourceNameFor, type CatalogPlugin, type ItemKind, type RemotePlugin } from '@/lib/plugin-catalog'
import { getBrowserSessionContextIdentity, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { getErrorMessage } from '@/lib/utils'
import { PluginServerRow } from './plugin-server-row'

type View = 'have' | 'more'
const KINDS: { kind: ItemKind; title: string; hint: string }[] = [
  { kind: 'skill', title: 'Skills', hint: 'On: every client lists it. Off: agents still find it through Code Mode.' },
  { kind: 'agent', title: 'Subagents', hint: 'On: Claude and Codex chats that Labby starts can use it.' },
]

/** `3 of 5`, or a dash when a plugin has none of that kind. */
export function onCount(plugin: CatalogPlugin, kind: ItemKind): string {
  return countOf(plugin.items.filter((item) => item.kind === kind).map((item) => item.on))
}

const countOf = (on: boolean[]) => on.length ? `${on.filter(Boolean).length} of ${on.length}` : '—'

/** Add a plugin's server, or bring the one made from it up to date and turn it on. */
async function turnServerOn(server: PluginServer, values: Record<string, string>) {
  const params = serverParams(server, values)
  const made = server.upstream
  if (!made) {
    await gatewayAction('gateway.add', confirmGatewayParams(params))
    return
  }
  if (made.enabled && made.outdated) {
    const { command = null, args = [], url = null } = params.spec
    await gatewayAction('gateway.update', confirmGatewayParams({ name: made.name, patch: { command, args, url } }))
  }
  if (!made.enabled) await gatewayApi.enableGateway(made.name)
}

type PluginRef = { source: string; name: string }
const itemKey = (plugin: string, kind: string, name: string) => JSON.stringify([plugin, kind, name])
const newBadge = <OrbitBadge tone="accent">New</OrbitBadge>

/** Remember only names. Keep additions marked until their plugin or marketplace list is viewed. */
function catalogHistory(sources: SkillSource[], scope: string, viewed?: PluginRef | 'more') {
  const seen = new Map<string, Set<string>>()
  for (const source of sources) {
    if (!source.commit || source.last_error) continue
    if (viewed && viewed !== 'more' && source.name !== viewed.source) continue
    const names = new Map<string, string>()
    const add = (plugin: string, kind: string, name: string) => names.set(itemKey(plugin, kind, name), plugin)
    for (const skill of source.skills) add(skill.plugin ?? source.name, 'skill', skill.name)
    for (const agent of source.agents ?? []) add(agent.plugin, 'agent', agent.name)
    for (const hook of source.hooks ?? []) add(hook.plugin, 'hooks', hook.revision)
    for (const server of source.servers ?? []) add(server.plugin, 'server', server.name)
    for (const plugin of source.remote_plugins ?? []) add('', 'remote', plugin.name)
    const key = `labby-plugins:${scope}:${source.name}`
    try {
      const saved: unknown = JSON.parse(window.localStorage.getItem(key) ?? 'null')
      const known = new Set<string>(Array.isArray(saved) ? saved : names.keys())
      seen.set(source.name, known)
      const group = viewed === 'more' ? '' : viewed?.name
      const next = [...names.keys()].filter((name) => known.has(name) || names.get(name) === group)
      window.localStorage.setItem(key, JSON.stringify(next))
    } catch { /* The catalog also works with storage disabled. */ }
  }
  return seen
}

/** Gateway · Plugins: what every added repository holds, and what clients and chats get of it. */
export function PluginsPage() {
  const mobile = useIsMobile()
  const scope = React.useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionContextIdentity, getBrowserSessionContextIdentity)
  const [seen, setSeen] = React.useState(new Map<string, Set<string>>())
  const [sources, setSources] = React.useState<SkillSource[]>([])
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [busy, setBusy] = React.useState<string | null>(null)
  const [filter, setFilter] = React.useState('')
  const [view, setView] = React.useState<View>('have')
  const [review, setReview] = React.useState<string | null>(null)
  const [open, setOpen] = React.useState<PluginRef | null>(null)

  const load = React.useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    try {
      const next = await listSkillSources(signal)
      if (signal?.aborted) return
      setSeen(catalogHistory(next, scope))
      setSources(next)
      setError(null)
    } catch (cause) {
      if (!signal?.aborted) setError(getErrorMessage(cause, 'Unable to load plugins.'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [scope])

  React.useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  const plugins = catalogPlugins(sources)
  const remote = remotePlugins(sources)
  const detail = open ? plugins.find((plugin) => plugin.source === open.source && plugin.name === open.name) : undefined

  const hooks = detail?.hooks
  const isNew = (source: string, plugin: string, kind: string, name: string) =>
    seen.get(source)?.has(itemKey(plugin, kind, name)) === false
  const hasNew = (plugin: CatalogPlugin) =>
    plugin.items.some((item) => isNew(plugin.source, plugin.name, item.kind, item.name))
    || (plugin.hooks && isNew(plugin.source, plugin.name, 'hooks', plugin.hooks.revision))
    || plugin.servers.some((server) => isNew(plugin.source, plugin.name, 'server', server.name))

  React.useEffect(() => {
    if (open || view === 'more') catalogHistory(sources, scope, open ?? 'more')
  }, [open, scope, sources, view])

  const change = async (plugin: CatalogPlugin, kind: ItemKind, names: string[], on: boolean) => {
    const list = exposeList(plugins, plugin.source, kind, { plugin: plugin.name, names: new Set(names), on })
    return save(plugin.source, kind === 'skill' ? { skills: list } : { agents: list })
  }

  const save = async (source: string, choice: Parameters<typeof exposeSkillSource>[1]) => {
    setBusy('expose')
    try {
      setSources(await exposeSkillSource(source, choice))
      await load()
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'The change could not be saved.'))
      if (choice.hooks) await load()
    } finally {
      setBusy(null)
    }
  }

  const setHooks = (enabled: boolean) => {
    setReview(null)
    if (!detail || !hooks?.definition || (enabled && hooks.revision !== review)) return
    void save(detail.source, { hooks: { plugin: detail.name, revision: hooks.revision, enabled } })
  }

  const switchServer = async (server: PluginServer, change: () => Promise<unknown>) => {
    setBusy(`server/${server.name}`)
    try {
      await change()
    } catch (cause) {
      toast.error(getErrorMessage(cause, `${server.name} could not be changed.`))
    } finally {
      await load()
      setBusy(null)
    }
  }

  const add = async (plugin: RemotePlugin) => {
    const name = sourceNameFor(plugin.name, sources.map((source) => source.name))
    setBusy(`add/${plugin.name}`)
    try {
      // Added with its skills off, so nothing reaches a client before it is picked.
      await addSkillSource({ name, url: plugin.url, ref: plugin.ref, root: plugin.root, expose_skills: [] })
      const added = (await syncSkillSources(name)).find((source) => source.name === name)
      if (added?.last_error) toast.error(`${plugin.name}: ${added.last_error}`)
      else toast.success(`Added ${plugin.name}. Pick what to turn on.`)
      await load()
      setView('have')
    } catch (cause) {
      toast.error(getErrorMessage(cause, `${plugin.name} could not be added.`))
    } finally {
      setBusy(null)
    }
  }

  const needle = filter.trim().toLowerCase()
  const has = (...texts: (string | undefined)[]) => !needle || texts.some((text) => text?.toLowerCase().includes(needle))
  const rows = plugins.filter((plugin) => has(plugin.name, plugin.source, plugin.hooks ? 'Claude hooks' : '', ...plugin.items.flatMap((item) => [item.name, item.description]), ...plugin.servers.map((server) => server.name)))
  const moreRows = remote.filter((plugin) => has(plugin.name, plugin.description, plugin.category, plugin.url))

  const columns: OrbitColumn<CatalogPlugin>[] = [
    { id: 'plugin', label: 'Plugin', width: '1.6fr', render: (plugin) => <OrbitCellName icon={<Package />} tone="pink">{plugin.name} {hasNew(plugin) && newBadge}</OrbitCellName> },
    { id: 'source', label: 'Repository', width: '1fr', render: (plugin) => <span className="orbit-mono orbit-muted">{plugin.source}</span> },
    { id: 'skills', label: 'Skills on', width: '.7fr', render: (plugin) => <span>{onCount(plugin, 'skill')}</span> },
    { id: 'agents', label: 'Subagents on', width: '.7fr', render: (plugin) => <span>{onCount(plugin, 'agent')}</span> },
    { id: 'servers', label: 'Servers on', width: '.7fr', render: (plugin) => <span>{countOf(plugin.servers.map((server) => server.upstream?.enabled ?? false))}</span> },
  ]
  if (plugins.some((plugin) => plugin.hooks)) {
    columns.push({ id: 'hooks', label: 'Claude hooks', width: '.8fr', render: ({ hooks }) => hooks
      ? <OrbitBadge tone={hooks.enabled ? 'success' : 'neutral'}>{hooks.enabled ? 'On' : 'Off'}</OrbitBadge>
      : <span>—</span> })
  }
  const moreColumns: OrbitColumn<RemotePlugin>[] = [
    { id: 'plugin', label: 'Plugin', width: '1fr', render: (plugin) => <OrbitCellName icon={<Package />} tone="pink">
      {plugin.name} {isNew(plugin.marketplace, '', 'remote', plugin.name) && newBadge}
      {mobile ? <span className="orbit-muted block whitespace-normal py-1 text-xs font-normal [overflow-wrap:anywhere]">{plugin.url}</span> : null}
    </OrbitCellName> },
    { id: 'description', label: 'Description', width: '2fr', render: (plugin) => <span className="orbit-muted" title={plugin.description}>{plugin.description ?? '—'}</span> },
    { id: 'from', label: 'From', width: '1.3fr', render: (plugin) => <span className="orbit-mono orbit-muted" title={`${plugin.url}${plugin.root ? ` · ${plugin.root}` : ''} · listed by ${plugin.marketplace}`}>{plugin.url.replace(/^https:\/\/(github\.com\/)?/, '').replace(/\.git$/, '')}</span> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Plugins' }]} />
      <div className="orbit-page" data-orbit-gateway data-plugins-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Plugins"
          sub="Pick the skills clients list and the subagents chats get. Servers and Claude hooks stay off until you turn them on."
          actions={<div className="orbit-chips" role="group" aria-label="View">
            <button type="button" className="orbit-filter-chip" aria-pressed={view === 'have'} onClick={() => setView('have')}>Yours<span className="orbit-chip-count">{plugins.length}</span></button>
            <button type="button" className="orbit-filter-chip" aria-pressed={view === 'more'} onClick={() => setView('more')}>More in your marketplaces<span className="orbit-chip-count">{remote.length}</span></button>
          </div>}
        />
        {error ? <OrbitBanner title="Plugins are unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar search={filter} onSearch={setFilter} placeholder="Filter by plugin, skill, subagent or repository">
          <OrbitButton tone="ghost" aria-label="Refresh" title="Refresh" icon={loading ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={loading} onClick={() => void load()} />
        </OrbitToolbar>
        {view === 'have' ? (
          <OrbitTable
            columns={mobile ? columns.slice(0, 2) : columns}
            minWidth={mobile ? 0 : undefined}
            inspect={false}
            rows={rows}
            rowKey={(plugin) => `${plugin.source}/${plugin.name}`}
            rowLabel={(plugin) => `${plugin.name} from ${plugin.source}`}
            onOpen={(plugin) => setOpen({ source: plugin.source, name: plugin.name })}
            empty={loading ? 'Loading plugins…' : plugins.length === 0 ? 'Nothing yet. Add a repository on the Skills page.' : undefined}
          />
        ) : (
          <OrbitTable
            columns={mobile ? moreColumns.slice(0, 1) : moreColumns}
            minWidth={mobile ? 0 : undefined}
            trailingWidth="92px"
            rows={moreRows}
            rowKey={(plugin) => `${plugin.url} ${plugin.root ?? ''}`}
            rowLabel={(plugin) => plugin.name}
            empty={loading ? 'Loading plugins…' : remote.length === 0 ? 'None of your repositories lists a plugin from another one.' : undefined}
            trailing={(plugin) => plugin.added_as
              ? <OrbitBadge tone="success"><Check size={12} aria-hidden="true" /> Added</OrbitBadge>
              : <OrbitButton aria-label={`Add ${plugin.name}`} icon={busy === `add/${plugin.name}` ? <Loader2 className="animate-spin" /> : <Plus />} disabled={busy !== null} onClick={() => void add(plugin)}>Add</OrbitButton>}
          />
        )}
      </div>

      <Sheet open={Boolean(detail)} onOpenChange={(next) => { if (!next) setOpen(null) }}>
        <SheetContent side="right" className="w-full overflow-y-auto sm:max-w-[min(640px,92vw)]">
          {detail ? <>
            <SheetHeader>
              <SheetTitle>{detail.name}</SheetTitle>
              <SheetDescription>From {detail.source}</SheetDescription>
            </SheetHeader>
            <div className="grid gap-6 px-4 pb-6">
              {KINDS.map(({ kind, title, hint }) => {
                const items = detail.items.filter((item) => item.kind === kind)
                if (!items.length) return null
                const all = items.every((item) => item.on)
                return <section key={kind} className="grid gap-2" aria-label={title}>
                  <div className="flex items-center justify-between gap-3">
                    <h3 className="text-sm font-semibold">{title}</h3>
                    <OrbitButton tone="ghost" disabled={busy !== null} onClick={() => void change(detail, kind, items.map((item) => item.name), !all)}>{all ? 'Turn all off' : 'Turn all on'}</OrbitButton>
                  </div>
                  <p className="text-xs text-aurora-text-muted">{hint}</p>
                  <ul className="grid gap-3">
                    {items.map((item) => {
                      const id = `${kind}-${item.name}`
                      return <li key={id} className="flex items-start gap-3">
                        {kind === 'skill' ? <Brain className="mt-0.5 size-4 shrink-0 text-aurora-text-muted" aria-hidden="true" /> : <Bot className="mt-0.5 size-4 shrink-0 text-aurora-text-muted" aria-hidden="true" />}
                        <label htmlFor={id} className="grid min-w-0 flex-1 gap-0.5">
                          <span className="font-mono text-xs">{item.name} {isNew(detail.source, detail.name, kind, item.name) && newBadge}</span>
                          {item.description ? <span className="line-clamp-2 text-xs text-aurora-text-muted" title={item.description}>{item.description}</span> : null}
                          {item.notes.map((note) => <span key={note} className="text-xs text-aurora-text-muted">{note}</span>)}
                        </label>
                        <Switch id={id} aria-label={item.name} checked={item.on} disabled={busy !== null} onCheckedChange={(on) => void change(detail, kind, [item.name], on)} />
                      </li>
                    })}
                  </ul>
                </section>
              })}
              {hooks ? <section className="grid min-w-0 gap-3" aria-label="Claude hooks">
                <div className="flex items-center justify-between gap-3">
                  <h3 className="text-sm font-semibold">Claude hooks {isNew(detail.source, detail.name, 'hooks', hooks.revision) && newBadge}</h3>
                  <OrbitBadge tone={hooks.enabled ? 'success' : 'neutral'}>{hooks.enabled ? 'On' : 'Off'}</OrbitBadge>
                </div>
                {hooks.definition ? <>
                  <p className="text-xs text-aurora-text-muted">These hooks run automatically in Claude chats on this gateway. Each source update needs a new approval.</p>
                  {Object.entries(hooks.definition.hooks).map(([event, groups]) => <div key={event} className="grid min-w-0 gap-1">
                    <h4 className="break-all font-mono text-xs font-semibold">{event}</h4>
                    <pre className="max-h-64 overflow-auto whitespace-pre-wrap rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface p-3 text-xs [overflow-wrap:anywhere]">{JSON.stringify(groups, null, 2)}</pre>
                  </div>)}
                  <OrbitButton className="justify-self-start" disabled={busy !== null}
                    onClick={() => hooks.enabled ? setHooks(false) : setReview(hooks.revision)}>
                    {hooks.enabled ? 'Turn off hooks' : 'Enable hooks…'}
                  </OrbitButton>
                </> : <p className="text-xs text-aurora-text-muted">Hooks stay off because the complete definition cannot be shown safely.</p>}
              </section> : null}
              {detail.servers.length ? <section className="grid gap-2" aria-label="Servers">
                <h3 className="text-sm font-semibold">MCP servers</h3>
                <p className="text-xs text-aurora-text-muted">On: Labby starts or connects to it, and agents reach its tools like those of your other servers.</p>
                <ul className="grid gap-3">
                  {detail.servers.map((server) => <PluginServerRow
                    key={server.name}
                    server={server}
                    isNew={isNew(detail.source, detail.name, 'server', server.name)}
                    busy={busy === `server/${server.name}`}
                    disabled={busy !== null}
                    onTurnOn={(values) => void switchServer(server, () => turnServerOn(server, values))}
                    onTurnOff={() => void switchServer(server, () => gatewayApi.disableGateway(server.upstream?.name ?? server.name))}
                  />)}
                </ul>
              </section> : null}
            </div>
          </> : null}
        </SheetContent>
      </Sheet>
      {detail && hooks && <ActionConfirmationDialog
        open={review === hooks.revision && !hooks.enabled}
        title={`Enable Claude hooks for ${detail.name}?`}
        description={`The hooks shown from ${detail.source} can run commands with the permissions of each Claude chat on this gateway. This applies the next time Claude starts.`}
        confirmLabel="Enable hooks"
        onOpenChange={(next) => { if (!next) setReview(null) }}
        onConfirm={() => setHooks(true)}
      />}
    </>
  )
}
