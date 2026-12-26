'use client'

import * as React from 'react'
import Link from 'next/link'
import { ChevronDown, ScrollText, Terminal } from 'lucide-react'

import { useConsoleShell } from '@/components/console/console-shell-context'
import { logRowKeys, logSource, useLogStream } from '@/components/logs/logs-page-content'
import { OrbitBadge } from '@/components/orbit/orbit-page'
import { formatLatency } from '@/components/orbit/map-geometry'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { snippetsApi } from '@/lib/api/snippets-client'
import { useGatewaySnapshots } from '@/lib/hooks/use-gateways'
import type { ServerLogEntry } from '@/lib/types/traces'
import type { SnippetExecutionReceipt } from '@/lib/types/snippets'
import { getErrorMessage } from '@/lib/utils'

const ALL = 'ALL'
/** Rows the drawer keeps; the full history is on the Logs page. */
const MAX_ROWS = 50

/** `19:58:51.096` in local time, as the prototype's drawer shows it. */
export function drawerTime(timestamp: string | number | null | undefined): string {
  if (timestamp === null || timestamp === undefined) return '--:--:--.---'
  const date = new Date(timestamp)
  if (Number.isNaN(date.getTime())) return '--:--:--.---'
  const pad = (value: number, width = 2) => String(value).padStart(width, '0')
  return `${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`
}

/** The server a line belongs to: the upstream field when the record carries one. */
function lineSource(entry: ServerLogEntry): string {
  return typeof entry.fields.upstream === 'string' && entry.fields.upstream ? entry.fields.upstream : logSource(entry)
}

function lineDuration(entry: ServerLogEntry): string {
  const elapsed = entry.fields.elapsed_ms
  return typeof elapsed === 'number' && Number.isFinite(elapsed) ? formatLatency(elapsed) : '—'
}

/**
 * The prototype's logs drawer: a glass panel above the dock with a Logs tab
 * (the shared server-log poller, optionally narrowed to one upstream) and a
 * Code Mode tab (recent snippet run receipts). Opened from the dock's Logs
 * button or Ctrl+`; the chevron and Escape close it.
 */
export function OrbitLogsDrawer() {
  const { logsOpen, setLogsOpen } = useConsoleShell()
  if (!logsOpen) return null
  return <LogsDrawerPanel onClose={() => setLogsOpen(false)} />
}

