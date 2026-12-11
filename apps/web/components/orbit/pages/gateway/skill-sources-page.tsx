'use client'

import * as React from 'react'
import { Brain, GitBranch, Loader2, MoreHorizontal, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { catalogAge } from '@/components/orbit/pages/catalog/catalog-tile'
import { formatCadence } from '@/components/orbit/pages/catalog/sources-page'
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { addSkillSource, listSkillSources, removeSkillSource, syncSkillSources, type SkillSource } from '@/lib/api/skill-sources-client'
import { getErrorMessage } from '@/lib/utils'

type SourceChip = 'all' | 'failing'

/** Source name rule enforced by the server: lowercase letters, digits and '-'. */
export const SOURCE_NAME_PATTERN = /^[a-z0-9][a-z0-9-]{0,63}$/
export const MIN_INTERVAL_SECS = 30

/** One status per source, in the Orbit badge vocabulary. */
export function skillSourceStatus(source: SkillSource): { label: string; tone: OrbitTone; failing: boolean } {
  if (source.syncing) return { label: 'Syncing', tone: 'accent', failing: false }
  if (source.last_error) return { label: source.commit ? 'Fetch failing' : 'Failing', tone: 'error', failing: true }
  if (!source.commit) return { label: 'Pending', tone: 'warn', failing: false }
  return { label: 'Synced', tone: 'success', failing: false }
}

/** Suggest a source name from a repository URL: `git@github.com:acme/agent-skills.git` → `agent-skills`. */
export function suggestSourceName(url: string): string {
  const last = url.trim().replace(/\/+$/, '').split(/[/:]/).pop() ?? ''
  return last.replace(/\.git$/, '').toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 64)
}

const EMPTY_FORM = { name: '', url: '', ref: '', path: '', interval: '' }

/** Validation for the add form; returns the first problem, or null. */
export function skillSourceFormError(form: typeof EMPTY_FORM, taken: readonly string[]): string | null {
  if (!form.url.trim()) return 'Enter the repository URL.'
  if (form.url.trim().startsWith('-')) return 'The URL cannot start with "-".'
  if (!SOURCE_NAME_PATTERN.test(form.name.trim())) return 'Name must be lowercase letters, digits or "-".'
  if (taken.includes(form.name.trim())) return 'A source with this name already exists.'
  if (form.interval.trim()) {
    const parsed = Number(form.interval)
    if (!Number.isInteger(parsed) || parsed < MIN_INTERVAL_SECS) return `Check interval must be a whole number of seconds, at least ${MIN_INTERVAL_SECS}.`
  }
  return null
}

