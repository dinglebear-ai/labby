'use client'

import * as React from 'react'
import { FileArchive, Loader2, MoreHorizontal, Trash2, Upload } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { controlPlaneAction, uploadArtifactBytes } from '@/lib/api/artifact-control-client'
import { ArtifactUploadWorkflowError, runArtifactUpload, type ArtifactUploadStage } from '@/lib/api/artifact-upload-workflow'
import { getErrorMessage } from '@/lib/utils'
import { createConnectionResolver } from './artifact-connection'
import { catalogAge } from './catalog-tile'

type JsonObject = Record<string, unknown>

/** An upload started from this page. The catalog API has no upload listing, so the table holds this session's uploads only. */
export type SessionUpload = {
  id: string
  filename: string
  size: number
  startedAt: string
  state: { kind: 'running'; stage: ArtifactUploadStage | 'resolving the authority' } | { kind: 'queued'; jobId?: string } | { kind: 'failed'; stage: string; message: string } | { kind: 'deleted' }
}

export function uploadStatus(upload: SessionUpload): { label: string; tone: OrbitTone } {
  switch (upload.state.kind) {
    case 'running': return { label: 'Uploading', tone: 'accent' }
    case 'queued': return { label: 'Ingest queued', tone: 'success' }
    case 'failed': return { label: 'Failed', tone: 'error' }
    case 'deleted': return { label: 'Deleted', tone: 'neutral' }
  }
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}

function objectAt(value: unknown, key: string): JsonObject | null {
  if (!value || typeof value !== 'object') return null
  const candidate = (value as JsonObject)[key]
  return candidate && typeof candidate === 'object' && !Array.isArray(candidate) ? candidate as JsonObject : null
}

function stringAt(value: JsonObject | null, ...keys: string[]) {
  for (const key of keys) if (typeof value?.[key] === 'string') return value[key] as string
  return ''
}

