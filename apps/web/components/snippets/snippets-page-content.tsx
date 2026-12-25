'use client'

import * as React from 'react'
import { toast } from 'sonner'
import {
  ArrowDown,
  ArrowUp,
  ChevronLeft,
  ChevronRight,
  Copy,
  FileCode2,
  FlaskConical,
  Loader2,
  Pencil,
  Plus,
  Play,
  ShieldCheck,
  Trash2,
  WandSparkles,
} from 'lucide-react'
import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { AppHeader } from '@/components/app-header'
import { OrbitBanner, OrbitBadge, OrbitButton, OrbitPageHead, OrbitToolbar } from '@/components/orbit/orbit-page'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { SafeMarkdown } from '@/components/markdown/safe-markdown'
import { SnippetHistory } from './snippet-history'
import { builderInputSpecs, inputSpecFromSchema, inputSpecsFrontmatter } from './builder-inputs'
import { inheritedInputSchema } from './execution-preview-model'
import { ExecutionPreview } from './execution-preview'
import { WorkflowStepEditor } from './workflow-step-editor'
import { generateWorkflowCode, readWorkflowPlan, type WorkflowPlan } from './workflow-model'
import { mappedParameterError, type ParameterSchema } from './tool-parameter-model'
import { getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { snippetsApi, SnippetsApiError } from '@/lib/api/snippets-client'
import type { ResolvedSnippet, SnippetExecutionReceipt, SnippetInfo, SnippetInputSpec, SnippetListResponse } from '@/lib/types/snippets'
import {
  buildSnippetParams,
  collectSnippetTags,
  filterSnippets,
  inputPlaceholder,
  parseSnippetBody,
  withRenamedSource,
  withSnippetDescription,
  withWorkflowDraft,
  workflowIntroduction,
  snippetKey,
  sortSnippetsByName,
  tokenizeSnippetSource,
  type SnippetSortDirection,
  type SnippetTokenKind,
} from './snippet-model'

/**
 * Snippets screen body, measured off the Gateway Console mock.
 *
 * The mock draws one `--radius-2` card holding a filter row, a six-column
 * snippet table, and an inline detail region that expands under the selected
 * row. Everything in here is sized/coloured from that mock's live DOM.
 *
 * `SnippetInfo` carries no run data. CALLS, RUNS, LAST RUN and STATUS come from
 * the caller's recent receipts and render `—` when those could not be read;
 * nothing is invented. Upstream servers *are* recoverable for the selected snippet, because its
 * resolved body is fetched — they surface as the TOOLS CALLED chips.
 */

// ---------------------------------------------------------------------------
// Measured chrome
// ---------------------------------------------------------------------------

const SNIPPET_COLUMNS = '1.6fr .6fr .5fr .8fr .8fr 40px'
/** Receipts behind the run columns, read in pages of the most `snippets.history` returns at once. */
const SNIPPET_HISTORY_WINDOW = 200
const SNIPPET_HISTORY_PAGE = 50

type SnippetRunHistory =
  | { kind: 'loading' }
  | { kind: 'disabled' }
  | { kind: 'error'; message: string }
  | { kind: 'ready'; receipts: SnippetExecutionReceipt[] }

/** The most recent receipts across every snippet, newest first, up to the window. */
async function recentRunHistory(signal: AbortSignal): Promise<SnippetRunHistory> {
  const receipts: SnippetExecutionReceipt[] = []
  let cursor: string | null = null
  do {
    const page = await snippetsApi.history({ limit: SNIPPET_HISTORY_PAGE, ...(cursor ? { cursor } : {}) }, signal)
    if (page?.receipt_status === 'disabled') return { kind: 'disabled' }
    receipts.push(...(page?.receipts ?? []))
    cursor = page?.receipts?.length ? page.next_cursor ?? null : null
  } while (cursor && receipts.length < SNIPPET_HISTORY_WINDOW)
  return { kind: 'ready', receipts }
}

type SnippetStatusChip = 'all' | 'ok' | 'failed'
/** `unfinished`: no completion was recorded, so the run is still going or was interrupted. */
type SnippetRunStatus = 'ok' | 'failed' | 'unfinished'
type SnippetRunStats = { runs: number; calls: number; lastRunMs: number; status: SnippetRunStatus }

const RUN_STATUS_BADGE: Record<SnippetRunStatus, { tone: 'success' | 'error' | 'neutral'; label: string }> = {
  ok: { tone: 'success', label: 'OK' },
  failed: { tone: 'error', label: 'Failed' },
  unfinished: { tone: 'neutral', label: 'Unfinished' },
}
const UNFINISHED_RUN = 'The most recent run has no recorded completion: it is still going or was interrupted'

function receiptStatus(receipt: SnippetExecutionReceipt): SnippetRunStatus {
  if (receipt.error_kind !== null) return 'failed'
  const status = receipt.status.toLowerCase()
  if (status === 'started') return 'unfinished'
  return ['ok', 'success', 'succeeded', 'completed'].includes(status) ? 'ok' : 'failed'
}

/** Per-snippet telemetry from the most recent receipts: run count, last run's calls, time and outcome. */
export function snippetRunStats(receipts: readonly SnippetExecutionReceipt[]): Map<string, SnippetRunStats> {
  const stats = new Map<string, SnippetRunStats>()
  for (const receipt of receipts) {
    const current = stats.get(receipt.snippet_name)
    const status = receiptStatus(receipt)
    if (!current) {
      stats.set(receipt.snippet_name, { runs: 1, calls: receipt.tool_calls, lastRunMs: receipt.created_at_ms, status })
      continue
    }
    current.runs += 1
    if (receipt.created_at_ms > current.lastRunMs) Object.assign(current, { calls: receipt.tool_calls, lastRunMs: receipt.created_at_ms, status })
  }
  return stats
}

function formatRunAge(ms: number, now = Date.now()): string {
  const minutes = Math.round(Math.max(0, now - ms) / 60_000)
  if (minutes < 1) return 'just now'
  if (minutes < 60) return `${minutes} min ago`
  const hours = Math.round(minutes / 60)
  return hours < 48 ? `${hours} h ago` : `${Math.round(hours / 24)} d ago`
}

const CONTROL: React.CSSProperties = {
  border: '1px solid color-mix(in srgb, var(--aurora-border-default) 70%, var(--aurora-page-bg))',
  background: 'var(--aurora-control-surface)',
  outline: 'none',
  fontFamily: 'inherit',
  color: 'var(--aurora-text-primary)',
}

const SECTION_LABEL: React.CSSProperties = {
  fontSize: 9.5,
  fontWeight: 700,
  letterSpacing: '0.14em',
  textTransform: 'uppercase',
  color: 'color-mix(in srgb, var(--aurora-text-muted) 75%, transparent)',
  marginBottom: 7,
}

const CODE_BLOCK: React.CSSProperties = {
  margin: 0,
  padding: '12px 14px',
  maxHeight: 340,
  borderRadius: 9,
  border: '1px solid color-mix(in srgb, var(--aurora-border-default) 50%, var(--aurora-page-bg))',
  background: 'var(--gw4-0_62)',
  fontFamily: "'JetBrains Mono', var(--font-mono)",
  fontSize: 11,
  lineHeight: 1.75,
  overflow: 'auto',
  whiteSpace: 'pre-wrap',
  wordBreak: 'break-word',
}

const TOKEN_COLOR: Record<SnippetTokenKind, string | undefined> = {
  plain: undefined,
  comment: 'color-mix(in srgb, var(--aurora-text-muted) 65%, transparent)',
  meta: 'color-mix(in srgb, var(--aurora-text-muted) 65%, transparent)',
  string: 'var(--aurora-success)',
  keyword: 'var(--aurora-accent-pink)',
  key: 'var(--aurora-accent-strong)',
}

/** The mock's stand-in for a value its fixture does not carry. */
function MissingCell({ title, align = 'center' }: { title: string; align?: 'start' | 'center' }) {
  return (
    <span
      title={title}
      style={{
        justifySelf: align,
        fontSize: 11.5,
        fontVariantNumeric: 'tabular-nums',
        color: 'color-mix(in srgb, var(--aurora-text-muted) 55%, transparent)',
      }}
    >
      —
    </span>
  )
}

function SectionLabel({ children }: { children: React.ReactNode }) {
  return <div style={SECTION_LABEL}>{children}</div>
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

type RunningAction = { key: string; label: string; name: string }
type ActionState =
  | { kind: 'success'; label: string; detail: string }
  | { kind: 'error'; label: string; detail: string }

const RESULT_LIMIT = 2000

/** An action's result as text, saying so when only its start is shown. */
function resultText(result: unknown): string {
  if (!isObject(result)) return String(result)
  const text = JSON.stringify(result, null, 2)
  return text.length > RESULT_LIMIT ? `${text.slice(0, RESULT_LIMIT)}\n… ${text.length - RESULT_LIMIT} more characters not shown` : text
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : 'Unknown snippets error'
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null
}

function actionResultFailed(result: unknown): boolean {
  if (!isObject(result)) return false
  if (typeof result.valid === 'boolean') return !result.valid
  if (typeof result.all_ok === 'boolean') return !result.all_ok
  if (isObject(result.result) && result.result.all_ok === false) return true
  if (typeof result.passed === 'boolean') return !result.passed
  if (Array.isArray(result.results)) {
    return result.results.some((entry) => isObject(entry) && entry.passed === false)
  }
  if (isObject(result.result) && typeof result.result.ok === 'boolean') return !result.result.ok
  return false
}

function inputEntries(snippet: SnippetInfo | null): Array<[string, SnippetInputSpec]> {
  return Object.entries(snippet?.inputs ?? {})
}

export function SnippetsPageContent() {
  const authorityEpoch = React.useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const [snippets, setSnippets] = React.useState<SnippetInfo[]>([])
  const [overriddenNames, setOverriddenNames] = React.useState<string[]>([])
  const [diagnosticsOmitted, setDiagnosticsOmitted] = React.useState(0)
  const [diagnostics, setDiagnostics] = React.useState<SnippetListResponse['diagnostics']>([])
  const [fixtureJson, setFixtureJson] = React.useState<Record<string, string>>({})
  const [historyRevision, setHistoryRevision] = React.useState(0)
  const [toolSchemas, setToolSchemas] = React.useState<Record<string, ParameterSchema>>({})
  const [executionPreview, setExecutionPreview] = React.useState<{name:string;executionId?:string;params:Record<string,unknown>;epoch:number}>()
  const [builderInputSpecsState, setBuilderInputSpecsState] = React.useState<Record<string,SnippetInputSpec>>({})
  const [builderMappingError, setBuilderMappingError] = React.useState('')
  const [builderUncommittedText, setBuilderUncommittedText] = React.useState(false)
  const [builderEdit, setBuilderEdit] = React.useState<ResolvedSnippet>()
  const [workflowPlan, setWorkflowPlan] = React.useState<WorkflowPlan>({version:1,steps:[]})
  const [editDigest, setEditDigest] = React.useState<string | undefined>()
  const [selectedKey, setSelectedKey] = React.useState<string | null>(null)
  const [selectedDetail, setSelectedDetail] = React.useState<ResolvedSnippet | null>(null)
  const [detailError, setDetailError] = React.useState<string | null>(null)
  const [loading, setLoading] = React.useState(true)
  const [error, setError] = React.useState<string | null>(null)
  // Each snippet keeps its own latest result, for the signed-in user who asked for it.
  const [actionStates, setActionStates] = React.useState<Record<string, ActionState>>({})
  const [runningActions, setRunningActions] = React.useState<RunningAction[]>([])
  const actionKey = (snippet: Pick<SnippetInfo, 'source' | 'name'>) => `${authorityEpoch}:${snippetKey(snippet)}`
  const setActionState = (snippet: Pick<SnippetInfo, 'source' | 'name'>, state: ActionState) =>
    setActionStates((current) => ({ ...current, [actionKey(snippet)]: state }))
  const clearActionState = (snippet: Pick<SnippetInfo, 'source' | 'name'>) =>
    setActionStates((current) => Object.fromEntries(Object.entries(current).filter(([key]) => key !== actionKey(snippet))))
  const [query, setQuery] = React.useState('')
  const [activeTag, setActiveTag] = React.useState<string | null>(null)
  const [sortDirection, setSortDirection] = React.useState<SnippetSortDirection>('asc')
  const [inputValues, setInputValues] = React.useState<Record<string, Record<string, string>>>({})
  const [createOpen, setCreateOpen] = React.useState(false)
  const [createName, setCreateName] = React.useState('')
  const [createDescription, setCreateDescription] = React.useState('')
  const [createBody, setCreateBody] = React.useState('async () => {\n  return { ok: true }\n}')
  // The code last typed by hand and the draft it was typed over.
  const [typedCode, setTypedCode] = React.useState<{ text: string; over: string }>()
  // The workflow name the source was last given; its `name:` line follows a new one.
  const sourceNameRef = React.useRef('')
  const [replacementDraft, setReplacementDraft] = React.useState<string>()
  const [createStep, setCreateStep] = React.useState(0)
  const [createIntent, setCreateIntent] = React.useState<'inspect' | 'transform' | 'fanout' | 'custom'>('inspect')

  const [createInputJson, setCreateInputJson] = React.useState('{}')
  const [expertCreate, setExpertCreate] = React.useState(false)
  const [createError, setCreateError] = React.useState<string | null>(null)
  const [creating, setCreating] = React.useState(false)
  const [editOpen, setEditOpen] = React.useState(false)
  const [editDescription, setEditDescription] = React.useState('')
  const [editBody, setEditBody] = React.useState('')
  const [editError, setEditError] = React.useState<string | null>(null)
  const [saving, setSaving] = React.useState(false)
  const [removeConfirmKey, setRemoveConfirmKey] = React.useState<string | null>(null)
  const [removing, setRemoving] = React.useState(false)
  const [discardDraft, setDiscardDraft] = React.useState<'create' | 'edit' | null>(null)
  const savesCopy = Boolean(builderEdit && createName.trim() && createName.trim() !== builderEdit.name)
  const createDraft = JSON.stringify([createName, createDescription, createBody, createInputJson, workflowPlan])
  const createDraftRef = React.useRef(createDraft)
  createDraftRef.current = createDraft
  // The builder's starting content: empty, or the workflow opened for editing.
  const openedCreateDraftRef = React.useRef(createDraft)
  React.useEffect(() => { if (createOpen) openedCreateDraftRef.current = createDraftRef.current }, [createOpen])

  React.useEffect(() => {
    setToolSchemas({});setInputValues({});setFixtureJson({});setExecutionPreview(undefined);setActionStates({});setRunningActions([])
    setWorkflowPlan({version:1,steps:[]});setCreateInputJson('{}');setBuilderInputSpecsState({});setBuilderEdit(undefined);setBuilderMappingError('');setCreateBody('async () => ({ok:true})');setCreateOpen(false);setEditOpen(false);setEditBody('');
    setCreateStep(0);setCreateIntent('inspect');setExpertCreate(false);setCreateName('');setCreateDescription('');setCreateError(null);setEditDescription('');setEditError(null);setDiscardDraft(null)
    setTypedCode(undefined);setReplacementDraft(undefined);sourceNameRef.current = ''
  }, [authorityEpoch])

  const reload = React.useCallback(async () => {
    setLoading(true)
    try {
      const response = await snippetsApi.listDetails()
      const next = response.snippets.filter((snippet) => !snippet.shadowed)
      setDiagnostics(response.diagnostics ?? [])
      setDiagnosticsOmitted(response.diagnostics_omitted ?? 0)
      setOverriddenNames(response.snippets.filter((snippet) => snippet.shadowed).map((snippet) => snippet.name))
      setSnippets(next)
      setSelectedKey((current) => {
        if (current && next.some((snippet) => snippetKey(snippet) === current)) return current
        return next[0] ? snippetKey(next[0]) : null
      })
      setError(null)
    } catch (err) {
      setError(errorMessage(err))
    } finally {
      setLoading(false)
    }
  }, [])

  React.useEffect(() => {
    const controller = new AbortController()
    setLoading(true)
    snippetsApi
      .listDetails(controller.signal)
      .then((response) => {
        const next = response.snippets.filter((snippet) => !snippet.shadowed)
        setDiagnostics(response.diagnostics ?? [])
        setDiagnosticsOmitted(response.diagnostics_omitted ?? 0)
        setOverriddenNames(response.snippets.filter((snippet) => snippet.shadowed).map((snippet) => snippet.name))
        setSnippets(next)
        setSelectedKey(next[0] ? snippetKey(next[0]) : null)
        setError(null)
      })
      .catch((err) => {
        if (!controller.signal.aborted) setError(errorMessage(err))
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false)
      })
    return () => controller.abort()
  }, [])

  React.useEffect(() => {
    const selected = snippets.find((snippet) => snippetKey(snippet) === selectedKey) ?? null
    if (!selected) {
      setSelectedDetail(null)
      setDetailError(null)
      return
    }

    const controller = new AbortController()
    snippetsApi
      .get(selected.name, controller.signal)
      .then((detail) => {
        setSelectedDetail(detail)
        setDetailError(null)
      })
      .catch((err) => {
        if (controller.signal.aborted) return
        setSelectedDetail(null)
        setDetailError(errorMessage(err))
      })

    return () => controller.abort()
  }, [selectedKey, snippets])

  const tags = React.useMemo(() => collectSnippetTags(snippets), [snippets])
  const [readHistory, setReadHistory] = React.useState<{ epoch: number; history: SnippetRunHistory } | null>(null)
  // Receipts belong to the authority that read them, so another one starts from nothing.
  const runHistory = React.useMemo<SnippetRunHistory>(() => readHistory?.epoch === authorityEpoch ? readHistory.history : { kind: 'loading' }, [readHistory, authorityEpoch])
  const [statusChip, setStatusChip] = React.useState<SnippetStatusChip>('all')
  React.useEffect(() => {
    const controller = new AbortController()
    recentRunHistory(controller.signal)
      .then((history) => { if (!controller.signal.aborted) setReadHistory({ epoch: authorityEpoch, history }) })
      .catch((err) => { if (!controller.signal.aborted) setReadHistory({ epoch: authorityEpoch, history: { kind: 'error', message: errorMessage(err) } }) })
    return () => controller.abort()
  }, [authorityEpoch, historyRevision])
  const runStats = React.useMemo(() => snippetRunStats(runHistory.kind === 'ready' ? runHistory.receipts : []), [runHistory])
  const visible = React.useMemo(
    () => sortSnippetsByName(filterSnippets(snippets, query, activeTag), sortDirection)
      .filter((snippet) => statusChip === 'all' || runStats.get(snippet.name)?.status === statusChip),
    [snippets, query, activeTag, sortDirection, statusChip, runStats],
  )

  const selected = React.useMemo(
    () => snippets.find((snippet) => snippetKey(snippet) === selectedKey) ?? null,
    [selectedKey, snippets],
  )
  const selectedDetailLoaded = selectedDetail?.name === selected?.name && selectedDetail?.source === selected?.source
  const parsed = React.useMemo(
    () => parseSnippetBody(selectedDetailLoaded ? selectedDetail?.body : null),
    [selectedDetail, selectedDetailLoaded],
  )
  const sourceTokens = React.useMemo(() => tokenizeSnippetSource(parsed.source), [parsed.source])


  const runAction = async (snippet: Pick<SnippetInfo, 'source' | 'name'>, label: string, fn: () => Promise<unknown>) => {
    const action = { key: actionKey(snippet), label, name: snippet.name }
    setRunningActions((current) => [...current, action])
    clearActionState(snippet)
    // Started from an unselected row, it opens the detail that shows it.
    setSelectedKey(snippetKey(snippet))
    try {
      const result = await fn()
      setActionState(snippet, { kind: actionResultFailed(result) ? 'error' : 'success', label, detail: resultText(result) })
    } catch (err) {
      setActionState(snippet, { kind: 'error', label, detail: errorMessage(err) })
    } finally {
      setRunningActions((current) => current.filter((other) => other !== action))
      if (label === 'Execute' || label === 'Test') setHistoryRevision((value) => value + 1)
    }
  }

  /** Coerce the INPUTS table into typed params before test/exec. */
  const withParams = (
    snippet: SnippetInfo,
    label: string,
    fn: (params: Record<string, unknown>) => Promise<unknown>,
  ) => {
    const built = buildSnippetParams(snippet.inputs, inputValues[snippetKey(snippet)])
    if (!built.ok) {
      setActionState(snippet, { kind: 'error', label, detail: built.error })
      setSelectedKey(snippetKey(snippet))
      return
    }
    if (label === 'Execute') { setExecutionPreview({name:snippet.name,params:built.params,epoch:authorityEpoch}); return }
    void runAction(snippet, label, () => fn(built.params))
  }

  const setInputValue = (key: string, name: string, value: string) => {
    setInputValues((current) => ({ ...current, [key]: { ...current[key], [name]: value } }))
  }

  const actionState = selected ? actionStates[actionKey(selected)] : undefined
  // While any snippet's action runs, the detail buttons wait for it.
  const runningAction = runningActions.find(({ key }) => key.startsWith(`${authorityEpoch}:`))
  const running = runningAction?.label ?? null
  const runningHere = (selected && runningActions.findLast(({ key }) => key === actionKey(selected))?.label) ?? null

  const resetCreate = () => {
    setTypedCode(undefined)
    sourceNameRef.current = ''
    setBuilderInputSpecsState({})
    setBuilderEdit(undefined)
    setBuilderMappingError('')
    setCreateStep(0)
    setCreateIntent('inspect')
    setWorkflowPlan({version:1,steps:[]})
    setToolSchemas({})
    setCreateInputJson('{}')
    setExpertCreate(false)
    setCreateName('')
    setCreateDescription('')
    setCreateBody('async () => {\n  return { ok: true }\n}')
    setCreateError(null)
  }

  const closeDraft = (kind: 'create' | 'edit') => {
    setDiscardDraft(null)
    if (kind === 'edit') { setEditOpen(false); return }
    setCreateOpen(false)
    resetCreate()
  }

  /** Cancel, Escape, the close button and an outside click. A save in progress is waited for. */
  const requestCloseDraft = (kind: 'create' | 'edit') => {
    if (kind === 'create' ? creating : saving) return
    const changed = kind === 'create'
      ? createDraft !== openedCreateDraftRef.current || Boolean(builderMappingError) || builderUncommittedText
      : editBody !== (selectedDetail?.body ?? '') || editDescription !== (selectedDetail?.description ?? '')
    if (changed) setDiscardDraft(kind)
    else closeDraft(kind)
  }

  const applyBuilderDraft = () => {
    if (createIntent !== 'custom' && builderMappingError) { setCreateError(builderMappingError); return }
    const tools = [...new Set(workflowPlan.steps.map(step => step.tool))]
    let exampleInput: Record<string, unknown>
    try {
      const parsed = JSON.parse(createInputJson) as unknown
      if (!isObject(parsed) || Array.isArray(parsed)) throw new Error('Inputs must be a JSON object.')
      for (const name of Object.keys(parsed)) {
        if (!/^[A-Za-z0-9_-]{1,128}$/.test(name)) {
          throw new Error(`Input name "${name}" must contain 1–128 letters, digits, underscores, or hyphens.`)
        }
      }
      exampleInput = parsed
    } catch (err) {
      setCreateError(err instanceof Error ? err.message : 'Inputs must be valid JSON.')
      return
    }
    setCreateError(null)
    const safeName = createName.trim() || 'my-workflow'
    const description = createDescription.trim() || 'Reusable Labby workflow'
    if (!/^[a-z0-9][a-z0-9_-]*$/.test(safeName)) {
      setCreateError('Workflow name must contain lowercase letters, digits, underscores, or hyphens and start with a letter or digit.')
      return
    }
    if (/[\r\n]/.test(description) || description.startsWith('"') || description.endsWith('"')) {
      setCreateError('Description must fit on one line and cannot start or end with a double quote.')
      return
    }
    if (createIntent === 'custom') { reviewCurrentCode(safeName); return }
    let execution: string
    const unresolved = workflowPlan.steps.flatMap(step=>JSON.stringify(step.mapping).match(/\$input\.[A-Za-z0-9_-]+/g)??[]).map(reference=>reference.slice(7)).find(name=>!Object.prototype.hasOwnProperty.call(exampleInput,name)&&!Object.prototype.hasOwnProperty.call(builderInputSpecsState,name))
    if (unresolved) { setCreateError(`Unknown snippet input ${unresolved}`); return }
    try {
      for (const step of workflowPlan.steps) {
        const schemaError = toolSchemas[step.id] ? mappedParameterError(toolSchemas[step.id], step.mapping, exampleInput,builderInputSpecsState) : undefined
        if (schemaError) throw new Error(`${step.id}: ${schemaError}`)
      }
      execution = generateWorkflowCode(workflowPlan)
    } catch (err) { setCreateError(errorMessage(err)); return }
    let inputLines:string[]
    try { inputLines=inputSpecsFrontmatter(builderInputSpecs(builderInputSpecsState,exampleInput,inheritedInputSchema(workflowPlan,toolSchemas),inheritedInputSchema(workflowPlan,toolSchemas,'ignore'))) } catch(error){setCreateError(errorMessage(error));return}
    const declarations = [
      ...(inputLines.length ? ['inputs:',...inputLines] : []),
      ...(tools.length ? ['tools:', ...tools.map((tool) => `  - ${JSON.stringify(tool)}`)] : []),
    ]
    const edited = builderEdit ? withWorkflowDraft(builderEdit, { name: safeName, description, declarations, code: execution }) : null
    const body = edited ?? [
      '---',
      `name: ${safeName}`,
      `description: ${description}`,
      `tags: [builder, ${createIntent}]`,
      ...declarations,
      '---',
      '',
      workflowIntroduction({ name: safeName, description }),
      '',
      '```js',
      execution,
      '```',
    ].join('\n')
    const typed = typedCode?.text === createBody && typedCode.over !== createBody
    if (typed && body !== createBody) { setReplacementDraft(body); return }
    setCreateBody(body)
    sourceNameRef.current = safeName
    setCreateStep(2)
  }

  /** Continue with the code as it stands, under the workflow's current name. */
  const reviewCurrentCode = (name: string) => {
    const rename = (text: string) => withRenamedSource(text, sourceNameRef.current, name)
    if (typedCode?.text === createBody) setTypedCode({ text: rename(createBody), over: rename(typedCode.over) })
    setCreateBody(rename(createBody))
    sourceNameRef.current = name
    setExpertCreate(true)
    setCreateStep(2)
  }

  const typeCode = (text: string) => {
    setTypedCode({ text, over: typedCode?.text === createBody ? typedCode.over : createBody })
    setCreateBody(text)
  }

  /** Both answers continue to the review step: with the new draft, or with the code that was typed. */
  const answerReplacement = (draft: string | undefined) => {
    setReplacementDraft(undefined)
    if (draft === undefined) { reviewCurrentCode(createName.trim()); return }
    setCreateBody(draft)
    sourceNameRef.current = createName.trim()
    setCreateStep(2)
  }

  /** Whether the draft that was being saved still belongs to the signed-in user. */
  const sameSession = () => getBrowserSessionEpoch() === authorityEpoch

  /** Replace the saved source that was read; a snippet that already overrides a built-in keeps doing so. */
  const replacing = (name: string, digest: string | undefined) => ({
    force: true,
    expected_digest: digest,
    ...(overriddenNames.includes(name) ? { shadow_builtin: true } : {}),
  })

  const createSnippet = async (runAfterSave = false) => {
    const name = createName.trim()
    if (!name) {
      setCreateError('Name is required.')
      return
    }
    if (!createBody.trim()) {
      setCreateError('Snippet body is required.')
      return
    }

    const replaces = builderEdit?.content_digest && builderEdit.name === name ? builderEdit.content_digest : undefined
    setCreating(true)
    setCreateError(null)
    try {
      const runParams = runAfterSave ? JSON.parse(createInputJson) as Record<string, unknown> : {}
      await snippetsApi.validate(name, createBody)
      const created = await snippetsApi.create({
        name,
        body: createBody,
        // Under a new name this is a copy: without force the server refuses a name that is taken.
        ...(replaces ? replacing(name, replaces) : {}),
        ...(createDescription.trim() ? { description: createDescription.trim() } : {}),
      })
      await reload()
      if (!sameSession()) return
      setSelectedKey(snippetKey(created))
      setCreateOpen(false)
      resetCreate()
      if (runAfterSave) {
        setExecutionPreview({name:created.name,params:runParams,epoch:authorityEpoch})
      } else {
        setActionState(created, replaces
          ? { kind: 'success', label: 'Save', detail: `Saved ${created.name}` }
          : { kind: 'success', label: 'Create', detail: `Created ${created.name}` })
      }
    } catch (err) {
      if (sameSession()) setCreateError(err instanceof SnippetsApiError && err.code === 'confirmation_required'
        ? `${name} is the name of a built-in snippet. Choose another name.`
        : errorMessage(err))
    } finally {
      setCreating(false)
    }
  }

  const openEditor = () => {
    if (!selected || selected.source === 'builtin') return
    if (!selectedDetailLoaded || !selectedDetail) {
      setActionState(selected, { kind: 'error', label: 'Edit', detail: 'Wait for the snippet source to finish loading.' })
      return
    }
    setEditDigest(selectedDetail.content_digest ?? undefined)
    setEditDescription(selectedDetail.description ?? '')
    setEditBody(selectedDetail.body)
    setEditError(null)
    setEditOpen(true)
  }

  const saveSnippet = async () => {
    if (!selected || selected.source === 'builtin') return
    if (!editBody.trim()) {
      setEditError('Snippet body is required.')
      return
    }

    setSaving(true)
    setEditError(null)
    try {
      const descriptionChanged = editDescription !== (selectedDetail?.description ?? '')
      const body = descriptionChanged ? withSnippetDescription(editBody, editDescription.trim()) : editBody
      await snippetsApi.validate(selected.name, body)
      const updated = await snippetsApi.create({
        name: selected.name,
        body,
        ...(editDescription.trim() ? { description: editDescription.trim() } : {}),
        ...replacing(selected.name, editDigest),
      })
      await reload()
      if (!sameSession()) return
      setSelectedKey(snippetKey(updated))
      setEditOpen(false)
      setActionState(updated, { kind: 'success', label: 'Save', detail: `Saved ${updated.name}` })
    } catch (err) {
      if (sameSession()) setEditError(errorMessage(err))
    } finally {
      setSaving(false)
    }
  }

  const removeConfirmSnippet = removeConfirmKey
    ? (snippets.find((snippet) => snippetKey(snippet) === removeConfirmKey) ?? null)
    : null

  // Removal reports through a toast, not `actionState`. Every other action on
  // this page reports inside the selected snippet's detail row, which is right
  // for them because their subject still exists afterwards. Removal destroys
  // its own subject: `reload` moves the selection to a different snippet, or to
  // null when that was the last one — so a detail-row message lands under an
  // unrelated snippet or renders nowhere at all. A toast also sidesteps the
  // original bug directly, since it portals above the confirmation dialog's
  // modal overlay instead of behind it. This matches how the gateways page
  // reports the same action (`toast.success('Server removed successfully')`).
  const confirmRemove = async () => {
    const snippet = removeConfirmSnippet
    if (!snippet) {
      setRemoveConfirmKey(null)
      return
    }
    setRemoving(true)
    try {
      const result = await snippetsApi.remove(snippet.name)
      // The backend signals refusal by throwing, so `removed: false` is not
      // reachable today — but reporting "Removed X" without looking would be
      // the same unverified-success bug this page's Save flow already had.
      // Read it before `reload`, which can fail on its own and must not be
      // able to turn a completed removal into a "Remove failed".
      const removed = result.removed
      await reload()
      if (removed) {
        clearActionState(snippet)
        toast.success(`Removed ${snippet.name}`)
      } else {
        toast.error(`${snippet.name} was not removed.`)
      }
    } catch (err) {
      toast.error(`Remove failed: ${errorMessage(err)}`)
    } finally {
      setRemoveConfirmKey(null)
      setRemoving(false)
    }
  }

  const copyRunCommand = async (snippet: SnippetInfo) => {
    const command = `labby snippet run ${snippet.name} --json`
    try {
      await navigator.clipboard.writeText(command)
      toast.success('Run command copied')
    } catch {
      toast.error(`Copy failed. Run: ${command}`)
    }
  }

  const historyRead = runHistory.kind === 'ready'
  const statusCount = (chip: Exclude<SnippetStatusChip, 'all'>) => !historyRead ? undefined : snippets.filter((snippet) => runStats.get(snippet.name)?.status === chip).length
  const noTelemetry = runHistory.kind === 'ready' ? `No run among the last ${SNIPPET_HISTORY_WINDOW} receipts`
    : runHistory.kind === 'loading' ? 'Reading run history'
    : runHistory.kind === 'disabled' ? 'Run receipts are disabled on this gateway'
    : 'Run history could not be read'

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Snippets' }]} />
      <div className="orbit-page" data-catalog-page="snippets">
        <OrbitPageHead
          eyebrow="Catalog · Library"
          title="Snippets"
          sub="Saved Code Mode workflows you run by name, with receipts and replay."
          actions={<OrbitButton tone="primary" icon={<Plus />} aria-label="New snippet" title="New snippet" onClick={() => setCreateOpen(true)}>New snippet</OrbitButton>}
        />

        {diagnostics?.length || diagnosticsOmitted > 0 ? <div role="alert" className="orbit-banner block text-sm text-aurora-error">
          <strong>Some snippet files could not be loaded</strong>
          {diagnostics?.map((diagnostic, index) => <p key={index}>{diagnostic.path}: {diagnostic.message}</p>)}
          {diagnosticsOmitted > 0 ? <p>{diagnosticsOmitted} additional diagnostics omitted. Fix the reported files and refresh to inspect more.</p> : null}
        </div> : null}

        {runHistory.kind === 'error' ? (
          <OrbitBanner title="Run history could not be read." action={<OrbitButton onClick={() => setHistoryRevision((value) => value + 1)}>Retry</OrbitButton>}>{runHistory.message}</OrbitBanner>
        ) : runHistory.kind === 'disabled' ? (
          <OrbitBanner title="Run receipts are disabled on this gateway.">Runs, last run and status cannot be shown.</OrbitBanner>
        ) : null}

        <OrbitToolbar
          search={query}
          onSearch={setQuery}
          placeholder="Filter snippets"
          chips={[{ id: 'all', label: 'All', count: snippets.length }, { id: 'ok', label: 'OK', count: statusCount('ok') }, { id: 'failed', label: 'Failed', count: statusCount('failed') }]}
          active={statusChip}
          onChip={(id) => setStatusChip(id as SnippetStatusChip)}
        >
          {tags.length ? <div className="orbit-chips" role="group" aria-label="Tags">{tags.map((tag) => {
            const active = activeTag === tag
            return <button key={tag} type="button" className="orbit-filter-chip" aria-pressed={active} onClick={() => setActiveTag(active ? null : tag)}>{tag}</button>
          })}</div> : null}
          <span className="orbit-muted whitespace-nowrap text-xs tabular-nums">{visible.length} of {snippets.length} snippets</span>
        </OrbitToolbar>

        <section className="orbit-card orbit-table-wrap" aria-label="Snippet list">
          <div className="orbit-tbl" style={{ minWidth: 720 }}>
            {/* Only SNIPPET is sortable; the run columns come from recent receipts. */}
            <div className="orbit-th" style={{ gridTemplateColumns: SNIPPET_COLUMNS }}>
              <span>
                <button type="button" className="catalog-th-sort" onClick={() => setSortDirection((current) => (current === 'asc' ? 'desc' : 'asc'))}>
                  Snippet
                  {sortDirection === 'asc' ? <ArrowUp size={10} /> : <ArrowDown size={10} />}
                </button>
              </span>
              <span title="Tool calls made by the most recent run">Calls</span>
              <span title={`Runs among the last ${SNIPPET_HISTORY_WINDOW} receipts`}>Runs</span>
              <span>Last run</span>
              <span>Status</span>
              <span aria-hidden="true" />
            </div>

            {error ? (
              <div className="orbit-empty text-aurora-error">Failed to load snippets: {error}</div>
            ) : loading && snippets.length === 0 ? (
              Array.from({ length: 5 }, (_, index) => (
                <div key={index} className="orbit-tr animate-pulse" style={{ gridTemplateColumns: SNIPPET_COLUMNS, cursor: 'default' }}>
                  <span style={{ height: 10, borderRadius: 4, background: 'color-mix(in srgb, var(--aurora-text-muted) 18%, transparent)' }} />
                </div>
              ))
            ) : visible.length === 0 ? (
              <div className="orbit-empty">
                {snippets.length === 0
                  ? 'No executable snippets found.'
                  : statusChip !== 'all' && !historyRead
                    ? `${noTelemetry}, so snippets cannot be filtered by status.`
                    : 'No snippets match this filter.'}
              </div>
            ) : (
              visible.map((snippet) => {
                const key = snippetKey(snippet)
                const isSelected = selected ? snippetKey(selected) === key : false
                const stats = runStats.get(snippet.name)
                return (
                  <React.Fragment key={key}>
                    <div
                      className="orbit-tr"
                      // The name is the row's button; a click anywhere beside the buttons does the same.
                      onClick={(event) => {
                        if (!(event.target as HTMLElement).closest('button')) setSelectedKey(isSelected ? null : key)
                      }}
                      style={{ gridTemplateColumns: SNIPPET_COLUMNS }}
                    >
                      <span className="orbit-td">
                        <span className="orbit-cell-name">
                          <span className="orbit-icon-box" aria-hidden="true" title={`${snippet.source} snippet · ${snippet.path}`}><FileCode2 /></span>
                          <span>
                            <button type="button" className="catalog-row-toggle" aria-pressed={isSelected} onClick={() => setSelectedKey(isSelected ? null : key)}>
                              <span className="orbit-mono">{snippet.name}</span>{' '}
                              <span className="orbit-muted" style={{ fontWeight: 400, marginLeft: 4, fontSize: 12 }}>{snippet.description ?? 'No description provided.'}</span>
                            </button>
                          </span>
                        </span>
                      </span>
                      <span className="orbit-td">{stats && stats.status !== 'unfinished' ? stats.calls : <MissingCell align="start" title={`Calls — ${stats ? UNFINISHED_RUN : noTelemetry}`} />}</span>
                      <span className="orbit-td">{stats ? stats.runs : <MissingCell align="start" title={`Runs — ${noTelemetry}`} />}</span>
                      <span className="orbit-td orbit-muted">{stats ? formatRunAge(stats.lastRunMs) : <MissingCell align="start" title={`Last run — ${noTelemetry}`} />}</span>
                      <span className="orbit-td" title={stats?.status === 'unfinished' ? UNFINISHED_RUN : undefined}>{stats ? <OrbitBadge tone={RUN_STATUS_BADGE[stats.status].tone}>{RUN_STATUS_BADGE[stats.status].label}</OrbitBadge> : historyRead ? <OrbitBadge tone="neutral">Not run</OrbitBadge> : <MissingCell align="start" title={`Status — ${noTelemetry}`} />}</span>
                      <span className="orbit-td orbit-td-trail">
                        <button
                          type="button"
                          className="orbit-icon-btn"
                          title="Execute now"
                          aria-label={`Execute ${snippet.name}`}
                          onClick={() =>
                            withParams(snippet, 'Execute', (params) =>
                              snippetsApi.exec(snippet.name, params),
                            )
                          }
                        >
                          <Play size={12} fill="currentColor" strokeWidth={0} />
                        </button>
                      </span>
                    </div>

                    {isSelected ? (
                      <div
                        style={{
                          borderTop:
                            '1px solid color-mix(in srgb, var(--aurora-accent-primary) 20%, var(--aurora-border-default))',
                          boxShadow:
                            'inset 3px 0 0 color-mix(in srgb, var(--aurora-accent-primary) 42%, transparent)',
                        }}
                      >
                        <div
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            gap: 6,
                            flexWrap: 'wrap',
                            padding: '10px 16px',
                            borderBottom:
                              '1px solid color-mix(in srgb, var(--aurora-border-default) 55%, var(--aurora-page-bg))',
                            background: 'var(--gw0-0_30)',
                          }}
                        >
                          {(snippet.tags ?? []).map((tag) => (
                            <span
                              key={tag}
                              style={{
                                display: 'inline-flex',
                                alignItems: 'center',
                                height: 19,
                                padding: '0 8px',
                                borderRadius: 6,
                                border:
                                  '1px solid color-mix(in srgb, var(--aurora-border-strong) 80%, transparent)',
                                background: 'var(--gw0-0_48)',
                                fontSize: 9.5,
                                fontWeight: 650,
                                letterSpacing: '0.06em',
                                textTransform: 'uppercase',
                                color: 'var(--aurora-text-muted)',
                              }}
                            >
                              {tag}
                            </span>
                          ))}
                          <span className="text-xs text-aurora-text-muted">{snippet.source} · {snippet.path}{snippet.source === 'user' && overriddenNames.includes(snippet.name) ? ' · overrides built-in' : ''}</span>
                          <div style={{ flex: '1 1 0%' }} />
                          <DetailButton
                            label="Validate"
                            icon={<ShieldCheck size={11} />}
                            busy={runningHere === 'Validate'}
                            disabled={running !== null}
                            onClick={() =>
                              void runAction(snippet, 'Validate', () => snippetsApi.validate(snippet.name))
                            }
                          />
                          <DetailButton
                            label="Test offline"
                            icon={<FlaskConical size={11} />}
                            busy={runningHere === 'Test offline'}
                            disabled={running !== null}
                            onClick={() => withParams(snippet, 'Test offline', (params) => {
                              const raw = fixtureJson[key]?.trim()
                              const fixture: unknown = raw ? JSON.parse(raw) : undefined
                              if (fixture !== undefined && (!isObject(fixture) || Array.isArray(fixture))) throw new Error('Fixture must be a JSON object.')
                              return snippetsApi.testOffline(snippet.name, params, fixture as Record<string, unknown> | undefined)
                            })}
                          />
                          <DetailButton
                            label="Test live"
                            icon={<FlaskConical size={11} />}
                            busy={runningHere === 'Test'}
                            disabled={running !== null}
                            onClick={() =>
                              withParams(snippet, 'Test', (params) =>
                                snippetsApi.testLive(snippet.name, params),
                              )
                            }
                          />
                          <DetailButton
                            label="Execute"
                            icon={<Play size={11} fill="currentColor" strokeWidth={0} />}
                            busy={runningHere === 'Execute'}
                            disabled={running !== null}
                            primary
                            onClick={() =>
                              withParams(snippet, 'Execute', (params) =>
                                snippetsApi.exec(snippet.name, params),
                              )
                            }
                          />
                          <DetailButton
                            label="Copy run command"
                            icon={<Copy size={11} />}
                            disabled={running !== null}
                            onClick={() => void copyRunCommand(snippet)}
                          />
                          {snippet.source !== 'builtin' ? (
                            <>
                              {selectedDetailLoaded && selectedDetail && readWorkflowPlan(selectedDetail.body) ? <DetailButton label="Edit workflow" icon={<Pencil size={11}/>} disabled={running !== null || !selectedDetailLoaded || !selectedDetail.content_digest} onClick={()=>{const plan=readWorkflowPlan(selectedDetail.body);if(!plan)return;resetCreate();setWorkflowPlan(plan);setCreateName(selectedDetail.name);setCreateDescription(selectedDetail.description??'');setCreateInputJson(JSON.stringify(Object.fromEntries(Object.entries(selectedDetail.inputs??{}).filter(([,spec])=>spec.default!==undefined).map(([name,spec])=>[name,spec.default])),null,2));setBuilderInputSpecsState(selectedDetail.inputs??{});setBuilderEdit(selectedDetail);sourceNameRef.current=selectedDetail.name;setCreateBody(selectedDetail.body);setCreateStep(1);setCreateOpen(true)}}/> : null}
                              <DetailButton
                                label="Edit"
                                icon={<Pencil size={11} />}
                                disabled={running !== null || !selectedDetailLoaded}
                                onClick={openEditor}
                              />
                              <DetailButton
                                label="Remove"
                                icon={<Trash2 size={11} />}
                                disabled={running !== null}
                                danger
                                onClick={() => setRemoveConfirmKey(snippetKey(snippet))}
                              />
                            </>
                          ) : null}
                        </div>

                        <div
                          style={{
                            padding: '14px 16px',
                            display: 'flex',
                            flexDirection: 'column',
                            gap: 14,
                          }}
                        >
                          <div>
                            <SectionLabel>Tools called</SectionLabel>
                            {detailError ? (
                              <p style={{ margin: 0, fontSize: 11.5, color: 'var(--aurora-error)' }}>
                                Failed to load snippet body: {detailError}
                              </p>
                            ) : !selectedDetailLoaded ? (
                              <p style={{ margin: 0, fontSize: 11.5, color: 'var(--aurora-text-muted)' }}>
                                Loading source…
                              </p>
                            ) : parsed.tools.length === 0 ? (
                              <p style={{ margin: 0, fontSize: 11.5, color: 'var(--aurora-text-muted)' }}>
                                No <code>callTool</code> references found in this snippet&apos;s source.
                              </p>
                            ) : (
                              <div style={{ display: 'flex', gap: 5, flexWrap: 'wrap' }}>
                                {parsed.tools.map((tool) => (
                                  <span
                                    key={tool}
                                    style={{
                                      display: 'inline-flex',
                                      alignItems: 'center',
                                      gap: 5,
                                      height: 24,
                                      padding: '0 9px',
                                      borderRadius: 8,
                                      border:
                                        '1px solid color-mix(in srgb, var(--aurora-accent-primary) 24%, transparent)',
                                      background:
                                        'color-mix(in srgb, var(--aurora-accent-primary) 8%, transparent)',
                                      fontSize: 11,
                                      color: 'var(--aurora-accent-strong)',
                                    }}
                                  >
                                    {tool}
                                  </span>
                                ))}
                              </div>
                            )}
                          </div>

                          <div>
                            <SectionLabel>Inputs</SectionLabel>
                            {inputEntries(snippet).length === 0 ? (
                              <p style={{ margin: 0, fontSize: 11.5, color: 'var(--aurora-text-muted)' }}>
                                This snippet does not declare typed inputs.
                              </p>
                            ) : (
                              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                                {inputEntries(snippet).map(([name, spec]) => (
                                  <div key={name}>
                                    <div
                                      style={{
                                        display: 'grid',
                                        gridTemplateColumns: '140px 90px minmax(0px, 1fr)',
                                        gap: 10,
                                        alignItems: 'center',
                                      }}
                                    >
                                      <span style={{ fontSize: 11.5, color: 'var(--aurora-text-primary)' }}>
                                        {name}
                                      </span>
                                      <span style={{ fontSize: 10.5, color: 'var(--aurora-text-muted)' }}>
                                        {spec.ty}
                                        {spec.required ? ' *' : ''}
                                        {spec.nullable ? ' · null allowed' : ''}
                                      </span>
                                      <input
                                        aria-label={name}
                                        placeholder={inputPlaceholder(spec)}
                                        value={inputValues[key]?.[name] ?? ''}
                                        onChange={(event) => setInputValue(key, name, event.target.value)}
                                        style={{
                                          ...CONTROL,
                                          height: 30,
                                          padding: '0 10px',
                                          borderRadius: 8,
                                          fontSize: 11,
                                        }}
                                      />
                                    </div>
                                    {spec.description ? (
                                      <p
                                        style={{
                                          margin: '3px 0 0',
                                          fontSize: 10.5,
                                          color: 'color-mix(in srgb, var(--aurora-text-muted) 80%, transparent)',
                                        }}
                                      >
                                        {spec.description}
                                      </p>
                                    ) : null}
                                  </div>
                                ))}
                              </div>
                            )}
                          </div>

                          <div className="grid gap-2">
                            <Label htmlFor={`fixture-${key}`}>Offline fixture (JSON, optional)</Label>
                            <Textarea id={`fixture-${key}`} value={fixtureJson[key] ?? ''} onChange={(event) => setFixtureJson((current) => ({ ...current, [key]: event.target.value }))} className="min-h-28 font-mono text-xs" placeholder="Leave blank to use this snippet's adjacent .test.json fixture" />
                            <p className="text-xs text-aurora-text-muted">Offline tests use mocked responses and report assertions and budgets. They never call live tools.</p>
                          </div>
                          <SnippetHistory key={snippetKey(snippet)} name={snippet.name} revision={historyRevision} onReplay={receipt=>setExecutionPreview({name:receipt.snippet_name,executionId:receipt.execution_id,params:{},epoch:authorityEpoch})} />
                          {/* Deliberate addition: the mock has no tutorial region,
                              but built-in snippets ship rendered walkthroughs and
                              dropping them would lose real functionality. */}
                          {selectedDetailLoaded && parsed.tutorial ? (
                            <div>
                              <SectionLabel>Tutorial</SectionLabel>
                              <div
                                style={{
                                  ...CODE_BLOCK,
                                  fontFamily: 'inherit',
                                  fontSize: 12,
                                  lineHeight: 1.6,
                                  whiteSpace: 'normal',
                                }}
                              >
                                <SafeMarkdown
                                  text={parsed.tutorial}
                                  className="text-aurora-text-muted [&_h1]:font-display [&_h1]:text-[17px] [&_h1]:font-extrabold [&_h1]:text-aurora-text-primary [&_h2]:mt-4 [&_h2]:font-display [&_h2]:text-[14px] [&_h2]:font-bold [&_h2]:text-aurora-text-primary [&_h3]:mt-3 [&_h3]:font-semibold [&_h3]:text-aurora-text-primary [&_li]:my-1 [&_ol]:my-2 [&_ol]:list-decimal [&_ol]:pl-5 [&_p]:my-2 [&_pre]:my-2 [&_pre]:overflow-auto [&_pre]:rounded-[8px] [&_pre]:border [&_pre]:border-aurora-border-strong [&_pre]:bg-aurora-control-surface [&_pre]:p-2.5 [&_table]:my-2 [&_td]:border [&_td]:border-aurora-border-strong [&_td]:px-2 [&_td]:py-1 [&_th]:border [&_th]:border-aurora-border-strong [&_th]:px-2 [&_th]:py-1 [&_ul]:my-2 [&_ul]:list-disc [&_ul]:pl-5"
                                />
                              </div>
                            </div>
                          ) : null}

                          <div>
                            <SectionLabel>Source</SectionLabel>
                            {detailError ? (
                              <p style={{ margin: 0, fontSize: 11.5, color: 'var(--aurora-error)' }}>
                                Failed to load snippet body: {detailError}
                              </p>
                            ) : !selectedDetailLoaded ? (
                              <p style={{ margin: 0, fontSize: 11.5, color: 'var(--aurora-text-muted)' }}>
                                Loading source…
                              </p>
                            ) : (
                              <pre style={CODE_BLOCK}>
                                {sourceTokens.map((token, tokenIndex) => (
                                  <span
                                    key={tokenIndex}
                                    style={{ color: TOKEN_COLOR[token.kind] }}
                                  >
                                    {token.text}
                                  </span>
                                ))}
                              </pre>
                            )}
                          </div>

                          {runningAction && !runningHere ? (
                            <p role="status" className="m-0 text-xs text-aurora-text-muted">
                              Waiting for {runningAction.label.toLowerCase()} of {runningAction.name} to finish.
                            </p>
                          ) : null}
                          {runningHere ? (
                            <div>
                              <SectionLabel>{runningHere} running</SectionLabel>
                              <p
                                style={{
                                  margin: 0,
                                  display: 'flex',
                                  alignItems: 'center',
                                  gap: 6,
                                  fontSize: 11.5,
                                  color: 'var(--aurora-text-muted)',
                                }}
                              >
                                <Loader2 className="animate-spin" size={12} />
                                Running {runningHere.toLowerCase()}…
                              </p>
                            </div>
                          ) : null}
                          {actionState ? (
                            <div>
                              <SectionLabel>{actionState.label} {actionState.kind === 'success' ? 'completed' : 'failed'}</SectionLabel>
                              <pre
                                style={{
                                  ...CODE_BLOCK,
                                  maxHeight: 240,
                                  color:
                                    actionState.kind === 'error'
                                      ? 'var(--aurora-error)'
                                      : 'var(--aurora-text-muted)',
                                }}
                              >
                                {actionState.detail}
                              </pre>
                            </div>
                          ) : null}
                        </div>
                      </div>
                    ) : null}
                  </React.Fragment>
                )
              })
            )}
          </div>
          </section>
      </div>
      <Dialog open={createOpen} onOpenChange={(open) => { if (open) setCreateOpen(true); else requestCloseDraft('create') }}>
        <DialogContent className="max-w-3xl" showCloseButton={!creating}>
          <DialogHeader className="shrink-0">
            <DialogTitle className="flex items-center gap-2"><WandSparkles className="size-5 text-cyan-400" /> Build a snippet</DialogTitle>
            <DialogDescription>
              Turn an intent into a reusable workflow. You can inspect and edit every generated line before saving.
            </DialogDescription>
          </DialogHeader>
          <ol className="flex shrink-0 gap-2" aria-label="Builder progress">
            {['Choose a pattern', 'Name and tools', 'Review and run'].map((label, index) => (
              <li key={label} aria-current={index === createStep ? 'step' : undefined} className={`flex-1 rounded-aurora-1 border px-3 py-2 text-xs ${index === createStep ? 'border-aurora-accent-primary/60 bg-aurora-accent-primary/10 text-aurora-accent-primary' : index < createStep ? 'border-aurora-success/30 text-aurora-success' : 'border-aurora-border-subtle text-aurora-text-muted'}`}>
                <span className="mr-2 font-mono">{index + 1}</span>{label}
              </li>
            ))}
          </ol>
          <div className="grid min-h-0 flex-1 gap-4 overflow-y-auto py-3">
            {createStep === 0 ? (
              <div className="grid grid-cols-2 gap-3">
                {([
                  ['inspect', 'Inspect one system', 'Run one tool and return a clear, reusable result.'],
                  ['transform', 'Run a sequence', 'Call tools in order when each step contributes to the final result.'],
                  ['fanout', 'Gather in parallel', 'Ask several independent tools at once and collect every result.'],
                  ['custom', 'Start from code', 'Skip the guide and open the full expert editor.'],
                ] as const).map(([id, title, copy]) => (
                  <button key={id} type="button" aria-pressed={createIntent === id} onClick={() => { setCreateIntent(id); if (id === 'custom') setExpertCreate(true) }} className={`rounded-aurora-2 border p-4 text-left transition ${createIntent === id ? 'border-aurora-accent-primary/60 bg-aurora-accent-primary/10' : 'border-aurora-border-subtle bg-aurora-panel-low hover:border-aurora-accent-primary/30'}`}>
                    <strong className="block text-sm text-aurora-text-primary">{title}</strong>
                    <span className="mt-2 block text-xs leading-5 text-aurora-text-muted">{copy}</span>
                  </button>
                ))}
              </div>
            ) : createStep === 1 ? (
              <div className="grid gap-4">
                <div className="grid grid-cols-2 gap-3">
                  <div className="grid gap-2"><Label htmlFor="snippet-name">Workflow name</Label><Input id="snippet-name" value={createName} onChange={(event) => setCreateName(event.target.value)} placeholder="daily-fleet-check" autoComplete="off" aria-describedby={savesCopy ? 'snippet-name-copy' : undefined} /></div>
                  <div className="grid gap-2"><Label htmlFor="snippet-description">What should it accomplish?</Label><Input id="snippet-description" value={createDescription} onChange={(event) => setCreateDescription(event.target.value)} placeholder="Check the fleet and highlight anything unhealthy" /></div>
                  {savesCopy ? <p id="snippet-name-copy" className="col-span-2 text-xs text-aurora-text-muted [overflow-wrap:anywhere]">Saves a copy as {createName.trim()}. {builderEdit?.name} stays unchanged.</p> : null}
                </div>
                <div className="grid gap-2">
                  <strong className="text-sm leading-none font-medium">{createIntent === 'custom' ? 'Custom source' : 'Selected tools'}</strong>
                  <p className="text-xs text-aurora-text-muted">{createIntent === 'custom' ? 'Continue to edit your async JavaScript source. Tools are optional for custom code.' : 'Choose tools below. Each addition creates a separate named step.'}</p>
                  <p className="text-xs text-aurora-text-muted">{createIntent === 'custom' ? 'Validation checks source syntax and metadata before saving.' : 'Search the current authorized catalog. Add distinct steps, map values, and review dependencies before building.'}</p>
                </div>
                {createIntent !== 'custom' ? <WorkflowStepEditor key={authorityEpoch} plan={workflowPlan} sequential={createIntent === 'transform'} onChange={setWorkflowPlan} inputs={(() => { try { const parsed = JSON.parse(createInputJson); return isObject(parsed) && !Array.isArray(parsed) ? parsed : {} } catch { return {} } })()} onInputsChange={inputs => setCreateInputJson(JSON.stringify(inputs,null,2))} schemas={toolSchemas} onValidationError={setBuilderMappingError} onUncommittedText={setBuilderUncommittedText} declaredInputs={builderInputSpecsState} onInputSchema={(name,schema)=>setBuilderInputSpecsState(current=>({...current,...Object.prototype.hasOwnProperty.call(current,name)?{}:{[name]:inputSpecFromSchema(schema)}}))} onSchema={(id,schema)=>setToolSchemas(current=>{const next={...current};if(schema)next[id]=schema;else delete next[id];return next})} /> : null}
                <div className="grid gap-2">
                  <Label htmlFor="snippet-inputs">Example inputs</Label>
                  <Textarea id="snippet-inputs" value={createInputJson} onChange={(event) => setCreateInputJson(event.target.value)} placeholder={'{"query":"unhealthy services","limit":10}'} className="min-h-20 font-mono text-xs" />
                  <p className="text-xs text-aurora-text-muted">These values are used for the first run. Non-sensitive examples become defaults; newly declared required inputs and credentials remain required without saved defaults.</p>
                </div>
              </div>
            ) : (
              <div className="grid gap-3">
                <div className="flex items-center justify-between"><div><strong className="text-sm">Runnable draft</strong><p className="text-xs text-aurora-text-muted">Validation checks the real Labby snippet parser. Runtime errors remain visible after save.</p></div><Button type="button" size="sm" variant="outline" disabled={creating} onClick={() => setExpertCreate((value) => !value)}>{expertCreate ? 'Guided view' : 'Edit code'}</Button></div>
                {expertCreate ? <Textarea id="snippet-body" aria-label="Snippet source" disabled={creating} value={createBody} onChange={(event) => typeCode(event.target.value)} className="min-h-64 font-mono text-[12px] leading-5" spellCheck={false} /> : <pre className="max-h-64 overflow-auto rounded-aurora-2 border border-aurora-border-subtle bg-aurora-page-bg/60 p-4 font-mono text-xs leading-5 text-aurora-text-muted whitespace-pre-wrap">{createBody}</pre>}
              </div>
            )}
            {createError ? <p role="alert" className="text-sm text-aurora-error">{createError}</p> : null}
          </div>
          <DialogFooter className="shrink-0">
            {createStep > 0 ? <Button variant="outline" onClick={() => { setCreateError(null); setCreateStep((step) => step - 1) }} disabled={creating}><ChevronLeft className="size-4" /> Back</Button> : <Button variant="outline" onClick={() => requestCloseDraft('create')}>Cancel</Button>}
            <div className="flex-1" />
            {createStep === 0 ? <Button onClick={() => setCreateStep(1)}>Use this pattern <ChevronRight className="size-4" /></Button> : createStep === 1 ? <Button onClick={applyBuilderDraft} disabled={!createName.trim()}>{createIntent === 'custom' ? 'Review code' : 'Build draft'} <ChevronRight className="size-4" /></Button> : <><Button variant="outline" onClick={() => void createSnippet(false)} disabled={creating}>{creating ? <Loader2 className="size-4 animate-spin" /> : <ShieldCheck className="size-4" />} Validate and save</Button><Button onClick={() => void createSnippet(true)} disabled={creating}>{creating ? <Loader2 className="size-4 animate-spin" /> : <Play className="size-4" />} Save and run</Button></>}
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <Dialog open={editOpen} onOpenChange={(open) => { if (open) setEditOpen(true); else requestCloseDraft('edit') }}>
        <DialogContent className="max-w-2xl" showCloseButton={!saving}>
          <DialogHeader>
            <DialogTitle>Edit {selected?.name ?? 'snippet'}</DialogTitle>
            <DialogDescription>
              Validate and overwrite this user snippet in your Labby home.
            </DialogDescription>
          </DialogHeader>
          <div className="grid gap-4 py-2">
            <div className="grid gap-2">
              <Label htmlFor="snippet-edit-description">Description</Label>
              <Input
                id="snippet-edit-description"
                disabled={saving}
                value={editDescription}
                onChange={(event) => setEditDescription(event.target.value)}
                placeholder="What this workflow does"
              />
            </div>
            <div className="grid gap-2">
              <Label htmlFor="snippet-edit-body">Snippet body</Label>
              <Textarea
                id="snippet-edit-body"
                disabled={saving}
                value={editBody}
                onChange={(event) => setEditBody(event.target.value)}
                className="min-h-64 font-mono text-[13px] leading-5"
                spellCheck={false}
              />
            </div>
            {editError ? <p role="alert" className="text-sm text-destructive">{editError}</p> : null}
          </div>
          <DialogFooter>
            <Button variant="outline" onClick={() => requestCloseDraft('edit')} disabled={saving}>
              Cancel
            </Button>
            <Button onClick={() => void saveSnippet()} disabled={saving}>
              {saving ? <Loader2 className="size-4 animate-spin" /> : <ShieldCheck className="size-4" />}
              Validate and save
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      {executionPreview?.epoch === authorityEpoch ? <ExecutionPreview key={`${authorityEpoch}:${executionPreview.executionId??executionPreview.name}`} name={executionPreview.name} executionId={executionPreview.executionId} initialParams={executionPreview.params} onClose={()=>setExecutionPreview(undefined)} onRun={run=>{const snippet=snippets.find(({name})=>name===executionPreview.name)??{source:'user' as const,name:executionPreview.name};void runAction(snippet,'Execute',run)}} /> : null}
      <ActionConfirmationDialog
        open={discardDraft !== null}
        title="Discard changes?"
        description="Your changes to this snippet have not been saved."
        confirmLabel="Discard changes"
        cancelLabel="Keep editing"
        onOpenChange={(open) => { if (!open) setDiscardDraft(null) }}
        onConfirm={() => { if (discardDraft) closeDraft(discardDraft) }}
      />
      <ActionConfirmationDialog
        open={replacementDraft !== undefined}
        title="Replace your edited code?"
        description="Building the draft replaces the code you typed. Keep my code reopens it without the changes from the guided steps."
        confirmLabel="Replace my code"
        cancelLabel="Keep my code"
        onOpenChange={(open) => { if (!open) answerReplacement(undefined) }}
        onConfirm={() => answerReplacement(replacementDraft)}
      />
      <ActionConfirmationDialog
        open={removeConfirmKey !== null}
        title="Remove snippet?"
        description={`This permanently deletes ${removeConfirmSnippet?.name ?? 'this snippet'} from your user snippets. This cannot be undone.`}
        confirmLabel="Remove snippet"
        busy={removing}
        onOpenChange={(open) => {
          if (!open) setRemoveConfirmKey(null)
        }}
        onConfirm={() => void confirmRemove()}
      />
    </>
  )
}

