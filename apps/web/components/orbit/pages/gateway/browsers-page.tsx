'use client'

import * as React from 'react'
import { toast } from 'sonner'
import { Check, Globe2, Loader2, MonitorSmartphone, RefreshCw, Unplug } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCard, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { Switch } from '@/components/ui/switch'
import { browserApi } from '@/lib/api/browser-client'
import { formatUiDateTime, formatUiRelativeTime } from '@/lib/format-ui-time'
import type { BrowserIdentity, BrowserPairing, BrowserSession } from '@/lib/types/browser'
import { cn } from '@/lib/utils'

type BrowserData = {
  browsers: BrowserIdentity[]
  pairings: BrowserPairing[]
  sessions: BrowserSession[]
  sessionNextCursor: string | null
}

const POLL_INTERVAL_MS = 5_000
const PAIRING_FINGERPRINT_LENGTH = 12

function normalizePairingFingerprint(value: string): string {
  return value.toUpperCase().replace(/[^0-9A-F]/g, '').slice(0, PAIRING_FINGERPRINT_LENGTH)
}

function validPairingFingerprint(value: string): boolean {
  return new RegExp(`^[0-9A-F]{${PAIRING_FINGERPRINT_LENGTH}}$`).test(value)
}

function browserName(browsers: BrowserIdentity[], id: string): string {
  return browsers.find((browser) => browser.id === id)?.display_name ?? 'Unknown browser'
}

function pageLabel(session: BrowserSession): string {
  return session.page_title.trim() || `${session.origin}${session.sanitized_path}`
}

type BrowserChip = 'all' | 'paired' | 'pending'
/** One table row: a paired identity, or a pairing request still waiting for its fingerprint. */
type BrowserRow = { kind: 'browser'; browser: BrowserIdentity } | { kind: 'pairing'; pairing: BrowserPairing }

function rowName(row: BrowserRow): string {
  return row.kind === 'browser' ? row.browser.display_name : row.pairing.display_name
}

function rowExtension(row: BrowserRow): string {
  return row.kind === 'browser' ? row.browser.extension_id : row.pairing.extension_id
}

