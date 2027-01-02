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
  renderThread: (thread: PhoenixSessionSummary) => ReactNode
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
    setBusy(false)
    setError('')
  }, [scope])

  function resetResult() {
    generation.current++
    setResult(undefined)
    setBusy(false)
    setError('')
  }

  async function search(offset = 0) {
    if (!host.historySearch || !info?.endpoint || !consent || !scope || !query.trim() || busy) return
    const current = ++generation.current
    // Consume consent even if the endpoint responds with an error.
    setConsentKey('')
    setBusy(true)
    setError('')
    try {
      const next = await host.historySearch(scope, query.trim(), info.endpoint, offset)
      if (generation.current === current) {
        setResult(next)
        // Each page forwards a fresh subset. Require a fresh opt-in.
        setConsentKey('')
      }
    } catch {
      if (generation.current === current) setError('Topic search could not finish. Try again, or search by title.')
    } finally {
      if (generation.current === current) setBusy(false)
    }
  }

  const matching = topics && result
    ? result.items.flatMap(item => threads.filter(thread => thread.session_id === item.session))
    : threads.filter(thread => thread.title?.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()) || !query.trim())
  return <div>
    <div className="grid gap-2 px-2 py-2">
      <label className="relative block">
        <span className="sr-only">{topics ? 'Conversation topic' : 'Thread title'}</span>
        <Search size={14} aria-hidden className="pointer-events-none absolute left-2.5 top-2.5 text-aurora-text-muted"/>
        <Input className="h-8 pl-8 pr-8 text-xs" value={query} maxLength={512}
          placeholder={topics ? 'e.g. session startup benchmark' : 'Find by title'}
          onChange={event => { setQuery(event.target.value); resetResult() }}
          onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); if (topics) void search() } }}/>
        {query && <button type="button" onClick={() => { setQuery(''); resetResult() }}
          className="absolute right-1 top-1 grid size-6 place-items-center rounded-md text-aurora-text-muted hover:bg-aurora-hover-bg" aria-label="Clear search"><X size={13}/></button>}
      </label>
      {info?.available && scope && <button type="button" aria-expanded={topics}
        className="w-fit text-left text-xs font-semibold text-aurora-accent-strong hover:underline"
        onClick={() => { setTopics(!topics); setConsentKey(''); resetResult() }}>
        {topics ? 'Search by title instead' : 'Find conversations by topic'}
      </button>}
      {topics && info?.endpoint && <div className="grid gap-2 rounded-md border border-aurora-border-default bg-aurora-control-surface p-2 text-xs">
        <p className="text-aurora-text-muted">Find past conversations even when their titles aren’t useful.</p>
        <label className="grid gap-1"><span className="font-semibold">Workspace</span><select
          className="h-8 w-full min-w-0 rounded-md border border-aurora-control-outline bg-aurora-control-surface px-2 text-xs focus-visible:ring-2 focus-visible:ring-aurora-accent-primary"
          value={scope} disabled={busy} onChange={event => { chooseWorkspace(event.target.value); setConsentKey(''); resetResult() }}>
          {workspaces.map(value => <option key={value} value={value}>{value.replace(/^file:\/\//, '')}</option>)}
        </select></label>
        <p className="break-all"><span className="font-semibold">Embedding endpoint:</span> {info.endpoint}</p>
        <p className="text-aurora-text-muted">Sends your query and up to three initial message excerpts per chat to this endpoint. It may log requests. Only your detached chats in this folder (up to {info.limit} per search). Labby stores no index.</p>
        <label className="flex items-start gap-2"><input className="mt-0.5" type="checkbox" checked={consent}
          onChange={event => setConsentKey(event.target.checked ? currentConsentKey : '')}/><span>Allow text to be sent to this endpoint for this search.</span></label>
        <Button size="sm" type="button" disabled={!query.trim() || !consent || busy} onClick={() => void search()}>{busy ? 'Searching…' : 'Search topics'}</Button>
        {result && <div role="status" className="grid gap-1 text-aurora-text-muted">
          <p>Ranked {result.searched} of {result.eligible} eligible chats. Unsupported or unreadable histories are skipped.</p>
          {result.nextOffset != null && <Button size="sm" variant="outline" type="button" disabled={!consent || busy}
            onClick={() => void search(result.nextOffset ?? 0)}>Search older chats</Button>}
        </div>}
        {error && <p role="alert" className="text-aurora-status-error">{error}</p>}
      </div>}
    </div>
    <div className="max-h-56 overflow-y-auto">
      {topics && !result ? <p className="px-2 py-4 text-center text-xs text-aurora-text-muted">Search topics to rank matching chats.</p>
        : matching.length ? matching.map(renderThread)
          : <p className="px-2 py-4 text-center text-xs text-aurora-text-muted">{query.trim() ? 'No matching chats in this search.' : empty}</p>}
    </div>
  </div>
}
