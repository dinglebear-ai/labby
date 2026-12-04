'use client'

import { FormEvent, useEffect, useRef, useState } from 'react'
import { RefreshCw, Search, Wrench } from 'lucide-react'
import { useCollectionView } from '@/hooks/use-collection-view'
import { AppHeader } from '@/components/app-header'
import { CollectionViewToggle } from '@/components/console/collection-view-toggle'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCard, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { subscribeToBrowserSession } from '@/lib/auth/session-store'
import { describeCodeModeTool, searchCodeModeTools, type ToolDescription, type ToolSearchHit } from '@/lib/api/tool-browser-client'
import { GatewayApiError } from '@/lib/api/gateway-client-core'
import { useGatewayCodeModeConfig } from '@/lib/hooks/use-gateways'

type SafetyChip = 'all' | 'read-only' | 'destructive'

type BrowserError = { message: string; status?: number; requestId?: string; retry?: () => void }

function isAbortError(error: unknown) {
  return error instanceof DOMException && error.name === 'AbortError'
}

export function toolBrowserError(error: unknown, fallback: string): BrowserError {
  if (error instanceof GatewayApiError) {
    if (error.status === 401) return { message: 'Sign in to search tools.', status: 401, requestId: error.requestId }
    if (error.status === 403) return { message: 'Administrator access is required.', status: 403, requestId: error.requestId }
    if (error.status >= 500) return { message: 'Tools are temporarily unavailable.', status: error.status, requestId: error.requestId }
    return { message: error.message, status: error.status, requestId: error.requestId }
  }
  return { message: error instanceof Error ? error.message : fallback }
}

export interface ResultsSummaryState {
  total: number
  shown: number
  hasError: boolean
  /** The query that produced the current results, or `null` before any search. */
  executedQuery: string | null
  loading: boolean
  /** `codeModeConfig?.enabled` — `undefined` when unknown. */
  codeModeEnabled: boolean | undefined
  codeModeConfigMissing: boolean
  codeModeConfigFailed: boolean
}

/**
 * Pick the one-line label under the search box.
 *
 * Exported and pure because this is the whole point of the fix: a completed
 * "Browse all" that finds nothing used to render the same placeholder as
 * before any search ran, so nothing told the operator the request had
 * happened — which is exactly what a disabled Code Mode looks like, since the
 * search endpoint reports 0 tools rather than why. The rules are subtle enough
 * to deserve direct tests, and they cannot be driven through the component:
 * the unit-test DOM does not implement React's synthetic change events, so a
 * simulated keystroke silently does nothing and any test written that way
 * passes against the bug as readily as against the fix.
 */
export function resultsSummary(state: ResultsSummaryState): string {
  // Keep the count when a *detail* fetch fails: `loadDetail` sets `error`
  // without touching results, and blanking the label while result cards are
  // still on screen just looks broken.
  if (state.total > 0) {
    return `${state.total} matches${state.shown < state.total ? ` · showing ${state.shown}` : ''}`
  }
  if (state.hasError) return ''
  if (state.executedQuery === null || state.loading) {
    return 'Search, or browse the live catalog without a query'
  }
  // Branch on the query that produced these results, not the live input —
  // otherwise clearing the box after a failed search silently upgrades
  // "no matches for zzz" into a claim about every connected server.
  if (state.executedQuery.trim()) return 'No matching tools'
  if (state.codeModeEnabled === false) {
    return 'Code Mode is disabled, so this catalog is empty. Enable it from Gateway.'
  }
  // Check the failure before the missing check, not inside it. SWR serves the
  // last-good `data` when a revalidation fails, so a stale-but-present config
  // with a live fetch error would otherwise fall through to the confident
  // gateway-wide claim below while we are in fact flying blind.
  if (state.codeModeConfigFailed) {
    return 'No tools returned, and the Code Mode setting could not be read to explain why.'
  }
  if (state.codeModeConfigMissing || state.codeModeEnabled === undefined) {
    // Still loading, or loaded without a usable `enabled` flag. Either way we
    // cannot say whether Code Mode is the reason, so do not assert that it is
    // not.
    return 'No tools returned.'
  }
  return 'No tools exposed by any connected server.'
}

