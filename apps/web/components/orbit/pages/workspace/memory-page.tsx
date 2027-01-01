'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import { CircleAlert, Loader2, Pencil, Plus, Power, RefreshCw, Trash2 } from 'lucide-react'

import { ActionConfirmationDialog } from '@/components/action-confirmation-dialog'
import { AppHeader } from '@/components/app-header'
import { OrbitBanner, OrbitButton, OrbitPageHead, OrbitToolbar } from '@/components/orbit/orbit-page'
import { Textarea } from '@/components/ui/textarea'
import {
  MemoryApiError,
  editFact,
  forgetFact,
  listFacts,
  readFact,
  readMemorySettings,
  saveFact,
  searchFacts,
  turnMemory,
  type Fact,
  type MemorySettings,
} from '@/lib/api/memory-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { mayKeepText, readKeptDraft, updateKeptDraft, useKeptDraft } from '@/lib/hooks/use-kept-draft'
import { addedLabel } from '@/lib/stash/format'
import { getErrorMessage } from '@/lib/utils'

const DRAFT_KEY = 'memory:new'
/** The server takes no longer fact. */
const MAX_TEXT = 1000

function Problem({ children }: { children: React.ReactNode }) {
  return <p role="alert" className="flex items-start gap-2 text-[13px] text-aurora-text-primary [overflow-wrap:anywhere]"><CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-aurora-error" />{children}</p>
}

