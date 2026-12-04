'use client'

import * as React from 'react'
import { useSearchParams } from 'next/navigation'
import { Download, MoreHorizontal, Plus, Sparkles } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitBanner, OrbitButton, OrbitPageHead, OrbitToolbar, type OrbitTone } from '@/components/orbit/orbit-page'
import { ArtifactControlPlane } from '@/components/skills/artifact-control-plane'
import { SkillLibraryPageContent } from '@/components/skills/skill-library-page'
import { SkillsPageContent } from '@/components/skills/skills-page-content'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { skillLibrary, type SkillLibraryItem, type SkillLibraryPage } from '@/lib/api/skill-library-client'
import { getErrorMessage } from '@/lib/utils'
import { CatalogEmpty, CatalogTile, CatalogTiles } from './catalog-tile'

type SkillChip = 'all' | 'active' | 'update'

/** Active: the latest revision is the one callers load. Update: a newer revision is saved but not activated. */
export function skillState(item: SkillLibraryItem): { label: string; tone: OrbitTone; chip: Exclude<SkillChip, 'all'> | 'other' } {
  if (item.archived) return { label: 'Archived', tone: 'neutral', chip: 'other' }
  if (!item.active_revision_id) return { label: 'Draft', tone: 'neutral', chip: 'other' }
  if (item.active_revision_id !== item.latest_revision_id) return { label: 'Update', tone: 'accent', chip: 'update' }
  return { label: 'Active', tone: 'success', chip: 'active' }
}

type Panel = { kind: 'library'; action?: 'create' | 'import' } | { kind: 'upstreams' } | { kind: 'control-plane' }

/** Catalog · Library · Skills: the skills callers load through the gateway. */
export function CatalogSkillsPage() {
  const searchParams = useSearchParams()
  const upstream = searchParams.get('upstream')?.trim() || undefined
  const [page, setPage] = React.useState<SkillLibraryPage | null>(null)
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<SkillChip>('all')
  const [panel, setPanel] = React.useState<Panel | null>(() => searchParams.get('view') === 'control-plane' ? { kind: 'control-plane' } : upstream ? { kind: 'upstreams' } : null)

  const load = React.useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    try {
      const next = await skillLibrary.list('', signal)
      if (signal?.aborted) return
      setPage(next)
      setError(null)
    } catch (cause) {
      if (!signal?.aborted) setError(getErrorMessage(cause, 'The skill library could not be loaded.'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [])

  React.useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  const items = page?.items ?? []
  const needle = filter.trim().toLowerCase()
  const visible = items.filter(item => (chip === 'all' || skillState(item).chip === chip) && (!needle || `${item.name} ${item.provenance.source} ${item.access_label}`.toLowerCase().includes(needle)))
  const count = (value: SkillChip) => items.filter(item => skillState(item).chip === value).length
  const closePanel = () => { setPanel(null); void load() }

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Skills' }]} />
      <div className="orbit-page" data-catalog-page="skills">
        <OrbitPageHead
          eyebrow="Catalog · Library"
          title="Skills"
          sub="Skills callers load through the gateway. Trust and exposure are set per upstream."
          actions={<>
            <DropdownMenu>
              <DropdownMenuTrigger asChild><button type="button" className="orbit-icon-btn" aria-label="More skill views" title="More skill views"><MoreHorizontal size={16} aria-hidden="true" /></button></DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onClick={() => setPanel({ kind: 'upstreams' })}>Upstream skills, trust and exposure</DropdownMenuItem>
                <DropdownMenuItem onClick={() => setPanel({ kind: 'control-plane' })}>Artifact control plane</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
            <OrbitButton icon={<Download />} onClick={() => setPanel({ kind: 'library', action: 'import' })}>Import</OrbitButton>
            <OrbitButton tone="primary" icon={<Plus />} disabled={page !== null && !page.can_create} title={page !== null && !page.can_create ? 'This session cannot create skills' : undefined} onClick={() => setPanel({ kind: 'library', action: 'create' })}>New skill</OrbitButton>
          </>}
        />
        {error ? <OrbitBanner title="Skill library unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter skills"
          chips={[{ id: 'all', label: 'All', count: items.length }, { id: 'active', label: 'Installed', count: count('active') }, { id: 'update', label: 'Update', count: count('update') }]}
          active={chip}
          onChip={id => setChip(id as SkillChip)}
        />
        {loading && !page ? <CatalogEmpty>Loading skills…</CatalogEmpty>
          : visible.length === 0 ? <CatalogEmpty action={items.length === 0 && page?.can_create ? <OrbitButton tone="primary" icon={<Plus />} onClick={() => setPanel({ kind: 'library', action: 'create' })}>New skill</OrbitButton> : undefined}>{items.length ? 'Nothing matches. Clear the filter to see everything.' : error ? 'Skills could not be loaded.' : 'No skills in your library yet.'}</CatalogEmpty>
          : <CatalogTiles>{visible.map(item => {
            const state = skillState(item)
            return <CatalogTile
              key={item.artifact_id}
              icon={<Sparkles />}
              tone="pink"
              title={item.name}
              badge={{ tone: state.tone, label: state.label }}
              description={`${item.access_label} · ${item.visibility === 'shared' ? 'shared with the team' : 'private to you'} · ${item.latest_revision_files.length} ${item.latest_revision_files.length === 1 ? 'file' : 'files'}`}
              foot={[item.provenance.source, `generation ${item.current_generation}`]}
              onClick={() => setPanel({ kind: 'library' })}
            />
          })}</CatalogTiles>}
      </div>

      <Sheet open={panel !== null} onOpenChange={open => { if (!open) closePanel() }}>
        <SheetContent side="right" className="w-full overflow-y-auto sm:max-w-[min(1100px,92vw)]">
          <SheetHeader>
            <SheetTitle>{panel?.kind === 'upstreams' ? 'Upstream skills' : panel?.kind === 'control-plane' ? 'Artifact control plane' : 'Skill library'}</SheetTitle>
            <SheetDescription>{panel?.kind === 'upstreams' ? 'Per-upstream skill discovery, trust and exposure.' : panel?.kind === 'control-plane' ? 'Authority connections, discovery, intake, lineage and policy.' : 'Create, import, validate, activate and archive revisioned skills.'}</SheetDescription>
          </SheetHeader>
          <div className="px-4 pb-6">
            {panel?.kind === 'library' ? <SkillLibraryPageContent initialAction={panel.action} /> : null}
            {panel?.kind === 'upstreams' ? <SkillsPageContent upstream={upstream} embedded /> : null}
            {panel?.kind === 'control-plane' ? <ArtifactControlPlane /> : null}
          </div>
        </SheetContent>
      </Sheet>
    </>
  )
}
