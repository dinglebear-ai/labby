'use client'

import { useEffect, useRef, useState } from 'react'
import { flushSync } from 'react-dom'
import { Bot, File, Folder, Terminal } from 'lucide-react'
import type { PhoenixHost } from '@/lib/api/phoenix-agent-host'
import { canComplete, stillFitting, type PhoenixCompletion, type TypedMessage } from '@/lib/api/phoenix-completions'

const NOTHING: PhoenixCompletion[] = []

export interface PhoenixCompletions {
  items: PhoenixCompletion[]
  /** What Enter inserts. Nothing once the word is an item in full: Enter then sends. */
  chosen?: PhoenixCompletion
  insert: (item: PhoenixCompletion) => void
  /** Closes the menu until the message changes, and leaves the message as it is. */
  dismiss: () => void
  edited: (field: HTMLTextAreaElement) => void
  moved: (field: HTMLTextAreaElement) => void
}

/** What the agent host offers for the word at the cursor of `message`, in the chat `sessionId`. */
export function usePhoenixCompletions(host: PhoenixHost | undefined, sessionId: string | undefined, message: string, setMessage: (message: string) => void): PhoenixCompletions {
  const field = useRef<HTMLTextAreaElement>(null)
  const [typed, setTyped] = useState<TypedMessage>()
  const [answer, setAnswer] = useState<{ host: PhoenixHost; sessionId: string; asked: TypedMessage; items: PhoenixCompletion[] }>()
  const [dismissed, setDismissed] = useState(false)
  // A message that Phoenix put into the composer, such as one to try again, was not typed.
  const now = !dismissed && typed?.text === message && canComplete(typed) ? typed : undefined

  useEffect(() => {
    if (!host || !sessionId || !now) return
    let stale = false
    const answered = (items: PhoenixCompletion[]) => { if (!stale) setAnswer({ host, sessionId, asked: now, items }) }
    // Without an answer there is no menu, and typing and sending work as ever.
    host.completions(sessionId, now.text, now.offset).then(answered, () => answered(NOTHING))
    return () => { stale = true }
  }, [host, sessionId, now])

  const items = now && answer && answer.host === host && answer.sessionId === sessionId ? stillFitting(answer.items, answer.asked, now) : NOTHING
  const finished = items.some((item) => message.slice(item.start, item.end) === item.label)

  const moved = (element: HTMLTextAreaElement) => {
    field.current = element
    const { value: text, selectionStart: offset, selectionEnd } = element
    // Nothing completes while text is selected.
    setTyped((known) => offset !== selectionEnd ? undefined : known?.text === text && known.offset === offset ? known : { text, offset })
  }
  return {
    items,
    chosen: finished ? undefined : items[0],
    insert: (item) => {
      flushSync(() => setMessage(message.slice(0, item.start) + item.insert + message.slice(item.end)))
      const cursor = item.start + item.insert.length
      field.current?.focus()
      field.current?.setSelectionRange(cursor, cursor)
    },
    dismiss: () => setDismissed(true),
    edited: (element) => { setDismissed(false); moved(element) },
    moved,
  }
}

function CompletionIcon({ kind }: { kind: string }) {
  if (kind === 'command') return <Terminal size={14}/>
  if (kind === 'directory') return <Folder size={14}/>
  if (kind === 'document') return <File size={14}/>
  return <Bot size={14}/>
}

/** The `/` and `@` menu over the composer. */
export function PhoenixCompletionMenu({ completions: { items, chosen, insert } }: { completions: PhoenixCompletions }) {
  if (items.length === 0) return null
  const commands = items.every((item) => item.kind === 'command')
  return <div role="listbox" aria-label={commands ? 'Phoenix commands' : 'Phoenix mentions'} className="absolute inset-x-0 bottom-[calc(100%+8px)] z-30 max-h-[310px] overflow-y-auto rounded-xl border border-aurora-border-strong bg-aurora-panel-strong p-2 shadow-2xl">
    <div className="flex items-center justify-between px-2 py-1.5"><strong className="text-[10px] uppercase tracking-[.14em] text-aurora-text-muted">{commands ? 'Commands' : 'Mentions'}</strong><span className="text-[10px] text-aurora-text-muted">↵ {chosen ? 'insert' : 'send'} · esc dismiss</span></div>
    {items.map((item, index) => <button type="button" role="option" aria-selected={item === chosen} key={index} onClick={() => insert(item)} className="flex w-full items-center gap-3 rounded-lg px-2.5 py-2 text-left hover:bg-aurora-hover-bg aria-[selected=true]:bg-aurora-accent-primary/10">
      <span className="grid size-7 shrink-0 place-items-center rounded-lg border border-aurora-accent-primary/40 text-aurora-accent-strong"><CompletionIcon kind={item.kind}/></span>
      <span className="min-w-0 flex-1"><strong className="block truncate text-[12.5px]">{item.label}</strong>{item.detail ? <small className="block truncate text-[11px] text-aurora-text-muted">{item.detail}</small> : null}</span>
      {item.kind ? <span className="rounded-md border border-aurora-border-default px-2 py-1 text-[9px] font-bold uppercase tracking-wide text-aurora-text-muted">{item.kind}</span> : null}
    </button>)}
  </div>
}
