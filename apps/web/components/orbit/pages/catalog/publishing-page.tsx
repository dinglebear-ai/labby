'use client'

import * as React from 'react'
import { Loader2, MoreHorizontal, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { ArtifactTypeMark } from '@/components/depot/artifact-type'
import { artifactId, artifactLabel } from '@/components/depot/library-model'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { controlPlaneAction } from '@/lib/api/artifact-control-client'
import { depotCall, type DepotArtifact } from '@/lib/api/depot-client'
import { getErrorMessage } from '@/lib/utils'
import { createConnectionResolver } from './artifact-connection'

type PublishingChip = 'all' | 'review'

/** Artifacts whose license review is open or disputed need an operator decision. */
export function needsReview(artifact: DepotArtifact): boolean {
  const review = artifact.license?.reviewState
  return review === 'unreviewed' || review === 'disputed'
}

export function publicationState(artifact: DepotArtifact): { label: string; tone: OrbitTone } {
  if (needsReview(artifact)) return { label: artifact.license?.reviewState === 'disputed' ? 'Disputed' : 'Review', tone: 'warn' }
  const state = artifact.publication?.state
  if (state === 'published') return { label: 'Published', tone: 'success' }
  if (state === 'listed') return { label: 'Listed', tone: 'accent' }
  if (state === 'withdrawn') return { label: 'Withdrawn', tone: 'error' }
  return { label: state ? state[0].toUpperCase() + state.slice(1) : 'Draft', tone: 'neutral' }
}

type Editing =
  | { kind: 'publication'; artifact: DepotArtifact; state: string; visibility: string; distribution: string }
  | { kind: 'license'; artifact: DepotArtifact; declared: string; redistribution: string; reviewState: string; takedownState: string }

function Choice({ label, value, options, onChange }: { label: string; value: string; options: string[]; onChange: (value: string) => void }) {
  return <label className="grid gap-1.5 text-xs text-aurora-text-muted">{label}<Select value={value} onValueChange={onChange}><SelectTrigger aria-label={label}><SelectValue /></SelectTrigger><SelectContent>{options.map(option => <SelectItem key={option} value={option}>{option.replaceAll('_', ' ')}</SelectItem>)}</SelectContent></Select></label>
}

/** Catalog · Manage · Publishing: publication, visibility, license and review for library artifacts. */
export function CatalogPublishingPage() {
  const [resolveConnection] = React.useState(createConnectionResolver)
  const [artifacts, setArtifacts] = React.useState<DepotArtifact[]>([])
  const [cursor, setCursor] = React.useState<string>()
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<PublishingChip>('all')
  const [editing, setEditing] = React.useState<Editing | null>(null)
  const [saving, setSaving] = React.useState(false)

  const load = React.useCallback(async (next?: string, signal?: AbortSignal) => {
    setLoading(true)
    try {
      const response = await depotCall<{ result: { artifacts: DepotArtifact[]; nextCursor?: string } }>('depot.artifacts.list', { limit: 200, ...(next ? { cursor: next } : {}) }, signal)
      if (signal?.aborted) return
      setArtifacts(current => next ? [...current, ...response.result.artifacts.filter(item => !current.some(existing => artifactId(existing) === artifactId(item)))] : response.result.artifacts)
      setCursor(response.result.nextCursor)
      setError(null)
    } catch (cause) {
      if (!signal?.aborted) setError(getErrorMessage(cause, 'The library could not be loaded.'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [])

  React.useEffect(() => {
    const controller = new AbortController()
    void load(undefined, controller.signal)
    return () => controller.abort()
  }, [load])

  const save = async () => {
    if (!editing) return
    setSaving(true)
    try {
      const connectionId = await resolveConnection()
      const id = artifactId(editing.artifact)
      const connection = connectionId ? { connection_id: connectionId } : {}
      if (editing.kind === 'publication') {
        await controlPlaneAction('artifacts', 'artifacts.set_publication', { id, state: editing.state, visibility: editing.visibility, distribution: editing.distribution, ...connection })
        toast.success('Publication policy saved')
      } else {
        await controlPlaneAction('artifacts', 'artifacts.set_license', { id, declared: editing.declared.trim() || null, redistribution: editing.redistribution, review_state: editing.reviewState, takedown_state: editing.takedownState, ...connection })
        toast.success('License policy saved')
      }
      setEditing(null)
      await load()
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'The policy could not be saved.'))
    } finally {
      setSaving(false)
    }
  }

  const needle = filter.trim().toLowerCase()
  const rows = artifacts.filter(artifact => (chip === 'all' || needsReview(artifact)) && (!needle || `${artifactLabel(artifact)} ${artifact.namespace ?? ''}`.toLowerCase().includes(needle)))
  const reviewCount = artifacts.filter(needsReview).length

  const editPublication = (artifact: DepotArtifact) => setEditing({ kind: 'publication', artifact, state: artifact.publication?.state ?? 'draft', visibility: artifact.publication?.visibility ?? 'private', distribution: artifact.publication?.distribution ?? 'metadata' })
  const editLicense = (artifact: DepotArtifact) => setEditing({ kind: 'license', artifact, declared: artifact.license?.declared ?? '', redistribution: artifact.license?.redistribution ?? 'unknown', reviewState: artifact.license?.reviewState ?? 'unreviewed', takedownState: artifact.license?.takedownState ?? 'none' })

  const columns: OrbitColumn<DepotArtifact>[] = [
    { id: 'artifact', label: 'Artifact', width: '1.6fr', render: artifact => <span className="orbit-cell-name"><ArtifactTypeMark artifact={artifact} compact /><span>{artifactLabel(artifact)}</span></span> },
    { id: 'visibility', label: 'Visibility', width: '.8fr', render: artifact => <span className="orbit-muted">{artifact.publication?.visibility ?? '—'}</span> },
    { id: 'license', label: 'License', width: '.8fr', render: artifact => artifact.license?.declared ? <span className="orbit-mono">{artifact.license.declared}</span> : <span className="orbit-muted">Undeclared</span> },
    { id: 'revision', label: 'Revision', width: '.8fr', render: artifact => { const revision = artifact.currentRevision?.id ?? artifact.currentRevisionId; return revision ? <span className="orbit-mono" title={revision}>{revision.replace(/^sha256:/, '').slice(0, 10)}</span> : <span className="orbit-muted">—</span> } },
    { id: 'state', label: 'State', width: '1fr', render: artifact => { const state = publicationState(artifact); return <OrbitBadge tone={state.tone}>{state.label}</OrbitBadge> } },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Publishing' }]} />
      <div className="orbit-page" data-catalog-page="publishing">
        <OrbitPageHead
          eyebrow="Catalog · Manage"
          title="Publishing"
          sub="Publication, visibility, license and review for artifacts leaving your library."
        />
        {error ? <OrbitBanner title="Library unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter artifacts"
          chips={[{ id: 'all', label: 'All', count: artifacts.length }, { id: 'review', label: 'Review', count: reviewCount }]}
          active={chip}
          onChip={id => setChip(id as PublishingChip)}>
          <OrbitButton tone="ghost" aria-label="Refresh" title="Refresh" icon={loading ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={loading} onClick={() => void load()} />
        </OrbitToolbar>
        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={artifactId}
          rowLabel={artifact => `${artifactLabel(artifact)}, ${publicationState(artifact).label}`}
          onOpen={editPublication}
          empty={loading ? 'Loading the library…' : error && artifacts.length === 0 ? 'The library could not be loaded.' : artifacts.length === 0 ? 'No artifacts in your library yet.' : undefined}
          trailing={artifact => (
            <DropdownMenu>
              <DropdownMenuTrigger asChild><button type="button" className="orbit-icon-btn" aria-label={`Actions for ${artifactLabel(artifact)}`}><MoreHorizontal size={16} aria-hidden="true" /></button></DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onClick={() => editPublication(artifact)}>Publication…</DropdownMenuItem>
                <DropdownMenuItem onClick={() => editLicense(artifact)}>License and review…</DropdownMenuItem>
                <DropdownMenuItem asChild><a href={`/library/?artifact=${encodeURIComponent(artifactId(artifact))}`}>Open in Library</a></DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        />
        {cursor ? <div className="text-center"><OrbitButton disabled={loading} onClick={() => void load(cursor)}>Load more</OrbitButton></div> : null}
      </div>

      <Dialog open={Boolean(editing)} onOpenChange={open => { if (!open) setEditing(null) }}>
        <DialogContent className="max-w-lg">
          {editing ? <>
            <DialogHeader>
              <DialogTitle>{editing.kind === 'publication' ? 'Publication' : 'License and review'} · {artifactLabel(editing.artifact)}</DialogTitle>
              <DialogDescription>{editing.kind === 'publication' ? 'Who can find this artifact and whether its bytes are distributed.' : 'The declared license, what it allows, and where review stands.'}</DialogDescription>
            </DialogHeader>
            {editing.kind === 'publication' ? <div className="grid gap-3 sm:grid-cols-3">
              <Choice label="State" value={editing.state} options={['draft', 'listed', 'published', 'withdrawn']} onChange={state => setEditing({ ...editing, state })} />
              <Choice label="Visibility" value={editing.visibility} options={['private', 'unlisted', 'public']} onChange={visibility => setEditing({ ...editing, visibility })} />
              <Choice label="Distribution" value={editing.distribution} options={['metadata', 'bytes']} onChange={distribution => setEditing({ ...editing, distribution })} />
            </div> : <div className="grid gap-3">
              <label className="grid gap-1.5 text-xs text-aurora-text-muted">Declared license<Input aria-label="Declared license" value={editing.declared} onChange={event => setEditing({ ...editing, declared: event.target.value })} placeholder="MIT" /></label>
              <div className="grid gap-3 sm:grid-cols-3">
                <Choice label="Redistribution" value={editing.redistribution} options={['metadata_only', 'cache_for_index', 'redistributable', 'forkable', 'restricted', 'unknown']} onChange={redistribution => setEditing({ ...editing, redistribution })} />
                <Choice label="Review state" value={editing.reviewState} options={['unreviewed', 'reviewed', 'disputed']} onChange={reviewState => setEditing({ ...editing, reviewState })} />
                <Choice label="Takedown state" value={editing.takedownState} options={['none', 'requested', 'restricted', 'removed']} onChange={takedownState => setEditing({ ...editing, takedownState })} />
              </div>
            </div>}
            <DialogFooter>
              <OrbitButton onClick={() => setEditing(null)}>Cancel</OrbitButton>
              <OrbitButton tone="primary" disabled={saving} icon={saving ? <Loader2 className="animate-spin" /> : undefined} onClick={() => void save()}>Save</OrbitButton>
            </DialogFooter>
          </> : null}
        </DialogContent>
      </Dialog>
    </>
  )
}
