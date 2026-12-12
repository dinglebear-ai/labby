'use client'

import * as React from 'react'
import { usePathname, useRouter, useSearchParams } from 'next/navigation'
import { Compass, Loader2, RefreshCw } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { depotCoveragePulse, discoveryFailureMessage, exactImportParams } from '@/components/depot/depot-page-content'
import { DiscoverArtifactInspection } from '@/components/depot/discover-artifact-inspection'
import { discoverKindPresentation } from '@/components/depot/discover-kind-presentation'
import { OrbitBanner, OrbitButton, OrbitPageHead, OrbitToolbar, type OrbitTone } from '@/components/orbit/orbit-page'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { controlPlaneAction } from '@/lib/api/artifact-control-client'
import { getArtifact, listArtifacts, listProviderOptions, type DepotProviderOption, type FederatedArtifact } from '@/lib/api/depot-client'
import { getBrowserSessionEpoch } from '@/lib/auth/session-store'
import { artifactKey } from '@/lib/depot/provider-model'
import { getErrorMessage } from '@/lib/utils'
import { CatalogEmpty, CatalogTile, CatalogTiles } from './catalog-tile'

const USE_MOCK_DATA = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

/** The prototype's chips mapped to the kinds the catalog filters by; Loadouts and Bundles have no catalog kind, so Agents and Prompts take their place. */
export const DISCOVER_CHIPS: ReadonlyArray<{ id: string; label: string }> = [
  { id: 'all', label: 'All' },
  { id: 'skill', label: 'Skills' },
  { id: USE_MOCK_DATA ? 'mcp' : 'mcp-server', label: 'MCP servers' },
  { id: 'agent', label: 'Agents' },
  { id: 'prompt', label: 'Prompts' },
]

export function discoverTone(kind = ''): OrbitTone {
  const key = kind.toLowerCase()
  if (key.includes('mcp')) return 'protocol'
  if (key.includes('skill') || key.includes('agent')) return 'pink'
  if (key.includes('loadout') || key.includes('bundle') || key.includes('plugin') || key.includes('package')) return 'warn'
  return 'accent'
}

export function discoverFoot(artifact: FederatedArtifact): string {
  const stars = artifact.metrics?.stars
  const installs = artifact.metrics?.installs
  if (typeof stars === 'number' || typeof installs === 'number') {
    return [typeof stars === 'number' ? `★ ${stars.toLocaleString()}` : null, typeof installs === 'number' ? `${installs.toLocaleString()} installs` : null].filter(Boolean).join(' · ')
  }
  return artifact.updatedLabel ? `Updated ${artifact.updatedLabel}` : artifact.namespace ?? 'Add to Library'
}

type Listing = { items: FederatedArtifact[]; cursor?: string; loading: boolean; error?: string; coverage?: string; failures: string[]; total?: number; exact: boolean }

