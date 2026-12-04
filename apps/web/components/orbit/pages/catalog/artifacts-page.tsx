'use client'

import * as React from 'react'
import { useSearchParams } from 'next/navigation'
import { Download, Link2, MoreHorizontal } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { ArtifactTypeMark, artifactTypeDefinition } from '@/components/depot/artifact-type'
import { DiscoverArtifactInspection } from '@/components/depot/discover-artifact-inspection'
import { LibraryUpstream } from '@/components/depot/library-upstream'
import { artifactExportFilename, artifactId, artifactKind, artifactLabel, libraryUpdatedLabel, serializeArtifact } from '@/components/depot/library-model'
import { libraryUpstreamHref, localLibraryFederatedArtifact } from '@/components/depot/local-library-model'
import { updateLibraryUrl } from '@/components/depot/library-url'
import { OrbitBanner, OrbitButton, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { depotCall, type DepotArtifact } from '@/lib/api/depot-client'
import { getBrowserSessionEpoch } from '@/lib/auth/session-store'
import { getErrorMessage } from '@/lib/utils'

function download(filename: string, content: string) {
  const url = URL.createObjectURL(new Blob([content], { type: 'application/json' }))
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = filename
  anchor.click()
  URL.revokeObjectURL(url)
}

/** Kind chips: All plus every kind present in the loaded rows, most common first. */
export function artifactKindChips(artifacts: readonly DepotArtifact[], active: string) {
  const counts = new Map<string, number>()
  for (const artifact of artifacts) counts.set(artifactKind(artifact), (counts.get(artifactKind(artifact)) ?? 0) + 1)
  if (active !== 'all' && !counts.has(active)) counts.set(active, 0)
  return [
    { id: 'all', label: 'All', count: artifacts.length },
    ...[...counts].sort((a, b) => b[1] - a[1]).map(([kind, count]) => ({ id: kind, label: artifactTypeDefinition(kind).label, count })),
  ]
}

/** Catalog · Library · Artifacts: everything in the library, private, team and public. */
export function CatalogArtifactsPage() {
  const searchParams = useSearchParams()
  const selectedId = searchParams.get('artifact')?.trim() ?? ''
  const kind = searchParams.get('kind')?.trim().toLowerCase() || 'all'
  const urlQuery = searchParams.get('q')?.trim() ?? ''
  const [query, setQuery] = React.useState(urlQuery)
  const [observedUrlQuery, setObservedUrlQuery] = React.useState(urlQuery)
  // Back, forward and same-route links replace the search before a stale draft reloads.
  if (observedUrlQuery !== urlQuery) {
    setObservedUrlQuery(urlQuery)
    setQuery(urlQuery)
  }
  const [artifacts, setArtifacts] = React.useState<DepotArtifact[]>([])
  const [cursor, setCursor] = React.useState<string>()
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [detail, setDetail] = React.useState<{ id: string; artifact: DepotArtifact } | null>(null)
  const [detailLoading, setDetailLoading] = React.useState(false)
  const [copied, setCopied] = React.useState<string>()
  const request = React.useRef<AbortController | null>(null)

  const load = React.useCallback(async (search: string, next?: string) => {
    request.current?.abort()
    const controller = new AbortController()
    request.current = controller
    const epoch = getBrowserSessionEpoch()
    const isCurrent = () => !controller.signal.aborted && epoch === getBrowserSessionEpoch()
    setLoading(true)
    try {
      const normalized = search.trim()
      const response = await depotCall<{ result: { artifacts: DepotArtifact[]; nextCursor?: string } }>('depot.artifacts.list', { limit: 200, ...(normalized.length >= 3 ? { query: normalized } : {}), ...(next ? { cursor: next } : {}) }, controller.signal)
      if (!isCurrent()) return
      setArtifacts(current => next ? [...current, ...response.result.artifacts.filter(item => !current.some(existing => artifactId(existing) === artifactId(item)))] : response.result.artifacts)
      setCursor(response.result.nextCursor)
      setError(null)
    } catch (cause) {
      if (isCurrent()) setError(getErrorMessage(cause, 'The catalog could not be loaded.'))
    } finally {
      if (isCurrent()) setLoading(false)
    }
  }, [])

  React.useEffect(() => {
    const timer = window.setTimeout(() => {
      updateLibraryUrl({ q: query.trim() })
      void load(query)
    }, query ? 300 : 0)
    return () => { window.clearTimeout(timer); request.current?.abort() }
  }, [load, query])

  React.useEffect(() => {
    if (!selectedId) return
    const controller = new AbortController()
    setDetailLoading(true)
    void depotCall<{ result: { artifact: DepotArtifact } }>('depot.artifacts.get', { artifactId: selectedId }, controller.signal)
      .then(response => { if (!controller.signal.aborted && response.result.artifact) setDetail({ id: selectedId, artifact: response.result.artifact }) })
      .catch(cause => { if (!controller.signal.aborted) toast.error(getErrorMessage(cause, 'Artifact details are unavailable.')) })
      .finally(() => { if (!controller.signal.aborted) setDetailLoading(false) })
    return () => controller.abort()
  }, [selectedId])

  const copy = async (label: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value)
      setCopied(label)
      toast.success(`${label} copied`)
      window.setTimeout(() => setCopied(undefined), 1500)
    } catch {
      toast.error(`Could not copy ${label.toLowerCase()}. Allow clipboard access and try again.`)
    }
  }
  const linkFor = (artifact: DepotArtifact) => `${window.location.origin}/library/?artifact=${encodeURIComponent(artifactId(artifact))}`

  const needle = query.trim().toLowerCase()
  const rows = artifacts.filter(artifact => (kind === 'all' || artifactKind(artifact) === kind)
    && (!needle || [artifact.name, artifact.title, artifact.description, artifact.namespace, artifact.descriptor?.name, artifact.descriptor?.title, ...(artifact.descriptor?.tags ?? [])].some(value => value?.toLowerCase().includes(needle))))

  const current = detail?.id === selectedId ? detail.artifact : null
  const preview = React.useMemo(() => current ? localLibraryFederatedArtifact(current) : null, [current])
  const upstreamHref = current ? libraryUpstreamHref(current) : undefined
  const fileCount = current?.currentRevision?.fileCount ?? current?.currentRevision?.components?.length

  const columns: OrbitColumn<DepotArtifact>[] = [
    { id: 'artifact', label: 'Artifact', width: '1.6fr', render: artifact => <span className="orbit-cell-name"><ArtifactTypeMark artifact={artifact} compact /><span title={artifact.description ?? artifact.descriptor?.description}>{artifactLabel(artifact)}</span></span> },
    { id: 'kind', label: 'Kind', width: '.8fr', render: artifact => <span className="orbit-muted">{artifactTypeDefinition(artifactKind(artifact)).label}</span> },
    { id: 'revision', label: 'Revision', width: '.7fr', render: artifact => { const revision = artifact.currentRevision?.id ?? artifact.currentRevisionId; return revision ? <span className="orbit-mono" title={revision}>{revision.replace(/^sha256:/, '').slice(0, 10)}</span> : <span className="orbit-muted">—</span> } },
    { id: 'source', label: 'Source', width: '1.2fr', render: artifact => { const namespace = artifact.namespace ?? artifact.descriptor?.namespace; return namespace ? <span className="orbit-mono" title={namespace}>{namespace}</span> : <span className="orbit-muted">—</span> } },
    { id: 'updated', label: 'Updated', width: '.8fr', render: artifact => { const label = libraryUpdatedLabel(artifact); return <span className="orbit-muted">{label === '—' ? label : `${label} ago`}</span> } },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Artifacts' }]} />
      <div className="orbit-page" data-catalog-page="artifacts" data-library-page="1">
        <OrbitPageHead
          eyebrow="Catalog · Library"
          title="Artifacts"
          sub="Everything in your library: private, team and public, forks and follows."
        />
        {error ? <OrbitBanner title="Library unavailable" action={<OrbitButton disabled={loading} onClick={() => void load(query)}>Retry loading</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar search={query} onSearch={setQuery} placeholder="Filter artifacts" chips={artifactKindChips(artifacts, kind)} active={kind} onChip={next => updateLibraryUrl({ kind: next })}>
          <button type="button" className="orbit-icon-btn" aria-label="Export loaded library metadata" title="Export loaded artifact metadata; this does not include artifact content" disabled={artifacts.length === 0} onClick={() => download('library-metadata.json', JSON.stringify({ artifacts, complete: !cursor }, null, 2))}><Download size={16} aria-hidden="true" /></button>
        </OrbitToolbar>
        <section aria-label="Artifact collection" data-library-collection="1" className="flex min-w-0 flex-col gap-3">
          <OrbitTable
            columns={columns}
            rows={rows}
            rowKey={artifactId}
            rowLabel={artifactLabel}
            onOpen={artifact => updateLibraryUrl({ artifact: artifactId(artifact) })}
            empty={loading && artifacts.length === 0 ? 'Loading the Labby catalog…' : error && artifacts.length === 0 ? 'The library could not be loaded.' : artifacts.length === 0 ? 'No artifacts in your library yet. Explore Discover to add one.' : undefined}
            trailing={artifact => (
              <DropdownMenu>
                <DropdownMenuTrigger asChild><button type="button" className="orbit-icon-btn" aria-label={`Actions for ${artifactLabel(artifact)}`}><MoreHorizontal size={16} aria-hidden="true" /></button></DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  <DropdownMenuItem onClick={() => updateLibraryUrl({ artifact: artifactId(artifact) })}>Inspect</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => void copy('Share link', linkFor(artifact))}><Link2 className="size-3.5" />Copy link</DropdownMenuItem>
                  <DropdownMenuItem onClick={() => { download(artifactExportFilename(artifact), serializeArtifact(artifact)); toast.success('Artifact metadata exported') }}><Download className="size-3.5" />Export metadata</DropdownMenuItem>
                  <DropdownMenuItem asChild><a href={`/publishing/`}>Publishing…</a></DropdownMenuItem>
                </DropdownMenuContent>
              </DropdownMenu>
            )}
          />
          {cursor ? <div className="text-center"><OrbitButton disabled={loading} onClick={() => void load(query, cursor)}>Load more</OrbitButton></div> : null}
        </section>
      </div>
      <DiscoverArtifactInspection
        artifact={preview}
        previewMode
        fixtureContent={false}
        revisionComponents={current?.currentRevision?.components}
        upstream={current ? <LibraryUpstream artifact={current} /> : undefined}
        specLabels={fileCount === undefined ? [] : [`${fileCount} ${fileCount === 1 ? 'file' : 'files'}`]}
        inLibrary
        loading={detailLoading}
        open={Boolean(selectedId)}
        copied={copied}
        importing={false}
        onImport={async () => undefined}
        onFork={upstreamHref ? () => { window.location.href = upstreamHref } : undefined}
        onSend={async () => { await copy('Share link', window.location.href) }}
        installFormats={['JSON']}
        onInstallFormat={() => { if (current) download(artifactExportFilename(current), serializeArtifact(current)) }}
        onOpenChange={open => { if (!open) updateLibraryUrl({ artifact: null }) }}
        onCopy={(label, value) => { if (value) void copy(label, value) }}
        onExport={() => { if (current) download(artifactExportFilename(current), serializeArtifact(current)) }}
      />
    </>
  )
}
