'use client'

import { useEffect, useId, useRef, useState, type KeyboardEvent } from 'react'
import { flushSync } from 'react-dom'
import { Archive, Bot, File, Folder, MessageSquareText, Terminal } from 'lucide-react'
import type { PhoenixHost } from '@/lib/api/phoenix-agent-host'
import { completedText, type PhoenixMention } from '@/lib/api/phoenix-mentions'
import { canComplete, continuesWord, isWholeWord, stillFitting, type PhoenixCompletion, type TypedMessage } from '@/lib/api/phoenix-completions'
import { STASH_KIND, stashCompletions, stashWord } from '@/lib/api/phoenix-stash'
import { StashError } from '@/lib/stash/client'
import { visible } from './phoenix-approval-card'

const NOTHING: PhoenixCompletion[] = []

/** A pause in typing before the stash is asked, which counts its requests. */
const STASH_PAUSE_MS = 150

/** What tells an item from another one, as a file of the stash can be named like one of the host's. */
const keyOf = ({ insert, attachment }: PhoenixCompletion) => JSON.stringify([insert, attachment])

export interface PhoenixCompletions {
  items: PhoenixCompletion[]
  /**
   * What Enter inserts: the item the arrow keys marked, or else the first that
   * goes on from the typed word. Nothing once the word is an item in full, or
   * when the items only contain it: Enter then sends.
   */
  chosen?: PhoenixCompletion
  menuId: string
  optionId: (index: number) => string
  insert: (item: PhoenixCompletion) => void
  /** Closes the menu until the message changes, and leaves the message as it is. */
  dismiss: () => void
  /** Takes a key in the composer that is for the open menu. */
  onKey: (event: KeyboardEvent) => boolean
  edited: (field: HTMLTextAreaElement) => void
  moved: (field: HTMLTextAreaElement) => void
}

/** What the agent host, and after it the stash, offers for the word at the cursor of `message`, in the chat `sessionId`. Before there is a chat, only the stash does. */
export function usePhoenixCompletions(host: PhoenixHost | undefined, sessionId: string | undefined, message: string, mentions: PhoenixMention[], onInsert: (item: PhoenixCompletion) => void): PhoenixCompletions {
  const field = useRef<HTMLTextAreaElement>(null)
  const [typed, setTyped] = useState<TypedMessage>()
  const [answer, setAnswer] = useState<{ host: PhoenixHost; sessionId: string; asked: TypedMessage; items: PhoenixCompletion[] }>()
  const [dismissed, setDismissed] = useState(false)
  const [marked, setMarked] = useState<{ word: TypedMessage; key: string }>()
  const menuId = useId()
  // A message that Phoenix put into the composer, such as one to try again, was not typed.
  const now = !dismissed && typed?.text === message && canComplete(typed, host?.completionTriggers()) ? typed : undefined

  useEffect(() => {
    if (!host || !sessionId || !now) return
    let stale = false
    const answered = (items: PhoenixCompletion[]) => { if (!stale) setAnswer({ host, sessionId, asked: now, items }) }
    // Without an answer there is no menu, and typing and sending work as ever.
    host.completions(sessionId, now.text, now.offset).then(answered, () => answered(NOTHING))
    return () => { stale = true }
  }, [host, sessionId, now])

  // The stash answers for itself, so it never holds back or replaces what the host offers.
  // It needs no chat either, so the first message of one can already name its files.
  const [stashed, setStashed] = useState<{ sessionId?: string; asked: TypedMessage; items: PhoenixCompletion[] }>()
  const withoutStash = useRef(false)
  useEffect(() => {
    if (!now || withoutStash.current || !stashWord(now)) return
    const controller = new AbortController()
    const answered = (items: PhoenixCompletion[]) => { if (!controller.signal.aborted) setStashed({ sessionId, asked: now, items }) }
    const timer = window.setTimeout(() => {
      stashCompletions(now, controller.signal).then(answered, (reason: unknown) => {
        // This gateway serves no stash, so it is not asked again.
        if (reason instanceof StashError && reason.status === 404) withoutStash.current = true
        answered(NOTHING)
      })
    }, STASH_PAUSE_MS)
    return () => { window.clearTimeout(timer); controller.abort() }
  }, [sessionId, now])

  const offered = now && answer && answer.host === host && answer.sessionId === sessionId ? stillFitting(answer.items, answer.asked, now) : NOTHING
  const fromStash = now && stashed && stashed.sessionId === sessionId ? stillFitting(stashed.items, stashed.asked, now) : NOTHING
  const items = fromStash.length ? [...offered, ...fromStash] : offered
  const picked = marked && marked.word === now ? items.find((item) => keyOf(item) === marked.key) : undefined
  // A name that was only typed attaches nothing yet, so Enter still picks it.
  const isAttached = (item: PhoenixCompletion) => !item.attachment || mentions.some((mention) => mention.text === item.insert.trimEnd())
  const finished = items.some((item) => isWholeWord(item, message) && isAttached(item))
  const chosen = picked ?? (finished ? undefined : items.find((item) => continuesWord(item, message)))

  const moved = (element: HTMLTextAreaElement) => {
    field.current = element
    const { value: text, selectionStart: offset, selectionEnd } = element
    // Nothing completes while text is selected.
    setTyped((known) => offset !== selectionEnd ? undefined : known?.text === text && known.offset === offset ? known : { text, offset })
  }
  const insert = (item: PhoenixCompletion) => {
    const { cursor } = completedText(message, item)
    flushSync(() => onInsert(item))
    field.current?.focus()
    field.current?.setSelectionRange(cursor, cursor)
  }
  const dismiss = () => { setDismissed(true); field.current?.focus() }
  const mark = (step: 1 | -1) => {
    if (!now) return
    const from = chosen ? items.indexOf(chosen) : step === 1 ? -1 : 0
    setMarked({ word: now, key: keyOf(items[(from + step + items.length) % items.length]) })
  }
  const onKey = (event: KeyboardEvent) => {
    const arrow = !(event.shiftKey || event.ctrlKey || event.altKey || event.metaKey)
    if (items.length === 0) return false
    if (event.key === 'Escape') dismiss()
    else if (event.key === 'ArrowDown' && arrow) mark(1)
    else if (event.key === 'ArrowUp' && arrow) mark(-1)
    else if (event.key === 'Enter' && !event.shiftKey && chosen) insert(chosen)
    else return false
    return true
  }
  return {
    items,
    chosen,
    menuId,
    optionId: (index) => `${menuId}-${index}`,
    insert,
    dismiss,
    onKey,
    edited: (element) => { setDismissed(false); moved(element) },
    moved,
  }
}

