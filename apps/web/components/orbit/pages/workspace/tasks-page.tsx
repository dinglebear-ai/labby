'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import { Clock3, MoreHorizontal, Pencil, Plus, Trash2, X } from 'lucide-react'
import { AppHeader } from '@/components/app-header'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { TaskScheduleForm, validateRetryPolicy, type ScheduleDraft } from '@/components/depot/task-schedule-form'
import { OrbitBadge, OrbitButton, OrbitCard, OrbitCellName, OrbitPageHead, OrbitTable, OrbitToolbar, type OrbitColumn, type OrbitTone } from '@/components/orbit/orbit-page'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { authorityIdentity, useBrowserSession, type AuthorityOwner } from '@/lib/auth/session'
import { isAbortError } from '@/lib/api/service-action-client'
import type { AgentView, TaskView } from '@/lib/agent-tasks/client'
import { armTaskSchedule, createTaskSchedule, deleteTaskSchedule, editTaskSchedule, getScheduledTask, getScheduledTaskResult, getTaskSchedule, listScheduleAgents, listTaskSchedules, pauseTaskSchedule, runTaskSchedule, scheduleLabel, scheduleTimezone, type ScheduleSpec, type TaskSchedule, type TaskScheduleDetail } from '@/lib/agent-tasks/schedules'

const LABEL = 'text-[9.5px] font-bold uppercase tracking-[.1em] text-aurora-text-muted'
const message = (error: unknown) => error instanceof Error ? error.message : 'Task request failed.'

function nextLabel(row: TaskSchedule) {
  if (!row.armed) return 'Paused'
  if (row.next_run_at === null) return '—'
  const minutes = Math.ceil((row.next_run_at - Date.now()) / 60_000)
  return minutes <= 0 ? 'due' : minutes < 60 ? `in ${minutes} min` : minutes < 1440 ? `in ${Math.ceil(minutes / 60)} h` : `in ${Math.ceil(minutes / 1440)} d`
}

function Definition({ fields }: { fields: Array<[string, string | number | null | undefined]> }) {
  return <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1.5 rounded-lg border border-aurora-border-subtle bg-aurora-control-surface px-[11px] py-[9px] text-[11.5px]">{fields.map(([label, value]) => <div className="contents" key={label}><dt className="text-aurora-text-muted">{label}</dt><dd title={String(value ?? '')} className="min-w-0 truncate text-aurora-text-primary">{value ?? 'Not reported'}</dd></div>)}</dl>
}

type TaskChip = 'all' | 'running' | 'failed'
type TaskStatus = { label: string; tone: OrbitTone; running: boolean; failed: boolean }

/** One status per schedule, from its latest admitted run and its armed state. */
export function taskStatus(row: TaskSchedule, states: Record<string, TaskView>): TaskStatus {
  const state = row.last_task_id ? states[row.last_task_id]?.state : undefined
  if (row.last_error_kind || state === 'failed' || state === 'expired') return { label: 'Failed', tone: 'error', running: false, failed: true }
  if (state && ['running', 'queued', 'pending'].includes(state)) return { label: 'Running', tone: 'accent', running: true, failed: false }
  if (!row.armed) return { label: 'Paused', tone: 'neutral', running: false, failed: false }
  if (state === 'succeeded') return { label: 'OK', tone: 'success', running: false, failed: false }
  if (state === 'cancelled') return { label: 'Cancelled', tone: 'neutral', running: false, failed: false }
  if (row.last_task_id) return { label: 'Not reported', tone: 'neutral', running: false, failed: false }
  return { label: 'Not run', tone: 'neutral', running: false, failed: false }
}

/**
 * The prototype's Tasks table — task, schedule, agent, next run, status —
 * with a row menu for run now, arm/pause, edit and delete. Opening a row
 * shows its latest run and definition below the table.
 */
