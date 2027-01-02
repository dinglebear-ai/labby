'use client'

import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Search, X } from 'lucide-react'
import { Input } from '@/components/ui/input'
import { Button } from '@/components/ui/button'
import type { HistorySearchInfo, HistorySearchResult, PhoenixHost } from '@/lib/api/phoenix-agent-host'
import type { PhoenixSessionSummary } from '@/lib/api/phoenix-client'

type Props = {
  host: PhoenixHost
  workspace: string
  threads: PhoenixSessionSummary[]
  empty: string
  renderThread: (thread: PhoenixSessionSummary, detail?: string) => ReactNode
}

/** Use only existing summary metadata, never text returned by embedding. */
function matchDetail(thread: PhoenixSessionSummary): string {
  const provider = thread.model === 'codex' ? 'Codex' : thread.model === 'claude' ? 'Claude' : thread.model
  const date = thread.modifiedAt ? new Date(thread.modifiedAt) : undefined
  const stamp = date && Number.isFinite(date.getTime()) ? new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' }).format(date) : undefined
  return [provider, stamp].filter(Boolean).join(' · ')
}

/** The normal title filter stays local. Topic search is explicit, scoped,
 * and discloses the exact embedding receiver before any text is sent. */
export function PhoenixThreadSearch({ host, workspace, threads, empty, renderThread }: Props) {
  const [query, setQuery] = useState('')
  const [chosenWorkspace, chooseWorkspace] = useState('')
  const workspaces = [...new Set([...(workspace ? [workspace] : []), ...threads.flatMap(thread =>
    thread.workspace && (!workspace || (workspace.startsWith('file://') ? workspace : 'file://' + encodeURI(workspace)) !== thread.workspace) ? [thread.workspace] : [])])]
  const scope = workspaces.includes(chosenWorkspace) ? chosenWorkspace : workspaces[0] ?? ''

  const [info, setInfo] = useState<HistorySearchInfo>()
  const [topics, setTopics] = useState(false)
  const [formMode, setFormMode] = useState<'edit' | 'older' | null>('edit')
  const [consentKey, setConsentKey] = useState('')
  const currentConsentKey = JSON.stringify([scope, info?.endpoint])
  const consent = consentKey === currentConsentKey
  const [result, setResult] = useState<HistorySearchResult>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const generation = useRef(0)

  useEffect(() => {
    let alive = true
    setInfo(undefined)
    setTopics(false)
    setFormMode('edit')
    chooseWorkspace('')
    setConsentKey('')
    setResult(undefined)
    setBusy(false)
    setError('')
    generation.current++
    void host.historySearchInfo?.().then(value => {
      if (alive) setInfo(value)
    }).catch(() => undefined)
    const invalidate = () => { generation.current++ }
    return () => { alive = false; invalidate() }
  }, [host, workspace])

  useEffect(() => {
    generation.current++
    setConsentKey('')
    setResult(undefined)
    setFormMode('edit')
    setBusy(false)
    setError('')
  }, [scope])

  function resetResult() {
    generation.current++
    setResult(undefined)
    setFormMode('edit')
    setBusy(false)
    setError('')
  }

  async function search(offset = 0) {
    if (!host.historySearch || !info?.available || (!info.localOnly && !consent) || !scope || !query.trim() || busy) return
    const current = ++generation.current
    // Consume consent even if the endpoint responds with an error.
    setConsentKey('')
    setBusy(true)
    setError('')
    try {
      const next = await host.historySearch(scope, query.trim(), consent && info.endpoint ? info.endpoint : null, offset)
      if (generation.current === current) {
        setResult(next)
        setFormMode(null)
        // Each page forwards a fresh subset. Require a fresh opt-in.
        setConsentKey('')
      }
    } catch {
      if (generation.current === current) setError('Topic search could not finish. Try again, or search by title.')
    } finally {
      if (generation.current === current) setBusy(false)
    }
  }

  const compact = topics && !!result && formMode === null
  const olderOffset = formMode === 'older' ? result?.nextOffset : undefined
  const matching = topics && result
    ? result.items.flatMap(item => threads.filter(thread => thread.session_id === item.session))
    : threads.filter(thread => thread.title?.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()) || !query.trim())
  return <div>
    <div className="grid gap-2 px-2 py-2">
      {!compact && <label className="relative block">
        <span className="sr-only">{topics ? 'Conversation topic' : 'Thread title'}</span>
        <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-2.5 text-aurora-text-muted"/>
        <Input className="h-8 pl-8 pr-8 text-xs" value={query} maxLength={512}
          placeholder={topics ? 'e.g. session startup benchmark' : 'Find by title'} disabled={formMode === 'older' || busy}
          onChange={event => { setQuery(event.target.value); setConsentKey(''); resetResult() }}
          onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); if (topics) void search(olderOffset ?? 0) } }}/>
        {query && formMode !== 'older' && !busy && <button type="button" onClick={() => { setQuery(''); resetResult() }}
          className="absolute right-1 top-1 grid size-6 place-items-center rounded-md text-aurora-text-muted hover:bg-aurora-hover-bg" aria-label="Clear search"><X size={13}/></button>}
      </label>}
      {info?.available && scope && <button type="button" aria-expanded={topics}
        className="w-fit text-left text-xs font-semibold text-aurora-accent-strong hover:underline"
        onClick={() => { setTopics(!topics); setConsentKey(''); setFormMode('edit'); resetResult() }}>
        {topics ? 'Search by title instead' : 'Find conversations by topic'}
      </button>}
      {compact && result && <div className="grid gap-1.5 rounded-md border border-aurora-border-default px-2 py-2 text-xs">
        <p className="font-semibold break-words">{query}</p>
        <p className="truncate text-aurora-text-muted" title={scope}>{scope.replace(/^file:\/\//, '')}</p>
        <p role="status" className="text-aurora-text-muted">Ranked {result.searched} of {result.eligible} eligible chats. Unreadable histories skipped.</p>
        <div className="flex flex-wrap items-center gap-1.5">
          <Button size="sm" variant="outline" type="button" onClick={() => { setConsentKey(''); setFormMode('edit') }}>Edit search</Button>
          {result.nextOffset != null && <Button size="sm" variant="outline" type="button" onClick={() => { setConsentKey(''); setFormMode('older') }}>Search older chats</Button>}
        </div>
      </div>}
      {topics && !compact && info?.available && <div className="grid gap-2 rounded-md border border-aurora-border-default bg-aurora-control-surface p-2 text-xs">
        {olderOffset != null
          ? <p className="text-aurora-text-muted">Search the next page of older chats.</p>
          : <p className="text-aurora-text-muted">Search the first messages of past chats by topic or phrase.</p>}
        <label className="grid gap-1"><span className="font-semibold">Workspace</span><select
          className="h-8 w-full min-w-0 rounded-md border border-aurora-control-outline bg-aurora-control-surface px-2 text-xs focus-visible:ring-2 focus-visible:ring-aurora-accent-primary"
          value={scope} disabled={busy || formMode === 'older'} onChange={event => { chooseWorkspace(event.target.value); setConsentKey(''); resetResult() }}>
          {workspaces.map(value => <option key={value} value={value}>{value.replace(/^file:\/\//, '')}</option>)}
        </select></label>
        {info.localOnly && !consent && <p className="text-aurora-text-muted">Searches up to {info.limit} past chats on this host. No excerpts sent to an embedding service.</p>}
        {info.endpoint && <label className="flex items-start gap-2"><input className="mt-0.5" type="checkbox" checked={consent}
          onChange={event => setConsentKey(event.target.checked ? currentConsentKey : '')}/><span className="min-w-0 break-words">Use this embedding service instead for this page. Send the query and up to three early excerpts per chat to <span className="break-all">{info.endpoint}</span>. It may log requests.</span></label>}
        <div className="flex gap-1.5">
          <Button className="flex-1" size="sm" type="button" disabled={!query.trim() || (!info.localOnly && !consent) || busy} onClick={() => void search(olderOffset ?? 0)}>{busy ? 'Searching…' : olderOffset != null ? 'Search this older page' : 'Search topics'}</Button>
          {result && <Button size="sm" variant="outline" type="button" disabled={busy} onClick={() => { setConsentKey(''); setFormMode(null) }}>Cancel</Button>}
        </div>
        {error && <p role="alert" className="text-aurora-status-error">{error}</p>}
      </div>}
    </div>
    <div className="max-h-56 overflow-y-auto">
      {topics && !result ? <p className="px-2 py-4 text-center text-xs text-aurora-text-muted">Search topics to rank matching chats.</p>
        : matching.length ? matching.map(thread => renderThread(thread, topics && result ? matchDetail(thread) : undefined))
          : <p className="px-2 py-4 text-center text-xs text-aurora-text-muted">{query.trim() ? 'No matching chats in this search.' : empty}</p>}
    </div>
  </div>
}
