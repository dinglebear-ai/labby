'use client'

import { useCallback, useEffect, useRef, useState, useMemo } from 'react'
import { Bot, Columns2, Copy, Download, Eye, File, FileArchive, FileCode2, FileJson, FileText, Globe, History, Link2, MoreHorizontal, Image, Inbox, Pencil, RefreshCw, Trash2, Upload, X } from 'lucide-react'

import { AppHeader } from '@/components/app-header'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { OrbitBanner, OrbitButton, OrbitCellName, OrbitMeter, OrbitPageHead, OrbitToolbar } from '@/components/orbit/orbit-page'
import { StashCompareDialog } from '@/components/orbit/pages/workspace/stash-compare'
import { StashPreviewDialog, StashThumbnail, canPreview, shownAs } from '@/components/orbit/pages/workspace/stash-preview'
import { StashPublicLinksDialog } from '@/components/orbit/pages/workspace/stash-public-links'
import { StashVersionsDialog } from '@/components/orbit/pages/workspace/stash-versions'
import { Button } from '@/components/ui/button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { WorkspaceSelectionError } from '@/lib/auth/authority'
import { getSessionAuthority, selectSessionWorkspace } from '@/lib/auth/session-store'
import * as api from '@/lib/stash/client'
import { resolveStashOwner } from '@/lib/stash/owner'
import { addedLabel, bytes, errorCopy } from '@/lib/stash/format'
import type { StashFile, StashGrant, StashSearchIn, StashSpace, StashStats, StashFolder } from '@/lib/stash/types'
import { acceptGeneration, acceptGrantPage, acceptRecipientSearch, copyUri, inSpace, linkedFile, mergeFiles, mergeGrants, selectedRecipientId, type LinkedFile } from '@/lib/stash/view-state'

type StashChip = 'all' | StashSpace | 'shared'
type SortKey = 'name' | 'size' | 'added'
const COLUMNS = '1.8fr .7fr 1fr .8fr 40px'
type UploadState = { folder?: string; id: string; file: globalThis.File; status: 'pending' | 'uploading' | 'failed' | 'complete' | 'canceled'; abort?: AbortController; detail?: string }
const MAX_QUEUED_UPLOADS = 8
const UPLOAD_WORKERS = 2


/** Hand the browser an already-fetched blob as a named attachment. */
function saveBlob(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = filename
  anchor.rel = 'noopener'
  document.body.appendChild(anchor)
  anchor.click()
  anchor.remove()
  // Revoke after the click has been dispatched so the navigation can start.
  window.setTimeout(() => URL.revokeObjectURL(url), 0)
}

const olderCopies = (count: number) => `${count} older ${count === 1 ? 'copy' : 'copies'}`

function fileIcon(name: string) {
  const ext = name.split('.').pop()?.toLowerCase()
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'svg', 'avif', 'heic'].includes(ext || '')) return <Image />
  if (ext === 'json') return <FileJson />
  if (['md', 'txt', 'log'].includes(ext || '')) return <FileText />
  if (['zip', 'gz', 'tar', '7z'].includes(ext || '')) return <FileArchive />
  if (['rs', 'ts', 'tsx', 'js', 'py', 'prisma'].includes(ext || '')) return <FileCode2 />
  return <File />
}

/**
 * The prototype's Workspace › Stash table: files with size, access and age,
 * an Upload action, folder controls and a drop target. The service reports
 * no per-file share count, so Access shows ownership instead.
 */