function DetailButton({
  label,
  icon,
  onClick,
  busy,
  disabled,
  primary,
  danger,
}: {
  label: string
  icon: React.ReactNode
  onClick: () => void
  busy?: boolean
  disabled?: boolean
  primary?: boolean
  danger?: boolean
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      style={{
        display: 'inline-flex',
        alignItems: 'center',
        gap: 6,
        height: 28,
        padding: primary ? '0 13px' : '0 12px',
        borderRadius: 8,
        border: primary
          ? '1px solid color-mix(in srgb, var(--aurora-accent-primary) 55%, var(--aurora-border-strong))'
          : danger
            ? '1px solid color-mix(in srgb, var(--aurora-error) 45%, var(--aurora-border-strong))'
            : '1px solid color-mix(in srgb, var(--aurora-border-default) 70%, var(--aurora-page-bg))',
        background: primary
          ? 'color-mix(in srgb, var(--aurora-accent-primary) 9%, var(--aurora-panel-strong))'
          : danger
            ? 'color-mix(in srgb, var(--aurora-error) 9%, var(--aurora-panel-strong))'
            : 'var(--aurora-control-surface)',
        color: primary
          ? 'var(--aurora-accent-strong)'
          : danger
            ? 'var(--aurora-error)'
            : 'var(--aurora-text-muted)',
        fontFamily: 'inherit',
        fontSize: 11.5,
        fontWeight: 650,
        cursor: disabled ? 'progress' : 'pointer',
        opacity: disabled && !busy ? 0.55 : 1,
      }}
    >
      {busy ? <Loader2 className="animate-spin" size={11} /> : icon}
      {label}
    </button>
  )
}