export function TaskScheduleRows({ rows, agents, states, busy, canOperate, canDelete, onToggle, onRun, onEdit, onDelete }: { rows: TaskSchedule[]; agents: AgentView[]; states: Record<string, TaskView>; busy?: string; canOperate: boolean; canDelete: boolean; onToggle: (row: TaskSchedule) => void; onRun: (row: TaskSchedule) => void; onEdit: (row: TaskSchedule) => void; onDelete: (row: TaskSchedule) => void }) {
  const [chip, setChip] = useState<TaskChip>('all')
  const [search, setSearch] = useState('')
  const [open, setOpen] = useState<string>()
  const statuses = new Map(rows.map(row => [row.schedule_id, taskStatus(row, states)]))
  const status = (row: TaskSchedule) => statuses.get(row.schedule_id)!
  const needle = search.trim().toLowerCase()
  const shown = rows.filter(row => (chip === 'all' || (chip === 'running' ? status(row).running : status(row).failed)) && (!needle || `${row.name} ${row.agent_id}`.toLowerCase().includes(needle)))
  const toggle = (row: TaskSchedule) => setOpen(current => current === row.schedule_id ? undefined : row.schedule_id)
  const selected = rows.find(row => row.schedule_id === open)
  const selectedAgent = selected ? agents.find(value => value.agent_id === selected.agent_id) : undefined

  const columns: OrbitColumn<TaskSchedule>[] = [
    { id: 'task', label: 'Task', width: '1.6fr', render: row => <OrbitCellName icon={<Clock3 />}><button type="button" className="ws-plain-btn" aria-expanded={open === row.schedule_id} aria-label={`Inspect ${row.name}`} onClick={() => toggle(row)}>{row.name}</button></OrbitCellName> },
    { id: 'schedule', label: 'Schedule', width: '1fr', render: row => <span className="orbit-muted" title={`${scheduleLabel(row.schedule)} · ${scheduleTimezone(row.schedule)}`}>{scheduleLabel(row.schedule)}</span> },
    { id: 'agent', label: 'Agent', width: '1fr', render: row => { const agent = agents.find(value => value.agent_id === row.agent_id); return <span className="orbit-mono" title={agent ? `Agent v${agent.version} · catalog ${agent.catalog_generation}` : 'The server did not report the pinned Agent.'}>{row.agent_id}</span> } },
    { id: 'next', label: 'Next run', width: '.8fr', render: row => <time className="orbit-muted" dateTime={row.next_run_at ? new Date(row.next_run_at).toISOString() : undefined} title={row.next_run_at ? new Date(row.next_run_at).toLocaleString() : undefined}>{nextLabel(row)}</time> },
    { id: 'status', label: 'Status', width: '.8fr', render: row => <OrbitBadge tone={status(row).tone} pulse={status(row).running}>{status(row).label}</OrbitBadge> },
  ]

  return <>
    <OrbitToolbar
      search={search}
      onSearch={setSearch}
      placeholder="Filter tasks"
      chips={[
        { id: 'all', label: 'All', count: rows.length },
        { id: 'running', label: 'Running', count: rows.filter(row => status(row).running).length },
        { id: 'failed', label: 'Failed', count: rows.filter(row => status(row).failed).length },
      ]}
      active={chip}
      onChip={id => setChip(id as TaskChip)}
    />
    <OrbitTable
      columns={columns}
      rows={shown}
      rowKey={row => row.schedule_id}
      rowLabel={row => `${row.name}, ${status(row).label}`}
      onOpen={toggle}
      minWidth={720}
      empty={<><b style={{ color: 'var(--aurora-text-primary)' }}>No {chip === 'all' ? '' : chip + ' '}scheduled tasks{needle ? ' match this filter' : ''}.</b><br />Create a task from an active agent in this workspace.</>}
      trailing={row => <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <button type="button" className="orbit-icon-btn" aria-label={`Actions for ${row.name}`}><MoreHorizontal size={16} aria-hidden="true" /></button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          <DropdownMenuItem disabled={!canOperate || Boolean(busy)} onClick={() => onRun(row)}>Run now</DropdownMenuItem>
          <DropdownMenuItem disabled={!canOperate || Boolean(busy)} onClick={() => onToggle(row)}>{row.armed ? 'Pause' : 'Arm'}</DropdownMenuItem>
          <DropdownMenuItem onClick={() => setOpen(row.schedule_id)}>Inspect</DropdownMenuItem>
          <DropdownMenuItem disabled={!canOperate || Boolean(busy)} onClick={() => onEdit(row)}>Edit</DropdownMenuItem>
          <DropdownMenuSeparator />
          <DropdownMenuItem variant="destructive" disabled={!canDelete || Boolean(busy)} onClick={() => onDelete(row)}>Delete</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>}
    />
    {selected ? <OrbitCard title={selected.name} actions={<OrbitButton tone="ghost" aria-label={`Close ${selected.name}`} onClick={() => setOpen(undefined)}><X aria-hidden="true" /></OrbitButton>}>
      <div className="ws-detail-grid">
        <div><h3 className={`${LABEL} mb-2`}>Latest run</h3>{selected.last_task_id ? <TaskRunDetails key={selected.last_task_id} taskId={selected.last_task_id} known={states[selected.last_task_id]} /> : <p className="text-xs text-aurora-text-muted">No admitted runs yet.</p>}{selected.last_error_kind ? <p className="mt-2 text-xs text-aurora-error">Admission failed: {selected.last_error_kind}</p> : null}<p className="mt-3 text-[11px] leading-relaxed text-aurora-text-muted">Missed runs coalesce into one. Retries use fresh access checks and never replay cancelled tasks. Already admitted tasks have their own lifecycle.</p></div>
        <div><h3 className={`${LABEL} mb-2`}>Definition</h3><Definition fields={[['Schedule', `${scheduleLabel(selected.schedule)} · ${scheduleTimezone(selected.schedule)}`], ['Agent', selected.agent_id], ['Revision', selectedAgent ? `v${selectedAgent.version}` : undefined], ['Runtime', selectedAgent ? 'Assistant LLM' : undefined], ['Catalog', selectedAgent?.catalog_generation], ['Retries', selected.retry_policy?.max_retries ? `${selected.retry_policy.max_retries} retries · ${selected.retry_policy.backoff_ms / 60000}m delay` : 'No automatic retries'], ['Next retry', selected.next_retry_at ? new Date(selected.next_retry_at).toLocaleString() : 'None pending'], ['Schedule revision', selected.revision]]} /><div className="mt-2 flex justify-end gap-2"><OrbitButton icon={<Pencil />} disabled={!canOperate || Boolean(busy)} onClick={() => onEdit(selected)}>Edit</OrbitButton><OrbitButton icon={<Trash2 />} disabled={!canDelete || Boolean(busy)} onClick={() => onDelete(selected)}>Delete</OrbitButton></div></div>
      </div>
    </OrbitCard> : null}
  </>
}