/** Catalog · Manage · Uploads: skill archives and marketplace JSON uploaded for ingest. */
export function CatalogUploadsPage() {
  const [uploads, setUploads] = React.useState<SessionUpload[]>([])
  const [filter, setFilter] = React.useState('')
  const [dialogOpen, setDialogOpen] = React.useState(false)
  const [file, setFile] = React.useState<File | null>(null)
  const [namespace, setNamespace] = React.useState('uploads')
  const [busy, setBusy] = React.useState(false)
  const [resolveConnection] = React.useState(createConnectionResolver)

  const patch = (id: string, state: SessionUpload['state']) => setUploads(current => current.map(item => item.id === id ? { ...item, state } : item))

  const start = async () => {
    if (!file || busy) return
    const localId = `local-${crypto.randomUUID()}`
    let rowId = localId
    setBusy(true)
    setDialogOpen(false)
    setUploads(current => [{ id: localId, filename: file.name, size: file.size, startedAt: new Date().toISOString(), state: { kind: 'running', stage: 'resolving the authority' } }, ...current])
    try {
      const connectionId = await resolveConnection()
      const withConnection = (params: object) => ({ ...params, ...(connectionId ? { connection_id: connectionId } : {}) })
      const job = await runArtifactUpload({
        file,
        namespace,
        create: filename => controlPlaneAction<JsonObject>('uploads', 'uploads.create', withConnection({ filename })),
        uploadId: created => stringAt(objectAt(created, 'upload'), 'id', 'uploadId'),
        putBytes: (uploadId, bytes) => uploadArtifactBytes(uploadId, bytes, connectionId || undefined),
        startJob: params => controlPlaneAction<JsonObject>('jobs', 'jobs.start', withConnection(params)),
        onCreated: (_created, uploadId) => {
          rowId = uploadId
          setUploads(current => current.map(item => item.id === localId ? { ...item, id: uploadId, state: { kind: 'running', stage: 'uploading bytes' } } : item))
        },
      })
      patch(rowId, { kind: 'queued', jobId: stringAt(objectAt(job, 'job') ?? (job as JsonObject), 'id', 'jobId') || undefined })
      toast.success('Upload stored and ingestion queued')
      setFile(null)
    } catch (cause) {
      const stage = cause instanceof ArtifactUploadWorkflowError ? cause.stage : 'uploading the artifact'
      const message = getErrorMessage(cause, `Failed while ${stage}.`)
      patch(rowId, { kind: 'failed', stage, message })
      toast.error(rowId !== localId ? `${message} Upload ${rowId} remains available to delete before retrying.` : message)
    } finally {
      setBusy(false)
    }
  }

  const remove = async (upload: SessionUpload) => {
    try {
      const connectionId = await resolveConnection()
      await controlPlaneAction('uploads', 'uploads.delete', { id: upload.id, ...(connectionId ? { connection_id: connectionId } : {}) })
      patch(upload.id, { kind: 'deleted' })
      toast.success('Upload deleted')
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'Upload could not be deleted.'))
    }
  }

  const needle = filter.trim().toLowerCase()
  const rows = uploads.filter(upload => !needle || upload.filename.toLowerCase().includes(needle))

  const columns: OrbitColumn<SessionUpload>[] = [
    { id: 'file', label: 'File', width: '1.8fr', render: upload => <OrbitCellName icon={<FileArchive />} mono>{upload.filename}</OrbitCellName> },
    { id: 'size', label: 'Size', width: '.8fr', render: upload => <span className="orbit-muted">{formatBytes(upload.size)}</span> },
    { id: 'status', label: 'Status', width: '1fr', render: upload => { const status = uploadStatus(upload); return <span title={upload.state.kind === 'failed' ? `${upload.state.stage}: ${upload.state.message}` : upload.state.kind === 'running' ? upload.state.stage : undefined}><OrbitBadge tone={status.tone} pulse={upload.state.kind === 'running'}>{status.label}</OrbitBadge></span> } },
    { id: 'uploaded', label: 'Uploaded', width: '.8fr', render: upload => <span className="orbit-muted">{catalogAge(upload.startedAt)}</span> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Uploads' }]} />
      <div className="orbit-page" data-catalog-page="uploads">
        <OrbitPageHead
          eyebrow="Catalog · Manage"
          title="Uploads"
          sub="Skill archives and marketplace JSON you uploaded for ingest."
          actions={<OrbitButton tone="primary" icon={busy ? <Loader2 className="animate-spin" /> : <Upload />} disabled={busy} onClick={() => setDialogOpen(true)}>Upload</OrbitButton>}
        />
        <OrbitBanner title="Showing this session’s uploads.">The catalog API does not list past uploads yet. Ingest results appear under Jobs.</OrbitBanner>
        <OrbitToolbar search={filter} onSearch={setFilter} placeholder="Filter uploads" chips={[{ id: 'all', label: 'All', count: uploads.length }]} active="all" />
        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={upload => upload.id}
          rowLabel={upload => `${upload.filename}, ${uploadStatus(upload).label}`}
          minWidth={620}
          empty={uploads.length === 0 ? 'No uploads in this session. Upload a skill archive or marketplace JSON to start an ingest.' : undefined}
          trailing={upload => upload.id.startsWith('local-') || upload.state.kind === 'deleted' || upload.state.kind === 'running' ? null : (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${upload.filename}`}><MoreHorizontal size={16} aria-hidden="true" /></button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem asChild><a href="/jobs/">Open Jobs</a></DropdownMenuItem>
                <DropdownMenuItem variant="destructive" onClick={() => void remove(upload)}><Trash2 className="size-3.5" />Delete upload</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        />
      </div>
      <Dialog open={dialogOpen} onOpenChange={setDialogOpen}>
        <DialogContent className="max-w-md">
          <DialogHeader><DialogTitle>Upload for ingest</DialogTitle><DialogDescription>A skill archive is ingested into the namespace below; a marketplace JSON file is ingested as a marketplace source.</DialogDescription></DialogHeader>
          <div className="grid gap-3">
            <div className="grid gap-1.5"><Label htmlFor="catalog-upload-file">File</Label><Input id="catalog-upload-file" type="file" accept=".zip,.tar,.tgz,.gz,.json" onChange={event => setFile(event.target.files?.[0] ?? null)} /></div>
            <div className="grid gap-1.5"><Label htmlFor="catalog-upload-namespace">Namespace</Label><Input id="catalog-upload-namespace" value={namespace} onChange={event => setNamespace(event.target.value)} /></div>
          </div>
          <DialogFooter>
            <OrbitButton onClick={() => setDialogOpen(false)}>Cancel</OrbitButton>
            <OrbitButton tone="primary" icon={<Upload />} disabled={!file || !namespace.trim() || busy} onClick={() => void start()}>Upload</OrbitButton>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </>
  )
}
