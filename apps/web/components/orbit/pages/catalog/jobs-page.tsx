'use client'

import * as React from 'react'
import { Loader2, MoreHorizontal, RefreshCw, RotateCcw, Workflow } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { cancelDepotIngestJob, depotIngestJobs, retryDepotIngestJob, type DepotIngestJob } from '@/lib/api/depot-client'
import { getErrorMessage } from '@/lib/utils'
import { catalogAge } from './catalog-tile'

type JobChip = 'all' | 'running' | 'failed'

const RUNNING = ['queued', 'pending', 'running', 'started']
const FAILED = ['failed', 'cancelled', 'canceled']

export function jobStatus(job: DepotIngestJob): { label: string; tone: OrbitTone; chip: Exclude<JobChip, 'all'> | 'done' } {
  const status = job.status.toLowerCase()
  if (RUNNING.includes(status)) return { label: status === 'queued' || status === 'pending' ? 'Queued' : 'Running', tone: 'accent', chip: 'running' }
  if (FAILED.includes(status)) return { label: status === 'failed' ? 'Failed' : 'Cancelled', tone: status === 'failed' ? 'error' : 'neutral', chip: 'failed' }
  return { label: status === 'succeeded' || status === 'completed' ? 'OK' : job.status, tone: 'success', chip: 'done' }
}

export function jobDuration(job: DepotIngestJob): string {
  const start = Date.parse(job.startedAt ?? job.createdAt ?? '')
  const end = Date.parse(job.finishedAt ?? '')
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return '—'
  const seconds = Math.round((end - start) / 1000)
  if (seconds < 60) return `${seconds} s`
  const minutes = Math.floor(seconds / 60)
  return minutes < 60 ? `${minutes} min ${seconds % 60} s` : `${Math.floor(minutes / 60)} h ${minutes % 60} min`
}

