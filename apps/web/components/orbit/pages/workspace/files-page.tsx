'use client'

import { useEffect, useRef, useState } from 'react'
import { ArrowUp, File, Folder, X } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { OrbitBanner, OrbitButton, OrbitCard, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn } from '@/components/orbit/orbit-page'
import { isInlineImageMime, listWorkspace, previewWorkspaceFile } from '@/lib/fs/client'
import type { FsEntry } from '@/lib/fs/types'

const PREVIEW_BYTES = 64 * 1024

function bytes(value: number): string {
  if (value < 1024) return `${value} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let size = value / 1024
  let unit = 0
  while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit += 1 }
  return `${size >= 10 ? size.toFixed(0) : size.toFixed(1)} ${units[unit]}`
}

function modifiedLabel(modified: string | undefined): string {
  if (!modified) return '—'
  const time = Date.parse(modified)
  if (!Number.isFinite(time)) return '—'
  const minutes = Math.round((Date.now() - time) / 60_000)
  if (minutes < 1) return 'just now'
  if (minutes < 60) return `${minutes} min ago`
  if (minutes < 1440) return `${Math.round(minutes / 60)} h ago`
  if (minutes < 10080) return `${Math.round(minutes / 1440)} d ago`
  return new Date(time).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' })
}

function parentPath(path: string): string {
  return path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : ''
}

type Preview = { path: string; state: 'loading' } | { path: string; state: 'text'; text: string; truncated: boolean } | { path: string; state: 'image'; url: string } | { path: string; state: 'none'; contentType: string } | { path: string; state: 'error'; message: string }

/**
 * The prototype's Workspace › Files table: a read-only, jailed listing of the
 * gateway's workspace root through `GET /v1/fs/list`. Folders open in place;
 * files open a capped preview from `GET /v1/fs/preview`.
 */
export function FilesPage() {
  const [path, setPath] = useState('')
  const [entries, setEntries] = useState<FsEntry[]>([])
  const [truncated, setTruncated] = useState(false)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string>()
  const [search, setSearch] = useState('')
  const [preview, setPreview] = useState<Preview>()
  // Only the most recent preview request may publish its result.
  const previewToken = useRef(0)

  useEffect(() => {
    const controller = new AbortController()
    setLoading(true)
    setError(undefined)
    setEntries([])
    void listWorkspace(path, { signal: controller.signal })
      .then((response) => {
        if (controller.signal.aborted) return
        setEntries([...response.entries].sort((a, b) => Number(b.kind === 'dir') - Number(a.kind === 'dir') || a.name.localeCompare(b.name)))
        setTruncated(response.truncated)
      })
      .catch((reason) => {
        if (!controller.signal.aborted) setError(reason instanceof Error ? reason.message : 'The workspace listing is unavailable.')
      })
      .finally(() => { if (!controller.signal.aborted) setLoading(false) })
    return () => controller.abort()
  }, [path])

  useEffect(() => () => { if (preview?.state === 'image') URL.revokeObjectURL(preview.url) }, [preview])

  const openPreview = (entry: FsEntry) => {
    const token = ++previewToken.current
    const show = (next: Preview) => { if (previewToken.current === token) setPreview(next) }
    setPreview({ path: entry.path, state: 'loading' })
    void previewWorkspaceFile(entry.path, { maxBytes: PREVIEW_BYTES })
      .then(async ({ blob, contentType }) => {
        if (previewToken.current !== token) return
        if (isInlineImageMime(contentType)) { show({ path: entry.path, state: 'image', url: URL.createObjectURL(blob) }); return }
        const base = contentType.split(';')[0]?.trim().toLowerCase() ?? ''
        if (base.startsWith('text/') || base === 'application/json' || base.endsWith('+json') || base === 'application/toml' || base === 'application/yaml') {
          show({ path: entry.path, state: 'text', text: await blob.text(), truncated: (entry.size ?? 0) > blob.size })
          return
        }
        show({ path: entry.path, state: 'none', contentType: base || 'unknown' })
      })
      .catch((reason) => show({ path: entry.path, state: 'error', message: reason instanceof Error ? reason.message : 'Preview unavailable.' }))
  }

  const open = (entry: FsEntry) => {
    if (!entry.accessible) return
    if (entry.kind === 'dir') { previewToken.current += 1; setPath(entry.path); setSearch(''); setPreview(undefined) }
    else if (entry.kind === 'file') openPreview(entry)
  }

  const needle = search.trim().toLowerCase()
  const shown = entries.filter((entry) => !needle || entry.name.toLowerCase().includes(needle))
  const columns: OrbitColumn<FsEntry>[] = [
    { id: 'path', label: 'Path', width: '2fr', render: (entry) => <OrbitCellName icon={entry.kind === 'dir' ? <Folder /> : <File />} tone={entry.kind === 'dir' ? 'warn' : 'accent'} mono>{entry.name}{entry.kind === 'dir' ? '/' : ''}{entry.accessible ? null : <span className="orbit-muted"> (unreadable)</span>}</OrbitCellName> },
    { id: 'size', label: 'Size', width: '.7fr', render: (entry) => <span className="orbit-muted">{typeof entry.size === 'number' ? bytes(entry.size) : '—'}</span> },
    { id: 'modified', label: 'Modified', width: '1fr', render: (entry) => <span className="orbit-muted" title={entry.modified}>{modifiedLabel(entry.modified)}</span> },
  ]

  return <>
    <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Files' }]} />
    <div className="orbit-page" data-workspace-page="files">
      <OrbitPageHead eyebrow="Workspace" title="Files" sub="A read-only, jailed view of the gateway’s workspace root, with previews." />
      {error ? <div role="alert" className="orbit-banner ws-alert"><span><b>Workspace files unavailable.</b> <span className="orbit-muted">{error}</span></span></div> : null}
      {truncated ? <OrbitBanner title="Listing truncated.">The server caps a directory at 10,000 entries.</OrbitBanner> : null}
      <OrbitToolbar search={search} onSearch={setSearch} placeholder="Filter files" chips={[{ id: 'all', label: 'All', count: entries.length }]} active="all">
        <span className="orbit-mono orbit-muted" title="Current folder">/{path}</span>
        {path ? <OrbitButton icon={<ArrowUp />} onClick={() => { setPath(parentPath(path)); setPreview(undefined) }}>Up</OrbitButton> : null}
      </OrbitToolbar>
      <OrbitTable
        columns={columns}
        rows={shown}
        rowKey={(entry) => entry.path}
        rowLabel={(entry) => `${entry.kind === 'dir' ? 'Open folder' : 'Preview'} ${entry.name}`}
        onOpen={open}
        minWidth={560}
        empty={loading ? 'Loading the workspace…' : error ? 'No listing to show.' : entries.length ? 'Nothing matches. Clear the filter to see everything.' : 'This folder is empty.'}
      />
      {preview ? <OrbitCard title={<span className="orbit-mono">{preview.path}</span>} actions={<OrbitButton tone="ghost" aria-label="Close preview" onClick={() => setPreview(undefined)}><X aria-hidden="true" /></OrbitButton>}>
        <div className="ws-card-body">
          {preview.state === 'loading' ? <p role="status" className="orbit-muted">Loading preview…</p>
            : preview.state === 'error' ? <p role="alert" style={{ color: 'var(--aurora-error)' }}>{preview.message}</p>
            : preview.state === 'none' ? <p className="orbit-muted">No inline preview for {preview.contentType}.</p>
            // eslint-disable-next-line @next/next/no-img-element -- a backend-approved blob URL, not an optimizable asset
            : preview.state === 'image' ? <img src={preview.url} alt={preview.path} style={{ maxWidth: '100%', maxHeight: 480, borderRadius: 10 }} />
            : <><pre className="orbit-mono" style={{ maxHeight: 480, overflow: 'auto', whiteSpace: 'pre-wrap', overflowWrap: 'anywhere', margin: 0 }}>{preview.text}</pre>{preview.truncated ? <p className="orbit-muted" style={{ marginTop: 8, fontSize: 12 }}>Showing the first {bytes(PREVIEW_BYTES)}.</p> : null}</>}
        </div>
      </OrbitCard> : null}
    </div>
  </>
}
