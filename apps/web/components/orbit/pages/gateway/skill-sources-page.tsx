'use client'

import * as React from 'react'
import { Brain, FileText, GitBranch, Loader2, MoreHorizontal, Plus, RefreshCw, Trash2 } from 'lucide-react'
import { toast } from 'sonner'

import { AppHeader } from '@/components/app-header'
import { OrbitBadge, OrbitBanner, OrbitButton, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { catalogAge, formatCadence } from '@/components/orbit/pages/catalog/catalog-tile'
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from '@/components/ui/alert-dialog'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { addSkillSource, listSkillSources, readSourceSkill, removeSkillSource, syncSkillSources, type SkillCopy, type SkillReadout, type SkillSource, type SourceSkill } from '@/lib/api/skill-sources-client'
import { getErrorMessage } from '@/lib/utils'

type SourceChip = 'all' | 'failing'
type SkillChip = 'all' | 'served' | 'unlisted' | 'off' | 'shadowed' | 'invalid'
type View = 'repos' | 'skills'

/** One row of the All skills view. */
export type SkillRow = { source: SkillSource; skill: SourceSkill }

const SKILL_STATUS: Record<SourceSkill['status'], { label: string; tone: OrbitTone }> = {
  served: { label: 'Served', tone: 'success' },
  unlisted: { label: 'Code Mode only', tone: 'neutral' },
  off: { label: 'Off', tone: 'neutral' },
  shadowed: { label: 'Shadowed', tone: 'neutral' },
  invalid: { label: 'Invalid', tone: 'error' },
}

/** Every skill across every source, in source precedence order. */
export function allSkillRows(sources: readonly SkillSource[]): SkillRow[] {
  return sources.flatMap((source) => source.skills.map((skill) => ({ source, skill })))
}

/** Source name rule enforced by the server: lowercase letters, digits and '-'. */
export const SOURCE_NAME_PATTERN = /^[a-z0-9][a-z0-9-]{0,63}$/
export const MIN_INTERVAL_SECS = 30

/** One status per source, in the Orbit badge vocabulary. */
export function skillSourceStatus(source: SkillSource): { label: string; tone: OrbitTone; failing: boolean } {
  if (source.syncing) return { label: 'Syncing', tone: 'accent', failing: false }
  if (source.last_error) return { label: source.commit ? 'Sync failing' : 'Failing', tone: 'error', failing: true }
  if (!source.commit) return { label: 'Pending', tone: 'warn', failing: false }
  return { label: 'Synced', tone: 'success', failing: false }
}

/** Suggest a source name from a repository URL: `git@github.com:acme/agent-skills.git` → `agent-skills`. */
export function suggestSourceName(url: string): string {
  const last = url.trim().replace(/\/+$/, '').split(/[/:]/).pop() ?? ''
  return last.replace(/\.git$/, '').toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 64)
}

/** A folder path as people read it: the server reports the top level as `.`. */
export function folderLabel(folder: string): string {
  return folder === '.' ? 'repository root' : folder
}