export function StashPage() {
  const [files, setFiles] = useState<StashFile[]>([])
  const [stats, setStats] = useState<StashStats>()
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<unknown>()
  /** The last read of the file list failed, as opposed to an action on one file. */
  const [unread, setUnread] = useState(false)
  const [statsError, setStatsError] = useState<unknown>()
  const [query, setQuery] = useState('')
  const [searchIn, setSearchIn] = useState<StashSearchIn>('name')
  /** Without words there is nothing to look for inside files, so the choice then changes nothing. */
  const searching: StashSearchIn = query.trim() ? searchIn : 'name'
  const [folder, setFolder] = useState<string | undefined>()
  const [folderDraft, setFolderDraft] = useState('')
  const [folders, setFolders] = useState<StashFolder[]>([])
  const [folderCursor, setFolderCursor] = useState<string | null>(null)
  const [folderError, setFolderError] = useState<unknown>()
  const [loadingFolders, setLoadingFolders] = useState(false)
  const [nextCursor, setNextCursor] = useState<string | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [chip, setChip] = useState<StashChip>('all')
  const [sort, setSort] = useState<SortKey>('added')
  const [ascending, setAscending] = useState(false)
  /** The space to list. A search looks everywhere, and its results are then told apart here. */
  const space: StashSpace | undefined = chip === 'agents' || chip === 'yours' ? chip : undefined
  const listedSpace = query.trim() ? undefined : space
  const visibleFiles = useMemo(() => files.filter((file) => chip === 'all' || (chip === 'shared' ? !file.owned : inSpace(file, chip))).sort((a, b) => {
    const order = sort === 'name' ? a.display_name.localeCompare(b.display_name) : sort === 'size' ? a.size_bytes - b.size_bytes : a.created_at - b.created_at
    return ascending ? order : -order
  }), [files, chip, sort, ascending])
  const [uploads, setUploads] = useState<UploadState[]>([])
  const [deleteTarget, setDeleteTarget] = useState<StashFile>()
  const [deletingFolder, setDeletingFolder] = useState(false)
  const [previewTarget, setPreviewTarget] = useState<StashFile>()
  const [versionsTarget, setVersionsTarget] = useState<StashFile>()
  const [linksTarget, setLinksTarget] = useState<StashFile>()
  /** The file that this page's address names, while it is in another workspace's Stash. */
  const [elsewhere, setElsewhere] = useState<LinkedFile>()
  const [linkError, setLinkError] = useState<string>()
  const [compareTarget, setCompareTarget] = useState<StashFile>()
  const [busyDelete, setBusyDelete] = useState(false)
  const [deleteError, setDeleteError] = useState<unknown>()
  const [manageTarget, setManageTarget] = useState<StashFile>()
  const [announcement, setAnnouncement] = useState('')
  const input = useRef<HTMLInputElement>(null)
  const generation = useRef(0)
  const loadAbort = useRef<AbortController | null>(null)
  const folderGeneration = useRef(0)
  const folderAbort = useRef<AbortController | null>(null)
  const uploadControllers = useRef(new Map<string, AbortController>())
  const downloadControllers = useRef(new Set<AbortController>())
  const uploadSequence = useRef(0)
  const mounted = useRef(true)
  const uploadBatchDirty = useRef(false)
  const statsLoaded = useRef(false)
  /** The search whose results are in the list, after where it looked. */
  const listedSearch = useRef('name:')
  const queryRef = useRef('')
  queryRef.current = query


  const cancelFolderLoad = useCallback(() => {
    folderGeneration.current += 1
    folderAbort.current?.abort()
    folderAbort.current = null
    if (mounted.current) setLoadingFolders(false)
  }, [])

  const loadFolders = useCallback(async (cursor?: string) => {
    if (cursor === undefined) cancelFolderLoad()
    else if (folderAbort.current) return
    const current = ++folderGeneration.current
    const controller = new AbortController()
    folderAbort.current = controller
    setLoadingFolders(true)
    try {
      const page = await api.listFolders(cursor, controller.signal)
      if (mounted.current && folderGeneration.current === current) {
        setFolders(previous => cursor === undefined ? page.folders : [...previous, ...page.folders.filter(item => !previous.some(existing => existing.folder === item.folder))])
        setFolderCursor(page.next_cursor)
        setFolderError(undefined)
      }
    } catch (reason) {
      if (mounted.current && folderGeneration.current === current && !(reason instanceof DOMException && reason.name === 'AbortError')) setFolderError(reason)
    } finally {
      if (mounted.current && folderGeneration.current === current) {
        folderAbort.current = null
        setLoadingFolders(false)
      }
    }
  }, [cancelFolderLoad])

  const loadMoreFolders = useCallback(() => {
    if (folderCursor !== null) void loadFolders(folderCursor)
  }, [folderCursor, loadFolders])

  const selectFolder = useCallback((next: string | undefined) => {
    if (next === folder) return
    generation.current += 1
    loadAbort.current?.abort()
    cancelFolderLoad()
    setFiles([])
    setNextCursor(null)
    setLoading(true)
    setLoadingMore(false)
    setError(undefined)
    setManageTarget(undefined)
    setDeleteTarget(undefined)
    setDeletingFolder(false)
    setPreviewTarget(undefined)
    setVersionsTarget(undefined)
    setLinksTarget(undefined)
    setCompareTarget(undefined)
    setDeleteError(undefined)
    // A folder is in one space or the other, so the one that was listed may not have it.
    setChip(current => current === 'shared' ? current : 'all')
    setFolder(next)
  }, [folder, cancelFolderLoad])

  const load = useCallback(async (search = '', cursor?: string, refreshStats = false) => {
    const current = ++generation.current
    const listing = `${searching}:${search}${listedSpace ? `:${listedSpace}` : ''}`
    if (cursor) setLoadingMore(true); else setLoading(true)
    setError(undefined)
    loadAbort.current?.abort()
    const controller = new AbortController()
    loadAbort.current = controller
    try {
      const pageRequest = api.listFiles(cursor, controller.signal, search || undefined, folder, searching, listedSpace)
      const shouldLoadStats = refreshStats || !statsLoaded.current
      if (shouldLoadStats) setStatsError(undefined)
      const statsRequest = shouldLoadStats ? api.getStats(controller.signal) : Promise.resolve(undefined)
      const folderRequest = shouldLoadStats ? loadFolders() : Promise.resolve()
      const [pageResult, statsResult] = await Promise.allSettled([pageRequest, statsRequest, folderRequest])
      if (acceptGeneration(generation.current, current)) {
        if (pageResult.status === 'fulfilled') {
          setFiles(previous => mergeFiles(previous, pageResult.value.files, Boolean(cursor)))
          setNextCursor(pageResult.value.next_cursor)
          if (!cursor) listedSearch.current = listing
          setUnread(false)
        } else if (!(pageResult.reason instanceof DOMException && pageResult.reason.name === 'AbortError')) {
          setError(pageResult.reason)
          setUnread(true)
          // Files found by another search are not an answer to this one, and neither is the page after them.
          if (listing !== listedSearch.current) { setFiles([]); setNextCursor(null); listedSearch.current = listing }
        }
        if (statsResult.status === 'fulfilled') {
          if (statsResult.value) { setStats(statsResult.value); statsLoaded.current = true }
        } else if (!(statsResult.reason instanceof DOMException && statsResult.reason.name === 'AbortError')) {
          setStatsError(statsResult.reason)
        }
      }
    } catch (reason) {
      if (acceptGeneration(generation.current, current) && !(reason instanceof DOMException && reason.name === 'AbortError')) setError(reason)
    } finally { if (acceptGeneration(generation.current, current)) { setLoading(false); setLoadingMore(false); loadAbort.current = null } }
  }, [folder, loadFolders, searching, listedSpace])

  // What finishes later than the search it started in refreshes the list as it is then.
  const reload = useRef(load)
  useEffect(() => { reload.current = load }, [load])

  useEffect(() => { const timer = window.setTimeout(() => void load(query.trim()), 250); return () => { window.clearTimeout(timer); generation.current += 1; loadAbort.current?.abort() } }, [load, query])

  useEffect(() => {
    mounted.current = true
    const controllers = uploadControllers.current
    const downloads = downloadControllers.current
    return () => {
      mounted.current = false
      cancelFolderLoad()
      for (const controller of controllers.values()) controller.abort()
      controllers.clear()
      for (const controller of downloads) controller.abort()
      downloads.clear()
    }
  }, [cancelFolderLoad])

  const runUpload = useCallback(async (item: UploadState, abort: AbortController) => {
    try {
      await api.uploadFile(item.file, abort.signal, item.folder)
      if (!mounted.current) return
      uploadBatchDirty.current = true
      setUploads(current => current.map(value => value.id === item.id ? { ...value, status: 'complete', abort: undefined } : value))
      setAnnouncement(`${item.file.name} uploaded.`)
    } catch (reason) {
      if (!mounted.current) return
      const canceled = reason instanceof DOMException && reason.name === 'AbortError'
      const detail = canceled ? 'Canceled' : errorCopy(reason).detail
      setUploads(current => current.map(value => value.id === item.id ? { ...value, status: canceled ? 'canceled' : 'failed', abort: undefined, detail } : value))
      setAnnouncement(canceled ? `${item.file.name} upload canceled.` : `${item.file.name} upload failed.`)
    } finally {
      uploadControllers.current.delete(item.id)
    }
  }, [])

  useEffect(() => {
    const availableWorkers = UPLOAD_WORKERS - uploads.filter(item => item.status === 'uploading').length
    if (availableWorkers <= 0) return
    const starting = uploads.filter(item => item.status === 'pending').slice(0, availableWorkers)
    if (!starting.length) return
    const controllers = new Map(starting.map(item => [item.id, new AbortController()]))
    for (const [id, controller] of controllers) uploadControllers.current.set(id, controller)
    setUploads(current => current.map(item => controllers.has(item.id)
      ? { ...item, status: 'uploading', abort: controllers.get(item.id), detail: undefined }
      : item))
    for (const item of starting) void runUpload(item, controllers.get(item.id)!)
  }, [runUpload, uploads])

  useEffect(() => {
    if (!uploadBatchDirty.current || uploads.some(item => item.status === 'pending' || item.status === 'uploading')) return
    uploadBatchDirty.current = false
    void load(queryRef.current.trim(), undefined, true)
  }, [load, uploads])

  const acceptFiles = useCallback((selected: FileList | File[]) => {
    const selectedFiles = Array.from(selected)
    if (!selectedFiles.length) return
    const announcedAvailable = MAX_QUEUED_UPLOADS - uploads.filter(item => item.status === 'pending' || item.status === 'uploading').length
    const announcedRejected = Math.max(0, selectedFiles.length - announcedAvailable)
    if (announcedRejected) setAnnouncement(`${announcedRejected} file${announcedRejected === 1 ? '' : 's'} left out. You can upload ${MAX_QUEUED_UPLOADS} at a time.`)
    setUploads(current => {
      const isActive = (item: UploadState) => item.status === 'pending' || item.status === 'uploading'
      const activeCount = current.filter(isActive).length
      const accepted = selectedFiles.slice(0, Math.max(0, MAX_QUEUED_UPLOADS - activeCount))
      const batch = accepted.map((file): UploadState => {
        const invalid = !file.name.trim() || file.name.includes('/') || file.name.includes('\\')
        return {
          id: `upload-${++uploadSequence.current}`,
          folder,
          file,
          status: invalid ? 'failed' : 'pending',
          detail: invalid ? 'Filename cannot be empty or contain path separators.' : undefined,
        }
      })
      const terminalSlots = MAX_QUEUED_UPLOADS - activeCount - batch.length
      const terminal = current.filter(item => !isActive(item))
      const retainedTerminal = terminalSlots > 0 ? new Set(terminal.slice(-terminalSlots)) : new Set<UploadState>()
      return [...current.filter(item => isActive(item) || retainedTerminal.has(item)), ...batch]
    })
    if (input.current) input.current.value = ''
  }, [uploads, folder])

  const download = useCallback(async (file: StashFile) => {
    const controller = new AbortController()
    downloadControllers.current.add(controller)
    try {
      const blob = await api.downloadFile(file.file_id, controller.signal)
      if (!mounted.current) return
      saveBlob(blob, file.display_name)
      setAnnouncement(`${file.display_name} download started.`)
    } catch (reason) {
      if (!mounted.current || (reason instanceof DOMException && reason.name === 'AbortError')) return
      setError(reason)
    } finally {
      downloadControllers.current.delete(controller)
    }
  }, [])

  const remove = async () => {
    if (!deleteTarget) return
    setBusyDelete(true); setError(undefined)
    setDeleteError(undefined)
    try {
      await api.deleteFile(deleteTarget.file_id)
      setAnnouncement(`${deleteTarget.display_name} deleted.`); setDeleteTarget(undefined); await load(query.trim(), undefined, true)
    } catch (reason) { setDeleteError(reason) } finally { setBusyDelete(false) }
  }

  const removeFolder = async () => {
    if (!folder) return
    setBusyDelete(true); setError(undefined)
    setDeleteError(undefined)
    try {
      const count = await api.deleteFolder(folder)
      setAnnouncement(`${count} ${count === 1 ? 'file' : 'files'} deleted from ${folder}.`); setDeletingFolder(false); await load(query.trim(), undefined, true)
    } catch (reason) { setDeleteError(reason) } finally { setBusyDelete(false) }
  }

  const showLinked = useCallback(async (signal: AbortSignal) => {
    const linked = linkedFile(window.location.search)
    setElsewhere(undefined)
    if (!linked) return
    const authority = getSessionAuthority()
    // Some workspaces have no Stash at all, so no file is in them.
    const here = resolveStashOwner(authority)
    if (authority && (!here.ok || here.owner?.id !== linked.team)) { setElsewhere(linked); return }
    try {
      const file = await api.getFile(linked.id, signal)
      if (!signal.aborted) setPreviewTarget(file)
    } catch (reason) {
      if (signal.aborted) return
      const missing = reason instanceof api.StashError && reason.status === 404
      setLinkError(missing ? 'It may have been deleted, or it belongs to someone who has not shared it with you.' : errorCopy(reason).detail)
    }
  }, [])
  useEffect(() => {
    const controller = new AbortController()
    void showLinked(controller.signal)
    return () => controller.abort()
  }, [showLinked])

  const switchToLinked = () => {
    if (!elsewhere) return
    // The page starts again in the other workspace, and then opens the file.
    try { selectSessionWorkspace(elsewhere.team ? { teamId: elsewhere.team } : {}) } catch (reason) {
      if (!(reason instanceof WorkspaceSelectionError)) throw reason
      setElsewhere(undefined)
      setLinkError('You are not in the Team that it belongs to.')
    }
  }

  const closePreview = () => {
    setPreviewTarget(undefined)
    // The address keeps naming a file only while that file is open. It can also
    // name one in another workspace that is still to be opened.
    if (previewTarget && linkedFile(window.location.search)?.id === previewTarget.file_id) window.history.replaceState(window.history.state, '', window.location.pathname)
  }

  const setAgentAccess = async (file: StashFile) => {
    const allowed = file.agent_access === false
    try {
      const changed = await api.setAgentAccess(file.file_id, allowed)
      if (!mounted.current) return
      setFiles(current => current.map(item => item.file_id === file.file_id ? { ...item, agent_access: changed.agent_access } : item))
      setAnnouncement(allowed ? `Agents can use ${file.display_name}.` : `${file.display_name} is hidden from agents.`)
    } catch (reason) { if (mounted.current) setError(reason) }
  }

  const copyLink = async (file: StashFile) => {
    if (!file.open_url) return
    const result = await copyUri(value => navigator.clipboard.writeText(value), file.open_url)
    if (result.ok) setAnnouncement(result.announcement); else setError(result.error)
  }

  const restored = async (file: StashFile, message: string) => {
    if (!mounted.current) return
    setFiles(current => current.map(item => item.file_id === file.file_id ? { ...item, ...file } : item))
    setVersionsTarget(current => current?.file_id === file.file_id ? file : current)
    setAnnouncement(message)
    await reload.current(queryRef.current.trim(), undefined, true)
  }

  const failure = error ? errorCopy(error) : undefined
  const statsFailure = statsError ? errorCopy(statsError) : undefined
  const statsReady = !loading && !statsFailure && statsLoaded.current && stats
  const folderCount = folders.find(item => item.folder === folder)?.file_count
  const copy = async (file: StashFile) => { const result = await copyUri(value => navigator.clipboard.writeText(value), file.uri); if (result.ok) setAnnouncement(result.announcement); else setError(result.error) }
  const sortHeader = (key: SortKey, label: string) => <button type="button" className="ws-sort" onClick={() => { if (sort === key) setAscending((value) => !value); else { setSort(key); setAscending(true) } }} aria-label={`Sort loaded files by ${label.toLowerCase()}`}>{label}{sort === key ? ascending ? ' ↑' : ' ↓' : ''}</button>
  return <>
    <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Stash' }]} />
    <div className="orbit-page" data-workspace-page="stash">
    <span className="sr-only" role="status" aria-live="polite">{announcement}</span>
    <OrbitPageHead eyebrow="Workspace" title="Stash" sub="Files that you and your agents saved, in folders. Share them with people or teams." actions={<OrbitButton tone="primary" icon={<Upload />} onClick={() => input.current?.click()}>Upload</OrbitButton>} />
    <input ref={input} type="file" multiple className="sr-only" tabIndex={-1} aria-hidden="true" onChange={event => acceptFiles(event.target.files || [])}/>
    {failure ? <div role="alert" className="orbit-banner ws-alert"><span><b>{failure.title}</b> <span className="orbit-muted">{failure.detail}</span></span><span style={{ marginLeft: 'auto' }}><OrbitButton icon={<RefreshCw />} onClick={() => void load(query.trim())}>Retry</OrbitButton></span></div> : null}
    {statsFailure ? <OrbitBanner title="Storage statistics unavailable." action={<OrbitButton icon={<RefreshCw />} onClick={() => void load(query.trim(), undefined, true)}>Retry stats</OrbitButton>}>{unread ? null : 'Your files remain usable. '}{statsFailure.detail}</OrbitBanner> : null}
    {elsewhere ? <OrbitBanner title="This file belongs to another team or person." action={<OrbitButton onClick={switchToLinked}>Open it there</OrbitButton>}>{elsewhere.team ? `It is in the Stash of the Team ${elsewhere.team}.` : 'It is in your personal Stash.'}</OrbitBanner> : null}
    {linkError ? <OrbitBanner title="The linked file could not be opened." action={<OrbitButton onClick={() => setLinkError(undefined)}>Dismiss</OrbitButton>}>{linkError}</OrbitBanner> : null}
    <OrbitToolbar search={query} onSearch={setQuery} placeholder="Search the stash" chips={[{ id: 'all', label: 'All' }, { id: 'yours', label: 'Yours' }, { id: 'agents', label: 'Agents' }, { id: 'shared', label: 'Shared' }]} active={chip} onChip={(id) => { const next = id as StashChip; if (next === 'yours' || next === 'agents') selectFolder(undefined); setChip(next) }} beside={
      <span role="group" aria-label="Search in" className="ws-search-in">
        {([['name', 'Names'], ['content', 'Contents']] as const).map(([id, label]) => <button key={id} type="button" aria-pressed={searchIn === id} onClick={() => {
          if (id === searchIn) return
          // The page after these files belongs to the search before.
          if (query.trim()) setNextCursor(null)
          setSearchIn(id)
        }}>{label}</button>)}
      </span>
    }>
      {statsReady ? <span className="orbit-muted" style={{ fontSize: 12.5 }} data-stash-stats><span data-stash-stat="files" data-value={stats.owned_file_count}>{stats.owned_file_count} {stats.owned_file_count === 1 ? 'file' : 'files'}</span> · <span data-stash-stat="size">{bytes(stats.owned_committed_bytes)}</span> · <span data-stash-stat="shared">{stats.owned_shared_file_count} shared</span></span> : null}
      {statsReady && stats.quota_bytes ? <StashUsage used={stats.quota_used_bytes ?? stats.owned_committed_bytes} quota={stats.quota_bytes}/> : null}
    </OrbitToolbar>
    <div className="ws-folders">
      <label>Folder<select aria-label="Document folder" value={folder === undefined ? 'all' : `folder:${folder}`} onChange={event => selectFolder(event.target.value === 'all' ? undefined : event.target.value.slice(7))}><option value="all">All files</option><option value="folder:">Unfiled</option>{folders.filter(item => item.folder).map(item => <option key={item.folder} value={`folder:${item.folder}`}>{item.folder} ({item.file_count})</option>)}{folder && !folders.some(item => item.folder === folder) ? <option value={`folder:${folder}`}>{folder}</option> : null}</select></label>
      <form onSubmit={event => { event.preventDefault(); selectFolder(folderDraft.trim()); setFolderDraft('') }}><label>Open a repo or folder<input value={folderDraft} onChange={event => setFolderDraft(event.target.value)} placeholder="dinglebear-ai/labby" maxLength={1024}/></label><OrbitButton type="submit" disabled={!folderDraft.trim()}>Open folder</OrbitButton></form>
      {folderCursor !== null ? <OrbitButton tone="ghost" disabled={loadingFolders} onClick={loadMoreFolders}>More folders</OrbitButton> : null}
      {folderError ? <span role="status" style={{ color: 'var(--aurora-warn)' }}>The list of folders is not available. <OrbitButton tone="ghost" onClick={() => void load(query.trim(), undefined, true)}>Retry folders</OrbitButton></span> : null}
      {folder && (folderCount || files.some(file => file.owned)) ? <OrbitButton icon={<Trash2 />} onClick={() => setDeletingFolder(true)}>Delete folder</OrbitButton> : null}
      {folder !== undefined ? <span style={{ flexBasis: '100%' }}>Uploads go to {folder || 'Unfiled'}. A folder appears once it has a file in it.</span> : null}
    </div>
    <button type="button" onClick={() => input.current?.click()} onDragOver={event => { event.preventDefault(); event.dataTransfer.dropEffect = 'copy' }} onDrop={event => { event.preventDefault(); acceptFiles(event.dataTransfer.files) }} className="ws-dropzone">
      <Upload size={16} aria-hidden="true"/><strong>Drop files here or browse</strong><span>agents read this over MCP as <code>stash://</code></span>
    </button>
    {uploads.length ? <div aria-label="Upload queue" className="orbit-card ws-card-body" style={{ paddingTop: 14, display: 'grid', gap: 8 }}>{uploads.map(item => <div key={item.id} className="flex items-center justify-between gap-3 text-sm"><span className="min-w-0 truncate text-aurora-text-primary">{item.file.name} — {item.status}{item.detail ? `: ${item.detail}` : ''}</span>{item.status === 'uploading' ? <Button variant="ghost" size="sm" onClick={() => item.abort?.abort()}><X/>Cancel</Button> : item.status === 'pending' ? <Button variant="ghost" size="sm" onClick={() => setUploads(current => current.map(value => value.id === item.id ? { ...value, status: 'canceled', detail: 'Canceled' } : value))}><X/>Cancel</Button> : item.status === 'failed' || item.status === 'canceled' ? <Button variant="outline" size="sm" onClick={() => setUploads(current => current.map(value => value.id === item.id ? { ...value, status: 'pending', detail: undefined } : value))}><RefreshCw/>Retry upload</Button> : null}</div>)}</div> : null}
    <section className="orbit-card orbit-table-wrap">
      <div className="orbit-tbl" style={{ minWidth: 640 }}>
        <div className="orbit-th" style={{ gridTemplateColumns: COLUMNS }}>{sortHeader('name', 'File')}{sortHeader('size', 'Size')}<span>Access</span>{sortHeader('added', 'When')}<span/></div>
        {loading ? <div role="status" className="orbit-empty">Loading your files…</div> : unread && files.length === 0 ? <div className="orbit-empty">Your files could not be read.</div> : visibleFiles.length === 0 ? <div className="orbit-empty"><Inbox className="mx-auto size-8"/><strong className="mt-3 block text-aurora-text-primary">{searching === 'content' ? 'No file contains these words' : query || chip !== 'all' ? 'No matches on this page' : 'Your Stash is empty'}</strong><p className="mt-1">{query || chip !== 'all' ? (nextCursor ? 'More files are available to search.' : searching === 'content' ? 'Only text files up to 512 KB are searched inside. Try other words, or search names.' : 'Try another filename or filter.') : 'Upload a file to make it available to your agents.'}</p></div> : visibleFiles.map(file => <FileRow key={file.file_id} file={file} onDelete={() => setDeleteTarget(file)} onManage={() => setManageTarget(file)} onDownload={() => download(file)} onCopy={() => copy(file)} onPreview={() => setPreviewTarget(file)} onPublicLinks={() => setLinksTarget(file)} onCopyLink={() => void copyLink(file)} onAgentAccess={() => void setAgentAccess(file)} onVersions={() => setVersionsTarget(file)} onCompare={() => setCompareTarget(file)}/>)}
      </div>
    </section>
    {nextCursor && !loading ? <OrbitButton className="mx-auto" disabled={loadingMore} onClick={() => void load(query.trim(), nextCursor)}>{loadingMore ? 'Loading…' : 'Load more'}</OrbitButton> : null}
    </div>
    <ActionConfirmationDialog open={Boolean(deleteTarget)} onOpenChange={open => { if (!open) { setDeleteTarget(undefined); setDeleteError(undefined) } }} title="Delete this file?" description={`This deletes ${deleteTarget?.display_name || 'the file'}${deleteTarget?.version_count ? `, its ${olderCopies(deleteTarget.version_count)},` : ''} for good. Nobody it was shared with can open it any more.`} confirmLabel="Delete file" busy={busyDelete} error={deleteError ? errorCopy(deleteError) : undefined} onConfirm={() => void remove()}/>
    <ActionConfirmationDialog open={deletingFolder} onOpenChange={open => { if (!open) { setDeletingFolder(false); setDeleteError(undefined) } }} title={`Delete everything in ${folder}?`} description={`This deletes all your files in this folder${folderCount ? `, which holds ${folderCount} ${folderCount === 1 ? 'file' : 'files'}` : ''} for good. Nobody they were shared with can open them any more. Files in folders inside it stay, and so do files that others shared with you.`} confirmLabel="Delete folder" busy={busyDelete} error={deleteError ? errorCopy(deleteError) : undefined} onConfirm={() => void removeFolder()}/>
    <StashPreviewDialog file={previewTarget} onClose={closePreview} onDownload={file => void download(file)} onCopyLink={file => void copyLink(file)}/>
    {linksTarget ? <StashPublicLinksDialog key={linksTarget.file_id} file={linksTarget} onClose={() => setLinksTarget(undefined)}/> : null}
    {versionsTarget ? <StashVersionsDialog key={versionsTarget.file_id} file={versionsTarget} onClose={() => setVersionsTarget(undefined)} onRestored={restored}/> : null}
    {compareTarget ? <StashCompareDialog key={compareTarget.file_id} file={compareTarget} files={files} onClose={() => setCompareTarget(undefined)}/> : null}
    <ManageDialog file={manageTarget} onClose={() => setManageTarget(undefined)} onChanged={async message => { setAnnouncement(message); await load(query.trim(), undefined, true) }} onError={setError}/>
  </>
}