/** Catalog · Discover: the sheet page over the galaxy map — every reachable catalog as cards. */
export function CatalogDiscoverPage() {
  const router = useRouter()
  const pathname = usePathname()
  const searchParams = useSearchParams()
  const kind = searchParams.get('kind') ?? 'all'
  const provider = searchParams.get('provider') ?? 'all'
  const selectedId = searchParams.get('artifact') ?? undefined
  const selectedProvider = searchParams.get('artifactProvider') ?? undefined
  const [query, setQuery] = React.useState(searchParams.get('q')?.trim() ?? '')
  const [listing, setListing] = React.useState<Listing>({ items: [], loading: true, failures: [], exact: false })
  const [providers, setProviders] = React.useState<DepotProviderOption[]>([])
  const [detail, setDetail] = React.useState<FederatedArtifact | null>(null)
  const [detailLoading, setDetailLoading] = React.useState(false)
  const [importing, setImporting] = React.useState(false)
  const [copied, setCopied] = React.useState<string>()
  const request = React.useRef<AbortController | null>(null)

  const setParams = React.useCallback((values: Record<string, string | undefined>) => {
    const params = new URLSearchParams(window.location.search)
    for (const [key, value] of Object.entries(values)) {
      if (value && value !== 'all') params.set(key, value)
      else params.delete(key)
    }
    router.replace(`${pathname}${params.size ? `?${params}` : ''}`, { scroll: false })
  }, [pathname, router])

  const load = React.useCallback(async (search: string, cursor?: string) => {
    request.current?.abort()
    const controller = new AbortController()
    request.current = controller
    const epoch = getBrowserSessionEpoch()
    const isCurrent = () => !controller.signal.aborted && epoch === getBrowserSessionEpoch()
    setListing(current => ({ ...current, loading: true, error: undefined, ...(cursor ? {} : { items: [], cursor: undefined }) }))
    try {
      const page = await listArtifacts({ provider, kind, query: search, limit: 50, cursor }, controller.signal)
      if (!isCurrent()) return
      setListing(current => {
        const seen = new Set(cursor ? current.items.map(item => artifactKey(item.providerId, item.artifactId)) : [])
        const fresh = page.items.filter(item => !seen.has(artifactKey(item.providerId, item.artifactId)))
        return { items: cursor ? [...current.items, ...fresh] : fresh, cursor: page.nextCursor ?? undefined, loading: false, coverage: page.state, failures: page.failures.map(failure => failure.kind), total: page.knownTotal ?? undefined, exact: page.totalIsExact }
      })
    } catch (cause) {
      if (isCurrent()) setListing(current => ({ ...current, loading: false, error: getErrorMessage(cause, 'Catalog search failed.') }))
    }
  }, [kind, provider])

  React.useEffect(() => {
    const search = query.trim()
    const timer = window.setTimeout(() => {
      if ((searchParams.get('q') ?? '') !== search) setParams({ q: search || undefined })
      if (search.length === 0 || search.length >= 3) void load(search)
      else setListing(current => ({ ...current, items: [], loading: false, cursor: undefined }))
    }, query ? 300 : 0)
    return () => { window.clearTimeout(timer); request.current?.abort() }
    // searchParams changes when q is written back; the query state already carries it.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load, query])

  React.useEffect(() => {
    const controller = new AbortController()
    void listProviderOptions(controller.signal).then(setProviders).catch(() => { /* The source selector stays on All sources. */ })
    return () => controller.abort()
  }, [])

  React.useEffect(() => {
    setDetail(null)
    if (!selectedId || !selectedProvider) return
    const controller = new AbortController()
    setDetailLoading(true)
    void getArtifact(selectedProvider, selectedId, controller.signal)
      .then(result => { if (!controller.signal.aborted) setDetail({ ...result.artifact, providerId: result.providerId, artifactId: result.artifactId }) })
      .catch(cause => { if (!controller.signal.aborted) toast.error(getErrorMessage(cause, 'Artifact details are unavailable.')) })
      .finally(() => { if (!controller.signal.aborted) setDetailLoading(false) })
    return () => controller.abort()
  }, [selectedId, selectedProvider])

  const addToLibrary = async (artifact: FederatedArtifact) => {
    if (USE_MOCK_DATA) { toast.success(`Preview: ${artifact.name ?? artifact.title ?? artifact.artifactId} would be added to Library`); return }
    if (importing) return
    setImporting(true)
    try {
      const [connections, library] = await Promise.all([
        controlPlaneAction<{ connections?: Array<{ id: string }> }>('artifacts', 'artifacts.list_connections'),
        controlPlaneAction<{ library_version?: number }>('artifacts', 'artifacts.list', { limit: 1 }),
      ])
      await controlPlaneAction('artifacts', 'artifacts.import', exactImportParams(artifact, connections.connections ?? [], library.library_version, `depot-import-${crypto.randomUUID()}`))
      toast.success('Exact Artifact imported into Labby')
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'The artifact could not be added to Library.'))
    } finally {
      setImporting(false)
    }
  }

  const copy = async (label: string, value?: string) => {
    if (!value) return
    try {
      await navigator.clipboard.writeText(value)
      setCopied(label)
      toast.success(`${label} copied`)
      window.setTimeout(() => setCopied(undefined), 1500)
    } catch {
      toast.error(`Could not copy ${label.toLowerCase()}.`)
    }
  }

  const exportArtifact = (artifact: FederatedArtifact) => {
    const label = artifact.name ?? artifact.title ?? artifact.kind ?? 'artifact'
    const url = URL.createObjectURL(new Blob([`${JSON.stringify(artifact, null, 2)}\n`], { type: 'application/json' }))
    const anchor = document.createElement('a')
    anchor.href = url
    anchor.download = `${label.toLowerCase().replace(/[^a-z0-9._-]+/g, '-')}.depot.json`
    anchor.click()
    URL.revokeObjectURL(url)
    toast.success('Artifact metadata exported')
  }

  const chips = DISCOVER_CHIPS.some(chip => chip.id === kind) ? DISCOVER_CHIPS : [...DISCOVER_CHIPS, { id: kind, label: kind }]
  const providerName = (id: string) => providers.find(item => item.id === id)?.name.replace(/\bDepot\b/g, 'Labby') ?? id
  const incomplete = Boolean(listing.error) || (listing.coverage !== undefined && !['complete', 'empty'].includes(listing.coverage))
  const coverage = depotCoveragePulse(listing.coverage, listing.error)
  const shortQuery = query.trim().length > 0 && query.trim().length < 3

  return (
    <>
      <AppHeader icon={<Compass className="size-3.5" />} breadcrumbs={[{ label: 'Discover' }]} />
      <div className="orbit-page" data-catalog-page="discover">
        <OrbitPageHead
          eyebrow="Catalog"
          title="Discover"
          sub="Search Labby’s catalog plus the registries, marketplaces and providers configured as discovery sources."
          badge={{ tone: coverage.color.includes('error') ? 'error' : coverage.color.includes('warn') ? 'warn' : 'success', label: coverage.label.replace(/_/g, ' '), pulse: listing.loading }}
        />
        {incomplete && !listing.loading ? <OrbitBanner title="Search coverage incomplete." action={<OrbitButton icon={<RefreshCw />} onClick={() => void load(query.trim())}>Retry search</OrbitButton>}>{discoveryFailureMessage(listing.error, listing.failures)}</OrbitBanner> : null}
        <OrbitToolbar search={query} onSearch={setQuery} placeholder="Search every catalog" chips={chips} active={kind} onChip={id => setParams({ kind: id, artifact: undefined, artifactProvider: undefined })}>
          <span className="orbit-muted whitespace-nowrap text-xs tabular-nums">{listing.loading ? 'Searching…' : listing.total === undefined ? `${listing.items.length} shown` : `${listing.items.length} of ${listing.exact ? '' : '≥ '}${listing.total.toLocaleString()}`}</span>
          <Select value={provider} onValueChange={value => setParams({ provider: value, artifact: undefined, artifactProvider: undefined })}>
            <SelectTrigger aria-label="Catalog source" className="h-9 w-44"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="all">All sources</SelectItem>
              {providers.map(item => <SelectItem key={item.id} value={item.id} disabled={!item.enabled}>{providerName(item.id)}</SelectItem>)}
            </SelectContent>
          </Select>
        </OrbitToolbar>
        {shortQuery ? <CatalogEmpty>Enter at least 3 characters to search.</CatalogEmpty>
          : listing.items.length === 0 ? <CatalogEmpty>{listing.loading ? <><Loader2 className="mr-2 inline size-4 animate-spin" />Searching the catalog…</> : incomplete ? 'Search results are not complete yet. Retry once every source is available.' : 'Nothing matches. Clear the filter to see everything.'}</CatalogEmpty>
          : <CatalogTiles>{listing.items.map(artifact => {
            const key = artifactKey(artifact.providerId, artifact.artifactId)
            const Icon = discoverKindPresentation(artifact.kind ?? '').icon
            const tone = discoverTone(artifact.kind)
            return <CatalogTile
              key={key}
              artifactKey={key}
              icon={<Icon />}
              tone={tone}
              title={artifact.title ?? artifact.name ?? artifact.artifactId}
              badge={{ tone, label: artifact.kind ?? 'artifact' }}
              description={artifact.description}
              foot={[discoverFoot(artifact), providerName(artifact.providerId)]}
              pressed={selectedId === artifact.artifactId && selectedProvider === artifact.providerId}
              onClick={() => setParams({ artifactProvider: artifact.providerId, artifact: artifact.artifactId })}
            />
          })}</CatalogTiles>}
        {listing.cursor && !shortQuery ? <div className="text-center"><OrbitButton disabled={listing.loading} onClick={() => void load(query.trim(), listing.cursor)}>{listing.loading ? 'Loading more artifacts…' : 'Load more'}</OrbitButton></div> : null}
      </div>
      <DiscoverArtifactInspection
        artifact={detail}
        previewMode={USE_MOCK_DATA}
        fixtureContent={USE_MOCK_DATA}
        inLibrary={false}
        importing={importing}
        onImport={addToLibrary}
        loading={detailLoading}
        open={Boolean(selectedId && selectedProvider)}
        focusKey={selectedId && selectedProvider ? artifactKey(selectedProvider, selectedId) : undefined}
        copied={copied}
        onOpenChange={open => { if (!open) setParams({ artifact: undefined, artifactProvider: undefined }) }}
        onCopy={(label, value) => void copy(label, value)}
        onExport={exportArtifact}
      />
    </>
  )
}