export function CompletionIcon({ kind, size = 14 }: { kind: string; size?: number }) {
  if (kind === 'command') return <Terminal aria-hidden size={size}/>
  if (kind === 'directory') return <Folder aria-hidden size={size}/>
  if (kind === 'document') return <File aria-hidden size={size}/>
  if (kind === STASH_KIND) return <Archive aria-hidden size={size}/>
  if (kind === 'chat') return <MessageSquareText aria-hidden size={size}/>
  return <Bot aria-hidden size={size}/>
}

const KIND_NAMES: Record<string, string> = { document: 'file', directory: 'folder', [STASH_KIND]: 'Stash file' }

/** The `/` and `@` menu over the composer. */
export function PhoenixCompletionMenu({ completions: { items, chosen, insert, dismiss, menuId, optionId } }: { completions: PhoenixCompletions }) {
  const marked = chosen && optionId(items.indexOf(chosen))
  // The list scrolls; the arrow keys can mark an item outside its view.
  useEffect(() => { if (marked) document.getElementById(marked)?.scrollIntoView({ block: 'nearest' }) }, [marked])
  if (items.length === 0) return null
  const commands = items.every((item) => item.kind === 'command')
  return <div role="listbox" id={menuId} onKeyDown={(event) => { if (event.key === 'Escape') { event.preventDefault(); dismiss() } }} aria-label={commands ? 'Phoenix commands' : 'Phoenix mentions'} className="absolute inset-x-0 bottom-[calc(100%+8px)] z-30 max-h-[310px] overflow-y-auto rounded-xl border border-aurora-border-strong bg-aurora-panel-strong p-2 shadow-2xl">
    <div className="flex items-center justify-between px-2 py-1.5"><strong className="text-[10px] uppercase tracking-[.14em] text-aurora-text-muted">{commands ? 'Commands' : 'Mentions'}</strong><span className="text-[10px] text-aurora-text-muted">↵ {chosen ? 'insert' : 'send'} · esc dismiss</span></div>
    {items.map((item, index) => <button type="button" role="option" id={optionId(index)} aria-selected={item === chosen} key={index} onClick={() => insert(item)} className="flex w-full items-center gap-3 rounded-lg px-2.5 py-2 text-left hover:bg-aurora-hover-bg aria-[selected=true]:bg-aurora-accent-primary/10">
      <span className="grid size-7 shrink-0 place-items-center rounded-lg border border-aurora-accent-primary/40 text-aurora-accent-strong"><CompletionIcon kind={item.kind}/></span>
      <span className="min-w-0 flex-1"><strong className="block truncate text-[12.5px]">{visible(item.label)}</strong>{item.detail ? <small className="block truncate text-[11px] text-aurora-text-muted">{visible(item.detail)}</small> : null}</span>
      {item.kind ? <span className="rounded-md border border-aurora-border-default px-2 py-1 text-[9px] font-bold uppercase tracking-wide text-aurora-text-muted">{KIND_NAMES[item.kind] ?? item.kind}</span> : null}
    </button>)}
  </div>
}