/** How much of the storage quota is used, and whether that is a lot. */
function StashUsage({ used, quota }: { used: number; quota: number }) {
  const share = used / quota
  const percent = share > 0 && share < 0.01 ? 'Under 1%' : `${Math.min(100, Math.floor(share * 100))}%`
  return <span className="orbit-muted ws-usage" data-stash-stat="quota"><span className="w-24 shrink-0"><OrbitMeter value={used} max={quota} tone={share >= 0.95 ? 'error' : share >= 0.8 ? 'warn' : 'accent'}/></span>{percent} of {bytes(quota)} used</span>
}

function FileRow({ file, onDelete, onManage, onDownload, onCopy, onPreview, onVersions, onCompare, onPublicLinks, onCopyLink, onAgentAccess }: { file: StashFile; onPublicLinks: () => void; onCopyLink: () => void; onAgentAccess: () => void; onDelete: () => void; onManage: () => void; onDownload: () => Promise<void>; onCopy: () => Promise<void>; onPreview: () => void; onVersions: () => void; onCompare: () => void }) {
  const added = new Date(file.created_at * 1000)
  const picture = canPreview(file)
  const opens = shownAs(file)
  const hidden = file.owned && file.agent_access === false
  const copies = file.owned ? file.version_count ?? 0 : 0
  const origin = [file.folder, file.saved_by && `Saved by ${file.saved_by}`, copies > 0 && olderCopies(copies), hidden && 'Hidden from agents'].filter(Boolean).join(' · ')
  return <article className="orbit-tr" style={{ gridTemplateColumns: COLUMNS, cursor: 'default' }} aria-label={file.display_name}>
    <span className="orbit-td"><OrbitCellName icon={picture ? <StashThumbnail file={file} icon={fileIcon(file.display_name)}/> : fileIcon(file.display_name)}><span className="ws-name-stack">{opens ? <button type="button" className="ws-open" onClick={onPreview} aria-label={`Preview ${file.display_name}`}>{file.display_name}</button> : <span>{file.display_name}</span>}{origin ? <span className="orbit-muted" style={{ fontSize: 11, fontWeight: 500 }} title={origin}>{origin}</span> : null}{file.snippet ? <span className="ws-snippet">{file.snippet}</span> : null}<button type="button" aria-label={`Copy URI for ${file.display_name}`} onClick={() => void onCopy()} title="Copy link" className="ws-uri"><code>{file.uri}</code><Copy size={10} aria-hidden="true"/></button></span></OrbitCellName></span>
    <span className="orbit-td orbit-muted">{bytes(file.size_bytes)}</span>
    <span className="orbit-td" style={{ color: file.owned ? 'var(--aurora-text-muted)' : 'var(--aurora-success)' }}>{file.owned ? 'Owner' : 'Shared with you'}</span>
    <time className="orbit-td orbit-muted" dateTime={added.toISOString()} title={file.expires_at ? `${added.toLocaleString()}, deletes itself ${new Date(file.expires_at * 1000).toLocaleString()}` : added.toLocaleString()}>{addedLabel(file.created_at)}{file.expires_at ? ' · temporary' : ''}</time>
    <span className="orbit-td orbit-td-trail"><DropdownMenu><DropdownMenuTrigger asChild><button type="button" className="orbit-icon-btn" aria-label={`Actions for ${file.display_name}`}><MoreHorizontal size={16} aria-hidden="true"/></button></DropdownMenuTrigger><DropdownMenuContent align="end">{opens ? <DropdownMenuItem onClick={onPreview}><Eye size={13}/>Preview</DropdownMenuItem> : null}{picture ? <DropdownMenuItem onClick={onCompare}><Columns2 size={13}/>Compare with…</DropdownMenuItem> : null}<DropdownMenuItem asChild><a aria-label={`Download ${file.display_name}`} href={api.downloadUrl(file.file_id)} download={file.display_name} onClick={(event) => { event.preventDefault(); void onDownload() }}><Download size={13}/>Download</a></DropdownMenuItem><DropdownMenuItem onClick={() => void onCopy()}><Copy size={13}/>Copy URI</DropdownMenuItem>{file.open_url ? <DropdownMenuItem onClick={onCopyLink}><Link2 size={13}/>Copy link</DropdownMenuItem> : null}{file.owned ? <><DropdownMenuItem onClick={onManage}><Pencil size={13}/>Manage file</DropdownMenuItem><DropdownMenuItem onClick={onPublicLinks}><Globe size={13}/>Public links</DropdownMenuItem>{file.agent_access === undefined ? null : <DropdownMenuItem onClick={onAgentAccess}><Bot size={13}/>{hidden ? 'Let agents use it' : 'Hide from agents'}</DropdownMenuItem>}{copies > 0 ? <DropdownMenuItem onClick={onVersions}><History size={13}/>Older copies ({copies})</DropdownMenuItem> : null}<DropdownMenuSeparator/><DropdownMenuItem onClick={onDelete} variant="destructive"><Trash2 size={13}/>Delete</DropdownMenuItem></> : null}</DropdownMenuContent></DropdownMenu></span>
  </article>
}