/** What sets a skipped copy apart from the one in use. */
export function copyNote(copy: SkillCopy): string {
  if (copy.reason) return copy.reason
  if (copy.same_skill_md) return 'same SKILL.md'
  return copy.description ? `different SKILL.md: ${copy.description}` : 'different SKILL.md'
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
  const [view, setView] = React.useState<View>('repos')
  const [skillChip, setSkillChip] = React.useState<SkillChip>('all')
  const [reading, setReading] = React.useState<SkillRow | null>(null)
  const [readout, setReadout] = React.useState<SkillReadout | null>(null)
  const [readError, setReadError] = React.useState<string | null>(null)

  React.useEffect(() => {
    if (!reading) return
    const controller = new AbortController()
    setReadout(null)
    setReadError(null)
    readSourceSkill(reading.source.name, reading.skill.name, controller.signal)
      .then((next) => { if (!controller.signal.aborted) setReadout(next) })
      .catch((cause) => { if (!controller.signal.aborted) setReadError(getErrorMessage(cause, 'The skill could not be read.')) })
    return () => controller.abort()
  }, [reading])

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
    return [source.name, source.url, source.ref ?? '', ...source.skills.map((skill) => skill.name)].some((value) => value.toLowerCase().includes(needle))
  })
  const skillRows = allSkillRows(sources)
  const visibleSkills = skillRows.filter(({ source, skill }) => (skillChip === 'all' || skill.status === skillChip)
    && (!needle || [skill.name, skill.description ?? '', source.name].some((value) => value.toLowerCase().includes(needle))))
  const skillChipCount = (status: SourceSkill['status']) => skillRows.filter((row) => row.skill.status === status).length
  const failingCount = sources.filter((source) => skillSourceStatus(source).failing).length
  const skillCount = skillRows.filter((row) => row.skill.status === 'served').length
  const now = Date.now()

  const columns: OrbitColumn<SkillSource>[] = [
    { id: 'source', label: 'Repository', width: '1.8fr', render: (source) => <OrbitCellName icon={<GitBranch />} tone="pink"><span title={source.url}>{source.name}<span className="orbit-muted orbit-mono"> · {source.url}</span></span></OrbitCellName> },
    { id: 'status', label: 'Status', width: '1fr', render: (source) => { const status = skillSourceStatus(source); return <OrbitBadge tone={status.tone} pulse={source.syncing}>{status.label}</OrbitBadge> } },
    { id: 'skills', label: 'Skills', width: '.6fr', render: (source) => <span title={source.skills.map((skill) => skill.name).join(', ')}>{source.skills.length}</span> },
    { id: 'commit', label: 'Commit', width: '.7fr', render: (source) => source.commit ? <span className="orbit-mono" title={source.commit}>{source.commit.slice(0, 10)}</span> : <span className="orbit-muted">—</span> },
    { id: 'synced', label: 'Checked', width: '.9fr', render: (source) => <span className="orbit-muted">{source.last_success_at ? catalogAge(source.last_success_at, now) : 'Never'}</span> },
    { id: 'cadence', label: 'Cadence', width: '.8fr', render: (source) => <span className="orbit-muted">{formatCadence(source.interval_secs)}</span> },
  ]

  const skillColumns: OrbitColumn<SkillRow>[] = [
    { id: 'skill', label: 'Skill', width: '1.1fr', render: ({ skill }) => <OrbitCellName icon={<Brain />} tone="pink" mono>{skill.name}</OrbitCellName> },
    { id: 'description', label: 'Description', width: '2.2fr', render: ({ skill }) => <span className="orbit-muted" title={skill.description}>{skill.description ?? '—'}</span> },
    { id: 'source', label: 'Repository', width: '.9fr', render: ({ source, skill }) => <span className="orbit-mono orbit-muted" title={skill.folder ? `${source.url} · ${folderLabel(skill.folder)}` : source.url}>{source.name}</span> },
    { id: 'status', label: 'Status', width: '.8fr', render: ({ skill }) => { const status = SKILL_STATUS[skill.status]; return <span title={skill.reason}><OrbitBadge tone={status.tone}>{status.label}</OrbitBadge></span> } },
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
            <div className="orbit-chips" role="group" aria-label="View">
              <button type="button" className="orbit-filter-chip" aria-pressed={view === 'repos'} onClick={() => setView('repos')}>Repositories<span className="orbit-chip-count">{sources.length}</span></button>
              <button type="button" className="orbit-filter-chip" aria-pressed={view === 'skills'} onClick={() => setView('skills')}>All skills<span className="orbit-chip-count">{skillRows.length}</span></button>
            </div>
            <OrbitButton icon={busy === 'sync-all' ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={busy !== null || sources.length === 0} onClick={() => void syncAll()}>Sync all</OrbitButton>
            <OrbitButton tone="primary" icon={<Plus />} onClick={() => setAdding(true)}>Add repository</OrbitButton>
          </>}
        />
        {error ? <OrbitBanner title="Skill sources are unavailable." action={<OrbitButton onClick={() => void load()}>Retry</OrbitButton>}>{error}</OrbitBanner> : null}
        <OrbitToolbar
          search={filter}
          onSearch={setFilter}
          placeholder={view === 'repos' ? 'Filter repositories and skills' : 'Filter skills by name, description or repository'}
          chips={view === 'repos'
            ? [{ id: 'all', label: 'All', count: sources.length }, { id: 'failing', label: 'Failing', count: failingCount }]
            : [{ id: 'all', label: 'All', count: skillRows.length }, { id: 'served', label: 'Served', count: skillChipCount('served') }, { id: 'unlisted', label: 'Code Mode only', count: skillChipCount('unlisted') }, { id: 'off', label: 'Off', count: skillChipCount('off') }, { id: 'shadowed', label: 'Shadowed', count: skillChipCount('shadowed') }, { id: 'invalid', label: 'Invalid', count: skillChipCount('invalid') }]}
          active={view === 'repos' ? chip : skillChip}
          onChip={(id) => (view === 'repos' ? setChip(id as SourceChip) : setSkillChip(id as SkillChip))}>
          <OrbitButton tone="ghost" aria-label="Refresh" title="Refresh" icon={loading ? <Loader2 className="animate-spin" /> : <RefreshCw />} disabled={loading} onClick={() => void load()} />
        </OrbitToolbar>
        {view === 'skills' ? (
          <OrbitTable
            columns={skillColumns}
            rows={visibleSkills}
            rowKey={({ source, skill }) => `${source.name}/${skill.name}`}
            rowLabel={({ source, skill }) => `${skill.name} from ${source.name}, ${SKILL_STATUS[skill.status].label}`}
            onOpen={setReading}
            empty={loading ? 'Loading skills…' : skillRows.length === 0 ? 'No skills yet. Add a repository, or sync one that has not been fetched.' : undefined}
          />
        ) : <OrbitTable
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
        />}
      </div>

      <Sheet open={Boolean(reading)} onOpenChange={(open) => { if (!open) setReading(null) }}>
        <SheetContent side="right" className="w-full overflow-y-auto sm:max-w-[min(820px,92vw)]">
          {reading ? <>
            <SheetHeader>
              <SheetTitle className="font-mono">{reading.skill.name}</SheetTitle>
              <SheetDescription>{reading.skill.description ?? 'No description'} · from {reading.source.name}</SheetDescription>
            </SheetHeader>
            <div className="grid gap-4 px-4 pb-6">
              <div className="flex flex-wrap items-center gap-2 text-xs">
                <OrbitBadge tone={SKILL_STATUS[reading.skill.status].tone}>{SKILL_STATUS[reading.skill.status].label}</OrbitBadge>
                <span className="font-mono text-aurora-text-muted">{reading.skill.uri}</span>
              </div>
              {reading.skill.reason ? <p className="text-xs text-aurora-text-muted">{reading.skill.reason}</p> : null}
              {reading.skill.folder ? <p className="text-xs text-aurora-text-muted">Found in <span className="font-mono">{folderLabel(reading.skill.folder)}</span></p> : null}
              {reading.skill.copies?.length ? <section className="grid gap-1.5">
                <h3 className="text-xs font-semibold uppercase tracking-wide text-aurora-text-muted">Skipped copies ({reading.skill.copies.length})</h3>
                <p className="text-xs text-aurora-text-muted">Each skill is served once. To use another copy, add the repository with that folder as its path.</p>
                <ul className="grid gap-1 text-xs">{reading.skill.copies.map((copy) => <li key={copy.folder} className="line-clamp-2 break-words" title={copyNote(copy)}><span className="font-mono">{folderLabel(copy.folder)}</span><span className="text-aurora-text-muted"> · {copyNote(copy)}</span></li>)}</ul>
              </section> : null}
              {readError ? <OrbitBanner title="The skill could not be read.">{readError}</OrbitBanner> : null}
              {!readout && !readError ? <p className="text-sm text-aurora-text-muted"><Loader2 className="mr-1.5 inline size-3.5 animate-spin" aria-hidden="true" />Reading SKILL.md…</p> : null}
              {readout ? <>
                <section className="grid gap-1.5">
                  <h3 className="text-xs font-semibold uppercase tracking-wide text-aurora-text-muted">Files</h3>
                  <ul className="grid gap-1">{readout.files.map((file) => <li key={file} className="flex items-center gap-1.5 font-mono text-xs"><FileText className="size-3.5 text-aurora-text-muted" aria-hidden="true" />{file}</li>)}</ul>
                </section>
                <section className="grid gap-1.5">
                  <h3 className="text-xs font-semibold uppercase tracking-wide text-aurora-text-muted">SKILL.md</h3>
                  <pre className="max-h-[60vh] overflow-auto whitespace-pre-wrap break-words rounded-lg border border-aurora-border-strong bg-aurora-panel-strong p-3 font-mono text-xs leading-relaxed">{readout.skill_md}</pre>
                </section>
              </> : null}
            </div>
          </> : null}
        </SheetContent>
      </Sheet>

      <Dialog open={Boolean(detail)} onOpenChange={(open) => { if (!open) setDetail(null) }}>
        <DialogContent className="max-w-xl">
          {detail ? <>
            <DialogHeader><DialogTitle>{detail.name}</DialogTitle><DialogDescription className="break-all font-mono text-xs">{detail.url}</DialogDescription></DialogHeader>
            <div role="region" aria-label="Repository details" tabIndex={0} className="aurora-scrollbar flex min-h-0 flex-col gap-4 overflow-y-auto overscroll-contain pr-1 focus-visible:outline-2 focus-visible:outline-aurora-accent-primary [&>*]:shrink-0">
            <dl className="grid grid-cols-[140px_minmax(0,1fr)] gap-x-4 gap-y-2 text-sm">
              <dt className="text-aurora-text-muted">Ref</dt><dd className="font-mono text-xs">{detail.ref ?? 'default branch'}</dd>
              <dt className="text-aurora-text-muted">Path</dt><dd className="font-mono text-xs">{detail.path === undefined ? 'found automatically' : detail.path || 'repository root'}</dd>
              {detail.folders?.length ? <><dt className="text-aurora-text-muted">Found in</dt><dd><ul className="grid gap-1 text-xs">{detail.folders.map((folder) => <li key={folder.path} className="break-words"><span className="font-mono">{folderLabel(folder.path)}</span><span className="text-aurora-text-muted"> · {folder.skills} {folder.skills === 1 ? 'skill' : 'skills'}</span>{folder.reason ? <span className="text-aurora-error"> · {folder.reason}</span> : null}</li>)}</ul></dd></> : null}
              <dt className="text-aurora-text-muted">Commit</dt><dd className="break-all font-mono text-xs">{detail.commit ?? 'Not fetched yet'}</dd>
              <dt className="text-aurora-text-muted">Cadence</dt><dd>{formatCadence(detail.interval_secs)}</dd>
              <dt className="text-aurora-text-muted">Last check</dt><dd>{detail.last_attempt_at ? new Date(detail.last_attempt_at).toLocaleString() : 'Never'}</dd>
              <dt className="text-aurora-text-muted">Last success</dt><dd>{detail.last_success_at ? new Date(detail.last_success_at).toLocaleString() : 'Never'}</dd>
              {detail.last_error ? <><dt className="text-aurora-text-muted">Last error</dt><dd className="break-words text-aurora-error">{detail.last_error}</dd></> : null}
              <dt className="text-aurora-text-muted">Skills</dt>
              <dd>{detail.skills.length ? <ul className="grid gap-1">{detail.skills.map((skill) => <li key={skill.name}><button type="button" className="flex items-center gap-1.5 font-mono text-xs hover:underline" onClick={() => { setDetail(null); setReading({ source: detail, skill }) }}><Brain className="size-3.5 text-aurora-text-muted" aria-hidden="true" />{skill.name}{skill.status !== 'served' ? <span className="text-aurora-text-muted"> · {SKILL_STATUS[skill.status].label.toLowerCase()}</span> : null}{skill.copies?.length ? <span className="text-aurora-text-muted"> · {skill.copies.length} {skill.copies.length === 1 ? 'copy' : 'copies'} skipped</span> : null}</button></li>)}</ul> : <span className="text-aurora-text-muted">None found</span>}</dd>
            </dl>
            <p className="text-xs text-aurora-text-muted">A skill in <span className="font-mono">$LABBY_HOME/skills</span> with the same name wins over a repository skill.</p>
            </div>
          </> : null}
        </DialogContent>
      </Dialog>

      <Dialog open={adding} onOpenChange={(open) => { setAdding(open); if (!open) { setForm(EMPTY_FORM); setNameEdited(false) } }}>
        <DialogContent className="max-w-lg">
          <DialogHeader><DialogTitle>Add skills repository</DialogTitle><DialogDescription>Labby fetches the repository with this host&apos;s git and finds its skills wherever they are kept: skills/, plugins, .agents, .claude and other tool folders. A skill found twice is served once. Private repositories use the host&apos;s git credentials or SSH agent; never put a token in the URL.</DialogDescription></DialogHeader>
          <div className="grid gap-3">
            <div className="grid gap-1.5"><Label htmlFor="skill-source-url">Repository URL</Label><Input id="skill-source-url" value={form.url} placeholder="https://github.com/org/agent-skills.git" onChange={(event) => { const url = event.target.value; setForm({ ...form, url, name: nameEdited ? form.name : suggestSourceName(url) }) }} /></div>
            <div className="grid gap-1.5"><Label htmlFor="skill-source-name">Name</Label><Input id="skill-source-name" value={form.name} placeholder="agent-skills" onChange={(event) => { setNameEdited(true); setForm({ ...form, name: event.target.value }) }} /></div>
            <div className="grid gap-3 sm:grid-cols-3">
              <div className="grid gap-1.5"><Label htmlFor="skill-source-ref">Ref</Label><Input id="skill-source-ref" value={form.ref} placeholder="default branch" onChange={(event) => setForm({ ...form, ref: event.target.value })} /></div>
              <div className="grid gap-1.5"><Label htmlFor="skill-source-path">Path</Label><Input id="skill-source-path" value={form.path} placeholder="found for you" onChange={(event) => setForm({ ...form, path: event.target.value })} /></div>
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
