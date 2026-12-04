'use client'

import * as React from 'react'
import { CirclePause, CirclePlay, GitBranch, Globe, Loader2, MoreHorizontal, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { sourcePresentation } from '@/components/depot/source-administration'
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { configureDepotSource, deleteDepotSource, depotSources, refreshDepotSource, startDepotRepoIngest, type DepotSource } from '@/lib/api/depot-client'
import { getErrorMessage } from '@/lib/utils'
import { catalogAge } from './catalog-tile'

type SourceChip = 'all' | 'stale'

/** One status per source, in the prototype's badge vocabulary. */
export function sourceStatus(source: DepotSource, now = Date.now()): { label: string; tone: OrbitTone; stale: boolean } {
  if (!source.enabled) return { label: 'Paused', tone: 'neutral', stale: false }
  if ((source.consecutiveFailures ?? 0) > 0 || source.lastError) return { label: 'Failing', tone: 'error', stale: true }
  if (!source.lastSuccessAt) return { label: 'Pending', tone: 'accent', stale: false }
  const synced = Date.parse(source.lastSuccessAt)
  if (Number.isFinite(synced) && now - synced > source.intervalSeconds * 2000) return { label: 'Stale', tone: 'warn', stale: true }
  return { label: 'Synced', tone: 'success', stale: false }
}

export function formatCadence(seconds: number): string {
  if (seconds % 86_400 === 0) return seconds === 86_400 ? 'Daily' : `Every ${seconds / 86_400} d`
  if (seconds % 3_600 === 0) return seconds === 3_600 ? 'Hourly' : `Every ${seconds / 3_600} h`
  if (seconds % 60 === 0) return `Every ${seconds / 60} min`
  return `Every ${seconds} s`
}

const EMPTY_REPO = { url: '', namespace: '', ref: '', subdir: '', credential: 'github-private' }

/** Catalog · Manage · Sources: every persisted Depot source and its refresh schedule. */
export function CatalogSourcesPage() {
  const [sources, setSources] = React.useState<DepotSource[]>([])
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [busy, setBusy] = React.useState<string | null>(null)
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<SourceChip>('all')
  const [detail, setDetail] = React.useState<DepotSource | null>(null)
  const [cadence, setCadence] = React.useState<{ source: DepotSource; value: string } | null>(null)
  const [deleteCandidate, setDeleteCandidate] = React.useState<DepotSource | null>(null)
  const [adding, setAdding] = React.useState(false)
  const [repo, setRepo] = React.useState(EMPTY_REPO)

  const load = React.useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    try {
      const next = await depotSources(signal)
      if (signal?.aborted) return
      setSources(next)
      setError(null)
    } catch (cause) {
      if (!signal?.aborted) setError(getErrorMessage(cause, 'Unable to load catalog sources.'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [])

  React.useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  const mutate = async (key: string, success: string, action: () => Promise<unknown>) => {
    setBusy(key)
    try {
      await action()
      toast.success(success)
      await load()
      return true
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'Catalog source operation failed.'))
      return false
    } finally {
      setBusy(null)
    }
  }

  const now = Date.now()
  const needle = filter.trim().toLowerCase()
  const rows = sources.filter(source => {
    if (chip === 'stale' && !sourceStatus(source, now).stale) return false
    if (!needle) return true
    const presentation = sourcePresentation(source)
    return `${presentation.label} ${presentation.location} ${source.kind}`.toLowerCase().includes(needle)
  })
  const staleCount = sources.filter(source => sourceStatus(source, now).stale).length

  const columns: OrbitColumn<DepotSource>[] = [
    { id: 'source', label: 'Source', width: '1.6fr', render: source => { const presentation = sourcePresentation(source); return <OrbitCellName icon={source.kind === 'repo' ? <GitBranch /> : <Globe />} tone="pink"><span title={presentation.location}>{presentation.label}<span className="orbit-muted orbit-mono"> · {presentation.location}</span></span></OrbitCellName> } },
    { id: 'status', label: 'Status', width: '1fr', render: source => { const status = sourceStatus(source, now); return <OrbitBadge tone={status.tone}>{status.label}</OrbitBadge> } },
    { id: 'revision', label: 'Revision', width: '.6fr', render: source => { const revision = source.resolvedRevision ?? source.artifactRevision; return revision ? <span className="orbit-mono" title={revision}>{revision.slice(0, 10)}</span> : <span className="orbit-muted">—</span> } },
    { id: 'synced', label: 'Synced', width: '1fr', render: source => <span className="orbit-muted">{source.lastSuccessAt ? catalogAge(source.lastSuccessAt, now) : 'Never'}</span> },
    { id: 'cadence', label: 'Cadence', width: '.8fr', render: source => <span className="orbit-muted">{formatCadence(source.intervalSeconds)}</span> },
  ]

  const addRepository = async () => {
    if (await mutate('add', 'Repository ingest started', () => startDepotRepoIngest(repo))) {
      setRepo(EMPTY_REPO)
      setAdding(false)
    }
  }

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Sources' }]} />
      <div className="orbit-page" data-catalog-page="sources">
        <OrbitPageHead
          eyebrow="Catalog · Manage"
          title="Sources"
          sub="Repositories and providers the catalog ingests from, with refresh cadence."
          actions={<OrbitButton tone="primary" icon={<Plus />} onClick={() => setAdding(true)}>Add source</OrbitButton>}
        />
        {error ? <OrbitBanner title="Catalog sources are unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter sources"
          chips={[{ id: 'all', label: 'All', count: sources.length }, { id: 'stale', label: 'Stale', count: staleCount }]}
          active={chip}
          onChip={id => setChip(id as SourceChip)}>
          <OrbitButton tone="ghost" aria-label="Refresh" title="Refresh" icon={loading ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={loading} onClick={() => void load()} />
        </OrbitToolbar>
        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={source => source.id}
          rowLabel={source => `${sourcePresentation(source).label}, ${sourceStatus(source, now).label}`}
          onOpen={setDetail}
          empty={loading ? 'Loading catalog sources…' : error && sources.length === 0 ? 'Sources could not be loaded.' : sources.length === 0 ? 'No sources are configured. Add a repository to start ingesting.' : undefined}
          trailing={source => {
            const label = sourcePresentation(source).label
            const rowBusy = busy?.endsWith(source.id) ?? false
            return (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${label}`} disabled={rowBusy}><MoreHorizontal size={16} aria-hidden="true" /></button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  <DropdownMenuItem onClick={() => setDetail(source)}>Details</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => void mutate('refresh-' + source.id, 'Source refresh queued', () => refreshDepotSource(source.id))}><RefreshCw className="size-3.5" />Refresh now</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => void mutate('configure-' + source.id, source.enabled ? 'Scheduled refresh paused' : 'Scheduled refresh resumed', () => configureDepotSource(source.id, { enabled: !source.enabled }))}>{source.enabled ? <CirclePause className="size-3.5" /> : <CirclePlay className="size-3.5" />}{source.enabled ? 'Pause schedule' : 'Resume schedule'}</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => setCadence({ source, value: String(source.intervalSeconds) })}>Change cadence…</DropdownMenuItem>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem variant="destructive" onClick={() => setDeleteCandidate(source)}><Trash2 className="size-3.5" />Delete source</DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            )
          }}
        />
      </div>

      <Dialog open={Boolean(detail)} onOpenChange={open => { if (!open) setDetail(null) }}>
        <DialogContent className="max-w-xl">
          {detail ? <>
            <DialogHeader><DialogTitle>{sourcePresentation(detail).label}</DialogTitle><DialogDescription className="break-all font-mono text-xs">{sourcePresentation(detail).location}</DialogDescription></DialogHeader>
            <dl className="grid grid-cols-[140px_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm">
              <dt className="text-aurora-text-muted">Kind</dt><dd>{detail.kind.replaceAll('_', ' ')}</dd>
              {typeof detail.args.ref === 'string' ? <><dt className="text-aurora-text-muted">Ref</dt><dd className="font-mono text-xs">{detail.args.ref}</dd></> : null}
              {typeof detail.args.subdir === 'string' ? <><dt className="text-aurora-text-muted">Subdirectory</dt><dd className="font-mono text-xs">{detail.args.subdir}</dd></> : null}
              {typeof detail.args.credential === 'string' ? <><dt className="text-aurora-text-muted">Credential</dt><dd className="font-mono text-xs">{detail.args.credential}</dd></> : null}
              <dt className="text-aurora-text-muted">Revision</dt><dd className="break-all font-mono text-xs">{detail.resolvedRevision ?? detail.artifactRevision ?? 'Pending'}</dd>
              <dt className="text-aurora-text-muted">Last success</dt><dd>{detail.lastSuccessAt ? new Date(detail.lastSuccessAt).toLocaleString() : 'Never'}</dd>
              <dt className="text-aurora-text-muted">Next attempt</dt><dd>{detail.nextAttemptAt ? new Date(detail.nextAttemptAt).toLocaleString() : '—'}</dd>
              <dt className="text-aurora-text-muted">Failures</dt><dd>{detail.consecutiveFailures ?? 0} consecutive</dd>
              {detail.lastError ? <><dt className="text-aurora-text-muted">Last error</dt><dd className="text-aurora-error">{detail.lastError}</dd></> : null}
            </dl>
          </> : null}
        </DialogContent>
      </Dialog>

      <Dialog open={Boolean(cadence)} onOpenChange={open => { if (!open) setCadence(null) }}>
        <DialogContent className="max-w-md">
          <DialogHeader><DialogTitle>Refresh cadence</DialogTitle><DialogDescription>Seconds between scheduled refreshes of {cadence ? sourcePresentation(cadence.source).label : 'this source'}.</DialogDescription></DialogHeader>
          {cadence ? (() => {
            const parsed = Number(cadence.value)
            const valid = Number.isInteger(parsed) && parsed >= 1 && parsed <= 31_536_000
            return <>
              <Input aria-label={`Refresh interval seconds for ${sourcePresentation(cadence.source).label}`} type="number" min={1} max={31_536_000} step={1} value={cadence.value} onChange={event => setCadence({ ...cadence, value: event.target.value })} />
              <p className="text-xs text-aurora-text-muted">{valid ? formatCadence(parsed) : 'Enter a whole number of seconds, up to one year.'}</p>
              <DialogFooter>
                <OrbitButton onClick={() => setCadence(null)}>Cancel</OrbitButton>
                <OrbitButton tone="primary" disabled={!valid || parsed === cadence.source.intervalSeconds || busy !== null} onClick={async () => { if (await mutate('interval-' + cadence.source.id, 'Cadence saved', () => configureDepotSource(cadence.source.id, { intervalSeconds: parsed }))) setCadence(null) }}>Save</OrbitButton>
              </DialogFooter>
            </>
          })() : null}
        </DialogContent>
      </Dialog>

      <Dialog open={adding} onOpenChange={setAdding}>
        <DialogContent className="max-w-lg">
          <DialogHeader><DialogTitle>Add repository source</DialogTitle><DialogDescription>Start a durable repository ingest. A successful ingest persists the source and schedules refreshes. Registries, marketplaces and well-known catalogs are configured under Settings › Discovery providers.</DialogDescription></DialogHeader>
          <div className="grid gap-3">
            <div className="grid gap-1.5"><Label htmlFor="depot-source-url">Repository URL</Label><Input id="depot-source-url" value={repo.url} onChange={event => setRepo({ ...repo, url: event.target.value })} placeholder="https://github.com/org/repo" /></div>
            <div className="grid gap-1.5"><Label htmlFor="depot-source-namespace">Namespace</Label><Input id="depot-source-namespace" value={repo.namespace} onChange={event => setRepo({ ...repo, namespace: event.target.value })} placeholder="team-skills" /></div>
            <div className="grid gap-3 sm:grid-cols-2">
              <div className="grid gap-1.5"><Label htmlFor="depot-source-ref">Ref</Label><Input id="depot-source-ref" value={repo.ref} onChange={event => setRepo({ ...repo, ref: event.target.value })} placeholder="main" /></div>
              <div className="grid gap-1.5"><Label htmlFor="depot-source-subdir">Subdirectory</Label><Input id="depot-source-subdir" value={repo.subdir} onChange={event => setRepo({ ...repo, subdir: event.target.value })} placeholder="skills" /></div>
            </div>
            <div className="grid gap-1.5"><Label htmlFor="depot-source-credential">Credential reference</Label><Input id="depot-source-credential" value={repo.credential} onChange={event => setRepo({ ...repo, credential: event.target.value })} placeholder="github-private" /><p className="text-xs text-aurora-text-muted">A reference to Depot-managed Git credentials. Secrets are never stored in source metadata.</p></div>
          </div>
          <DialogFooter>
            <a href="/settings/depot/" className="orbit-btn orbit-btn-ghost mr-auto">Discovery providers</a>
            <OrbitButton onClick={() => setAdding(false)}>Cancel</OrbitButton>
            <OrbitButton tone="primary" icon={busy === 'add' ? <Loader2 className="animate-spin" /> : <GitBranch />} disabled={busy === 'add' || !repo.url.trim() || !repo.namespace.trim()} onClick={() => void addRepository()}>Start ingest</OrbitButton>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <AlertDialog open={Boolean(deleteCandidate)} onOpenChange={open => { if (!open) setDeleteCandidate(null) }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete persisted source?</AlertDialogTitle>
            <AlertDialogDescription>This removes the persisted source and its refresh schedule. Already installed artifacts and skills remain in the catalog.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => {
              if (!deleteCandidate) return
              const source = deleteCandidate
              setDeleteCandidate(null)
              void mutate('delete-' + source.id, 'Source deleted', () => deleteDepotSource(source.id))
            }}>Delete source</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