/** Gateway · Skills: git repositories whose skills this gateway serves and keeps in sync. */
export function SkillSourcesPage() {
  const [sources, setSources] = React.useState<SkillSource[]>([])
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  const [busy, setBusy] = React.useState<string | null>(null)
  const [filter, setFilter] = React.useState('')
  const [chip, setChip] = React.useState<SourceChip>('all')
  const [detail, setDetail] = React.useState<SkillSource | null>(null)
  const [removing, setRemoving] = React.useState<SkillSource | null>(null)
  const [adding, setAdding] = React.useState(false)
  const [form, setForm] = React.useState(EMPTY_FORM)
  const [nameEdited, setNameEdited] = React.useState(false)

  const load = React.useCallback(async (signal?: AbortSignal) => {
    setLoading(true)
    try {
      const next = await listSkillSources(signal)
      if (signal?.aborted) return
      setSources(next)
      setError(null)
    } catch (cause) {
      if (!signal?.aborted) setError(getErrorMessage(cause, 'Unable to load skill sources.'))
    } finally {
      if (!signal?.aborted) setLoading(false)
    }
  }, [])

  React.useEffect(() => {
    const controller = new AbortController()
    void load(controller.signal)
    return () => controller.abort()
  }, [load])

  // While a fetch is in flight, poll so the badge settles without a manual refresh.
  const anySyncing = sources.some((source) => source.syncing)
  React.useEffect(() => {
    if (!anySyncing) return
    const timer = window.setInterval(() => void load(), 3000)
    return () => window.clearInterval(timer)
  }, [anySyncing, load])

  const run = async (key: string, action: () => Promise<SkillSource[]>, success: (next: SkillSource[]) => string) => {
    setBusy(key)
    try {
      const next = await action()
      const message = success(next)
      if (message) toast.success(message)
      await load()
      return true
    } catch (cause) {
      toast.error(getErrorMessage(cause, 'Skill source operation failed.'))
      return false
    } finally {
      setBusy(null)
    }
  }

  const syncOne = (source: SkillSource) => run('sync-' + source.name, () => syncSkillSources(source.name), (next) => {
    const updated = next.find((item) => item.name === source.name)
    if (updated?.last_error) {
      toast.error(`${source.name}: ${updated.last_error}`)
      return ''
    }
    return `${source.name} is up to date`
  })

  const syncAll = () => run('sync-all', () => syncSkillSources(), (next) => {
    const failed = next.filter((item) => item.last_error)
    if (failed.length) {
      toast.error(`${failed.length} of ${next.length} sources failed to fetch`)
      return ''
    }
    return `${next.length} sources up to date`
  })

  const formError = skillSourceFormError(form, sources.map((source) => source.name))
  const submit = async () => {
    if (formError) return
    const name = form.name.trim()
    const ok = await run('add', () => addSkillSource({
      name,
      url: form.url,
      ref: form.ref,
      path: form.path,
      interval_secs: form.interval.trim() ? Number(form.interval) : undefined,
    }), () => `Added ${name}; fetching now`)
    if (ok) {
      setAdding(false)
      setForm(EMPTY_FORM)
      setNameEdited(false)
      // The server starts the first fetch on its own; ask for it now so the
      // result shows up here without waiting for the schedule.
      void syncOne({ name } as SkillSource)
    }
  }

  const needle = filter.trim().toLowerCase()
  const rows = sources.filter((source) => {
    if (chip === 'failing' && !skillSourceStatus(source).failing) return false
    if (!needle) return true
    return [source.name, source.url, source.ref ?? '', ...source.skills].some((value) => value.toLowerCase().includes(needle))
  })
  const failingCount = sources.filter((source) => skillSourceStatus(source).failing).length
  const skillCount = sources.reduce((total, source) => total + source.skills.length, 0)
  const now = Date.now()

  const columns: OrbitColumn<SkillSource>[] = [
    { id: 'source', label: 'Repository', width: '1.8fr', render: (source) => <OrbitCellName icon={<GitBranch />} tone="pink"><span title={source.url}>{source.name}<span className="orbit-muted orbit-mono"> · {source.url}</span></span></OrbitCellName> },
    { id: 'status', label: 'Status', width: '1fr', render: (source) => { const status = skillSourceStatus(source); return <OrbitBadge tone={status.tone} pulse={source.syncing}>{status.label}</OrbitBadge> } },
    { id: 'skills', label: 'Skills', width: '.6fr', render: (source) => <span title={source.skills.join(', ')}>{source.skills.length}</span> },
    { id: 'commit', label: 'Commit', width: '.7fr', render: (source) => source.commit ? <span className="orbit-mono" title={source.commit}>{source.commit.slice(0, 10)}</span> : <span className="orbit-muted">—</span> },
    { id: 'synced', label: 'Checked', width: '.9fr', render: (source) => <span className="orbit-muted">{source.last_success_at ? catalogAge(source.last_success_at, now) : 'Never'}</span> },
    { id: 'cadence', label: 'Cadence', width: '.8fr', render: (source) => <span className="orbit-muted">{formatCadence(source.interval_secs)}</span> },
  ]

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Gateway' }, { label: 'Skills' }]} />
      <div className="orbit-page" data-orbit-gateway data-skill-sources-page>
        <OrbitPageHead
          eyebrow="Gateway"
          title="Skills"
          badge={sources.length ? { tone: failingCount ? 'error' : 'success', label: `${skillCount} skills from ${sources.length} ${sources.length === 1 ? 'repo' : 'repos'}` } : undefined}
          sub="Git repositories whose skills this gateway serves to every client. Labby checks each repo on its cadence and publishes new commits without a restart."
          actions={<>
            <OrbitButton icon={busy === 'sync-all' ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={busy !== null || sources.length === 0} onClick={() => void syncAll()}>Sync all</OrbitButton>
            <OrbitButton tone="primary" icon={<Plus />} onClick={() => setAdding(true)}>Add repository</OrbitButton>
          </>}
        />
        {error ? <OrbitBanner title="Skill sources are unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder="Filter repositories and skills"
          chips={[{ id: 'all', label: 'All', count: sources.length }, { id: 'failing', label: 'Failing', count: failingCount }]}
          active={chip}
          onChip={(id) => setChip(id as SourceChip)}>
          <OrbitButton tone="ghost" aria-label="Refresh" title="Refresh" icon={loading ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={loading} onClick={() => void load()} />
        </OrbitToolbar>
        <OrbitTable
          columns={columns}
          rows={rows}
          rowKey={(source) => source.name}
          rowLabel={(source) => `${source.name}, ${skillSourceStatus(source).label}`}
          onOpen={setDetail}
          empty={loading ? 'Loading skill sources…' : error && sources.length === 0 ? 'Skill sources could not be loaded.' : sources.length === 0 ? 'No repositories yet. Add one to serve its skills from this gateway.' : undefined}
          trailing={(source) => (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${source.name}`} disabled={busy !== null}><MoreHorizontal size={16} aria-hidden="true" /></button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onClick={() => setDetail(source)}>Details</DropdownMenuItem>
                <DropdownMenuItem onClick={() => void syncOne(source)}><RefreshCw className="size-3.5" />Sync now</DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem variant="destructive" onClick={() => setRemoving(source)}><Trash2 className="size-3.5" />Remove repository</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        />
      </div>

      <Dialog open={Boolean(detail)} onOpenChange={(open) => { if (!open) setDetail(null) }}>
        <DialogContent className="max-w-xl">
          {detail ? <>
            <DialogHeader><DialogTitle>{detail.name}</DialogTitle><DialogDescription className="break-all font-mono text-xs">{detail.url}</DialogDescription></DialogHeader>
            <dl className="grid grid-cols-[140px_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm">
              <dt className="text-aurora-text-muted">Ref</dt><dd className="font-mono text-xs">{detail.ref ?? 'default branch'}</dd>
              <dt className="text-aurora-text-muted">Path</dt><dd className="font-mono text-xs">{detail.path ?? 'skills/ or repository root'}</dd>
              <dt className="text-aurora-text-muted">Commit</dt><dd className="break-all font-mono text-xs">{detail.commit ?? 'Not fetched yet'}</dd>
              <dt className="text-aurora-text-muted">Cadence</dt><dd>{formatCadence(detail.interval_secs)}</dd>
              <dt className="text-aurora-text-muted">Last check</dt><dd>{detail.last_attempt_at ? new Date(detail.last_attempt_at).toLocaleString() : 'Never'}</dd>
              <dt className="text-aurora-text-muted">Last success</dt><dd>{detail.last_success_at ? new Date(detail.last_success_at).toLocaleString() : 'Never'}</dd>
              {detail.last_error ? <><dt className="text-aurora-text-muted">Last error</dt><dd className="break-words text-aurora-error">{detail.last_error}</dd></> : null}
              <dt className="text-aurora-text-muted">Skills</dt>
              <dd>{detail.skills.length ? <ul className="grid gap-1">{detail.skills.map((skill) => <li key={skill} className="flex items-center gap-1.5 font-mono text-xs"><Brain className="size-3.5 text-aurora-text-muted" aria-hidden="true" />{skill}</li>)}</ul> : <span className="text-aurora-text-muted">None found</span>}</dd>
            </dl>
            <p className="text-xs text-aurora-text-muted">A skill in <span className="font-mono">$LABBY_HOME/skills</span> with the same name wins over a repository skill.</p>
          </> : null}
        </DialogContent>
      </Dialog>

      <Dialog open={adding} onOpenChange={(open) => { setAdding(open); if (!open) { setForm(EMPTY_FORM); setNameEdited(false) } }}>
        <DialogContent className="max-w-lg">
          <DialogHeader><DialogTitle>Add skills repository</DialogTitle><DialogDescription>Labby fetches the repository with this host&apos;s git and serves every folder with a SKILL.md. Private repositories use the host&apos;s git credentials or SSH agent; never put a token in the URL.</DialogDescription></DialogHeader>
          <div className="grid gap-3">
            <div className="grid gap-1.5"><Label htmlFor="skill-source-url">Repository URL</Label><Input id="skill-source-url" value={form.url} placeholder="https://github.com/org/agent-skills.git" onChange={(event) => { const url = event.target.value; setForm({ ...form, url, name: nameEdited ? form.name : suggestSourceName(url) }) }} /></div>
            <div className="grid gap-1.5"><Label htmlFor="skill-source-name">Name</Label><Input id="skill-source-name" value={form.name} placeholder="agent-skills" onChange={(event) => { setNameEdited(true); setForm({ ...form, name: event.target.value }) }} /></div>
            <div className="grid gap-3 sm:grid-cols-3">
              <div className="grid gap-1.5"><Label htmlFor="skill-source-ref">Ref</Label><Input id="skill-source-ref" value={form.ref} placeholder="default branch" onChange={(event) => setForm({ ...form, ref: event.target.value })} /></div>
              <div className="grid gap-1.5"><Label htmlFor="skill-source-path">Path</Label><Input id="skill-source-path" value={form.path} placeholder="skills" onChange={(event) => setForm({ ...form, path: event.target.value })} /></div>
              <div className="grid gap-1.5"><Label htmlFor="skill-source-interval">Check every (s)</Label><Input id="skill-source-interval" type="number" min={MIN_INTERVAL_SECS} step={1} value={form.interval} placeholder="300" onChange={(event) => setForm({ ...form, interval: event.target.value })} /></div>
            </div>
            {form.url || form.name ? <p className="text-xs text-aurora-text-muted" role="status">{formError ?? 'Ready to add.'}</p> : null}
          </div>
          <DialogFooter>
            <OrbitButton onClick={() => setAdding(false)}>Cancel</OrbitButton>
            <OrbitButton tone="primary" icon={busy === 'add' ? <Loader2 className="animate-spin" /> : <GitBranch />} disabled={busy !== null || formError !== null} onClick={() => void submit()}>Add repository</OrbitButton>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <AlertDialog open={Boolean(removing)} onOpenChange={(open) => { if (!open) setRemoving(null) }}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Remove {removing?.name}?</AlertDialogTitle>
            <AlertDialogDescription>Its {removing?.skills.length ?? 0} skills stop being served to clients right away, and the local copy of the repository is deleted. The repository itself is not touched.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => {
              if (!removing) return
              const source = removing
              setRemoving(null)
              void run('remove-' + source.name, () => removeSkillSource(source.name), () => `Removed ${source.name}`)
            }}>Remove repository</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}
