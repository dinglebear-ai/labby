'use client'

import * as React from 'react'
import { flushSync } from 'react-dom'
import {
  Clipboard, Download, Save, CirclePlus,
  MoreHorizontal, RotateCcw, Settings2, CircleHelp, X, Code2, Eye,
} from 'lucide-react'

import { OrbitButton, type OrbitTone } from '@/components/orbit/orbit-page'
import {
  DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel,
  DropdownMenuSeparator, DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import {
  composeArtifactSource, artifactPath, artifactFrontmatterFields, artifactFrontmatterValue,
  ARTIFACT_KINDS, type ArtifactKind, type ArtifactMetadata, validateArtifactDraft,
} from '@/lib/editor/artifact-standards'
import { isComposing } from '@/lib/composing'
import { cn, getErrorMessage } from '@/lib/utils'
import { toast } from 'sonner'
import { gatewayApi } from '@/lib/api/gateway-client'
import { getMockGatewayFallback } from '@/lib/api/mock-fallback'
import { skillLibrary } from '@/lib/api/skill-library-client'
import { useProjectBoundSessionScope } from '@/lib/auth/session'
import { getBrowserSessionContextIdentity, getBrowserSessionEpoch, getBrowserSessionState, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { ArtifactFrontmatterPreview } from './artifact-frontmatter-preview'
import { ArtifactValidationPanel } from './artifact-validation-panel'
import { ArtifactWritingExample } from './artifact-writing-example'
import { ArtifactFormattingToolbar } from './artifact-formatting-toolbar'
import { formatArtifactSelection } from '@/lib/editor/artifact-formatting'
import { artifactLanguage } from '@/lib/editor/artifact-standards'
import { SafeMarkdown } from '@/components/markdown/safe-markdown'
import { ArtifactKindPicker } from './artifact-kind-picker'
import { ArtifactDescriptionField } from './artifact-description-field'
import { ArtifactFieldIndicator } from './artifact-field-indicator'
import { artifactValidationSummary, skillAuthoringSummary } from '@/lib/editor/artifact-validation-summary'
import {
  browserModelContext, registerCreatePageWebMcpTools,
  type CreatePageDraftPatch, type CreatePageDraftSnapshot, type CreatePageSaveReceipt,
} from './create-page-webmcp'
import { gatewaySkillDraft } from './gateway-skill-draft'

function withFrontmatterField(metadata: ArtifactMetadata, field: string, value: string): ArtifactMetadata {
  return {
    ...metadata,
    ...(field === 'license' ? { license: value } : {}),
    ...(field === 'compatibility' ? { compatibility: value } : {}),
    ...(field === 'allowed-tools' ? { allowedTools: value } : {}),
    frontmatter: { ...(metadata.frontmatter ?? {}), [field]: value },
  }
}

const STARTER_BODY = `## When to use

Invoke when the user asks to triage, group, or summarize open work in a repository.

## Steps

1. List open PRs and issues with labels and last activity.
2. Cluster by touched subsystem, not by label.
3. For each cluster write: what it is, who owns it, what unblocks it.`

const STARTER_METADATA: ArtifactMetadata = {
  name: 'repo-triage',
  description: 'Cluster open PRs and issues by subsystem, then draft a triage note per cluster.',
  tags: ['review', 'github'],
  license: '',
  compatibility: '',
  allowedTools: '',
}

type DraftStatus = 'draft' | 'unsaved' | 'saved' | 'credential' | 'error' | 'session'
type StoredCreateDraft = {
  version: 1
  kind: ArtifactKind
  metadata: ArtifactMetadata
  content: string
}
const CREATE_DRAFT_PREFIX = 'labby:create-draft:v1:'

function HighlightedArtifactSource({ content }: { content: string }) {
  const lines = content.split('\n')
  return <>{lines.map((line, index) => {
    const heading = /^(#{1,6}\s+)(.*)$/.exec(line)
    const list = /^(\s*(?:[-*]|\d+\.)\s+)(.*)$/.exec(line)
    const frontmatter = /^(\s*[a-zA-Z][\w-]*:)(.*)$/.exec(line)
    return <React.Fragment key={index}>{heading ? <><span className="text-aurora-accent-pink">{heading[1]}</span><span className="font-semibold text-aurora-text-primary">{heading[2]}</span></> : list ? <><span className="text-aurora-accent-primary">{list[1]}</span><span>{list[2]}</span></> : frontmatter ? <><span className="text-aurora-accent-primary">{frontmatter[1]}</span><span className="text-aurora-warn">{frontmatter[2]}</span></> : line}{index < lines.length - 1 ? '\n' : null}</React.Fragment>
  })}</>
}
const CREATE_DRAFT_SAVE_DELAY_MS = 120
const CREATE_DRAFT_MAX_BYTES = 1_000_000

function draftTooLarge(raw: string) {
  return new TextEncoder().encode(raw).length > CREATE_DRAFT_MAX_BYTES
}

const USE_MOCK_DATA = process.env.NEXT_PUBLIC_MOCK_DATA === 'true'

export function createDraftStorageKey(contextIdentity: string) {
  return `${CREATE_DRAFT_PREFIX}${encodeURIComponent(contextIdentity)}`
}

function safeCredentialReference(value: string) {
  return /^(?:\$\{[A-Z][A-Z0-9_]*\}|\$[A-Z][A-Z0-9_]*|\{\{[^{}]+\}\}|<[^<>]+>)$/.test(value.trim())
}

function credentialInValue(value: unknown, key = ''): boolean {
  if (typeof value === 'string') {
    if (/\bBearer\s+(?!\$\{|\$[A-Z_]|\{\{|<)[A-Za-z0-9._~+/=-]{8,}/i.test(value)) return true
    if (/\b(?:api[_-]?key|access[_-]?token|authorization|cookie|password|private[_-]?key|secret|token)\b["']?\s*[:=]\s*["']?(?!\$\{|\$[A-Z_]|\{\{|<)[^\s"',}\]]{4,}/i.test(value)) return true
    return Boolean(key && /(?:api[_-]?key|access[_-]?token|authorization|cookie|password|private[_-]?key|secret|token)/i.test(key) && value.trim() && !safeCredentialReference(value))
  }
  if (Array.isArray(value)) return value.some(item => credentialInValue(item, key))
  if (!value || typeof value !== 'object') return false
  return Object.entries(value).some(([childKey, child]) => credentialInValue(child, childKey))
}

export function draftMayContainCredential(value: string) {
  try { return credentialInValue(JSON.parse(value)) } catch { return credentialInValue(value) }
}

export function createArtifactDownload(kind: ArtifactKind, name: string, source: string) {
  const safeName = name.trim().replace(/[^a-z0-9._-]+/gi, '-') || 'untitled'
  const language = artifactLanguage(kind)
  const filename = kind === 'Skill' ? `${safeName}-SKILL.md` : `${safeName}.${language === 'markdown' ? 'md' : language === 'bash' ? 'sh' : 'json'}`
  return { filename, type: language === 'markdown' ? 'text/markdown;charset=utf-8' : language === 'json' ? 'application/json;charset=utf-8' : 'text/plain;charset=utf-8', content: source }
}

function parseStoredDraft(raw: string): StoredCreateDraft | null {
  if (draftTooLarge(raw)) return null
  try {
    const value = JSON.parse(raw) as Partial<StoredCreateDraft>
    const metadata = value.metadata
    if (value.version !== 1 || !ARTIFACT_KINDS.includes(value.kind as ArtifactKind) || typeof value.content !== 'string' || !metadata || typeof metadata !== 'object') return null
    if (typeof metadata.name !== 'string' || typeof metadata.description !== 'string' || !Array.isArray(metadata.tags) || !metadata.tags.every(tag => typeof tag === 'string') || typeof metadata.license !== 'string' || typeof metadata.compatibility !== 'string' || typeof metadata.allowedTools !== 'string') return null
    return value as StoredCreateDraft
  } catch { return null }
}

type CreatePageWebMcpRuntime = {
  snapshot: CreatePageDraftSnapshot
  configureDraft: (patch: CreatePageDraftPatch) => CreatePageDraftSnapshot
  saveSkill: () => Promise<CreatePageSaveReceipt>
}

type SaveAttempt =
  | { ok: true; receipt: CreatePageSaveReceipt }
  | { ok: false; error: string }
/** What the Create page needs from the composer to draw its own head and cards. */
type ArtifactComposerHead = {
  actions: React.ReactNode
  badge: { tone: OrbitTone; label: string }
  kind: ArtifactKind
  sourceFormat: string
}

export function ArtifactComposer({ renderHead }: { renderHead?: (head: ArtifactComposerHead) => React.ReactNode } = {}) {
  const [kind, setKind] = React.useState<ArtifactKind>('Skill')
  const [metadata, setMetadata] = React.useState<ArtifactMetadata>(STARTER_METADATA)
  const [content, setContent] = React.useState(STARTER_BODY)
  const [tagInput, setTagInput] = React.useState('')
  const contentRef = React.useRef<HTMLTextAreaElement>(null)
  const gutterRef = React.useRef<HTMLDivElement>(null)
  const highlightRef = React.useRef<HTMLPreElement>(null)
  const [documentView, setDocumentView] = React.useState<'source' | 'preview'>('source')
  const [frontmatterOpen, setFrontmatterOpen] = React.useState(false)
  const [renaming, setRenaming] = React.useState(false)
  const [tipsOpen, setTipsOpen] = React.useState(false)
  const [draftStatus, setDraftStatus] = React.useState<DraftStatus>('draft')
  const [draftLoaded, setDraftLoaded] = React.useState(false)
  const [saving, setSaving] = React.useState(false)
  const savingRef = React.useRef(false)
  const webMcpRuntimeRef = React.useRef<CreatePageWebMcpRuntime | null>(null)
  const gatewayDraftRequestRef = React.useRef<string | null>(null)
  const [savedName, setSavedName] = React.useState('')
  const [saveError, setSaveError] = React.useState('')
  const sessionEpoch = React.useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const sessionState = getBrowserSessionState()
  const projectScope = useProjectBoundSessionScope()
  const draftStorageKey = sessionState.status === 'authenticated' ? createDraftStorageKey(getBrowserSessionContextIdentity()) : null
  React.useEffect(() => {
    setSavedName('')
    setSaveError('')
  }, [sessionEpoch])
  React.useEffect(() => {
    setDraftLoaded(false)
    if (!draftStorageKey) {
      setDraftStatus('session')
      setDraftLoaded(true)
      return
    }
    try {
      const raw = window.localStorage.getItem(draftStorageKey)
      const saved = raw ? parseStoredDraft(raw) : null
      if (saved) {
        setKind(saved.kind)
        setMetadata(saved.metadata)
        setContent(saved.content)
        setDraftStatus('saved')
      } else {
        setKind('Skill')
        setMetadata(STARTER_METADATA)
        setContent(STARTER_BODY)
        setDraftStatus('draft')
      }
    } catch { setDraftStatus('error') }
    setDraftLoaded(true)
  }, [draftStorageKey, sessionEpoch])

  React.useEffect(() => {
    if (!draftLoaded) return
    const params = new URLSearchParams(window.location.search)
    if (params.get('intent') !== 'generate-skill') return
    const gatewayId = params.get('gateway')?.trim()
    if (!gatewayId || gatewayDraftRequestRef.current === gatewayId) return
    gatewayDraftRequestRef.current = gatewayId
    const controller = new AbortController()
    const gatewayRequest = USE_MOCK_DATA
      ? Promise.resolve(getMockGatewayFallback(gatewayId)).then((gateway) => {
          if (!gateway) throw new Error('Gateway not found')
          return gateway
        })
      : gatewayApi.get(gatewayId, controller.signal)
    void gatewayRequest.then((gateway) => {
      if (controller.signal.aborted) return
      const draft = gatewaySkillDraft(gateway)
      setKind('Skill')
      setMetadata(draft.metadata)
      setContent(draft.content)
      setDraftStatus('unsaved')
      const url = new URL(window.location.href)
      url.searchParams.delete('gateway')
      url.searchParams.delete('intent')
      window.history.replaceState(window.history.state, '', url)
      toast.success(`Drafted skill from ${gateway.name}`)
    }).catch((error: unknown) => {
      if (controller.signal.aborted) return
      gatewayDraftRequestRef.current = null
      toast.error(error instanceof Error ? error.message : 'Could not generate a skill draft from this server.')
    })
    return () => {
      controller.abort()
      if (gatewayDraftRequestRef.current === gatewayId) gatewayDraftRequestRef.current = null
    }
  }, [draftLoaded, sessionEpoch])

  const source = React.useMemo(() => composeArtifactSource(kind, metadata, content), [content, kind, metadata])
  const storedDraft = React.useMemo<StoredCreateDraft>(() => ({ version: 1, kind, metadata, content }), [content, kind, metadata])
  React.useEffect(() => {
    if (!draftLoaded || draftStatus !== 'unsaved' || !draftStorageKey) return
    const timer = window.setTimeout(() => {
      const serialized = JSON.stringify(storedDraft)
      if (draftMayContainCredential(serialized)) {
        try { window.localStorage.removeItem(draftStorageKey) } catch { /* The status below still reports that nothing was saved. */ }
        setDraftStatus('credential')
        return
      }
      if (draftTooLarge(serialized)) { setDraftStatus('error'); return }
      try {
        window.localStorage.setItem(draftStorageKey, serialized)
        setDraftStatus('saved')
      } catch { setDraftStatus('error') }
    }, CREATE_DRAFT_SAVE_DELAY_MS)
    return () => window.clearTimeout(timer)
  }, [draftLoaded, draftStatus, draftStorageKey, storedDraft])
  const issues = React.useMemo(() => validateArtifactDraft(kind, metadata, content), [content, kind, metadata])
  const authoringValidation = React.useMemo(
    () => kind === 'Skill' ? skillAuthoringSummary(metadata, content, issues) : artifactValidationSummary(issues),
    [content, issues, kind, metadata],
  )
  const saveAvailability = (nextKind: ArtifactKind, nextIssues: ReturnType<typeof validateArtifactDraft>) => {
    if (nextKind !== 'Skill') return { available: false, reason: 'Only Skill drafts can be saved to your library from the Create page.' }
    if (nextIssues.some((entry) => entry.severity === 'error')) return { available: false, reason: 'Fix validation errors before saving.' }
    if (!projectScope) return { available: false, reason: 'Select a project workspace to save to your library.' }
    return { available: true, reason: null }
  }
  const currentSaveAvailability = saveAvailability(kind, issues)
  const canSave = currentSaveAvailability.available
  const saveSkill = async (): Promise<SaveAttempt> => {
    if (!canSave) return { ok: false, error: currentSaveAvailability.reason ?? 'This draft cannot be saved.' }
    if (savingRef.current) return { ok: false, error: 'Saving is already in progress.' }
    savingRef.current = true
    setSaving(true)
    setSaveError('')
    setSavedName('')
    const submittingSessionEpoch = getBrowserSessionEpoch()
    const sessionChanged = () => submittingSessionEpoch !== getBrowserSessionEpoch()
    const changedBeforeSave: SaveAttempt = { ok: false, error: 'The session changed before the skill was saved.' }
    try {
      const name = metadata.name.trim()
      const files = [{ path: 'SKILL.md', content: source }]
      const library = await skillLibrary.list()
      if (sessionChanged()) return changedBeforeSave
      if (!library.can_create) throw new Error('This session cannot create skills in this library.')
      const checked = await skillLibrary.validate(name, files)
      if (sessionChanged()) return changedBeforeSave
      if (!checked.valid) throw new Error(`The library rejected this skill: ${checked.rejections.map(item => `${item.field} ${item.code}`).join(', ')}.`)
      const receipt = await skillLibrary.create({
        name,
        files,
        visibility: library.create_visibilities.includes('private') ? 'private' : library.create_visibilities[0] ?? 'private',
        expectedLibraryVersion: library.library_version,
        idempotencyKey: `gateway-admin-create-${crypto.randomUUID()}`,
      })
      if (sessionChanged()) return { ok: false, error: 'The session changed while saving. Check Artifacts before retrying.' }
      setSavedName(name)
      toast.success('Skill saved to your library')
      return { ok: true, receipt: { artifactId: receipt.artifact_id } }
    } catch (error) {
      const message = getErrorMessage(error, 'Saving failed. Check Artifacts before retrying.')
      if (!sessionChanged()) setSaveError(message)
      return { ok: false, error: message }
    } finally {
      savingRef.current = false
      setSaving(false)
    }
  }

  const markDraftDirty = () => setDraftStatus(draftStorageKey ? 'unsaved' : 'session')
  const currentWebMcpSnapshot: CreatePageDraftSnapshot = {
    kind,
    metadata,
    content,
    issues,
    canSave,
    saveReason: currentSaveAvailability.reason,
  }
  const configureDraftFromWebMcp = (patch: CreatePageDraftPatch): CreatePageDraftSnapshot => {
    const current = webMcpRuntimeRef.current?.snapshot ?? currentWebMcpSnapshot
    const nextKind = patch.kind ?? current.kind
    let nextMetadata: ArtifactMetadata = {
      ...current.metadata,
      ...(patch.name !== undefined ? { name: patch.name } : {}),
      ...(patch.description !== undefined ? { description: patch.description } : {}),
      ...(patch.tags !== undefined ? { tags: [...patch.tags] } : {}),
    }
    for (const [key, field] of [['license', 'license'], ['compatibility', 'compatibility'], ['allowedTools', 'allowed-tools']] as const) {
      if (patch[key] !== undefined) nextMetadata = withFrontmatterField(nextMetadata, field, patch[key])
    }
    const nextContent = patch.content ?? current.content
    const nextIssues = validateArtifactDraft(nextKind, nextMetadata, nextContent)
    const nextSaveAvailability = saveAvailability(nextKind, nextIssues)
    const snapshot: CreatePageDraftSnapshot = {
      kind: nextKind,
      metadata: nextMetadata,
      content: nextContent,
      issues: nextIssues,
      canSave: nextSaveAvailability.available,
      saveReason: nextSaveAvailability.reason,
    }
    markDraftDirty()
    setKind(nextKind)
    setMetadata(nextMetadata)
    setContent(nextContent)
    if (patch.tags !== undefined) setTagInput('')
    if (webMcpRuntimeRef.current) webMcpRuntimeRef.current.snapshot = snapshot
    return snapshot
  }
  const saveSkillFromWebMcp = async (): Promise<CreatePageSaveReceipt> => {
    const attempt = await saveSkill()
    if (!attempt.ok) throw new Error(attempt.error)
    return attempt.receipt
  }
  React.useEffect(() => {
    webMcpRuntimeRef.current = {
      snapshot: currentWebMcpSnapshot,
      configureDraft: configureDraftFromWebMcp,
      saveSkill: saveSkillFromWebMcp,
    }
  })
  React.useEffect(() => {
    const context = browserModelContext()
    if (!context?.registerTool) return
    const lifecycle = new AbortController()
    const runtime = () => {
      const current = webMcpRuntimeRef.current
      if (!current) throw new Error('The Create page is not ready for WebMCP yet.')
      return current
    }
    registerCreatePageWebMcpTools({
      context,
      signal: lifecycle.signal,
      getDraft: () => runtime().snapshot,
      configureDraft: (patch) => runtime().configureDraft(patch),
      saveSkill: () => runtime().saveSkill(),
    })
    return () => lifecycle.abort()
  }, [])

  const updateMetadata = (field: Exclude<keyof ArtifactMetadata, 'tags' | 'frontmatter'>) => (value: string) => { markDraftDirty(); setMetadata((current) => ({ ...current, [field]: value })) }
  const updateFrontmatter = (field: string) => (value: string) => {
    markDraftDirty()
    setMetadata(current => withFrontmatterField(current, field, value))
  }
  const addTag = () => {
    const tag = tagInput.trim().replace(/^#/, '').toLowerCase()
    if (!tag) return
    setMetadata(current => current.tags.includes(tag) ? current : { ...current, tags: [...current.tags, tag] })
    markDraftDirty()
    setTagInput('')
  }
  const removeTag = (tag: string) => { markDraftDirty(); setMetadata(current => ({ ...current, tags: current.tags.filter(item => item !== tag) })) }
  const copySource = React.useCallback(async () => {
    try {
      await navigator.clipboard.writeText(source)
      toast.success('Complete source copied')
    } catch {
      toast.error('Could not copy complete source')
    }
  }, [source])
  const downloadSource = React.useCallback(() => {
    const download = createArtifactDownload(kind, metadata.name, source)
    const url = URL.createObjectURL(new Blob([download.content], { type: download.type }))
    const anchor = document.createElement('a')
    anchor.href = url
    anchor.download = download.filename
    anchor.click()
    URL.revokeObjectURL(url)
  }, [kind, metadata.name, source])
  const append = (snippet: string) => { markDraftDirty(); setContent((current) => `${current.replace(/\s+$/, '')}\n\n${snippet}\n`) }
  const reset = () => {
    setKind('Skill')
    setMetadata(STARTER_METADATA)
    setContent(STARTER_BODY)
    setTagInput('')
    setDraftStatus(draftStorageKey ? 'draft' : 'session')
    if (draftStorageKey) {
      try { window.localStorage.removeItem(draftStorageKey) } catch { setDraftStatus('error') }
    }
  }
  const newArtifact = () => {
    const language = artifactLanguage(kind)
    setMetadata({ name: `untitled-${kind.toLowerCase()}`, description: '', tags: [], license: '', compatibility: '', allowedTools: '', frontmatter: {} })
    setContent(language === 'json' ? '{\n  \n}' : language === 'bash' ? '#!/usr/bin/env bash\nset -euo pipefail\n\n' : '## Instructions\n\n')
    setTagInput('')
    setFrontmatterOpen(false)
    setDocumentView('source')
    markDraftDirty()
    requestAnimationFrame(() => contentRef.current?.focus())
  }

  const draftStatusText = draftStatus === 'saved' ? 'Saved locally'
    : draftStatus === 'unsaved' ? 'Unsaved changes'
      : draftStatus === 'credential' ? 'Not saved — credential detected'
        : draftStatus === 'error' ? 'Draft could not be saved on this device'
          : draftStatus === 'session' ? 'Not saved — authenticated workspace required'
            : 'Local draft'

  const sourceFormat = artifactLanguage(kind) === 'markdown' ? 'Markdown' : artifactLanguage(kind) === 'bash' ? 'Shell' : 'JSON'
  const validationBadge: { tone: OrbitTone; label: string } = authoringValidation.passing < authoringValidation.total
    ? { tone: 'warn', label: `Needs work · ${authoringValidation.passing}/${authoringValidation.total} checks` }
    : { tone: 'success', label: `Passing · ${authoringValidation.passing}/${authoringValidation.total} checks` }

  const headerActions = <>
        <OrbitButton icon={<CirclePlus />} aria-label="Create new artifact" title="New artifact" onClick={newArtifact}>New</OrbitButton>
        <DropdownMenu>
          <DropdownMenuTrigger asChild><button type="button" className="orbit-icon-btn" aria-label="More artifact actions" title="More actions"><MoreHorizontal size={16} aria-hidden="true" /></button></DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="min-w-52 border-aurora-border-strong bg-aurora-panel-strong">
            <DropdownMenuLabel>Artifact actions</DropdownMenuLabel><DropdownMenuSeparator />
            <DropdownMenuItem onSelect={() => void copySource()}><Clipboard />Copy complete source</DropdownMenuItem>
            <DropdownMenuItem onSelect={downloadSource}><Download />Download {kind.toLowerCase()} file</DropdownMenuItem>
            <DropdownMenuItem onSelect={() => setFrontmatterOpen(true)}><Settings2 />Edit frontmatter</DropdownMenuItem>
            <DropdownMenuItem onSelect={() => setTipsOpen(open => !open)}><CircleHelp />{tipsOpen ? 'Hide writing tips' : 'Show writing tips'}</DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem onSelect={reset}><RotateCcw />Restore starter</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
        <OrbitButton tone="primary" icon={<Save className={cn(saving && 'animate-pulse')} />} aria-label={saving ? 'Saving skill' : 'Save skill to library'} title={currentSaveAvailability.reason ?? (saving ? 'Saving…' : 'Save skill to library')} disabled={!canSave || saving} onClick={() => void saveSkill()}>{saving ? 'Saving…' : 'Save'}</OrbitButton>
      </>

  return <>
    <div className="orbit-page" data-catalog-page="create">
      {renderHead?.({ actions: headerActions, badge: validationBadge, kind, sourceFormat })}
      {saveError || savedName || (sessionState.status === 'authenticated' && !projectScope) ? (
        <div className="orbit-banner text-aurora-text-muted" aria-live="polite">
          {saveError ? <p role="alert" className="text-aurora-error">{saveError}</p> : savedName ? <p>{savedName} is saved to your library. <a className="underline" href="/library/">Open Artifacts</a> to activate it.</p> : <p>Select a project workspace to save to your library.</p>}
        </div>
      ) : null}
      <div id="create-composer" className="w-full min-w-0">
        <div className={cn('grid items-start gap-3', tipsOpen && 'lg:grid-cols-[minmax(0,1fr)_272px]')}>
          <section className="min-w-0 overflow-hidden rounded-aurora-3 border border-[color-mix(in_srgb,var(--aurora-border-default)_45%,var(--aurora-page-bg))] bg-[linear-gradient(180deg,var(--aurora-panel-strong-top),var(--aurora-panel-strong))] shadow-aurora-strong">
            <div aria-label="Document controls" className="flex flex-wrap items-center gap-2 border-b border-aurora-border-default/55 bg-[var(--gw0-0_38)] py-[9px] pl-3.5 pr-3">
              <ArtifactKindPicker value={kind} onChange={value => { markDraftDirty(); setKind(value) }} />
              {renaming ? <input autoFocus aria-label="Artifact name" value={metadata.name} onChange={event => updateMetadata('name')(event.target.value)} onBlur={() => setRenaming(false)} onKeyDown={event => { if (!isComposing(event) && (event.key === 'Enter' || event.key === 'Escape')) { event.preventDefault(); setRenaming(false) } }} className="h-8 min-w-0 flex-1 rounded-lg border border-aurora-accent-primary bg-aurora-control-surface px-2 font-display text-base font-bold text-aurora-text-primary outline-none shadow-[0_0_0_2px_var(--aurora-focus-ring-strong)]" /> : <button type="button" aria-label="Show artifact metadata" title="Click for metadata · double-click to rename" onClick={() => setFrontmatterOpen(open => !open)} onDoubleClick={() => { setFrontmatterOpen(false); setRenaming(true) }} className="min-w-0 flex-1 truncate rounded-lg px-2 py-1 text-left font-display text-base font-bold text-aurora-text-primary hover:bg-aurora-hover-bg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary">{metadata.name || 'untitled-artifact'}</button>}
              <span aria-label="Draft save status" aria-live="polite" className={cn('ml-auto text-[11px]', draftStatus === 'error' || draftStatus === 'credential' ? 'text-aurora-warn' : 'text-aurora-text-muted')} title="Drafts are stored only in this browser and only for the current authenticated authority workspace.">{draftStatusText}</span>
            <div role="group" aria-label="Document view" className="flex w-fit shrink-0 gap-0.5 rounded-lg border border-aurora-border-default/55 bg-[var(--gw0-0_40)] p-0.5">
              {([['source', Code2], ['preview', Eye]] as const).map(([mode, Icon]) => <button key={mode} type="button" aria-label={mode === 'source' ? 'Source' : 'Preview'} title={mode === 'source' ? 'Source' : 'Preview'} aria-pressed={documentView === mode} onClick={() => setDocumentView(mode)} className={cn('grid size-7 place-items-center rounded-md focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary', documentView === mode ? 'bg-aurora-selected-bg text-aurora-accent-strong' : 'text-aurora-text-muted hover:text-aurora-text-primary')}><Icon className="size-3.5" /></button>)}
            </div>
            </div>
            {frontmatterOpen ? <div aria-label="Artifact metadata" className="border-b border-aurora-border-subtle bg-aurora-panel-low px-5 py-4 sm:px-[34px]">
            <div className="grid grid-cols-[6px_minmax(0,1fr)] items-start gap-x-3">
            <ArtifactFieldIndicator field="description" issues={issues} className="mt-[17px]" />
            <ArtifactDescriptionField value={metadata.description} onChange={updateMetadata('description')} />
            </div>
            <div className="mt-3 grid grid-cols-[6px_minmax(0,1fr)] items-start gap-x-3">
              <ArtifactFieldIndicator field="tags" issues={issues} className="mt-2" />
              <div className="flex h-6 min-w-0 items-center gap-1.5">
                {metadata.tags.map(tag => <span key={tag} className="inline-flex h-6 shrink-0 items-center gap-[5px] rounded-full border border-aurora-accent-primary/25 bg-aurora-accent-primary/8 pl-[10px] pr-1.5 text-[11.5px] text-aurora-accent-strong"><span>#{tag}</span><button type="button" aria-label={`Remove tag ${tag}`} onClick={() => removeTag(tag)} className="grid size-[14px] place-items-center rounded-full text-aurora-text-muted hover:text-aurora-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary"><X className="size-2.5" /></button></span>)}
                <input aria-label="Add a tag" value={tagInput} onChange={event => setTagInput(event.target.value)} onKeyDown={event => {
                  if (isComposing(event)) return
                  if ((event.key === 'Enter' || event.key === ',' || event.key === ' ') && tagInput.trim()) { event.preventDefault(); addTag() }
                  else if (event.key === 'Backspace' && !tagInput && metadata.tags.length) removeTag(metadata.tags.at(-1)!)
                }} onBlur={addTag} placeholder="add tag…" className="h-[18px] min-w-[80px] flex-1 bg-transparent px-0 py-0.5 text-[11.5px] text-aurora-text-primary outline-none placeholder:text-aurora-text-muted" />
              </div>
            </div>
            {artifactFrontmatterFields(kind).length ? <fieldset className="mt-4 grid gap-3 rounded-lg border border-aurora-border-default bg-aurora-control-surface p-4 sm:grid-cols-2 xl:grid-cols-3">
              <legend className="px-1 text-xs font-semibold text-aurora-text-muted">Official frontmatter fields</legend>
              {artifactFrontmatterFields(kind).map(field => <label key={field.frontmatterKey} className="grid content-start gap-1.5 text-xs text-aurora-text-muted">
                <span className="flex min-w-0 items-center gap-1.5"><span className="font-semibold text-aurora-text-primary">{field.label}</span><span className={cn('rounded-full border px-1.5 py-px text-[8.5px] font-bold uppercase tracking-[.08em]', field.ecosystem === 'Claude' ? 'border-aurora-accent-pink/35 text-aurora-accent-pink' : field.ecosystem === 'Codex' ? 'border-aurora-accent-primary/35 text-aurora-accent-primary' : 'border-aurora-success/35 text-aurora-success')}>{field.ecosystem}</span></span>
                <input aria-label={field.label} title={field.description} placeholder={field.placeholder ?? field.frontmatterKey} value={artifactFrontmatterValue(metadata, field.frontmatterKey)} onChange={event => updateFrontmatter(field.frontmatterKey)(event.target.value)} className="h-8 min-w-0 rounded border border-aurora-border-default bg-aurora-page-bg px-2 font-mono text-[11px] text-aurora-text-primary placeholder:text-aurora-text-muted/50 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-aurora-accent-primary" />
                <span className="line-clamp-2 text-[9.5px] leading-[1.35] text-aurora-text-muted">{field.description}</span>
              </label>)}
            </fieldset> : <div className="mt-4 rounded-lg border border-aurora-border-default bg-aurora-control-surface px-4 py-3 text-[11px] text-aurora-text-muted">{kind} is not a frontmatter-backed format. Its provider metadata lives in the artifact body.</div>}
            </div> : null}
            <div data-artifact-source="1" hidden={documentView !== 'source'} className="border-t border-aurora-border-subtle [&[hidden]]:hidden">
            {artifactLanguage(kind) === 'markdown' ? <ArtifactFormattingToolbar indicator={<ArtifactFieldIndicator field="content" issues={issues} className="mr-2" />} onSection={section => append(`## ${section}`)} onFormat={format => {
              const editor = contentRef.current
              if (!editor) return
              const result = formatArtifactSelection(content, editor.selectionStart, editor.selectionEnd, format)
              markDraftDirty()
              setContent(result.content)
              requestAnimationFrame(() => { editor.focus(); editor.setSelectionRange(result.cursor, result.cursor) })
            }} /> : null}
            <div className="relative min-w-0 overflow-hidden bg-aurora-control-surface pl-11">
              <div aria-hidden="true" className="pointer-events-none absolute inset-y-0 left-0 w-11 select-none overflow-hidden border-r border-aurora-border-subtle bg-aurora-page-bg text-right font-mono text-[12.5px] leading-[1.7] tabular-nums text-aurora-text-muted"><div ref={gutterRef} className="whitespace-pre py-3.5 pr-2.5 opacity-70">{Array.from({ length: content.split('\n').length }, (_, index) => index + 1).join('\n')}</div></div>
              <pre ref={highlightRef} aria-hidden="true" className="pointer-events-none absolute inset-0 ml-11 overflow-hidden whitespace-pre py-3.5 pl-3.5 pr-[18px] font-mono text-[12.5px] leading-[1.7] text-aurora-text-primary"><HighlightedArtifactSource content={content} /></pre>
              <textarea ref={contentRef} aria-label="Artifact content" wrap="off" spellCheck={false} placeholder="Write the instructions…" value={content} onScroll={event => { if (gutterRef.current) gutterRef.current.style.transform = `translateY(-${event.currentTarget.scrollTop}px)`; if (highlightRef.current) highlightRef.current.style.transform = `translate(${-event.currentTarget.scrollLeft}px, ${-event.currentTarget.scrollTop}px)` }} onKeyDown={event => {
                if (event.key !== 'Tab' || event.shiftKey || isComposing(event)) return
                event.preventDefault()
                const editor = event.currentTarget
                const start = editor.selectionStart
                const end = editor.selectionEnd
                // Render now: a caret set in a later frame would move under the next key, or pull focus back.
                flushSync(() => { markDraftDirty(); setContent(`${content.slice(0, start)}  ${content.slice(end)}`) })
                editor.setSelectionRange(start + 2, start + 2)
              }} onChange={(event)=>{ markDraftDirty(); setContent(event.target.value) }} className="aurora-scrollbar relative block min-h-[360px] w-full resize-y overflow-x-auto whitespace-pre bg-transparent pb-[18px] pl-3.5 pr-[18px] pt-3.5 font-mono text-[12.5px] leading-[1.7] text-transparent caret-aurora-text-primary outline-none [tab-size:2] selection:bg-aurora-accent-primary/30"/>
            </div>
            </div>
            {documentView === 'preview' ? <div aria-label="Artifact preview" title="Double-click to edit source" onDoubleClick={() => { setDocumentView('source'); requestAnimationFrame(() => contentRef.current?.focus()) }} className="min-h-[360px] cursor-text border-t border-aurora-border-subtle px-5 pb-[26px] pt-[22px] sm:px-[34px]">{artifactLanguage(kind) === 'markdown' ? <SafeMarkdown text={content} className="max-w-[78ch] text-sm leading-[1.65]" /> : <pre className="whitespace-pre-wrap break-words font-mono text-sm leading-6">{content}</pre>}</div> : null}
            <div aria-label="Artifact document status" className="flex items-center gap-2.5 border-t border-aurora-border-subtle bg-aurora-control-surface px-4 py-1.5 text-[10.5px] tabular-nums text-aurora-text-muted"><span className="min-w-0 flex-1 truncate">{artifactPath(kind, metadata.name)}</span><span className="shrink-0" title="Approximate tokens (characters ÷ 4)">~{Math.ceil(content.length / 4)} tokens · {content.trim() ? content.trim().split(/\s+/).length : 0} words · {content.length} chars</span></div>
          </section>
          <div id="artifact-writing-tips" hidden={!tipsOpen} className="flex flex-col gap-3 lg:sticky lg:top-3 [&[hidden]]:hidden [&>section]:order-2">
          <ArtifactFrontmatterPreview kind={kind} metadata={metadata} />
          <ArtifactWritingExample kind={kind} />
          <ArtifactValidationPanel kind={kind} metadata={metadata} content={content} issues={issues} onField={field => {
            if (field === 'content') {
              setDocumentView('source')
              requestAnimationFrame(() => contentRef.current?.focus())
              return
            }
            // The name field takes focus when it appears; the others live in the metadata section, which may be closed.
            if (field === 'name') { setRenaming(true); return }
            setFrontmatterOpen(true)
            const label = field === 'description' ? 'Artifact description' : field === 'tags' ? 'Add a tag' : null
            if (label) requestAnimationFrame(() => document.querySelector<HTMLElement>(`#create-composer [aria-label="${label}"]`)?.focus())
          }} />
          </div>
        </div>
      </div>
    </div>
  </>
}
