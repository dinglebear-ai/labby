'use client'

import * as React from 'react'
import useSWR from 'swr'
import { Search } from 'lucide-react'

import { useOptionalConsoleShell } from '@/components/console/console-shell-context'
import { listArtifacts, listProviderOptions, type FederatedArtifact } from '@/lib/api/depot-client'
import { GalaxyInspector } from './map-inspector'
import { useMapSize } from './use-map-size'

type ClusterId = 'skills' | 'mcp' | 'loadouts' | 'snippets' | 'other'

/** The prototype's four constellations, plus one for kinds it did not draw. */
export const CLUSTERS: ReadonlyArray<{ id: ClusterId; label: string; color: string; x: number; y: number; r: number }> = [
  { id: 'skills', label: 'Skills', color: 'var(--aurora-accent-pink)', x: 0.34, y: 0.47, r: 0.13 },
  { id: 'mcp', label: 'MCP servers', color: '#ff9645', x: 0.57, y: 0.37, r: 0.15 },
  { id: 'loadouts', label: 'Loadouts + bundles', color: 'var(--aurora-success)', x: 0.4, y: 0.73, r: 0.1 },
  { id: 'snippets', label: 'Snippets', color: 'var(--aurora-accent-primary)', x: 0.63, y: 0.71, r: 0.11 },
  { id: 'other', label: 'Agents + plugins', color: 'var(--aurora-protocol)', x: 0.2, y: 0.74, r: 0.08 },
]

export function clusterOf(kind: string | undefined): ClusterId {
  if (kind === 'skill') return 'skills'
  if (kind === 'mcp' || kind === 'mcp-server') return 'mcp'
  if (kind === 'loadout' || kind === 'bundle') return 'loadouts'
  if (kind === 'snippet') return 'snippets'
  return 'other'
}

/** Deterministic 0..1 values from an id, so stars keep their places between polls. */
function hash(text: string, salt: number): number {
  let value = 2166136261 ^ salt
  for (let index = 0; index < text.length; index += 1) value = Math.imul(value ^ text.charCodeAt(index), 16777619)
  return ((value >>> 0) % 10000) / 10000
}

export function starPosition(id: string, cluster: (typeof CLUSTERS)[number], width: number, height: number) {
  const angle = hash(id, 1) * Math.PI * 2
  const distance = Math.sqrt(hash(id, 2)) * cluster.r * Math.min(width, height * 1.4)
  return { x: cluster.x * width + Math.cos(angle) * distance, y: cluster.y * height + Math.sin(angle) * distance * 0.8 }
}

function artifactName(artifact: FederatedArtifact): string {
  return artifact.name ?? artifact.descriptor?.name ?? artifact.title ?? artifact.artifactId
}

const KIND_LABEL: Record<string, string> = { skill: 'Skill', mcp: 'MCP server', loadout: 'Loadout', bundle: 'Bundle', snippet: 'Snippet' }

function artifactMeta(artifact: FederatedArtifact, providers: ReadonlyMap<string, string>): string {
  const parts = [KIND_LABEL[artifact.kind ?? ''] ?? artifact.kind ?? 'Artifact', providers.get(artifact.providerId) ?? artifact.providerId]
  if (artifact.metrics?.stars) parts.push(`★ ${artifact.metrics.stars}`)
  if (artifact.metrics?.installs) parts.push(`${artifact.metrics.installs.toLocaleString()} installs`)
  return parts.join(' · ')
}

/**
 * Catalog's map page: every artifact in reach as a star, grouped into
 * constellations by kind, with a live search that lights its matches.
 */