export function BrowsersPage() {
  const [data, setData] = React.useState<BrowserData>({ browsers: [], pairings: [], sessions: [], sessionNextCursor: null })
  const [sessionCursors, setSessionCursors] = React.useState<Array<string | undefined>>([undefined])
  const sessionCursor = sessionCursors.at(-1)
  const [loading, setLoading] = React.useState(true)
  const [refreshing, setRefreshing] = React.useState(false)
  const [error, setError] = React.useState<string>()
  const [warnings, setWarnings] = React.useState<string[]>([])
  const [availability, setAvailability] = React.useState({ browsers: false, pairings: false, sessions: false })
  const [busyKey, setBusyKey] = React.useState<string>()
  const [pairingFingerprints, setPairingFingerprints] = React.useState<Record<string, string>>({})
  const [pairHelp, setPairHelp] = React.useState(false)
  const [revokeTarget, setRevokeTarget] = React.useState<BrowserIdentity>()
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<BrowserChip>('all')
  const loadGeneration = React.useRef(0)
  const mutationPending = React.useRef(false)

  const load = React.useCallback(async (signal?: AbortSignal, announce = false) => {
    const generation = ++loadGeneration.current
    if (announce) setRefreshing(true)
    try {
      const [browserResult, pairingResult, sessionResult] = await Promise.allSettled([
        browserApi.list(signal), browserApi.pairings(signal), browserApi.sessions(signal, sessionCursor),
      ])
      if (signal?.aborted || generation !== loadGeneration.current) return false

      const issue = (label: string, result: PromiseSettledResult<unknown>) =>
        result.status === 'rejected'
          ? `${label}: ${result.reason instanceof Error ? result.reason.message : 'request failed'}`
          : undefined
      const nextWarnings = [
        issue('paired browsers unavailable', browserResult),
        issue('pairing requests unavailable', pairingResult),
        issue('browser sessions unavailable', sessionResult),
        ...(sessionResult.status === 'fulfilled' ? sessionResult.value.detail_warnings : []),
      ].filter((message): message is string => Boolean(message))
      const allFailed = [browserResult, pairingResult, sessionResult].every(result => result.status === 'rejected')

      setData((current) => ({
        browsers: browserResult.status === 'fulfilled' ? browserResult.value : current.browsers,
        pairings: pairingResult.status === 'fulfilled' ? pairingResult.value : current.pairings,
        sessions: sessionResult.status === 'fulfilled' ? sessionResult.value.sessions : current.sessions,
        sessionNextCursor: sessionResult.status === 'fulfilled' ? sessionResult.value.next_cursor : current.sessionNextCursor,
      }))
      setAvailability((current) => ({
        browsers: browserResult.status === 'fulfilled' || current.browsers,
        pairings: pairingResult.status === 'fulfilled' || current.pairings,
        sessions: sessionResult.status === 'fulfilled' || current.sessions,
      }))
      setWarnings(allFailed ? [] : nextWarnings)
      setError(allFailed ? `Browser bridge state could not be loaded. ${nextWarnings.join('; ')}` : undefined)
      return !allFailed
    } finally {
      if (!signal?.aborted && generation === loadGeneration.current) {
        setLoading(false)
        setRefreshing(false)
      }
    }
  }, [sessionCursor])

  React.useEffect(() => {
    const controller = new AbortController()
    let timer: number | undefined
    const poll = async () => {
      await load(controller.signal)
      if (!controller.signal.aborted) timer = window.setTimeout(() => void poll(), POLL_INTERVAL_MS)
    }
    void poll()
    return () => { controller.abort(); if (timer) window.clearTimeout(timer) }
  }, [load])

  async function mutate(key: string, operation: () => Promise<unknown>, success: string) {
    if (mutationPending.current) return false
    mutationPending.current = true
    setBusyKey(key)
    try {
      await operation()
      toast.success(success)
      const refreshed = await load()
      if (!refreshed) toast.warning('The operation succeeded, but refreshed browser state could not be loaded.')
      return true
    } catch (cause) {
      toast.error(cause instanceof Error ? cause.message : 'The browser operation failed.')
      return false
    } finally {
      setBusyKey(undefined)
      mutationPending.current = false
    }
  }

  function showPreviousSessionPage() {
    if (sessionCursors.length <= 1) return
    setLoading(true)
    setSessionCursors((current) => current.slice(0, -1))
  }

  function showNextSessionPage() {
    if (!data.sessionNextCursor) return
    setLoading(true)
    const cursor = data.sessionNextCursor
    setSessionCursors((current) => [...current, cursor])
  }

  const activeSessions = data.sessions.filter((session) => session.status === 'active')
  const connected = data.browsers.filter((browser) => browser.connected && !browser.revoked_at)
  const enabled = activeSessions.filter((session) => session.enabled)
  const pagesByBrowser = new Map<string, number>()
  for (const session of activeSessions) pagesByBrowser.set(session.browser_id, (pagesByBrowser.get(session.browser_id) ?? 0) + 1)
  const needle = filter.trim().toLowerCase()
  const rows: BrowserRow[] = [
    ...(availability.pairings ? data.pairings.map((pairing): BrowserRow => ({ kind: 'pairing', pairing })) : []),
    ...(availability.browsers ? data.browsers.map((browser): BrowserRow => ({ kind: 'browser', browser })) : []),
  ]
  const visibleRows = rows.filter((row) => (chip === 'all' || (chip === 'pending') === (row.kind === 'pairing'))
    && (!needle || [rowName(row), rowExtension(row)].some((value) => value.toLowerCase().includes(needle))))
  const pairedCount = data.browsers.filter((browser) => !browser.revoked_at).length

  const columns: OrbitColumn<BrowserRow>[] = [
    { id: 'browser', label: 'Browser', width: '1.2fr', render: (row) => <OrbitCellName icon={<Globe2 />} tone={row.kind === 'pairing' ? 'warn' : 'accent'}>{rowName(row)}</OrbitCellName> },
    { id: 'extension', label: 'Extension', width: '1fr', render: (row) => <span className="orbit-mono orbit-muted" title={rowExtension(row)}>{rowExtension(row)}</span> },
    { id: 'status', label: 'Status', width: '.9fr', render: (row) => {
      if (row.kind === 'pairing') return <OrbitBadge tone="warn" pulse>Pending</OrbitBadge>
      const { browser } = row
      return <span data-browser-connection-dot><OrbitBadge tone={browser.revoked_at ? 'error' : browser.connected ? 'success' : 'warn'}>{browser.revoked_at ? 'Revoked' : browser.connected ? 'Connected' : 'Offline'}</OrbitBadge></span>
    } },
    { id: 'pages', label: 'Pages', width: '.5fr', render: (row) => row.kind === 'browser' && availability.sessions ? pagesByBrowser.get(row.browser.id) ?? 0 : <span className="orbit-muted">—</span> },
    { id: 'seen', label: 'Last seen', width: '.8fr', render: (row) => <span className="orbit-muted">{row.kind === 'pairing' ? `Expires ${formatUiRelativeTime(row.pairing.expires_at * 1000)}` : row.browser.last_seen_at ? formatUiRelativeTime(row.browser.last_seen_at * 1000) : 'Never'}</span> },
    { id: 'pairing', label: 'Fingerprint', width: '1.3fr', render: (row) => {
      if (row.kind === 'browser') return <span className="orbit-muted" title={formatUiDateTime(row.browser.paired_at * 1000)}>Paired {formatUiDateTime(row.browser.paired_at * 1000)}</span>
      const { pairing } = row
      const fingerprint = pairingFingerprints[pairing.id] ?? ''
      return (
        <span className="gw-inline-form">
          <input
            aria-label={`Pairing fingerprint for ${pairing.display_name}`}
            autoComplete="off"
            inputMode="text"
            maxLength={PAIRING_FINGERPRINT_LENGTH}
            placeholder="A1B2C3D4E5F6"
            spellCheck={false}
            value={fingerprint}
            onChange={(event) => setPairingFingerprints((current) => ({ ...current, [pairing.id]: normalizePairingFingerprint(event.target.value) }))}
          />
          <OrbitButton tone="primary" icon={busyKey === `pair:${pairing.id}` ? <Loader2 className="animate-spin" /> : <Check />} disabled={Boolean(busyKey) || !validPairingFingerprint(fingerprint)} onClick={() => void mutate(`pair:${pairing.id}`, () => browserApi.approvePairing(pairing.id, fingerprint), `${pairing.display_name} paired`)}>Approve</OrbitButton>
        </span>
      )
    } },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Control Plane' }, { label: 'Browsers' }]} />
      <div className="orbit-page" data-orbit-gateway data-browsers-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Browsers"
          sub="Paired WebMCP browser bridges. Approve pairing with the fingerprint shown in the extension."
          badge={{ tone: availability.browsers && connected.length > 0 ? 'success' : 'warn', label: availability.browsers ? `${connected.length} connected` : 'browser state unavailable' }}
          actions={<OrbitButton tone="primary" icon={<Globe2 />} aria-expanded={pairHelp} onClick={() => setPairHelp((open) => !open)}>Pair a browser</OrbitButton>}
        />
        {pairHelp ? (
          <OrbitCard title="Pair a browser">
            <p className="orbit-muted">Open the Labby extension in Chrome, point it at this gateway and choose Pair. The request appears under Pending below; type the fingerprint the extension shows and approve it.</p>
          </OrbitCard>
        ) : null}

        {error ? <OrbitBanner title="Browser bridge unavailable" action={<OrbitButton onClick={() => void load(undefined, true)}>Try again</OrbitButton>}>{error}</OrbitBanner> : null}
        {warnings.length > 0 ? <OrbitBanner title="Browser bridge is partially degraded">Available browser data remains usable. {warnings.join('; ')}</OrbitBanner> : null}

        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter browsers"
          chips={[
            { id: 'all', label: 'All', count: rows.length },
            { id: 'paired', label: 'Paired', count: availability.browsers ? pairedCount : undefined },
            { id: 'pending', label: 'Pending', count: availability.pairings ? data.pairings.length : undefined },
          ]}
          active={chip}
          onChip={(id) => setChip(id as BrowserChip)}>
          <OrbitButton tone="ghost" icon={<RefreshCw className={cn(refreshing && 'animate-spin')} />} aria-label="Refresh browser bridge" title="Refresh browser bridge" onClick={() => void load(undefined, true)} disabled={refreshing} />
        </OrbitToolbar>

        {loading ? (
          <OrbitCard><LoadingPanel label="Loading paired browsers" /></OrbitCard>
        ) : !availability.browsers && !availability.pairings ? (
          <OrbitCard><EmptyPanel icon={<Unplug />} title="Paired browser state unavailable" description="This part of Browser Bridge could not be loaded. Other bridge capabilities remain usable; retry when the browser identity service recovers." /></OrbitCard>
        ) : (
          <OrbitTable
            columns={columns}
            rows={visibleRows}
            rowKey={(row) => row.kind === 'pairing' ? `pairing:${row.pairing.id}` : row.browser.id}
            rowLabel={(row) => `${rowName(row)}, ${row.kind === 'pairing' ? 'pending' : row.browser.revoked_at ? 'revoked' : row.browser.connected ? 'connected' : 'offline'}`}
            trailing={(row) => row.kind === 'browser' && !row.browser.revoked_at ? (
              <button type="button" className="orbit-icon-btn" aria-label={`Revoke ${row.browser.display_name}`} title="Revoke" disabled={Boolean(busyKey)} onClick={() => setRevokeTarget(row.browser)}><Unplug size={16} aria-hidden="true" /></button>
            ) : null}
            empty={rows.length === 0
              ? <EmptyPanel icon={<MonitorSmartphone />} title="No paired browsers" description="Open the Labby Browser Bridge extension and send a pairing request. It will appear here for approval." />
              : 'Nothing matches. Clear the filter to see everything.'}
            minWidth={880}
          />
        )}
        {!loading && availability.pairings && !availability.browsers ? <OrbitBanner title="Paired browser state unavailable">Pending pairing requests are shown; paired identities could not be loaded.</OrbitBanner> : null}

        <OrbitCard
          title="Observed pages and tools"
          actions={<span className="gw-meta">{availability.sessions ? `${activeSessions.length} pages shown · ${enabled.length} enabled` : 'Discovery is metadata-only until execution is enabled per page'}</span>}
        >
          {loading ? <LoadingPanel label="Loading observed browser pages" /> : !availability.sessions ? <EmptyPanel icon={<Unplug />} title="Browser session state unavailable" description="Observed pages could not be loaded. Paired-browser and pairing controls remain usable if their services are available." /> : activeSessions.length === 0 ? <EmptyPanel icon={<Globe2 />} title={sessionCursors.length > 1 || data.sessionNextCursor ? "No active WebMCP pages on this session page" : "No WebMCP pages observed"} description={sessionCursors.length > 1 || data.sessionNextCursor ? "Use the session-page controls to review older or newer observed pages." : "Grant the extension access to a WebMCP-enabled page. Catalog metadata will appear after the next scan."} /> : (
            <div>
              {activeSessions.map((session) => (
                <div key={session.id} className="gw-session">
                  <div className="gw-session-head">
                    <div className="min-w-0">
                      <h3 className="gw-tile-title">{pageLabel(session)}</h3>
                      <div className="gw-meta break-all">{session.origin}{session.sanitized_path} · {browserName(data.browsers, session.browser_id)}</div>
                    </div>
                    <label className="flex items-center gap-[9px] text-xs font-semibold text-aurora-text-primary"><span>{session.enabled ? 'Execution enabled' : 'Execution disabled'}</span><Switch aria-label={`Enable tool execution for ${pageLabel(session)}`} checked={session.enabled} disabled={Boolean(busyKey)} onCheckedChange={(checked) => void mutate(`session:${session.id}`, () => browserApi.setSessionEnabled(session.id, checked, session.catalog_digest), `${pageLabel(session)} execution ${checked ? 'enabled' : 'disabled'}`)} /></label>
                  </div>
                  <div className="gw-tags">
                    <OrbitBadge tone="neutral">Tab {session.tab_id}</OrbitBadge>
                    <OrbitBadge tone="neutral">Revision {session.catalog_revision}</OrbitBadge>
                    <OrbitBadge tone={session.enabled ? 'success' : 'neutral'}>{session.tools.length} tool{session.tools.length === 1 ? '' : 's'}</OrbitBadge>
                    <span className="gw-meta self-center">Seen {formatUiRelativeTime(session.last_seen_at * 1000)}</span>
                  </div>
                  <div className="gw-tool-chips">{session.tools.map((tool) => <div key={tool.name} className="gw-tool-chip"><div className="truncate font-mono text-[11.5px] font-semibold text-aurora-accent-strong">{tool.name}</div>{tool.title && tool.title !== tool.name ? <div className="truncate text-[11.5px] text-aurora-text-primary">{tool.title}</div> : null}{tool.origin && tool.origin !== session.origin ? <p className="mt-1 text-[11px] font-semibold leading-normal text-aurora-warn">Registered by {tool.origin}, not by this page.</p> : null}<p className="mt-1 text-[11px] leading-normal text-aurora-text-muted">{tool.description || 'No description provided by the page.'}</p></div>)}</div>
                </div>
              ))}
            </div>
          )}
          {!loading && availability.sessions && (sessionCursors.length > 1 || data.sessionNextCursor) ? (
            <div className="gw-pager">
              <OrbitButton onClick={showPreviousSessionPage} disabled={sessionCursors.length <= 1 || Boolean(busyKey)}>Previous pages</OrbitButton>
              <span className="gw-meta">Session page {sessionCursors.length}</span>
              <OrbitButton onClick={showNextSessionPage} disabled={!data.sessionNextCursor || Boolean(busyKey)}>Next pages</OrbitButton>
            </div>
          ) : null}
        </OrbitCard>

        <ActionConfirmationDialog open={Boolean(revokeTarget)} title="Revoke browser identity?" description={`This disconnects ${revokeTarget?.display_name ?? 'the browser'}, disables its active page sessions, and requires a new pairing before it can reconnect.`} confirmLabel="Revoke browser" busy={Boolean(busyKey)} onOpenChange={(open) => { if (!open) setRevokeTarget(undefined) }} onConfirm={() => { if (!revokeTarget) return; const target = revokeTarget; void mutate(`revoke:${target.id}`, () => browserApi.revoke(target.id), `${target.display_name} revoked`).then((succeeded) => { if (succeeded) setRevokeTarget(undefined) }) }} />
      </div>
    </>
  )
}

function LoadingPanel({ label }: { label: string }) {
  return <div className="flex min-h-24 items-center justify-center text-xs text-aurora-text-muted"><Loader2 className="mr-2 size-4 animate-spin" />{label}</div>
}

function EmptyPanel({ icon, title, description }: { icon: React.ReactNode; title: string; description: string }) {
  return <div className="flex items-center gap-3 p-5 text-left text-aurora-text-muted"><span className="shrink-0 [&>svg]:size-5">{icon}</span><div><h3 className="text-sm font-semibold text-aurora-text-primary">{title}</h3><p className="mt-1 text-xs leading-normal">{description}</p></div></div>
}
