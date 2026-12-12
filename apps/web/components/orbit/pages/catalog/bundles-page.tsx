'use client'

import * as React from 'react'
import { Loader2, Package, Plus, Rocket, Trash2 } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitPageHead, OrbitToolbar, type OrbitTone } from '@/components/orbit/orbit-page'
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import {
  addSkillToBundle, controlPlaneAction, createSkillBundle, getSkillBundle, listSkillBundles, publishSkillBundle, removeSkillFromBundle, setSkillBundleVisibility,
  type SkillBundle, type SkillBundleSummary,
} from '@/lib/api/artifact-control-client'
import { getErrorMessage } from '@/lib/utils'
import { createConnectionResolver } from './artifact-connection'
import { CatalogEmpty, CatalogTile, CatalogTiles } from './catalog-tile'

type Visibility = SkillBundleSummary['visibility']

export function bundleVisibility(visibility: Visibility): { label: string; tone: OrbitTone } {
  if (visibility === 'public') return { label: 'Public', tone: 'success' }
  if (visibility === 'oauth') return { label: 'OAuth', tone: 'accent' }
  return { label: 'Bearer', tone: 'neutral' }
}

export function bundleState(bundle: SkillBundleSummary): string {
  if (!bundle.latestVersion) return 'Draft'
  return bundle.drift.clean ? `Published v${bundle.latestVersion}` : `v${bundle.latestVersion} · draft changed`
}