function LogsDrawerPanel({ onClose }: { onClose: () => void }) {
  const { logsTab: tab, setLogsTab: setTab } = useConsoleShell()
  const [server, setServer] = React.useState(ALL)
  const { data: gateways } = useGatewaySnapshots()
  const servers = React.useMemo(
    () => (gateways ?? []).map((gateway) => ({ name: gateway.name, label: gateway.display_name || gateway.name })).sort((a, b) => a.label.localeCompare(b.label)),
    [gateways],
  )

  return (
    <section aria-label="Logs" data-logs-drawer className="orbit-glass orbit-logs-drawer">
      <div className="orbit-logs-drawer-head">
        <div role="tablist" aria-label="Drawer view" className="orbit-logs-drawer-tabs">
          <button type="button" role="tab" id="logs-drawer-tab-logs" aria-controls="logs-drawer-panel" aria-selected={tab === 'logs'} className="orbit-logs-drawer-tab" onClick={() => setTab('logs')}>
            <ScrollText size={14} strokeWidth={1.8} aria-hidden="true" />Logs
          </button>
          <button type="button" role="tab" id="logs-drawer-tab-code" aria-controls="logs-drawer-panel" aria-selected={tab === 'code'} className="orbit-logs-drawer-tab" onClick={() => setTab('code')}>
            <Terminal size={14} strokeWidth={1.8} aria-hidden="true" />Code Mode
          </button>
        </div>
        <span style={{ flex: 1 }} />
        <Link href={tab === 'logs' ? '/logs' : '/code-mode'} className="orbit-logs-drawer-link" onClick={onClose}>
          {tab === 'logs' ? 'Open logs' : 'Open Code Mode'}
        </Link>
        {tab === 'logs' ? (
          <Select value={server} onValueChange={setServer}>
            <SelectTrigger aria-label="Log server" className="orbit-logs-drawer-filter">
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="end" sideOffset={4} className="max-h-72 rounded-xl border-aurora-border-default bg-[linear-gradient(180deg,var(--aurora-panel-strong-top),var(--aurora-panel-strong))] text-aurora-text-primary shadow-aurora-strong">
              <SelectItem value={ALL} textValue="All servers" className="rounded-lg text-xs">All servers</SelectItem>
              {servers.map((item) => (
                <SelectItem key={item.name} value={item.name} textValue={item.label} className="rounded-lg text-xs">
                  <span className="truncate">{item.label}</span>
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        ) : null}
        {tab === 'logs' ? <span className="orbit-logs-drawer-live" title="Polling every 5 s"><OrbitBadge tone="accent" pulse>Live</OrbitBadge></span> : null}
        <button type="button" className="orbit-icon-btn" aria-label="Close logs" title="Close — Ctrl+`" onClick={onClose}>
          <ChevronDown size={16} strokeWidth={1.8} aria-hidden="true" />
        </button>
      </div>
      <div id="logs-drawer-panel" role="tabpanel" aria-labelledby={tab === 'logs' ? 'logs-drawer-tab-logs' : 'logs-drawer-tab-code'} className="orbit-logs-drawer-body aurora-scrollbar">
        {tab === 'logs' ? <DrawerLogLines upstream={server === ALL ? undefined : server} /> : <DrawerCodeRuns />}
      </div>
    </section>
  )
}

function DrawerLogLines({ upstream }: { upstream?: string }) {
  const { entries, loading, error } = useLogStream({ upstream })
  // The poller returns newest first; the drawer shows the newest at the top, as the prototype does.
  const rows = entries.slice(0, MAX_ROWS)
  const keys = React.useMemo(() => logRowKeys(entries), [entries])
  if (error) return <p role="alert" className="orbit-logs-drawer-note orbit-logs-drawer-error">{error}</p>
  if (loading && rows.length === 0) return <p role="status" className="orbit-logs-drawer-note">Loading logs…</p>
  if (rows.length === 0) return <p className="orbit-logs-drawer-note">{upstream ? `No lines from ${upstream} in the latest sample.` : 'No log lines yet.'}</p>
  return (
    <div role="log" aria-label="Recent log lines">
      {rows.map((entry, index) => {
        const level = entry.level?.toLowerCase()
        return (
          <div key={keys[index]} data-drawer-line className="orbit-logs-drawer-line">
            <span>{drawerTime(entry.timestamp)}</span>
            <span data-level className={level ? `orbit-logs-drawer-lvl orbit-logs-drawer-lvl-${level}` : 'orbit-logs-drawer-lvl'}>{entry.level ?? '—'}</span>
            <span data-source className="orbit-logs-drawer-clip" title={lineSource(entry)}>{lineSource(entry)}</span>
            <span data-message className="orbit-logs-drawer-msg">{entry.message ?? entry.action ?? '—'}</span>
            <span data-duration style={{ textAlign: 'right' }}>{lineDuration(entry)}</span>
          </div>
        )
      })}
    </div>
  )
}

const RECENT_RUNS = 20

function receiptFailed(receipt: SnippetExecutionReceipt): boolean {
  return receipt.error_kind !== null || !['ok', 'success', 'succeeded', 'completed'].includes(receipt.status.toLowerCase())
}

/** Recent Code Mode snippet runs from the retained receipts; the browser cannot run an unsaved script. */
function DrawerCodeRuns() {
  const [state, setState] = React.useState<
    | { kind: 'loading' }
    | { kind: 'error'; message: string }
    | { kind: 'disabled' }
    | { kind: 'ready'; receipts: SnippetExecutionReceipt[] }
  >({ kind: 'loading' })

  React.useEffect(() => {
    const controller = new AbortController()
    snippetsApi.history({ limit: RECENT_RUNS }, controller.signal)
      .then((response) => {
        if (controller.signal.aborted) return
        setState(response.receipt_status === 'disabled' ? { kind: 'disabled' } : { kind: 'ready', receipts: response.receipts ?? [] })
      })
      .catch((cause) => { if (!controller.signal.aborted) setState({ kind: 'error', message: getErrorMessage(cause, 'Code Mode run history is unavailable.') }) })
    return () => controller.abort()
  }, [])

  if (state.kind === 'loading') return <p role="status" className="orbit-logs-drawer-note">Loading Code Mode runs…</p>
  if (state.kind === 'error') return <p role="alert" className="orbit-logs-drawer-note">Code Mode run history is unavailable: <span className="orbit-logs-drawer-error">{state.message}</span>. <Link href="/code-mode">Open Code Mode</Link></p>
  if (state.kind === 'disabled') return <p className="orbit-logs-drawer-note">Run receipts are disabled on this gateway. <Link href="/code-mode">Open Code Mode</Link></p>
  if (state.receipts.length === 0) return <p className="orbit-logs-drawer-note">No Code Mode snippet runs yet. <Link href="/code-mode">Open Code Mode</Link></p>
  return (
    <div role="log" aria-label="Recent Code Mode runs">
      {state.receipts.map((receipt) => {
        const failed = receiptFailed(receipt)
        return (
          <div key={receipt.execution_id} data-drawer-run className="orbit-logs-drawer-line">
            <span>{drawerTime(receipt.created_at_ms)}</span>
            <span className={`orbit-logs-drawer-lvl orbit-logs-drawer-lvl-${failed ? 'error' : 'info'}`}>{failed ? 'Failed' : 'OK'}</span>
            <span className="orbit-logs-drawer-clip" title={receipt.snippet_name}>{receipt.snippet_name}</span>
            <span className="orbit-logs-drawer-msg">
              {receipt.tool_calls} tool call{receipt.tool_calls === 1 ? '' : 's'} · {receipt.surface}{receipt.error_kind ? ` · ${receipt.error_kind}` : ''}
            </span>
            <span style={{ textAlign: 'right' }}>{formatLatency(receipt.elapsed_ms)}</span>
          </div>
        )
      })}
    </div>
  )
}