export function CapabilitiesPage({ initialQuery = '' }: { initialQuery?: string } = {}) {
  const [query, setQuery] = useState(initialQuery)
  const [results, setResults] = useState<ToolSearchHit[]>([])
  const [total, setTotal] = useState(0)
  const [detail, setDetail] = useState<ToolDescription | null>(null)
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<BrowserError | null>(null)
  // The query that produced `results`/`total`, NOT the live input value.
  // `query` changes on every keystroke while results only change on submit,
  // so branching the summary on `query` let a cleared input turn a stale
  // zero-result search into a confident claim about the whole gateway.
  const [executedQuery, setExecutedQuery] = useState<string | null>(null)
  const [view, setView] = useCollectionView('labby.tools.layout')
  const [chip, setChip] = useState<SafetyChip>('all')
  const activeRequest = useRef<AbortController | null>(null)
  const { data: codeModeConfig, error: codeModeConfigError } = useGatewayCodeModeConfig()


  useEffect(() => {
    const clearForSessionChange = () => {
      activeRequest.current?.abort()
      activeRequest.current = null
      setResults([]); setTotal(0); setDetail(null); setSelectedId(null); setError(null); setLoading(false); setExecutedQuery(null)
    }
    const unsubscribe = subscribeToBrowserSession(clearForSessionChange)
    return () => { unsubscribe(); activeRequest.current?.abort() }
  }, [])

  // The prototype lists every capability on arrival, so browse the live
  // catalog on mount; later searches run on submit. A remount (or React's
  // development double-run) aborts the earlier request through runSearch.
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(() => { void runSearch(initialQuery) }, [])

  async function runSearch(value: string) {
    activeRequest.current?.abort(); const controller = new AbortController(); activeRequest.current = controller
    setDetail(null); setSelectedId(null); setError(null); setResults([]); setTotal(0)
    setLoading(true)
    try {
      const response = await searchCodeModeTools(value, controller.signal)
      if (activeRequest.current !== controller) return
      setResults(response.results); setTotal(response.total); setExecutedQuery(value)
    } catch (cause) {
      if (activeRequest.current === controller && !isAbortError(cause)) {
        setError({ ...toolBrowserError(cause, 'Tools unavailable'), retry: () => void runSearch(value) })
      }
    } finally { if (activeRequest.current === controller) setLoading(false) }
  }

  async function selectTool(hit: ToolSearchHit) {
    setSelectedId(hit.id)
    await loadDetail(hit.id)
  }

  async function loadDetail(target: string) {
    activeRequest.current?.abort(); const controller = new AbortController(); activeRequest.current = controller
    setDetail(null); setError(null); setLoading(true)
    try {
      const response = await describeCodeModeTool(target, controller.signal)
      if (activeRequest.current === controller) setDetail(response)
    }
    catch (cause) {
      if (activeRequest.current === controller && !isAbortError(cause)) {
        setError({ ...toolBrowserError(cause, 'Tool not found'), retry: () => void loadDetail(target) })
      }
    }
    finally { if (activeRequest.current === controller) setLoading(false) }
  }

  const summary = resultsSummary({
    total,
    shown: results.length,
    hasError: error !== null,
    executedQuery,
    loading,
    codeModeEnabled: codeModeConfig?.enabled,
    codeModeConfigMissing: codeModeConfig === undefined,
    codeModeConfigFailed: Boolean(codeModeConfigError),
  })

  const readOnlyCount = results.filter((hit) => hit.safety?.read_only).length
  const destructiveCount = results.filter((hit) => hit.safety?.destructive).length

  const serverCount = new Set(results.map((hit) => hit.namespace)).size
  const visible = results.filter((hit) => chip === 'all' || (chip === 'read-only' ? hit.safety?.read_only : hit.safety?.destructive))
  const columns: OrbitColumn<ToolSearchHit>[] = [
    { id: 'name', label: 'Name', width: '2fr', render: (hit) => (
      <span className="orbit-cell-name">
        <span className="orbit-icon-box orbit-tone-protocol" aria-hidden="true"><Wrench /></span>
        <span className="gw-tool-cell">
          <button type="button" className="gw-tool-name" aria-pressed={selectedId === hit.id} onClick={() => void selectTool(hit)} title={hit.path}>{hit.path}</button>
          <p title={hit.description}>{hit.description || 'No description provided.'}</p>
        </span>
      </span>
    ) },
    { id: 'server', label: 'Server', width: '1fr', render: (hit) => <span className="orbit-muted" title={hit.namespace}>{hit.namespace}</span> },
    { id: 'tags', label: 'Tags', width: '1fr', render: (hit) => hit.tags.length ? <span className="orbit-muted" title={hit.tags.map((tag) => '#' + tag).join(' ')}>{hit.tags.slice(0, 3).map((tag) => '#' + tag).join(' ')}</span> : <span className="orbit-muted">—</span> },
    { id: 'safety', label: 'Safety', width: '1fr', render: (hit) => <Safety safety={hit.safety} /> },
    { id: 'signature', label: 'Signature', width: '1.4fr', render: (hit) => <span className="orbit-mono orbit-muted" title={hit.signature}>{hit.signature}</span> },
  ]

  return <>
    <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Capabilities' }]} />
    <div className="orbit-page" data-orbit-gateway data-tools-page>
      <OrbitPageHead
        eyebrow="Gateway"
        title="Capabilities"
        sub="Every tool your servers expose to Code Mode callers, with its safety hints and signature."
        badge={executedQuery !== null && !error ? { tone: 'success', label: 'Catalog live' } : undefined}
        actions={<OrbitButton icon={<RefreshCw className={loading ? 'animate-spin' : undefined} />} aria-label="Refresh tools" title="Refresh tools" disabled={loading} onClick={() => void runSearch(executedQuery ?? query)}>Refresh</OrbitButton>}
      />
      <form onSubmit={(event: FormEvent) => { event.preventDefault(); void runSearch(query) }}>
        <OrbitToolbar
          search={query}
          onSearch={setQuery}
          placeholder="Filter capabilities"
          chips={[
            { id: 'all', label: 'All', count: results.length },
            { id: 'read-only', label: 'Read only', count: readOnlyCount },
            { id: 'destructive', label: 'Destructive', count: destructiveCount },
          ]}
          active={chip}
          onChip={(id) => setChip(id as SafetyChip)}
        >
          <OrbitButton type="submit" icon={<Search />} aria-label={query.trim() ? 'Search tools' : 'Browse all tools'} title={query.trim() ? 'Search tools' : 'Browse all tools'} disabled={loading}>{query.trim() ? 'Search' : 'Browse all'}</OrbitButton>
          <CollectionViewToggle value={view} onChange={setView} ariaLabel="Tool view" />
        </OrbitToolbar>
      </form>
      <p className="gw-meta" role="status">{summary}{results.length > 0 ? ` · ${serverCount} server${serverCount === 1 ? '' : 's'}` : ''}</p>
      {error ? <OrbitBanner title={error.message} action={error.status !== 401 && error.status !== 403 && error.retry ? <OrbitButton onClick={error.retry}>Retry</OrbitButton> : undefined}>{error.requestId ? 'Request ID: ' + error.requestId : undefined}</OrbitBanner> : null}
      {results.length === 0 && !loading && !error ? <OrbitCard><p className="orbit-empty">Search or browse the connected tool catalog.</p></OrbitCard> : null}
      {results.length > 0 && view === 'table' ? (
        <OrbitTable
          columns={columns}
          rows={visible}
          rowKey={(hit) => hit.id}
          rowLabel={(hit) => hit.path}
          onOpen={(hit) => void selectTool(hit)}
          minWidth={900}
        />
      ) : null}
      {results.length > 0 && view !== 'table' ? <div className={view === 'cards' ? 'gw-tiles' : 'orbit-card'}>{visible.map((hit) => <button key={hit.id} type="button" aria-pressed={selectedId === hit.id} onClick={() => void selectTool(hit)} className={view === 'cards' ? 'gw-tile text-left' : 'block w-full border-b border-aurora-border-default px-5 py-3 text-left transition last:border-b-0 hover:bg-aurora-hover-bg aria-pressed:bg-aurora-selected-bg'}><span className="flex items-center justify-between gap-2"><code className="truncate text-[12.5px] font-semibold text-aurora-accent-strong">{hit.path}</code><Safety safety={hit.safety} /></span><p className="line-clamp-2 text-xs leading-5">{hit.description || 'No description provided.'}</p><span className="gw-meta truncate">{hit.namespace}{hit.tags.length ? ' · #' + hit.tags.join(' #') : ''}</span></button>)}</div> : null}
      {detail ? <section aria-label="Tool details" className="orbit-card px-5 py-4"><div className="flex flex-wrap items-start justify-between gap-3"><div className="min-w-0"><code className="break-all text-sm font-bold text-aurora-accent-strong">{detail.path}</code><p className="mt-1.5 max-w-3xl text-[12.5px] leading-[1.55] text-aurora-text-primary">{detail.description}</p></div><Safety safety={detail.safety} /></div><div className="mt-3 grid gap-3 lg:grid-cols-[minmax(220px,.55fr)_minmax(0,1.45fr)]"><dl className="grid content-start gap-2 text-[11px]"><div><dt className="gw-eyebrow">ID</dt><dd className="mt-1 break-all font-mono text-aurora-text-primary">{detail.id}</dd></div><div><dt className="gw-eyebrow">Helper</dt><dd className="mt-1 break-all font-mono text-aurora-text-primary">{detail.helper}</dd></div></dl><div><h2 className="gw-eyebrow">Parameters · TypeScript</h2>{detail.typescript ? <pre className="aurora-scrollbar mt-2 max-h-[300px] overflow-auto rounded-[10px] border border-aurora-border-default bg-aurora-page-bg px-3.5 py-3 text-[11.5px] leading-[1.6] text-aurora-text-primary"><code>{detail.typescript}</code></pre> : <p className="mt-2 text-sm text-aurora-text-muted">Parameters unavailable{detail.typescript_omitted === 'size_limit' ? ' because the declaration exceeds the response limit.' : '.'}</p>}</div></div></section> : null}
    </div>
  </>
}

function Safety({ safety }: { safety?: { read_only?: boolean; destructive?: boolean } }) {
  if (!safety) return <OrbitBadge tone="neutral">Unknown</OrbitBadge>
  if (safety.destructive) return <OrbitBadge tone="error">Destructive</OrbitBadge>
  if (safety.read_only) return <OrbitBadge tone="success">Read only</OrbitBadge>
  return <OrbitBadge tone="neutral">Unspecified</OrbitBadge>
}