/** Catalog · Manage · Jobs: durable ingest and scheduled-refresh jobs. */
export function CatalogJobsPage() {
  const [jobs, setJobs] = React.useState<DepotIngestJob[]>([])
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [busy, setBusy] = React.useState<string | null>(null)
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<JobChip>('all')
  const [detail, setDetail] = React.useState<DepotIngestJob | null>(null)

  const load = React.useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    try {
      const next = await depotIngestJobs(100, signal)
      if (signal?.aborted) return
      setJobs(next)
      setError(null)
    } catch (cause) {
      if (!signal?.aborted) setError(getErrorMessage(cause, 'Ingest jobs are unavailable.'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [])

  React.useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  const mutate = async (key: string, success: string, action: () => Promise<unknown>) => {
    setBusy(key)
    try {
      await action()
      toast.success(success)
      await load()
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'Job operation failed.'))
    } finally {
      setBusy(null)
    }
  }

  const needle = filter.trim().toLowerCase()
  const rows = jobs.filter(job => (chip === 'all' || jobStatus(job).chip === chip) && (!needle || `${job.id} ${job.kind ?? ''} ${job.status}`.toLowerCase().includes(needle)))
  const count = (value: JobChip) => jobs.filter(job => jobStatus(job).chip === value).length

  const columns: OrbitColumn<DepotIngestJob>[] = [
    { id: 'job', label: 'Job', width: '1.8fr', render: job => <OrbitCellName icon={<Workflow />} mono>{job.id}</OrbitCellName> },
    { id: 'kind', label: 'Kind', width: '1fr', render: job => <span className="orbit-muted">{job.kind ?? 'unknown'}</span> },
    { id: 'status', label: 'Status', width: '1fr', render: job => { const status = jobStatus(job); return <OrbitBadge tone={status.tone} pulse={status.chip === 'running'}>{status.label}</OrbitBadge> } },
    { id: 'took', label: 'Took', width: '.7fr', render: job => <span className="orbit-muted" title={`Started ${catalogAge(job.startedAt ?? job.createdAt)}`}>{jobDuration(job)}</span> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Jobs' }]} />
      <div className="orbit-page" data-catalog-page="jobs">
        <OrbitPageHead
          eyebrow="Catalog · Manage"
          title="Jobs"
          sub="Ingest, publish and lifecycle jobs. Failed ones can be retried."
        />
        {error ? <OrbitBanner title="Ingest history unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter jobs"
          chips={[{ id: 'all', label: 'All', count: jobs.length }, { id: 'running', label: 'Running', count: count('running') }, { id: 'failed', label: 'Failed', count: count('failed') }]}
          active={chip}
          onChip={id => setChip(id as JobChip)}>
          <OrbitButton tone="ghost" aria-label="Refresh" title="Refresh" icon={loading ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={loading} onClick={() => void load()} />
        </OrbitToolbar>
        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={job => job.id}
          rowLabel={job => `${job.kind ?? 'Job'} ${job.id}, ${jobStatus(job).label}`}
          onOpen={setDetail}
          minWidth={680}
          empty={loading ? 'Loading jobs…' : error && jobs.length === 0 ? 'Ingest jobs could not be loaded.' : jobs.length === 0 ? 'No recent ingest jobs.' : undefined}
          trailing={job => {
            const status = job.status.toLowerCase()
            const retryable = FAILED.includes(status)
            const cancellable = RUNNING.includes(status)
            return (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <button type="button" className="orbit-icon-btn" aria-label={`Actions for job ${job.id}`} disabled={busy?.endsWith(job.id)}><MoreHorizontal size={16} aria-hidden="true" /></button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end">
                  <DropdownMenuItem onClick={() => setDetail(job)}>Details</DropdownMenuItem>
                  {retryable ? <DropdownMenuItem onClick={() => void mutate('retry-' + job.id, 'Retry queued', () => retryDepotIngestJob(job.id))}><RotateCcw className="size-3.5" />Retry job</DropdownMenuItem> : null}
                  {cancellable ? <DropdownMenuItem variant="destructive" onClick={() => void mutate('cancel-' + job.id, 'Cancellation requested', () => cancelDepotIngestJob(job.id))}>Cancel job</DropdownMenuItem> : null}
                </DropdownMenuContent>
              </DropdownMenu>
            )
          }}
        />
      </div>
      <Dialog open={Boolean(detail)} onOpenChange={open => { if (!open) setDetail(null) }}>
        <DialogContent className="max-w-2xl">
          {detail ? <>
            <DialogHeader><DialogTitle className="font-mono text-base">{detail.id}</DialogTitle><DialogDescription>{detail.kind ?? 'Ingest job'} · {jobStatus(detail).label}</DialogDescription></DialogHeader>
            <dl className="grid grid-cols-[120px_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm">
              <dt className="text-aurora-text-muted">Created</dt><dd>{detail.createdAt ? new Date(detail.createdAt).toLocaleString() : '—'}</dd>
              <dt className="text-aurora-text-muted">Started</dt><dd>{detail.startedAt ? new Date(detail.startedAt).toLocaleString() : '—'}</dd>
              <dt className="text-aurora-text-muted">Finished</dt><dd>{detail.finishedAt ? new Date(detail.finishedAt).toLocaleString() : '—'}</dd>
            </dl>
            {detail.error !== undefined && detail.error !== null ? <pre className="max-h-48 overflow-auto rounded-aurora-1 border border-aurora-border-subtle bg-aurora-control-surface p-3 text-xs text-aurora-error">{JSON.stringify(detail.error, null, 2)}</pre> : null}
            {detail.result !== undefined && detail.result !== null ? <pre className="max-h-72 overflow-auto rounded-aurora-1 border border-aurora-border-subtle bg-aurora-control-surface p-3 text-xs text-aurora-text-muted">{JSON.stringify(detail.result, null, 2)}</pre> : null}
          </> : null}
        </DialogContent>
      </Dialog>
    </>
  )
}