function TaskRunDetails({ taskId, known }: { taskId: string; known?: TaskView }) {
  const [record, setRecord] = useState(known)
  const [error, setError] = useState<string>()
  useEffect(() => {
    const controller = new AbortController()
    void getScheduledTask(taskId, controller.signal).then(async task => {
      if (!controller.signal.aborted) setRecord(task)
      if (['succeeded', 'failed', 'cancelled', 'expired'].includes(task.state)) { const result = await getScheduledTaskResult(taskId, controller.signal); if (!controller.signal.aborted) setRecord(result) }
    }).catch(reason => { if (!isAbortError(reason)) setError(message(reason)) })
    return () => controller.abort()
  }, [taskId, known?.state])
  return <div className="space-y-2"><Definition fields={[['Task', taskId], ['State', record?.state], ['Attempt', record?.attempt], ['Output digest', record?.output_digest], ['Error', record?.error_code]]} />{error ? <p role="alert" className="text-xs text-aurora-error">{error}</p> : null}</div>
}

export function TaskWorkspace({ owner, capabilities }: { owner: AuthorityOwner; capabilities: readonly string[] }) {
  const [rows, setRows] = useState<TaskSchedule[]>([])
  const [agents, setAgents] = useState<AgentView[]>([])
  const [states, setStates] = useState<Record<string, TaskView>>({})
  const [loading, setLoading] = useState(true)
  const [inventoryError, setInventoryError] = useState<string>()
  const [agentError, setAgentError] = useState<string>()
  const [error, setError] = useState<string>()
  const [notice, setNotice] = useState<string>()
  const [busy, setBusy] = useState<string>()
  const busyRef = useRef(false)
  const runKeys = useRef(new Map<string, string>())
  const newScheduleId = useRef<string | undefined>(undefined)
  const [form, setForm] = useState<'new' | TaskScheduleDetail>()
  const [deleting, setDeleting] = useState<TaskSchedule>()
  const controller = useRef(new AbortController())
  const refreshing = useRef<AbortSignal | null>(null)
  const canCreate = capabilities.includes('scope.create') && capabilities.includes('scope.operate') && owner.kind !== 'installation'
  const canOperate = capabilities.includes('scope.operate')
  const canDelete = capabilities.includes('scope.delete')
  const load = useCallback(async () => {
    const signal = controller.current.signal
    if (refreshing.current === signal || signal.aborted) return
    refreshing.current = signal
    const [inventory, definitions] = await Promise.allSettled([listTaskSchedules(signal), listScheduleAgents(signal)])
    if (!signal.aborted) {
      if (inventory.status === 'fulfilled') {
        const visible = inventory.value.filter(row => row.owner_kind === owner.kind && row.owner_id === owner.id)
        setRows(visible); setInventoryError(undefined)
        const result: Record<string, TaskView> = {}
        const ids = [...new Set(visible.map(row => row.last_task_id).filter((id): id is string => Boolean(id)))]
        for (let i = 0; i < ids.length; i += 4) {
          const batch = await Promise.allSettled(ids.slice(i, i + 4).map(id => getScheduledTask(id, signal)))
          for (const item of batch) if (item.status === 'fulfilled') result[item.value.task_id] = item.value
        }
        if (!signal.aborted) setStates(result)
      } else if (!isAbortError(inventory.reason)) setInventoryError(message(inventory.reason))
      if (definitions.status === 'fulfilled') { setAgents(definitions.value.filter(row => row.owner_kind === owner.kind && row.owner_id === owner.id)); setAgentError(undefined) } else if (!isAbortError(definitions.reason)) setAgentError(message(definitions.reason))
      setLoading(false)
    }
    if (refreshing.current === signal) refreshing.current = null
  }, [controller, owner.id, owner.kind])
  useEffect(() => { if (controller.current.signal.aborted) controller.current = new AbortController(); void load(); const timer = setInterval(() => void load(), 10_000); return () => { clearInterval(timer); controller.current.abort() } }, [load])
  const mutate = async (key: string, action: () => Promise<unknown>, success?: string) => {
    if (busyRef.current) return
    busyRef.current = true
    setBusy(key); setError(undefined); setNotice(undefined)
    try { await action(); if (!controller.current.signal.aborted) { setNotice(success); await load() } }
    catch (reason) { if (!isAbortError(reason)) setError(message(reason)); throw reason }
    finally { busyRef.current = false; if (!controller.current.signal.aborted) setBusy(undefined) }
  }
  const safe = (operation: Promise<unknown>) => { void operation.catch(() => undefined) }
  const save = async (draft: ScheduleDraft, schedule: ScheduleSpec) => {
    const retry_policy = validateRetryPolicy(draft)
    await mutate('save', async () => {
      if (form && form !== 'new') await editTaskSchedule({ schedule_id: form.schedule_id, name: draft.name.trim(), agent_id: draft.agentId, input: draft.input, schedule, retry_policy }, controller.current.signal)
      else await createTaskSchedule({ schedule_id: newScheduleId.current ?? (newScheduleId.current = crypto.randomUUID()), name: draft.name.trim(), owner_kind: owner.kind, owner_id: owner.id, ...(owner.kind === 'project' ? { project_id: owner.id } : {}), agent_id: draft.agentId, input: draft.input, schedule, armed: draft.armed, retry_policy }, controller.current.signal)
      if (!controller.current.signal.aborted) setForm(undefined)
    }, form === 'new' ? 'Task created.' : 'Task updated.').catch(() => undefined)
  }
  const edit = (row: TaskSchedule) => safe(mutate(row.schedule_id, async () => { const detail = await getTaskSchedule(row.schedule_id, controller.current.signal); if (!controller.current.signal.aborted) setForm(detail) }))
  return <>
    <TasksHead action={<span title={canCreate ? undefined : 'This workspace cannot create scheduled tasks'}><OrbitButton tone="primary" icon={<Plus />} disabled={!canCreate || Boolean(busy)} onClick={() => { setError(undefined); newScheduleId.current = crypto.randomUUID(); setForm('new') }}>New task</OrbitButton></span>} />
    {inventoryError ? <Alert title="Task inventory unavailable.">{inventoryError}</Alert> : null}
    {agentError ? <Alert title="Agent inventory unavailable.">{agentError}</Alert> : null}
    {error && !form && !deleting ? <Alert title="Task request failed.">{error}</Alert> : null}
    {notice ? <div role="status" className="orbit-banner"><span className="orbit-muted">{notice}</span></div> : null}
    {loading ? <OrbitCard><p role="status" className="orbit-empty">Loading scheduled tasks…</p></OrbitCard> : inventoryError && !rows.length ? null : <TaskScheduleRows rows={rows} agents={agents} states={states} busy={busy} canOperate={canOperate} canDelete={canDelete} onToggle={row => safe(mutate(row.schedule_id, () => row.armed ? pauseTaskSchedule(row.schedule_id, controller.current.signal) : armTaskSchedule(row.schedule_id, controller.current.signal), row.armed ? 'Task paused.' : 'Task armed.'))} onRun={row => { const key = runKeys.current.get(row.schedule_id) ?? crypto.randomUUID(); runKeys.current.set(row.schedule_id, key); safe(mutate(row.schedule_id, async () => { const response = await runTaskSchedule(row.schedule_id, key, controller.current.signal); runKeys.current.delete(row.schedule_id); return response }, 'Run accepted by the scheduler. Its result will appear after admission.')) }} onEdit={edit} onDelete={row => { setError(undefined); setDeleting(row) }} />}
    {form ? <TaskScheduleForm key={form === 'new' ? 'new' : form.schedule_id} detail={form === 'new' ? undefined : form} agents={agents} pending={busy === 'save'} error={error} onClose={() => { setForm(undefined); setError(undefined) }} onSave={save} /> : null}
    <ActionConfirmationDialog open={Boolean(deleting)} title="Delete this task schedule?" description={`Delete ${deleting?.name ?? 'this schedule'} and its schedule history. Already admitted task runs remain.`} confirmLabel="Delete schedule" busy={busy === deleting?.schedule_id} error={error ? { title: 'Delete failed', detail: error } : undefined} onOpenChange={open => { if (!open) { setDeleting(undefined); setError(undefined) } }} onConfirm={() => { if (deleting) safe(mutate(deleting.schedule_id, async () => { await deleteTaskSchedule(deleting.schedule_id, controller.current.signal); if (!controller.current.signal.aborted) setDeleting(undefined) }, 'Task schedule deleted.')) }} />
  </>
}

function TasksHead({ action }: { action?: React.ReactNode }) {
  return <OrbitPageHead eyebrow="Workspace" title="Tasks" sub="The queue and every schedule: cadence, timezone, retries, next and last run." actions={action} />
}

function Alert({ title, children }: { title: string; children: React.ReactNode }) {
  return <div role="alert" className="orbit-banner ws-alert"><span><b>{title}</b> <span className="orbit-muted">{children}</span></span></div>
}

export function TasksPage() {
  const session = useBrowserSession()
  const authority = session.status === 'authenticated' ? session.authority : undefined
  return <>
    <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Tasks' }]} />
    <div className="orbit-page" data-workspace-page="tasks">
      {authority ? <TaskWorkspace key={authorityIdentity(authority)} owner={authority.activeOwner} capabilities={authority.capabilities} /> : <><TasksHead action={<span title="Select an authenticated workspace to create tasks"><OrbitButton tone="primary" icon={<Plus />} disabled>New task</OrbitButton></span>} /><OrbitCard><p className="orbit-empty">Select an authenticated workspace to manage tasks.</p></OrbitCard></>}
    </div>
  </>
}