/** Workspace › Memory: what Labby remembers for the signed-in person. */
export function MemoryPage() {
  const [settings, setSettings] = useState<MemorySettings>()
  const [settingsError, setSettingsError] = useState<string>()
  const [turning, setTurning] = useState(false)
  const [facts, setFacts] = useState<Fact[]>()
  const [before, setBefore] = useState<string | null>(null)
  const [listError, setListError] = useState<string>()
  const [loadingMore, setLoadingMore] = useState(false)
  const [query, setQuery] = useState('')
  const [draft, setDraft] = useState(() => readKeptDraft<string>(DRAFT_KEY) ?? '')
  useKeptDraft(DRAFT_KEY, draft.trim() && mayKeepText(draft) ? draft : null)
  const [saving, setSaving] = useState(false)
  const [saveError, setSaveError] = useState<string>()
  const [editing, setEditing] = useState<{ fact: Fact; text: string; gone?: boolean; busy?: boolean; error?: string }>()
  const [forgetting, setForgetting] = useState<Fact>()
  const [forgetBusy, setForgetBusy] = useState(false)
  const [forgetError, setForgetError] = useState<string>()
  const [said, setSaid] = useState('')
  const loading = useRef<AbortController | null>(null)
  const listed = useRef<HTMLElement>(null)
  const search = query.trim()

  const readSettings = useCallback(async (signal?: AbortSignal) => {
    try {
      const next = await readMemorySettings(signal)
      if (signal?.aborted) return
      setSettings(next)
      setSettingsError(undefined)
    } catch (reason) {
      if (!signal?.aborted && !isAbortError(reason)) setSettingsError(getErrorMessage(reason, 'Could not read whether memory is on.'))
    }
  }, [])

  /** Read the newest facts, or those that fit the search. Answers what it read, unless a later read took over. */
  const load = useCallback(async (): Promise<Fact[] | undefined> => {
    loading.current?.abort()
    const controller = new AbortController()
    loading.current = controller
    setLoadingMore(false)
    try {
      const page = search ? { facts: await searchFacts(search, controller.signal), next_before: null } : await listFacts(undefined, controller.signal)
      if (controller.signal.aborted) return undefined
      setFacts(page.facts)
      setBefore(page.next_before)
      setListError(undefined)
      return page.facts
    } catch (reason) {
      if (controller.signal.aborted || isAbortError(reason)) return undefined
      // What another search found is no answer to this one.
      setFacts(undefined)
      setBefore(null)
      setListError(getErrorMessage(reason, 'Could not read your memories.'))
      return undefined
    }
  }, [search])

  // A save that ends after the search changed reads the list as it is then.
  const reload = useRef(load)
  useEffect(() => { reload.current = load }, [load])

  useEffect(() => {
    const timer = window.setTimeout(() => void load(), search ? 250 : 0)
    return () => { window.clearTimeout(timer); loading.current?.abort() }
  }, [load, search])

  useEffect(() => {
    const controller = new AbortController()
    void readSettings(controller.signal)
    return () => controller.abort()
  }, [readSettings])

  async function more() {
    if (!before || loadingMore) return
    const controller = new AbortController()
    loading.current?.abort()
    loading.current = controller
    setLoadingMore(true)
    try {
      const page = await listFacts(before, controller.signal)
      if (controller.signal.aborted) return
      setFacts((shown = []) => [...shown, ...page.facts.filter((fact) => !shown.some((other) => other.id === fact.id))])
      setBefore(page.next_before)
      setListError(undefined)
    } catch (reason) {
      if (!controller.signal.aborted && !isAbortError(reason)) setListError(getErrorMessage(reason, 'Could not read more memories.'))
    } finally {
      if (loading.current === controller) setLoadingMore(false)
    }
  }

  async function turn(on: boolean) {
    if (turning) return
    setTurning(true)
    setSettingsError(undefined)
    try {
      setSettings(await turnMemory(on))
      // A search or an edit is refused while memory is off.
      if (!on) { setQuery(''); setEditing(undefined) }
      setSaid(`Memory is ${on ? 'on' : 'off'}.`)
    } catch (reason) {
      setSettingsError(getErrorMessage(reason, `Could not turn memory ${on ? 'on' : 'off'}.`))
    } finally {
      setTurning(false)
    }
  }

  async function save() {
    const text = draft.trim()
    if (!text || saving) return
    setSaving(true)
    setSaveError(undefined)
    try {
      const { saved } = await saveFact(text)
      setSaid(saved ? 'Saved.' : 'Labby remembered that already.')
      // What was typed meanwhile, or on a later visit to the page, stays.
      setDraft((now) => now.trim() === text ? '' : now)
      updateKeptDraft<string>(DRAFT_KEY, (kept) => kept.trim() === text ? null : kept)
      await Promise.all([reload.current(), readSettings()])
    } catch (reason) {
      setSaveError(getErrorMessage(reason, 'Could not save it. Try again.'))
    } finally {
      setSaving(false)
    }
  }

  /** A refused change may be to a text that is no longer there, such as when an agent changed it. Answers what the
   * fact says now, `null` once it is forgotten, and nothing when that is not why, or cannot be read. */
  async function newest(fact: Fact, reason: unknown): Promise<Fact | null | undefined> {
    if (!(reason instanceof MemoryApiError) || (reason.status !== 409 && reason.status !== 404)) return undefined
    try {
      const now = await readFact(fact.id) ?? null
      if (now?.text === fact.text) return undefined
      setFacts((shown) => shown?.flatMap((other) => other.id !== fact.id ? [other] : now ? [now] : []))
      return now
    } catch {
      return undefined
    }
  }

  async function saveEdit() {
    if (!editing || editing.busy) return
    const { fact, text, gone } = editing
    setEditing({ fact, text, gone, busy: true })
    try {
      if (gone) {
        await saveFact(text.trim())
        await Promise.all([reload.current(), readSettings()])
      } else {
        const changed = await editFact(fact, text.trim())
        setFacts((shown) => shown?.map((other) => other.id === fact.id ? changed : other))
      }
      setEditing(undefined)
      setSaid('Saved.')
      listed.current?.focus()
    } catch (reason) {
      const now = gone ? undefined : await newest(fact, reason)
      setEditing({
        fact: now ?? fact,
        text,
        gone: gone || now === null,
        error: now ? `It changed meanwhile and now says: “${now.text}” Save again to replace that.`
          : now === null ? 'It was forgotten meanwhile. Save again to keep this as a new memory.'
            : getErrorMessage(reason, 'Could not save it. Try again.'),
      })
    }
  }

  async function forget() {
    if (!forgetting || forgetBusy) return
    setForgetBusy(true)
    setForgetError(undefined)
    try {
      await forgetFact(forgetting)
      setSaid('Forgotten.')
      setFacts((shown) => shown?.filter((other) => other.id !== forgetting.id))
      setForgetting(undefined)
      listed.current?.focus()
      void readSettings()
    } catch (reason) {
      const now = await newest(forgetting, reason)
      if (now) setForgetting(now)
      setForgetError(now ? 'It changed meanwhile. Above is what it says now.' : getErrorMessage(reason, 'Could not forget it. Try again.'))
    } finally {
      setForgetBusy(false)
    }
  }

  const off = settings?.on === false
  const editor = (edit: NonNullable<typeof editing>) => (
    <form className="grid min-w-0 flex-1 gap-2" onSubmit={(event) => { event.preventDefault(); void saveEdit() }} onKeyDown={(event) => { if (event.key === 'Escape' && !edit.busy) setEditing(undefined) }}>
      <Textarea autoFocus aria-label="Memory" value={edit.text} maxLength={MAX_TEXT} disabled={edit.busy} onChange={(event) => setEditing({ ...edit, text: event.target.value, error: undefined })} />
      {edit.error ? <Problem>{edit.error}</Problem> : null}
      <span className="flex justify-end gap-2">
        <OrbitButton disabled={edit.busy} onClick={() => setEditing(undefined)}>Cancel</OrbitButton>
        <OrbitButton type="submit" tone="primary" disabled={edit.busy || !edit.text.trim() || (!edit.gone && edit.text.trim() === edit.fact.text)}>{edit.busy ? 'Saving…' : 'Save'}</OrbitButton>
      </span>
    </form>
  )
  const row = (fact: Fact) => {
    const edit = editing?.fact.id === fact.id ? editing : undefined
    const at = new Date(fact.at)
    return (
      <li key={fact.id} className="flex items-start gap-3 border-t border-aurora-border-default px-[18px] py-3 first:border-t-0">
        {edit ? (
          editor(edit)
        ) : (
          <>
            <div className="min-w-0 flex-1 self-center">
              <p className="whitespace-pre-wrap text-sm leading-relaxed text-aurora-text-primary [overflow-wrap:anywhere]">{fact.text}</p>
              <time className="text-xs text-aurora-text-muted" dateTime={fact.at} title={`Saved or last edited ${at.toLocaleString()}`}>{addedLabel(at.getTime() / 1000)}</time>
            </div>
            <span className="flex shrink-0">
              {off ? null : <button type="button" className="orbit-icon-btn" aria-label={`Edit: ${fact.text}`} title="Edit this memory" disabled={editing?.busy} onClick={() => setEditing({ fact, text: fact.text })}><Pencil aria-hidden="true" className="size-4" /></button>}
              <button type="button" className="orbit-icon-btn" aria-label={`Forget: ${fact.text}`} title="Forget this for good" onClick={() => setForgetting(fact)}><Trash2 aria-hidden="true" className="size-4" /></button>
            </span>
          </>
        )}
      </li>
    )
  }

  return (
    <>
      <AppHeader breadcrumbs={[{ label: 'Workspace' }, { label: 'Memory' }]} />
      <div className="orbit-page" data-workspace-page="memory">
        <span className="sr-only" role="status" aria-live="polite">{said}</span>
        <OrbitPageHead
          eyebrow="Workspace"
          title="Memory"
          badge={settings ? { tone: settings.on ? 'success' : 'neutral', label: settings.on ? 'On' : 'Off' } : undefined}
          sub="What your agents remember between chats. Only you can see it."
          actions={settings ? <OrbitButton icon={<Power aria-hidden="true" />} disabled={turning} title={settings.on ? 'Agents stop saving and seeing memories. Nothing is deleted.' : 'Agents save and see memories again.'} onClick={() => void turn(!settings.on)}>{settings.on ? 'Turn off' : 'Turn on'}</OrbitButton> : undefined}
        />
        {settingsError ? <div role="alert" className="orbit-banner ws-alert"><span className="orbit-banner-text">{settingsError}</span>{settings ? null : <span className="orbit-banner-action"><OrbitButton icon={<RefreshCw />} onClick={() => void readSettings()}>Retry</OrbitButton></span>}</div> : null}
        {off ? <OrbitBanner title="Memory is off.">{facts?.length ? 'Agents save nothing and see none of these.' : 'Agents save nothing.'}</OrbitBanner> : null}
        {settings?.problem && !off ? <OrbitBanner title="Search matches words only.">{settings.problem}</OrbitBanner> : null}
        {off ? null : (
          <form className="orbit-card grid gap-2 p-[18px]" onSubmit={(event) => { event.preventDefault(); void save() }}>
            <Textarea
              aria-label="Something to remember"
              placeholder="Something to remember, such as “Use pnpm, never npm”"
              value={draft}
              maxLength={MAX_TEXT}
              onChange={(event) => { setDraft(event.target.value); setSaveError(undefined) }}
              onKeyDown={(event) => { if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) { event.preventDefault(); void save() } }}
            />
            {saveError ? <Problem>{saveError}</Problem> : null}
            <span className="flex justify-end">
              <OrbitButton type="submit" tone="primary" disabled={saving || !draft.trim()} icon={saving ? <Loader2 aria-hidden="true" className="motion-safe:animate-spin" /> : <Plus aria-hidden="true" />}>{saving ? 'Saving…' : 'Remember'}</OrbitButton>
            </span>
          </form>
        )}
        {off ? null : <OrbitToolbar search={query} onSearch={setQuery} placeholder="Search memories">
          {settings ? <span className="orbit-muted text-[12.5px]" title={`Labby keeps up to ${settings.max_facts.toLocaleString()} for you`}>{settings.facts.toLocaleString()} {settings.facts === 1 ? 'memory' : 'memories'}</span> : null}
        </OrbitToolbar>}
        {listError ? <div role="alert" className="orbit-banner ws-alert"><span className="orbit-banner-text">{listError}</span><span className="orbit-banner-action"><OrbitButton icon={<RefreshCw />} onClick={() => void load()}>Retry</OrbitButton></span></div> : null}
        {/* A fact that left the list keeps its editor, with what was typed. */}
        {editing && facts && !facts.some((fact) => fact.id === editing.fact.id) ? <section aria-label="Edited memory" className="orbit-card flex p-[18px]">{editor(editing)}</section> : null}
        {listError && !facts ? null : (
          <section ref={listed} tabIndex={-1} aria-label="Memories" className="orbit-card outline-none">
            {!facts ? <div role="status" className="orbit-empty">Loading your memories…</div>
              : facts.length ? <ul>{facts.map(row)}</ul>
                : <div className="orbit-empty">{search ? 'Nothing fits this search.' : 'Nothing yet. Add something above, or tell an agent to remember it.'}</div>}
          </section>
        )}
        {before && facts?.length ? <OrbitButton className="mx-auto" disabled={loadingMore} onClick={() => void more()}>{loadingMore ? 'Loading…' : 'Load more'}</OrbitButton> : null}
      </div>
      <ActionConfirmationDialog
        open={forgetting !== undefined}
        title="Forget this?"
        description={forgetting ? `“${forgetting.text}” This cannot be undone.` : ''}
        confirmLabel="Forget"
        busy={forgetBusy}
        error={forgetError ? { title: 'That did not work', detail: forgetError } : undefined}
        onOpenChange={(open) => { if (!open) { setForgetting(undefined); setForgetError(undefined) } }}
        onConfirm={() => void forget()}
      />
    </>
  )
}