/** Catalog · Library · Bundles: curated skill bundles with visibility and a publish target. */
export function CatalogBundlesPage() {
  const [resolveConnection] = React.useState(createConnectionResolver)
  const [bundles, setBundles] = React.useState<SkillBundleSummary[]>([])
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [filter, setFilter] = React.useState('')
  const [busy, setBusy] = React.useState<string | null>(null)
  const [creating, setCreating] = React.useState(false)
  const [draft, setDraft] = React.useState<{ slug: string; description: string; visibility: Visibility }>({ slug: '', description: '', visibility: 'bearer' })
  const [selected, setSelected] = React.useState<SkillBundle | null>(null)
  const [member, setMember] = React.useState({ namespace: '', name: '' })
  const [deleteSlug, setDeleteSlug] = React.useState<string | null>(null)

  const load = React.useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    try {
      const connectionId = await resolveConnection()
      const next = await listSkillBundles({ connectionId: connectionId || undefined, signal })
      if (signal?.aborted) return
      setBundles(next)
      setError(null)
    } catch (cause) {
      if (!signal?.aborted) setError(getErrorMessage(cause, 'Bundles are unavailable.'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [resolveConnection])

  React.useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  const run = async <T,>(key: string, success: string, action: (connectionId?: string) => Promise<T>) => {
    setBusy(key)
    try {
      const connectionId = (await resolveConnection()) || undefined
      const result = await action(connectionId)
      toast.success(success)
      await load()
      return result
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'Bundle operation failed.'))
      return undefined
    } finally {
      setBusy(null)
    }
  }

  const open = async (slug: string) => {
    try {
      const connectionId = (await resolveConnection()) || undefined
      setSelected(await getSkillBundle(slug, { connectionId }))
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'Bundle details are unavailable.'))
    }
  }

  const needle = filter.trim().toLowerCase()
  const visible = bundles.filter(bundle => !needle || `${bundle.slug} ${bundle.description}`.toLowerCase().includes(needle))

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Bundles' }]} />
      <div className="orbit-page" data-catalog-page="bundles">
        <OrbitPageHead
          eyebrow="Catalog · Library"
          title="Bundles"
          sub="Packages of skills with visibility and a publish target."
          actions={<OrbitButton tone="primary" icon={<Plus />} onClick={() => setCreating(true)}>New bundle</OrbitButton>}
        />
        {error ? <OrbitBanner title="Bundles are unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar search={filter} onSearch={setFilter} placeholder="Filter bundles" />
        {loading && bundles.length === 0 ? <CatalogEmpty>Loading bundles…</CatalogEmpty>
          : visible.length === 0 ? <CatalogEmpty>{bundles.length ? 'Nothing matches. Clear the filter to see everything.' : error ? 'Bundles could not be loaded.' : 'No bundles yet. Create one to package skills for publishing.'}</CatalogEmpty>
          : <CatalogTiles>{visible.map(bundle => (
            <CatalogTile
              key={bundle.slug}
              icon={<Package />}
              tone="warn"
              title={bundle.slug}
              badge={bundleVisibility(bundle.visibility)}
              description={bundle.description || 'No description.'}
              foot={[`${bundle.members} ${bundle.members === 1 ? 'skill' : 'skills'}`, bundleState(bundle)]}
              pressed={selected?.slug === bundle.slug}
              onClick={() => void open(bundle.slug)}
            />
          ))}</CatalogTiles>}
      </div>

      <Dialog open={creating} onOpenChange={setCreating}>
        <DialogContent className="max-w-md">
          <DialogHeader><DialogTitle>New bundle</DialogTitle><DialogDescription>Bundles start as drafts. Add skills, then publish a version.</DialogDescription></DialogHeader>
          <div className="grid gap-3">
            <div className="grid gap-1.5"><Label htmlFor="bundle-slug">Slug</Label><Input id="bundle-slug" value={draft.slug} onChange={event => setDraft({ ...draft, slug: event.target.value })} placeholder="starter-pack" /></div>
            <div className="grid gap-1.5"><Label htmlFor="bundle-description">Description</Label><Input id="bundle-description" value={draft.description} onChange={event => setDraft({ ...draft, description: event.target.value })} /></div>
            <div className="grid gap-1.5"><Label>Visibility</Label><Select value={draft.visibility} onValueChange={value => setDraft({ ...draft, visibility: value as Visibility })}><SelectTrigger aria-label="Bundle visibility"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="public">Public</SelectItem><SelectItem value="bearer">Bearer</SelectItem><SelectItem value="oauth">OAuth</SelectItem></SelectContent></Select></div>
          </div>
          <DialogFooter>
            <OrbitButton onClick={() => setCreating(false)}>Cancel</OrbitButton>
            <OrbitButton tone="primary" disabled={!draft.slug.trim() || busy !== null} onClick={async () => {
              const created = await run('create', 'Bundle created', connectionId => createSkillBundle({ slug: draft.slug.trim(), description: draft.description.trim() || undefined, visibility: draft.visibility }, { connectionId }))
              if (created) { setCreating(false); setDraft({ slug: '', description: '', visibility: 'bearer' }); setSelected(created) }
            }}>Create</OrbitButton>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog open={Boolean(selected)} onOpenChange={value => { if (!value) setSelected(null) }}>
        <DialogContent className="max-w-xl">
          {selected ? <>
            <DialogHeader>
              <DialogTitle className="flex items-center gap-3">{selected.slug}<OrbitBadge tone={bundleVisibility(selected.visibility).tone}>{bundleVisibility(selected.visibility).label}</OrbitBadge></DialogTitle>
              <DialogDescription>{selected.description || 'No description.'} · {bundleState(selected)}</DialogDescription>
            </DialogHeader>
            <div className="grid gap-4 text-sm">
              <section className="grid gap-2">
                <h3 className="text-xs font-bold uppercase tracking-[.14em] text-aurora-text-muted">Draft skills · {selected.draft.length}</h3>
                {selected.draft.length ? <ul className="grid gap-1">{selected.draft.map(item => <li key={`${item.namespace}/${item.name}`} className="flex items-center justify-between gap-2"><span className="font-mono text-xs">{item.namespace}/{item.name}</span><button type="button" className="orbit-icon-btn" aria-label={`Remove ${item.namespace}/${item.name}`} disabled={busy !== null} onClick={async () => { const next = await run('remove', 'Skill removed from bundle', connectionId => removeSkillFromBundle(selected.slug, item.namespace, item.name, { connectionId })); if (next) setSelected(next) }}><Trash2 size={14} aria-hidden="true" /></button></li>)}</ul> : <p className="text-aurora-text-muted">No skills in the draft yet.</p>}
                <div className="grid grid-cols-[1fr_1fr_auto] gap-2"><Input aria-label="Skill namespace" placeholder="namespace" value={member.namespace} onChange={event => setMember({ ...member, namespace: event.target.value })} /><Input aria-label="Skill name" placeholder="skill" value={member.name} onChange={event => setMember({ ...member, name: event.target.value })} /><OrbitButton disabled={!member.namespace.trim() || !member.name.trim() || busy !== null} onClick={async () => { const next = await run('add', 'Skill added to bundle', connectionId => addSkillToBundle(selected.slug, member.namespace.trim(), member.name.trim(), { connectionId })); if (next) { setSelected(next); setMember({ namespace: '', name: '' }) } }}>Add</OrbitButton></div>
              </section>
              {selected.publishedVersions.length ? <section className="grid gap-1"><h3 className="text-xs font-bold uppercase tracking-[.14em] text-aurora-text-muted">Published versions</h3>{selected.publishedVersions.map(version => <p key={version.number} className="flex justify-between text-xs"><span>v{version.number} · {version.skills} skills</span><span className="text-aurora-text-muted">{new Date(version.publishedAt).toLocaleString()}</span></p>)}</section> : null}
              <section className="flex items-center gap-2"><span className="text-xs text-aurora-text-muted">Visibility</span><Select value={selected.visibility} onValueChange={async value => { const next = await run('visibility', 'Visibility saved', connectionId => setSkillBundleVisibility(selected.slug, value as Visibility, { connectionId })); if (next) setSelected(next) }}><SelectTrigger aria-label="Change bundle visibility" className="w-40"><SelectValue /></SelectTrigger><SelectContent><SelectItem value="public">Public</SelectItem><SelectItem value="bearer">Bearer</SelectItem><SelectItem value="oauth">OAuth</SelectItem></SelectContent></Select></section>
            </div>
            <DialogFooter>
              <OrbitButton tone="ghost" icon={<Trash2 />} className="mr-auto" onClick={() => setDeleteSlug(selected.slug)}>Delete</OrbitButton>
              <OrbitButton tone="primary" icon={busy === 'publish' ? <Loader2 className="animate-spin" /> : <Rocket />} disabled={busy !== null || selected.draft.length === 0} onClick={async () => {
                const receipt = await run('publish', 'Bundle published', connectionId => publishSkillBundle(selected.slug, { connectionId }))
                if (receipt) { toast.message(`Mounted at ${receipt.mounts.join(' and ')}`); void open(selected.slug) }
              }}>Publish</OrbitButton>
            </DialogFooter>
          </> : null}
        </DialogContent>
      </Dialog>

      <AlertDialog open={Boolean(deleteSlug)} onOpenChange={value => { if (!value) setDeleteSlug(null) }}>
        <AlertDialogContent>
          <AlertDialogHeader><AlertDialogTitle>Delete bundle {deleteSlug}?</AlertDialogTitle><AlertDialogDescription>The bundle and its draft are removed. The skills it lists stay in your library.</AlertDialogDescription></AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => {
              const slug = deleteSlug
              setDeleteSlug(null)
              if (!slug) return
              void run('delete', 'Bundle deleted', connectionId => controlPlaneAction('bundles', 'bundles.delete', { slug, ...(connectionId ? { connection_id: connectionId } : {}) })).then(() => setSelected(null))
            }}>Delete bundle</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
