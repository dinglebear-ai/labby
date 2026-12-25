'use client'

import { useState } from 'react'
import { Check, Copy, Download, Loader2, Play, Radio, Search, Server, TriangleAlert, X } from 'lucide-react'
import { AppHeader } from '@/components/app-header'
import { OrbitButton, OrbitPageHead } from '@/components/orbit/orbit-page'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import {
  fieldValue,
  logDetailFields,
  logLineText,
  logSource,
  useLogStream,
  type LogLevel,
} from '@/components/logs/logs-page-content'
import { formatDuration } from '@/lib/dashboard/dashboard-metrics'
import { cn } from '@/lib/utils'

type Level = Exclude<LogLevel, 'ALL'>
const LEVEL_LABELS: Record<Level, string> = { INFO: 'Info', WARN: 'Warn', ERROR: 'Error', DEBUG: 'Debug' }
/** The prototype's chip order. */
const LEVEL_CHIPS: Level[] = ['INFO', 'WARN', 'ERROR', 'DEBUG']

/**
 * The Logs page from the Orbit prototype: a filter toolbar with level chips
 * and a follow toggle, then mono log rows. Rows expand to every structured
 * field; lines can be copied and the view downloaded as JSONL.
 */
export function LogsPage() {
  const {
    entries, query, setQuery, levels, setLevels, source, setSource, following, setFollowing, loading, error, meta, load,
    streamRef, sourceOptions, observedSources, failures, levelCounts, streamEntries, streamKeys, sourceLabel, hasFilters,
    sourceFacetLabel, download,
  } = useLogStream({})
  const [expandedLine, setExpandedLine] = useState<string | null>(null)
  const [copiedLine, setCopiedLine] = useState<string | null>(null)

  return <>
    <AppHeader breadcrumbs={[{ label: 'Logs' }]} />
    <div className="orbit-page" data-observe-page="logs">
      <OrbitPageHead
        eyebrow="Observe"
        title="Logs"
        sub="Live control-plane and upstream events."
        badge={following ? { tone: 'accent', label: 'Polling · 5s', pulse: true } : { tone: 'warn', label: 'Paused' }}
      />

      <form className="orbit-toolbar" onSubmit={(event) => { event.preventDefault(); void load() }}>
        <label className="orbit-search">
          <Search size={16} strokeWidth={1.7} aria-hidden="true" />
          <input value={query} onChange={(event) => setQuery(event.target.value)} aria-label="Filter logs" className="orbit-input" style={{ paddingRight: 36 }} placeholder="Filter by server, tool or text" />
          {query ? <button type="button" aria-label="Clear filter" title="Clear filter" onClick={() => setQuery('')} className="orbit-icon-btn" style={{ position: 'absolute', right: 2, width: 32, height: 32 }}><X aria-hidden="true" size={14} /></button> : null}
        </label>
        <div className="orbit-chips" role="group" aria-label="Log levels">
          <button type="button" className="orbit-filter-chip" aria-pressed={levels.length === 0} onClick={() => setLevels([])}>All</button>
          {LEVEL_CHIPS.map((item) => (
            <button
              key={item}
              type="button"
              className="orbit-filter-chip"
              aria-pressed={levels.includes(item)}
              onClick={() => setLevels((current) => current.includes(item) ? current.filter((level) => level !== item) : [...current, item])}
            >
              {LEVEL_LABELS[item]}
              <span className="orbit-chip-count">{levelCounts[item]}</span>
            </button>
          ))}
        </div>
        <div className="orbit-toolbar-extra">
          <Select value={source} onValueChange={setSource}>
            <SelectTrigger aria-label="Log source" data-visible-label="1" className="data-[size=default]:h-9 max-w-[220px] gap-[7px] rounded-[10px] border-aurora-border-strong bg-aurora-control-surface px-3 py-0 text-[13px] font-semibold text-aurora-text-primary hover:bg-aurora-hover-bg [&>svg]:size-[11px]">
              <Server aria-hidden="true" className="size-[14px] text-aurora-accent-strong" />
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="start" sideOffset={1} className="max-h-80 w-[220px] rounded-xl border-aurora-border-default bg-[linear-gradient(180deg,var(--aurora-panel-strong-top),var(--aurora-panel-strong))] text-aurora-text-primary shadow-aurora-strong">
              {['ALL', ...new Set([...sourceOptions, ...(source === 'ALL' ? [] : [source])])].map((item) => (
                <SelectItem key={item} value={item} textValue={item === 'ALL' ? 'Gateway (all)' : item} className="rounded-lg text-xs data-[state=checked]:bg-aurora-selected-bg data-[state=checked]:text-aurora-accent-strong">
                  <span className="truncate">{item === 'ALL' ? 'Gateway (all)' : item}</span>
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <OrbitButton title="Download current view as JSONL" icon={<Download />} onClick={download} disabled={entries.length === 0}>Download</OrbitButton>
          <OrbitButton aria-pressed={following} title={following ? 'Pause live tail' : 'Follow live tail'} icon={following ? <Radio /> : <Play />} onClick={() => setFollowing((value) => !value)}>
            {following ? 'Following' : 'Paused'}
          </OrbitButton>
        </div>
      </form>

      {error ? (
        <div role="alert" className="orbit-banner">
          <TriangleAlert size={16} aria-hidden="true" style={{ color: 'var(--aurora-error)', flexShrink: 0 }} />
          <span className="orbit-mono" style={{ color: 'var(--aurora-error)' }}>{error}</span>
        </div>
      ) : null}

      <section aria-label="Log stream" className="orbit-card flex h-[calc(100vh-28rem)] min-h-[320px] flex-col">
        <div ref={streamRef} role="log" aria-live={following ? 'polite' : 'off'} className="observe-log-scroll aurora-scrollbar">
          <div data-log-header="1" className="observe-log-row observe-log-head sticky top-0 z-10">
            <span>Time</span><span>Level</span><span>Source</span><span>Message</span><span style={{ textAlign: 'right' }}>Took</span><span />
          </div>
          {streamEntries.map((entry, index) => {
            const lineKey = streamKeys[index]
            const expanded = expandedLine === lineKey
            const level = entry.level?.toLowerCase()
            const elapsed = typeof entry.fields.elapsed_ms === 'number' && Number.isFinite(entry.fields.elapsed_ms) ? entry.fields.elapsed_ms : null
            return (
              <div key={lineKey} className={entry.level === 'ERROR' ? 'observe-log-row-error' : entry.level === 'WARN' ? 'observe-log-row-warn' : undefined}>
                <div
                  data-log-line="1"
                  role="button"
                  tabIndex={0}
                  aria-expanded={expanded}
                  onClick={() => setExpandedLine(expanded ? null : lineKey)}
                  onKeyDown={(event) => {
                    // Keys pressed on the copy button are the button's.
                    if (event.target !== event.currentTarget) return
                    if (event.key === 'Enter' || event.key === ' ') {
                      event.preventDefault()
                      setExpandedLine(expanded ? null : lineKey)
                    }
                  }}
                  className="observe-log-row observe-log-line"
                >
                  <span className="orbit-muted">{entry.timestamp ? new Date(entry.timestamp).toLocaleTimeString([], { hour12: false }) : '--:--:--'}</span>
                  <span className={cn('observe-lvl', level ? `observe-lvl-${level}` : null)}>{entry.level ?? '—'}</span>
                  <span className="orbit-muted" title={logSource(entry)}>{logSource(entry)}</span>
                  <span style={entry.level === 'ERROR' ? { color: 'var(--aurora-error)' } : entry.level === 'WARN' ? { color: 'var(--aurora-warn)' } : undefined}>{entry.message ?? entry.action ?? '—'}</span>
                  <span className="orbit-muted" style={{ textAlign: 'right', fontVariantNumeric: 'tabular-nums' }}>{elapsed === null ? '' : formatDuration(elapsed)}</span>
                  <button
                    type="button"
                    aria-label={copiedLine === lineKey ? 'Log line copied' : 'Copy log line'}
                    title={copiedLine === lineKey ? 'Copied' : 'Copy line'}
                    className="observe-log-copy"
                    onClick={(event) => {
                      event.stopPropagation()
                      void navigator.clipboard?.writeText(logLineText(entry)).then(
                        () => setCopiedLine(lineKey),
                        () => setCopiedLine(null),
                      )
                    }}
                  >
                    {copiedLine === lineKey ? <Check size={12} /> : <Copy size={12} />}
                  </button>
                </div>
                {expanded ? (
                  <div data-log-detail="1" className="observe-log-detail">
                    {logDetailFields(entry).map(([key, value]) => (
                      <div key={key} className="flex min-w-0 items-baseline gap-2">
                        <span className="shrink-0 text-aurora-text-muted">{key}</span>
                        <span className="min-w-0 truncate text-aurora-text-primary" title={fieldValue(value)}>{fieldValue(value)}</span>
                      </div>
                    ))}
                  </div>
                ) : null}
              </div>
            )
          })}
          {loading && entries.length === 0 ? <div className="grid min-h-56 place-items-center text-aurora-text-muted"><Loader2 className="size-5 animate-spin" aria-label="Loading logs" /></div> : null}
          {!loading && !error && entries.length === 0 ? (
            <div className="orbit-empty">
              <p style={{ margin: 0 }}>No lines match the current source, level, or filter.</p>
              {hasFilters ? <OrbitButton style={{ marginTop: 10 }} onClick={() => { setQuery(''); setLevels([]); setSource('ALL') }}>Clear filters</OrbitButton> : null}
            </div>
          ) : null}
        </div>
        <footer className="observe-log-foot">
          <span className={cn('orbit-dot', following ? 'orbit-dot-success' : 'orbit-dot-warn')} aria-hidden="true" />
          <span>{following ? 'Polling every 5s' : 'Paused'} · {sourceLabel} · {observedSources} observed source{observedSources === 1 ? '' : 's'} · {sourceFacetLabel.toLowerCase()}</span>
          <span style={{ marginLeft: 'auto' }}>
            {entries.length}/{meta.matched} lines · <span className={failures ? 'text-aurora-error' : ''}>{failures} errors</span> · {meta.scanned} scanned{meta.malformed ? ` · ${meta.malformed} malformed` : ''}{meta.truncated ? ' · truncated' : ''}
          </span>
        </footer>
      </section>
    </div>
  </>
}