export function DiscoverGalaxy() {
  const shell = useOptionalConsoleShell()
  const [ref, size] = useMapSize()
  const [query, setQuery] = React.useState('')
  const [debounced, setDebounced] = React.useState('')
  React.useEffect(() => {
    const timer = window.setTimeout(() => setDebounced(query.trim()), 250)
    return () => window.clearTimeout(timer)
  }, [query])

  const sky = useSWR(['galaxy-sky'] as const, () => listArtifacts({ limit: 200 }), { refreshInterval: 120_000, shouldRetryOnError: false })
  const search = useSWR(debounced ? (['galaxy-search', debounced] as const) : null, () => listArtifacts({ query: debounced, limit: 6 }), { shouldRetryOnError: false })
  const providers = useSWR(['galaxy-providers'] as const, () => listProviderOptions(), { shouldRetryOnError: false })
  const providerNames = React.useMemo(() => new Map((providers.data ?? []).map((provider) => [provider.id, provider.name])), [providers.data])

  const items = sky.data?.items ?? []
  const total = sky.data?.knownTotal ?? items.length
  const hits = search.data?.items ?? []
  const hitKeys = new Set(hits.map((hit) => `${hit.providerId}:${hit.artifactId}`))
  const clusters = CLUSTERS.filter((cluster) => cluster.id !== 'other' || items.some((item) => clusterOf(item.kind) === 'other'))
  const [picked, setPicked] = React.useState<string | null>(null)
  /** Picking a star or result opens its inspector over the galaxy, as in the prototype. */
  const open = (artifact: FederatedArtifact) => {
    const key = `${artifact.providerId}:${artifact.artifactId}`
    const close = () => { setPicked(null); shell?.setInspector(null) }
    setPicked(key)
    shell?.setInspector(<GalaxyInspector key={key} artifact={artifact} providerName={providerNames.get(artifact.providerId) ?? artifact.providerId} onClose={close} />)
  }

  return (
    <div ref={ref} className="orbit-map" data-orbit-map="galaxy">
      {clusters.map((cluster) => {
        const radius = cluster.r * Math.min(size.width, size.height * 1.4)
        return (
          <div key={cluster.id} className="orbit-cluster" style={{ left: cluster.x * size.width, top: cluster.y * size.height, width: radius * 2.2, height: radius * 1.9, color: cluster.color }}>
            <span className="orbit-cluster-label">{cluster.label}</span>
          </div>
        )
      })}
      <svg className="orbit-map-svg" width={size.width} height={size.height} aria-hidden="true">
        {items.map((artifact) => {
          const cluster = CLUSTERS.find((candidate) => candidate.id === clusterOf(artifact.kind))!
          const point = starPosition(artifact.artifactId, cluster, size.width, size.height)
          const lit = hitKeys.has(`${artifact.providerId}:${artifact.artifactId}`)
          const key = `${artifact.providerId}:${artifact.artifactId}`
          return <circle key={key} cx={point.x} cy={point.y} r={picked === key ? 5.5 : lit ? 4 : 1.4 + hash(artifact.artifactId, 3) * 1.8} style={{ fill: picked === key ? 'var(--aurora-accent-pink)' : cluster.color, opacity: debounced && !lit && picked !== key ? 0.35 : 0.85 }} />
        })}
      </svg>
      {items.filter((artifact) => hitKeys.has(`${artifact.providerId}:${artifact.artifactId}`)).map((artifact) => {
        const cluster = CLUSTERS.find((candidate) => candidate.id === clusterOf(artifact.kind))!
        const point = starPosition(artifact.artifactId, cluster, size.width, size.height)
        return (
          <button key={`label:${artifact.providerId}:${artifact.artifactId}`} type="button" className="orbit-node sans" data-galaxy-star style={{ left: point.x, top: point.y, borderColor: cluster.color }} onClick={() => open(artifact)}>
            <span className="orbit-dot" style={{ background: cluster.color }} aria-hidden="true" />
            {artifactName(artifact)}
          </button>
        )
      })}

      <section className="orbit-glass orbit-galaxy-search" aria-label="Search the catalog">
        <label className="orbit-galaxy-input">
          <Search size={18} strokeWidth={1.8} aria-hidden="true" />
          <input value={query} onChange={(event) => setQuery(event.target.value)} placeholder="Search the catalog" aria-label="Search the catalog" />
          {debounced ? <small>{hits.length} of {(search.data?.knownTotal ?? total).toLocaleString()}</small> : null}
        </label>
        {debounced ? (
          <div className="orbit-galaxy-results">
            {hits.map((artifact) => (
              <button key={`${artifact.providerId}:${artifact.artifactId}`} type="button" className="orbit-galaxy-result" onClick={() => open(artifact)}>
                <span className="orbit-dot" style={{ background: CLUSTERS.find((cluster) => cluster.id === clusterOf(artifact.kind))!.color }} aria-hidden="true" />
                <span className="orbit-galaxy-result-text">
                  <b className="orbit-mono">{artifactName(artifact)}</b>
                  <small>{artifactMeta(artifact, providerNames)}</small>
                </span>
                <span className="orbit-galaxy-result-action">{artifact.upstreamBehind ? 'Update' : 'Open'}</span>
              </button>
            ))}
            {search.data && hits.length === 0 ? <p className="orbit-muted" style={{ margin: '8px 4px' }}>Nothing matches “{debounced}”.</p> : null}
          </div>
        ) : null}
        <p className="orbit-galaxy-sources">
          {providers.data?.length ? `Searching ${providers.data.filter((provider) => provider.enabled).map((provider) => provider.name).join(', ')}` : 'Searching every enabled catalog source'}
        </p>
      </section>

      <div className="orbit-hero" aria-live="polite">
        <span className="orbit-hero-num">{total.toLocaleString()}</span>
        <span className="orbit-hero-meta">artifacts in reach · {(providers.data ?? []).filter((provider) => provider.enabled).length} sources</span>
      </div>
    </div>
  )
}