export function ManageDialog({ file, onClose, onChanged, onError }: { file?: StashFile; onClose: () => void; onChanged: (message: string) => Promise<void>; onError: (error: unknown) => void }) {
  const [folder, setFolder] = useState('');
  const [name, setName] = useState(''); const [grants, setGrants] = useState<StashGrant[]>([]); const [grantsRead, setGrantsRead] = useState<'loading' | 'ready' | 'failed'>('loading'); const [grantCursor, setGrantCursor] = useState<string | null>(null); const [busy, setBusy] = useState(false); const [localError, setLocalError] = useState<unknown>(); const grantGeneration = useRef(0); const [recipientQuery, setRecipientQuery] = useState(''); const [recipients, setRecipients] = useState<Array<{ principal_id: string; display_name: string }>>([]); const recipientGeneration = useRef(0)
  const loadGrants = useCallback(async (target: StashFile, cursor?: string, signal?: AbortSignal) => { const current = ++grantGeneration.current; try { const page = await api.listGrants(target.file_id, signal, cursor); if (acceptGrantPage(grantGeneration.current, current, file?.file_id, target.file_id)) { setGrants(previous => mergeGrants(previous, page.grants, Boolean(cursor))); setGrantCursor(page.next_cursor); setGrantsRead('ready') } } catch (error) { if (!(error instanceof DOMException && error.name === 'AbortError')) { if (grantGeneration.current === current) setGrantsRead('failed'); onError(error) } } }, [file?.file_id, onError])
  useEffect(() => { setFolder(file?.folder || ''); setName(file?.display_name || ''); setGrants([]); setGrantsRead('loading'); setGrantCursor(null); setRecipientQuery(''); setRecipients([]); setLocalError(undefined); recipientGeneration.current += 1; if (!file) return; const controller = new AbortController(); void loadGrants(file, undefined, controller.signal); return () => { grantGeneration.current += 1; controller.abort() } }, [file, loadGrants])
  useEffect(() => { setRecipients([]); const normalized = recipientQuery.trim(); if (normalized.length < 3 || !file) return; const responseGeneration = ++recipientGeneration.current; const responseFile = file.file_id; const controller = new AbortController(); const timer = window.setTimeout(() => { api.searchRecipients(normalized, controller.signal).then(values => { if (acceptRecipientSearch(recipientGeneration.current, responseGeneration, file.file_id, responseFile, recipientQuery, normalized)) setRecipients(values) }).catch(error => { if (!(error instanceof DOMException && error.name === 'AbortError')) onError(error) }) }, 250); return () => { window.clearTimeout(timer); recipientGeneration.current += 1; controller.abort() } }, [file, recipientQuery, onError])
  const filename = useRef<HTMLInputElement>(null)
  if (!file) return null
  // The row menu that opens this takes focus back from an `autoFocus` field, and the first stop here is the scroll area.
  const focusFilename = (event: Event) => { event.preventDefault(); filename.current?.focus() }
  const run = async (operation: () => Promise<unknown>, message: string) => { setBusy(true); setLocalError(undefined); try { await operation(); await onChanged(message); onClose() } catch (error) { setLocalError(error) } finally { setBusy(false) } }
  const failure = localError ? errorCopy(localError) : undefined
  return <Dialog open onOpenChange={open => { if (!open && !busy) onClose() }}><DialogContent onOpenAutoFocus={focusFilename} className="border-aurora-border-strong bg-aurora-panel-medium"><DialogTitle>Manage {file.display_name}</DialogTitle><DialogDescription>Rename, move, or manage read access.</DialogDescription><div role="region" aria-label="File details" tabIndex={0} className="aurora-scrollbar flex min-h-0 flex-col gap-4 overflow-y-auto overscroll-contain pr-1 focus-visible:outline-2 focus-visible:outline-aurora-accent-primary [&>*]:shrink-0">{failure ? <div role="alert" className="rounded-aurora-1 border border-aurora-error/35 bg-aurora-error/5 p-3"><strong className="text-sm text-aurora-error">{failure.title}</strong><p className="mt-1 text-xs text-aurora-text-muted">{failure.detail}</p></div> : null}<label className="text-xs font-semibold text-aurora-text-muted">Filename<input ref={filename} value={name} onChange={event => setName(event.target.value)} className="mt-2 h-10 w-full rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface px-3 text-sm text-aurora-text-primary"/></label><Button disabled={busy || !name.trim() || name === file.display_name} onClick={() => void run(() => api.renameFile(file.file_id, name.trim()), `${file.display_name} renamed.`)}><Pencil/>Rename</Button><label className="text-xs font-semibold text-aurora-text-muted">Folder<input value={folder} onChange={event => setFolder(event.target.value)} placeholder="Unfiled" maxLength={1024} className="mt-2 h-10 w-full rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface px-3 text-sm text-aurora-text-primary"/></label><Button disabled={busy || folder === (file.folder || '')} variant="outline" onClick={() => void run(() => api.moveFile(file.file_id, folder), `${file.display_name} moved.`)}>Move to folder</Button><div className="border-t border-aurora-border-subtle pt-4"><label className="text-xs font-semibold text-aurora-text-muted">Find a recipient<input value={recipientQuery} onChange={event => setRecipientQuery(event.target.value)} placeholder="Type at least 3 characters" className="mt-2 h-10 w-full rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface px-3 text-sm text-aurora-text-primary"/></label>{recipients.length ? <ul aria-label="Recipient results" className="mt-2 divide-y divide-aurora-border-subtle">{recipients.map(recipient => <li key={recipient.principal_id} className="flex items-center justify-between py-2"><span className="text-sm text-aurora-text-primary">{recipient.display_name}</span><Button size="sm" variant="outline" disabled={busy} onClick={() => { const selected = selectedRecipientId(recipients, recipient.principal_id); if (selected) void run(() => api.createGrant(file.file_id, selected), `Shared with ${recipient.display_name}.`) }}>Share</Button></li>)}</ul> : null}</div>{grants.length ? <div><h3 className="text-xs font-semibold text-aurora-text-muted">Shared with</h3><ul className="mt-2 divide-y divide-aurora-border-subtle">{grants.map(grant => <li key={grant.grant_id} className="flex items-center justify-between gap-3 py-2"><code className="truncate text-xs text-aurora-text-primary">{grant.grantee_principal_id}</code><Button size="sm" variant="ghost" disabled={busy} onClick={() => void run(() => api.revokeGrant(file.file_id, grant.grant_id), `Access revoked for ${file.display_name}.`)}>Revoke</Button></li>)}</ul>{grantCursor ? <Button variant="outline" size="sm" disabled={busy} onClick={() => void loadGrants(file, grantCursor)}>Show more</Button> : null}</div> : <p role="status" className="text-xs text-aurora-text-muted">{grantsRead === 'ready' ? 'Not shared with anyone.' : grantsRead === 'failed' ? 'Labby could not check who has access, so this file may still be shared.' : 'Loading who has access…'}</p>}</div></DialogContent></Dialog>
}
