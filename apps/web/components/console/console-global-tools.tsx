'use client'

import { FormEvent, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { flushSync } from 'react-dom'
import Link from 'next/link'
import { ArrowDownUp, ArrowRightLeft, ArrowUp, MessageSquareText, MessagesSquare, Paperclip, Send, Settings, Square, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { mayOpenPage } from '@/components/auth/page-access'
import { PhoenixThreadSearch } from './phoenix-thread-search'
import { PhoenixUnavailableNotice } from './phoenix-unavailable-notice'
import { getBrowserSessionContextIdentity, useBrowserSession } from '@/lib/auth/session'
import { getBrowserSessionEpoch, subscribeToBrowserSession } from '@/lib/auth/session-store'
import { phoenixSupports, type PhoenixAttachment, type PhoenixEvent, type PhoenixMessage, type PhoenixModel, type PhoenixSession, type PhoenixSessionSummary, type PhoenixStatus } from '@/lib/api/phoenix-client'
import { AGENT_HOST_LOST, PhoenixMachineAwayError, PhoenixTurnFailed, agentHostWorkingFolder, closePhoenixAgentHost, openPhoenixHost, phoenixAgentHost, setAgentHostWorkingFolder, type PhoenixSent } from '@/lib/api/phoenix-agent-host'
import { NO_MESSAGE, completedMessage, editedMessage, intoFolder, messageAhead, messageWithout, trimmedMessage, type MarkedMessage, type PhoenixMention } from '@/lib/api/phoenix-mentions'
import { readStashFile, stashFileType } from '@/lib/api/phoenix-stash'
import type { PhoenixAnswers, PhoenixApprovalOption, PhoenixPendingApproval, PhoenixPendingInput } from '@/lib/api/phoenix-agent-host-projection'
import { Textarea } from '@/components/ui/textarea'
import { Input } from '@/components/ui/input'
import { phoenixContextWindow, phoenixTotalTokens } from './phoenix-event-timeline'
import { accessMode, PhoenixAgentPicker, useAgentChoices, type KeptPicks } from './phoenix-agent-settings'
import { PhoenixAgentQuestion } from './phoenix-agent-question'
import { CompletionIcon, PhoenixCompletionMenu, usePhoenixCompletions } from './phoenix-completions'
import { PhoenixApprovalCard, visible } from './phoenix-approval-card'
import { ChangedLines, PhoenixChanges } from './phoenix-changes'
import { PhoenixConversation } from './phoenix-conversation'
import { PhoenixMachineAway, PhoenixMachinePicker } from './phoenix-machines'
import { PhoenixMoveMenu, usePhoenixMoves } from './phoenix-move'
import { useIsDesktop, useOptionalConsoleShell } from './console-shell-context'
import { OPEN_PHOENIX_EVENT } from '@/lib/command-palette-events'
import { isComposing } from '@/lib/composing'

function PhoenixMark() {
  return <svg aria-hidden="true" width="25" height="25" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round"><circle cx="12" cy="3.6" r="1.05"/><path d="M12.9 4.5c.5.7.6 1.5.3 2.4M11.7 7.2C9.7 4.9 7 3.8 3.7 4.1c1.5 2.4 3.5 4.1 6 5M12.3 7.2c2-2.3 4.7-3.4 8-3.1-1.5 2.4-3.5 4.1-6 5M12 7.6c-1.4 1.3-2.2 3.2-2.5 5.6-.3 2.5.5 4.8 2.5 7 2-2.2 2.8-4.5 2.5-7-.3-2.4-1.1-4.3-2.5-5.6zM9.6 15.4 7.1 18.7M14.4 15.4l2.5 3.3M12 20.5v1.4"/></svg>
}

// An agent streams many small changes; the panel draws them together.
const REDRAW_MS = 100
// A connection that is back sooner is not worth a word.
const DOWN_MS = 1_000

/** What Phoenix says of a prompt that starts another chat. */
const ONLY_THE_PROMPT = 'New conversation: only this prompt is copied. Earlier messages and attachments are not included. Review it before sending.'

/** Two chats of a session can use one id, and a call can ask twice: to run, and to give the agent its result. */
const askId = (sessionId: string | undefined, ask: PhoenixPendingApproval | PhoenixPendingInput) => [sessionId, ask.asker?.chat, 'toolCallId' in ask ? ask.toolCallId : ask.requestId, 'result' in ask ? 'result' : ''].join(' ')

/** Under the title of a chat in the list: its project, and what its agent does or has changed. */
function ThreadDetails({ thread }: { thread?: PhoenixSessionSummary }) {
  const { project, activity, changes } = thread ?? {}
  if (!project && !activity && !changes) return null
  return <span className="phoenix-meta flex min-w-0 items-center gap-1.5">
    <span className="truncate">{[project, activity].filter((text) => text !== undefined).map(visible).join(' · ')}</span>
    {changes ? <ChangedLines added={changes.added} removed={changes.removed}/> : null}
  </span>
}

const textLike = (file: File) => file.type.startsWith('text/') || /^(application\/(json|javascript|xml|yaml|x-yaml))$/.test(file.type) || /\.(md|txt|json|jsonl|ya?ml|toml|csv|ts|tsx|js|jsx|mjs|cjs|rs|py|go|java|kt|kts|sh|bash|zsh|fish|html?|css|scss|xml|sql|graphql|gql|ini|conf|log)$/i.test(file.name)
/** What a file goes with a message as, or nothing when Phoenix does not take it. */
const attachmentType = (file: File): PhoenixAttachment['type'] | undefined => {
  if (/^image\/(png|jpeg|webp)$/.test(file.type) && file.size <= 5 * 1024 * 1024) return 'image'
  if (/^audio\/(mpeg|wav|mp4|webm)$/.test(file.type) && file.size <= 5 * 1024 * 1024) return 'audio'
  if (textLike(file) && file.size <= 512 * 1024) return 'text'
}

/** A file as it goes with a message. */
const encodedAttachment = (file: File, type: PhoenixAttachment['type']) => new Promise<PhoenixAttachment>((resolve, reject) => {
  const reader = new FileReader()
  reader.onload = () => {
    const raw = String(reader.result)
    const url = type === 'text' ? 'data:text/plain;base64,' + (raw.split(',', 2)[1] ?? '') : raw
    resolve({ type, url, name: file.name })
  }
  reader.onerror = reject
  reader.readAsDataURL(file)
})

/**
 * What a message names, as it is sent. A picture, a recording or a text from
 * the stash goes as if it was picked from this computer, so that an agent
 * without Labby has it as well. Any other file of the stash goes as its link.
 */
const namedContent = (mentions: PhoenixMention[]): Promise<PhoenixSent[]> => Promise.all(mentions.map(async (mention) => {
  const { stash } = mention
  // An empty file of that name and type tells whether its content is worth reading.
  if (!stash || !attachmentType(new File([], stash.display_name, { type: stashFileType(stash) }))) return mention
  const file = await readStashFile(stash)
  const type = file && attachmentType(file)
  return type ? encodedAttachment(file, type) : mention
}))

/** Said of a message whose chat was left while its files were still read. */
const LEFT_BEFORE_SENT = 'This chat was left before the message could go, so it was not sent'

/** What Phoenix keeps of one machine while it shows the chats of another. */
interface KeptPanel extends KeptPicks {
  sessionId?: string
  title?: string
  model?: string
  draft?: MarkedMessage
  attachments?: PhoenixAttachment[]
  newThreadOnSend?: boolean
  /** What was refused or not sent after its chat was left, by that chat. */
  refused?: Map<string, { message: MarkedMessage; attachments: PhoenixAttachment[]; reason: string }>
}

/** The chat that the address of the page names, once: the address goes on without it. */
function linkedChat() {
  const url = new URL(window.location.href)
  const chat = url.searchParams.get('chat') ?? ''
  const machine = url.searchParams.get('machine') ?? ''
  if (!chat.startsWith('ahp-session:/')) return
  url.searchParams.delete('chat')
  url.searchParams.delete('machine')
  window.history.replaceState(window.history.state, '', url)
  return { chat, machine }
}

/** Phoenix, on this machine or on a linked one. */
export function PhoenixAvailability() {
  // Re-renders on every session change, so the identity below stays current.
  useSyncExternalStore(subscribeToBrowserSession, getBrowserSessionEpoch, () => 0)
  const identity = String(getBrowserSessionContextIdentity() ?? '')
  const [open, setOpen] = useState(false)
  // Another person starts on this machine, with nothing kept.
  const [chosen, setChosen] = useState({ identity, machine: '' })
  const machine = chosen.identity === identity ? chosen.machine : ''
  const kept = useMemo(() => ({ identity, panels: new Map<string, KeptPanel>() }), [identity])
  const keptOf = (name: string): KeptPanel => {
    const known = kept.panels.get(name) ?? {}
    kept.panels.set(name, known)
    return known
  }

  // ⌘J and other dock-free triggers toggle the panel through a window event,
  // so the shell never imports this lazily loaded module.
  useEffect(() => {
    const toggle = () => setOpen((value) => !value)
    window.addEventListener(OPEN_PHOENIX_EVENT, toggle)
    return () => window.removeEventListener(OPEN_PHOENIX_EVENT, toggle)
  }, [])
  // A link to a chat waits until the person is known, since what is kept is theirs.
  const [linked, setLinked] = useState('')
  useEffect(() => {
    const link = identity.startsWith('authenticated:') ? linkedChat() : undefined
    if (!link) return
    kept.panels.set(link.machine, { sessionId: link.chat })
    setChosen({ identity, machine: link.machine })
    setLinked(link.chat)
    setOpen(true)
  }, [identity, kept])
  // A relay to another machine is not kept for a panel that has left it.
  useEffect(() => machine ? () => closePhoenixAgentHost(identity, machine) : undefined, [identity, machine])

  // A panel of its own for each machine and for a chat from a link, so that no state of one is left in another.
  return <PhoenixPanel key={`${machine} ${linked}`} open={open} setOpen={setOpen} machine={machine} kept={keptOf(machine)} onMachine={(name, chat) => {
    if (chat) {
      const before = keptOf(name)
      // The chat brings its agent, and what was being written there goes to no other chat.
      const draft = before.sessionId === chat.sessionId && !before.newThreadOnSend && before.draft ? { ...before.draft, mentions: [] } : undefined
      Object.assign(before, { ...chat, model: undefined, newThreadOnSend: false, draft, attachments: undefined })
    }
    setChosen({ identity, machine: name })
  }}/>
}

function PhoenixPanel({ open, setOpen, machine, kept, onMachine }: { open: boolean; setOpen: (open: boolean) => void; /** Empty for this machine. */ machine: string; kept: KeptPanel; onMachine: (machine: string, chat?: { sessionId: string; title: string }) => void }) {
  const shell = useOptionalConsoleShell()
  const setPhoenixDocked = shell?.setPhoenixDocked
  // On a narrow screen the panel covers the page instead of standing beside it.
  const docks = useIsDesktop()
  const session = useBrowserSession()
  const identity = getBrowserSessionContextIdentity()
  const [status, setStatus] = useState<PhoenixStatus>()
  const [sessionId, setSessionId] = useState(kept.sessionId)
  const [messages, setMessages] = useState<PhoenixMessage[]>([])
  const [events, setEvents] = useState<PhoenixEvent[]>([])
  const [models, setModels] = useState<PhoenixModel[]>([])
  const [model, setModel] = useState(kept.model ?? '')
  const [attachments, setAttachments] = useState(kept.attachments ?? [])
  const [input, setInput] = useState(kept.draft?.text ?? '')
  // What the message names. It follows the text, however that changes.
  const [marked, setMarked] = useState(kept.draft ?? NO_MESSAGE)
  const draft = useMemo(() => editedMessage(marked, input), [marked, input])
  useEffect(() => { setMarked(draft) }, [draft])
  const write = (message: MarkedMessage) => { setInput(message.text); setMarked(message) }
  const [error, setError] = useState<string>()
  const [sending, setSending] = useState(false)
  const [interrupting, setInterrupting] = useState(false)
  const [steering, setSteering] = useState(false)
  const [workflowNotice, setWorkflowNotice] = useState<string>()
  const [copiedIndex, setCopiedIndex] = useState<number>()
  const [newThreadOnSend, setNewThreadOnSend] = useState(kept.newThreadOnSend ?? false)
  const agentHost = useMemo(() => phoenixAgentHost(String(identity ?? ''), machine), [identity, machine])
  const hear = useCallback((listener: () => void) => agentHost.onChange(listener), [agentHost])
  const summaries = useSyncExternalStore(hear, () => agentHost.summaries(), () => agentHost.summaries())
  const online = useSyncExternalStore(hear, () => agentHost.online(), () => true)
  const [title, setTitle] = useState(kept.title ?? 'Phoenix')
  useEffect(() => { Object.assign(kept, { sessionId, title, model, draft, attachments, newThreadOnSend }) })
  // Whether the open chat has been without its connection for a while.
  const [waited, setWaited] = useState(false)
  useEffect(() => {
    if (online || !open || !sessionId) return
    const timer = window.setTimeout(() => setWaited(true), DOWN_MS)
    return () => { window.clearTimeout(timer); setWaited(false) }
  }, [online, open, sessionId])
  const down = waited && !online
  const [editingTitle, setEditingTitle] = useState(false)
  const titleRef = useRef(title)
  // The title to go back to while it is edited.
  const titleBeforeEditRef = useRef<string | undefined>(undefined)
  const [modelMenuOpen, setModelMenuOpen] = useState(false)
  const [threadMenuOpen, setThreadMenuOpen] = useState(false)
  const [settingsOpen, setSettingsOpen] = useState(false)
  const [moveOpen, setMoveOpen] = useState(false)
  const [threadHistory, setThreadHistory] = useState<PhoenixSessionSummary[]>([])
  // Until the host has listed the threads, an empty list says nothing.
  const [threadsRead, setThreadsRead] = useState<{ error?: string }>()
  const composerRef = useRef<HTMLFormElement>(null)
  const agentChoices = useAgentChoices(open ? agentHost : undefined, model, newThreadOnSend ? undefined : sessionId, kept)
  const completions = usePhoenixCompletions(open ? agentHost : undefined, newThreadOnSend ? undefined : sessionId, input, draft.mentions, (item) => write(completedMessage(draft, item)))
  const [listed, setListed] = useState<PhoenixPendingApproval[]>([])
  // An approval goes from the panel while its answer is on the way, and comes back if the host does not take it.
  const [answering, setAnswering] = useState<string[]>([])
  const approvals = listed.filter((approval) => !answering.includes(askId(sessionId, approval)))
  const [inputs, setInputs] = useState<PhoenixPendingInput[]>([])
  const [unread, setUnread] = useState<string>()
  const [activity, setActivity] = useState<string>()
  const [hostFolder, setHostFolder] = useState(() => agentHostWorkingFolder(machine))
  const shownRef = useRef<PhoenixSession | undefined>(undefined)
  const showSession = (current: PhoenixSession, transcript = true) => {
    shownRef.current = current
    setListed(current.approvals ?? [])
    setInputs(current.inputs ?? [])
    setUnread(current.unread)
    setActivity(current.activity)
    if (!transcript) return
    setMessages(current.messages)
    setEvents(current.events ?? [])
  }
  const panelRef = useRef<HTMLElement>(null)
  const threadToggleRef = useRef<HTMLButtonElement>(null)
  const settingsToggleRef = useRef<HTMLButtonElement>(null)
  const moveToggleRef = useRef<HTMLButtonElement>(null)
  const headerMenuRef = useRef<HTMLElement>(null)
  // Dismiss only the local header menus, never the panel or its draft.
  useEffect(() => {
    if (!open || (!threadMenuOpen && !settingsOpen && !moveOpen)) return
    const outside = (event: Event) => {
      const path = event.composedPath()
      const trigger = threadMenuOpen ? threadToggleRef.current : moveOpen ? moveToggleRef.current : settingsToggleRef.current
      if ((headerMenuRef.current && path.includes(headerMenuRef.current)) || (trigger && path.includes(trigger))) return
      setThreadMenuOpen(false)
      setSettingsOpen(false)
      setMoveOpen(false)
    }
    document.addEventListener('pointerdown', outside)
    document.addEventListener('focusin', outside)
    return () => {
      document.removeEventListener('pointerdown', outside)
      document.removeEventListener('focusin', outside)
    }
  }, [open, threadMenuOpen, settingsOpen, moveOpen])
  const scrollRef = useRef<HTMLDivElement>(null)
  const closeAfterTurnRef = useRef<string | undefined>(undefined)
  const sessionIdRef = useRef(sessionId)
  const modelRef = useRef(model)
  const openRef = useRef(open)
  const requestGenerationRef = useRef(0)
  // The message this page is sending: the chat it is in, and whether that chat is being left for a new one.
  const pendingSendRef = useRef<{ generation: number; sessionId?: string; starting: boolean } | undefined>(undefined)
  const pendingSend = (id: string) => {
    const pending = pendingSendRef.current
    return pending?.sessionId === id && pending.generation === requestGenerationRef.current ? pending : undefined
  }

  // Phoenix docks as a left column; the shell moves the sheet, pill and dock aside.
  useEffect(() => {
    setPhoenixDocked?.(open)
    return () => setPhoenixDocked?.(false)
  }, [open, setPhoenixDocked])

  useEffect(() => {
    if (!open) return
    const opener = document.activeElement
    panelRef.current?.focus()
    return () => {
      // Closed: the keyboard goes back to where it was, unless it has gone on already.
      const { activeElement } = document
      if ((!activeElement || activeElement === document.body) && opener instanceof HTMLElement) opener.focus()
    }
  }, [open])

  const shownFor = useRef(identity)
  useEffect(() => {
    requestGenerationRef.current += 1
    // Identity changes and unmount revoke pending work; layout changes do not.
    const revoke = () => { requestGenerationRef.current += 1 }
    // A panel that comes back to its machine goes on with what it kept.
    if (shownFor.current === identity) return revoke
    shownFor.current = identity
    setStatus(undefined)
    setListed([])
    setInputs([])
    setUnread(undefined)
    setSessionId(undefined)
    setMessages([])
    setEvents([])
    setModels([])
    setModel('')
    setAttachments([])
    setInput('')
    setError(undefined)
    setSending(false)
    setInterrupting(false)
    setSteering(false)
    setWorkflowNotice(undefined)
    setCopiedIndex(undefined)
    setThreadHistory([])
    setTitle('Phoenix')
    setEditingTitle(false)
    setThreadMenuOpen(false)
    setNewThreadOnSend(false)
    return revoke
  }, [identity])

  // A stale read may still belong to a pending send after the panel closes.
  const letGo = useCallback((id: string) => {
    if (openRef.current ? id !== sessionIdRef.current : !pendingSend(id)) void agentHost.release(id)
  }, [agentHost])

  // Shows a session, and whether a turn runs there, whoever started it.
  const follow = useCallback((id: string, current: PhoenixSession, draw: 'all' | 'waiting' | 'nothing' = 'all') => {
    const pending = pendingSend(id)
    // The host does not have this page's message yet, so the panel is ahead of it.
    if (pending?.starting || (pending && current.running === false)) return
    if (draw !== 'nothing') showSession(current, draw === 'all')
    if (current.running !== undefined) setSending(current.running)
  }, [])

  // Why a linked machine is not available, and whether signing in to it can help.
  const [away, setAway] = useState<{ reason: string; signIn: boolean }>()
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    if (!open || session.status !== 'authenticated') return
    const controller = new AbortController()
    setError(undefined)
    setAway(undefined)
    // Why Phoenix could not run last time may have changed since.
    setStatus((current) => current?.available ? current : undefined)
    void openPhoenixHost(agentHost, undefined, undefined, machine).then(async (nextStatus) => {
      if (controller.signal.aborted) return
      setStatus(nextStatus)
      if (!nextStatus.available) return
      const resumed = sessionIdRef.current
      // Closing the panel stopped watching the open chat, so it is read again.
      const reading = resumed ? agentHost.read(resumed).then((thread) => {
        if (controller.signal.aborted || resumed !== sessionIdRef.current) return letGo(resumed)
        follow(resumed, thread)
        return thread.provider
      }, (reason: unknown) => {
        if (!controller.signal.aborted && resumed === sessionIdRef.current) setError(reason instanceof Error ? reason.message : 'Phoenix could not read this chat again')
      }) : undefined
      const catalog = await agentHost.models()
      // A chat that was opened from another machine says itself which agent it runs.
      const brought = modelRef.current ? undefined : await reading
      if (controller.signal.aborted) return
      const availableModels = catalog.models ?? []
      setModels(availableModels)
      const selected = availableModels.find((entry) => entry.isDefault) ?? availableModels[0]
      // The panel remembers what was picked while it was closed.
      if (brought) setModel(brought)
      else if (selected && !availableModels.some((entry) => entry.model === modelRef.current)) {
        setModel(selected.model)
        if (sessionIdRef.current) setNewThreadOnSend(true)
      }
    }).catch((reason: unknown) => {
      if (controller.signal.aborted) return
      if (reason instanceof PhoenixMachineAwayError) {
        setAway({ reason: reason.message, signIn: reason.signIn })
        // It was available when the panel was closed.
        setStatus(undefined)
      } else setError(reason instanceof Error ? reason.message : 'Phoenix can’t be reached right now')
    })
    return () => controller.abort()
  }, [agentHost, attempt, follow, identity, letGo, machine, open, session.status])

  useEffect(() => {
    setThreadsRead(undefined)
    if (!open || session.status !== 'authenticated' || status?.available !== true) return
    const controller = new AbortController()
    const isCurrent = () => !controller.signal.aborted && identity === getBrowserSessionContextIdentity()
    void agentHost.list().then((result) => {
      if (!isCurrent()) return
      setThreadHistory(result.sessions ?? [])
      setThreadsRead({})
      // A chat from a link came without its title.
      const shown = result.sessions?.find((thread) => thread.session_id === sessionIdRef.current)?.title
      if (shown) setTitle((current) => current === 'Phoenix' ? shown : current)
    }, (reason: unknown) => {
      if (isCurrent()) setThreadsRead({ error: `Phoenix could not read your threads: ${reason instanceof Error ? reason.message : String(reason)}` })
    })
    return () => controller.abort()
  }, [agentHost, identity, open, session.status, status?.available])

  useEffect(() => { openRef.current = open }, [open])
  useEffect(() => { sessionIdRef.current = sessionId }, [sessionId])
  // How many messages were sent to each chat.
  const sendsRef = useRef(new Map<string, number>())
  const countSend = (id: string) => {
    const sends = (sendsRef.current.get(id) ?? 0) + 1
    sendsRef.current.set(id, sends)
    return sends
  }
  useEffect(() => { modelRef.current = model }, [model])
  useEffect(() => { titleRef.current = title }, [title])
  useEffect(() => { if (!editingTitle) titleBeforeEditRef.current = undefined }, [editingTitle])
  // A read or start that a newer navigation superseded still subscribed on the host; let it go.
  const abandon = (id: string) => { if (id !== sessionIdRef.current) void agentHost.release(id) }

  // Stop watching a host session once Phoenix leaves it, so its adapter can idle out.
  useEffect(() => {
    if (!open || !sessionId) return
    const watched = sessionId
    return () => {
      // A dropped connection needs its watch to recover the pending turn.
      if (pendingSend(watched) && !agentHost.watched(watched)) return
      void agentHost.release(watched).then(async () => {
        // Catch a completion during close, then let the subscription finish our send.
        if (openRef.current || !pendingSend(watched)) return
        try {
          await agentHost.read(watched)
          letGo(watched)
        } catch {
          // The turn request owns terminal errors.
        }
      })
    }
  }, [agentHost, letGo, open, sessionId])

  // What waits, in the order the cards show.
  const cards = [
    ...approvals.map((approval) => ({ id: askId(sessionId, approval), label: 'New approval request' })),
    ...inputs.map((request) => ({ id: askId(sessionId, request), label: 'New question' })),
  ]
  // One of them comes into view once, a question before an approval. The panel then stays with it until it is answered, whatever else arrives.
  const [read, setRead] = useState<string>()
  const waiting = cards.some((card) => card.id === read) ? read : cards[inputs.length ? approvals.length : 0]?.id
  const place = useRef(-1)
  useEffect(() => { setRead(waiting) }, [waiting])
  useEffect(() => { place.current = cards.findIndex((card) => card.id === waiting) })
  useEffect(() => {
    if (waiting) scrollRef.current?.querySelectorAll('[data-phoenix-approval]')[place.current]?.scrollIntoView({ block: 'start', behavior: 'smooth' })
  }, [waiting, open])
  useEffect(() => {
    if (!waiting) scrollRef.current?.scrollTo({ top: scrollRef.current.scrollHeight, behavior: 'smooth' })
  }, [waiting, messages, sending])
  // What else waits meanwhile.
  const [visited, setVisited] = useState<string[]>([])
  const missed = cards.findIndex((card) => card.id !== waiting && !visited.includes(card.id))
  const showMissed = () => {
    const card = scrollRef.current?.querySelectorAll<HTMLElement>('[data-phoenix-approval]')[missed]
    if (card) {
      card.scrollIntoView({ block: 'start', behavior: 'smooth' })
      // The button goes away, and the keyboard goes on from the card.
      card.tabIndex = -1
      card.focus({ preventScroll: true })
    }
    setVisited((current) => [...current, cards[missed].id])
  }

  // The open chat is drawn again when it changes on the host, also by another client.
  // `sending` is a dependency because the end of a send may leave another turn running.
  useEffect(() => {
    if (!open || !sessionId) return
    let timer: number | undefined
    let live = true
    let waiting = false
    const redraw = () => {
      timer = undefined
      const current = sessionId === sessionIdRef.current ? agentHost.watched(sessionId) : undefined
      const shown = shownRef.current
      if (!current) return false
      setError((known) => known === AGENT_HOST_LOST ? undefined : known)
      // A transcript cut for an edit stays until the chat itself changes, also when a subagent asks or a new connection brings the same chat again.
      const same = current.messages === shown?.messages || (!current.running && !shown?.running && JSON.stringify([current.messages, current.events]) === JSON.stringify([shown?.messages, shown?.events]))
      follow(sessionId, current, current === shown ? 'nothing' : same ? 'waiting' : 'all')
      return true
    }
    // Nothing to show is a dropped connection, which the host opens again by itself. When that fails, the panel says why.
    const catchUp = async () => {
      if (redraw() || waiting || sessionId !== sessionIdRef.current) return
      waiting = true
      try {
        await agentHost.read(sessionId, true)
        if (!openRef.current || sessionId !== sessionIdRef.current) letGo(sessionId)
        else if (live) redraw()
      } catch (reason) {
        // A reason that is shown already says more.
        if (live) setError((known) => known ?? (reason instanceof Error ? reason.message : 'Phoenix could not read this chat again'))
      } finally {
        waiting = false
      }
    }
    const stop = agentHost.onChange(() => { timer ??= window.setTimeout(() => void catchUp(), REDRAW_MS) })
    redraw()
    return () => { live = false; stop(); window.clearTimeout(timer) }
  }, [agentHost, follow, letGo, open, sending, sessionId])

  // The open chat takes the name the host has for it, whoever gave it. Only a
  // name that is new counts, so one given here stays until the host has it.
  useEffect(() => {
    if (!open || !sessionId) return
    let known: string | undefined
    const take = () => {
      const name = agentHost.titleOf(sessionId)
      if (name === known) return
      known = name
      if (!name) return
      const before = titleBeforeEditRef.current
      // A title that is being typed is left alone.
      setTitle((current) => before === undefined || current === before ? name : current)
      if (before !== undefined) titleBeforeEditRef.current = name
      setThreadHistory((current) => current.map((thread) => thread.session_id === sessionId ? { ...thread, title: name } : thread))
    }
    take()
    return agentHost.onChange(take)
  }, [agentHost, open, sessionId])

  useEffect(() => {
    if (!open || !sending || !sessionId) return
    const controller = new AbortController()
    let reading = false
    const refresh = async () => {
      if (reading) return
      reading = true
      try {
        const current = await agentHost.read(sessionId, true)
        const left = sessionId !== sessionIdRef.current
        if (controller.signal.aborted || left) {
          letGo(sessionId)
        } else {
          follow(sessionId, current)
        }
      } catch {
        // The pending turn request owns terminal errors; polling only streams progress.
      } finally {
        reading = false
      }
    }
    const timer = window.setInterval(() => { void refresh() }, 400)
    return () => { controller.abort(); window.clearInterval(timer) }
  }, [agentHost, follow, letGo, open, sending, sessionId])

  /** Puts a message that the host did not take back into the composer. */
  const giveBack = useCallback((message: MarkedMessage) => {
    setInput((current) => current ? [message.text, current].filter(Boolean).join('\n') : message.text)
    setMarked((current) => messageAhead(message, current))
  }, [])

  // What was refused or not sent after its chat was left comes back with that chat.
  const [, setRefusals] = useState(0)
  const keepRefused = (id: string, sends: number, message: MarkedMessage, sentAttachments: PhoenixAttachment[], reason: string) => {
    // A newer message to this chat took its place.
    if (sends !== sendsRef.current.get(id)) return
    kept.refused ??= new Map()
    kept.refused.set(id, { message, attachments: sentAttachments, reason })
    // The chat may be open again already.
    setRefusals((count) => count + 1)
  }
  // The request that opens another chat now. The composer is that one's already.
  const [opening, setOpening] = useState<number>()
  const back = status?.available && sessionId && opening === undefined ? kept.refused?.get(sessionId) : undefined
  useEffect(() => {
    if (!sessionId || !back || !kept.refused?.delete(sessionId)) return
    giveBack(back.message)
    setAttachments((current) => [...back.attachments, ...current].slice(0, 4))
    setError(back.reason)
  }, [back, giveBack, kept, sessionId])

  const sendTurn = async (prompt: string, forceNewThread = false) => {
    const text = prompt.trim()
    // A suggested prompt goes past the message being written, with nothing of it.
    const isDraft = prompt === input
    const outgoing = isDraft ? trimmedMessage(draft) : { text, mentions: [] }
    const outgoingAttachments = isDraft ? attachments : []
    if ((!text && outgoingAttachments.length === 0) || sending) return
    const displayText = text || `Attached: ${outgoingAttachments.map((attachment) => attachment.name).join(', ')}`
    const requestGeneration = ++requestGenerationRef.current
    setSending(true)
    setSteering(false)
    setInterrupting(false)
    setError(undefined)
    setWorkflowNotice((current) => current === ONLY_THE_PROMPT ? undefined : current)
    if (isDraft) {
      setInput((current) => current === prompt ? '' : current)
      setAttachments([])
    }
    setMessages((current) => [...current, { role: 'user', text: displayText, ...(outgoing.mentions.length ? { attachments: outgoing.mentions.map(({ name, kind }) => ({ name, kind })) } : {}) }])
    let activeSessionId = forceNewThread || newThreadOnSend ? undefined : sessionId
    const sends = activeSessionId ? countSend(activeSessionId) : 0
    const pending = { generation: requestGeneration, sessionId, starting: !activeSessionId }
    pendingSendRef.current = pending
    try {
      // Read first, so that no chat starts for a message that cannot go.
      const named = outgoing.mentions.some(({ stash }) => stash) ? await namedContent(outgoing.mentions) : outgoing.mentions
      // Whoever left the chat meanwhile wants no turn there.
      if (requestGeneration !== requestGenerationRef.current) {
        if (activeSessionId) keepRefused(activeSessionId, sends, outgoing, outgoingAttachments, LEFT_BEFORE_SENT)
        return
      }
      if (!activeSessionId) {
        const started = await agentHost.start(model || undefined, undefined, undefined, agentChoices.picks)
        if (requestGeneration !== requestGenerationRef.current) {
          abandon(started.session_id)
          return
        }
        activeSessionId = started.session_id
        setSessionId(activeSessionId)
        // The chat before is left, also for a read of it that is still on its way.
        sessionIdRef.current = activeSessionId
        // What a subagent of the chat before asks stays with that chat.
        setListed([])
        setInputs([])
        setUnread(undefined)
        // The name given to a chat that had not started; one still being typed is saved when it is done.
        const firstWords = displayText.slice(0, 54)
        const name = sessionId ? 'Phoenix' : titleBeforeEditRef.current ?? titleRef.current
        if (sessionId) {
          setTitle('Phoenix')
          setEditingTitle(false)
        }
        // Another agent can be picked while this one starts.
        setNewThreadOnSend(modelRef.current !== model)
        setThreadHistory((current) => current.some((thread) => thread.session_id === started.session_id) ? current : [{ session_id: started.session_id, title: name === 'Phoenix' ? firstWords : name, preview: displayText, model: model || null, message_count: 1, turn_status: 'in_progress' }, ...current])
        // Ahead of the message, so that a name the agent makes up from it does not come first.
        if (name !== 'Phoenix') await agentHost.rename(activeSessionId, name).catch((reason: unknown) => {
          setThreadHistory((current) => current.map((thread) => thread.session_id === started.session_id && thread.title === name ? { ...thread, title: firstWords } : thread))
          if (requestGeneration !== requestGenerationRef.current) return
          setTitle((current) => current === name ? 'Phoenix' : current)
          setError(reason instanceof Error ? reason.message : 'Phoenix could not rename that thread')
        })
      }
      Object.assign(pending, { sessionId: activeSessionId, starting: false })
      // The panel reports connection loss separately. Only restore the draft once the host can check the turn.
      const updated = await agentHost.send(activeSessionId, text, [...outgoingAttachments, ...named], true)
      if (requestGeneration !== requestGenerationRef.current) return
      showSession(updated)
    } catch (reason) {
      if (requestGeneration !== requestGenerationRef.current) return
      if (reason instanceof PhoenixTurnFailed) {
        // The message is in the chat, from where it can be edited or tried again.
        showSession(reason.session)
      } else {
        giveBack(outgoing)
        setAttachments((current) => [...outgoingAttachments, ...current].slice(0, 4))
        setMessages((current) => current.filter((message, index) => index !== current.length - 1 || message.role !== 'user' || message.text !== displayText))
      }
      setError(reason instanceof Error ? reason.message : 'Phoenix could not complete the turn')
    } finally {
      if (pendingSendRef.current === pending) pendingSendRef.current = undefined
      // A closed panel watched the chat only for this turn.
      if (!openRef.current && pending.sessionId) void agentHost.release(pending.sessionId)
      if (requestGeneration === requestGenerationRef.current) {
        setSending(false)
        const closing = closeAfterTurnRef.current
        if (closing) {
          closeAfterTurnRef.current = undefined
          await agentHost.close(closing).catch(() => undefined)
          setSessionId(undefined)
        }
      }
    }
  }

  const dropMention = (mention: PhoenixMention) => {
    write(messageWithout(draft, mention))
    composerRef.current?.querySelector('textarea')?.focus()
  }

  const submit = (event: FormEvent) => {
    event.preventDefault()
    // Guidance goes to the turn that runs; a message for a new chat waits for its end.
    if (sending && phoenixSupports(status, 'steer') && !newThreadOnSend) void steerTurn()
    else void sendTurn(input)
  }

  const steerTurn = async () => {
    const outgoing = trimmedMessage(draft)
    const { text } = outgoing
    const outgoingAttachments = attachments
    if (!sessionId || (!text && outgoingAttachments.length === 0) || steering) return
    const displayText = text || `Attached: ${outgoingAttachments.map((attachment) => attachment.name).join(', ')}`
    const requestGeneration = requestGenerationRef.current
    const isCurrent = () => requestGeneration === requestGenerationRef.current
    const sends = countSend(sessionId)
    setSteering(true)
    setError(undefined)
    setInput('')
    setAttachments([])
    setMessages((current) => [...current, { role: 'user', text: displayText, ...(outgoing.mentions.length ? { attachments: outgoing.mentions.map(({ name, kind }) => ({ name, kind })) } : {}) }])
    try {
      const named = outgoing.mentions.some(({ stash }) => stash) ? await namedContent(outgoing.mentions) : outgoing.mentions
      if (!isCurrent()) throw new Error(LEFT_BEFORE_SENT)
      const updated = await agentHost.steer(sessionId, text, [...outgoingAttachments, ...named])
      if (!isCurrent()) return
      const refreshed = await agentHost.read(sessionId).catch(() => undefined)
      if (!isCurrent()) return
      if (refreshed) showSession(refreshed)
      setWorkflowNotice(updated.status === 'steered' ? 'Guidance added to the active turn' : undefined)
    } catch (reason) {
      const why = reason instanceof Error ? reason.message : 'Phoenix could not steer the active turn'
      if (!isCurrent()) {
        keepRefused(sessionId, sends, outgoing, outgoingAttachments, why)
        return
      }
      giveBack(outgoing)
      setAttachments((current) => [...outgoingAttachments, ...current].slice(0, 4))
      setMessages((current) => current.filter((message, index) => index !== current.length - 1 || message.role !== 'user' || message.text !== displayText))
      setError(why)
    } finally {
      letGo(sessionId)
      if (isCurrent()) setSteering(false)
    }
  }

  const addAttachments = async (files: FileList | null) => {
    if (!files?.length) return
    const requestGeneration = requestGenerationRef.current
    const epoch = getBrowserSessionEpoch()
    const isCurrent = () => requestGeneration === requestGenerationRef.current && epoch === getBrowserSessionEpoch()
    const selected = Array.from(files).slice(0, Math.max(0, 4 - attachments.length))
    if (selected.length < files.length) setError('A message takes at most four attachments. The others were left out.')
    const accepted = selected.map((file) => ({ file, type: attachmentType(file) })).filter((entry): entry is { file: File; type: PhoenixAttachment['type'] } => Boolean(entry.type))
    if (accepted.length !== selected.length) setError('Phoenix accepts PNG/JPEG/WebP images, supported audio, and UTF-8 text/code files up to 512 KiB. Binary files are not supported.')
    try {
      const encoded = await Promise.all(accepted.map(({ file, type }) => encodedAttachment(file, type)))
      if (!isCurrent()) return
      setAttachments((current) => [...current, ...encoded].slice(0, 4))
    } catch {
      if (isCurrent()) setError('Phoenix could not read the selected attachments. Try selecting the files again.')
    }
  }

  const closePanel = async () => {
    setOpen(false)
  }

  const closeThread = async (id: string) => {
    if (sending && id === sessionId) return
    const requestGeneration = requestGenerationRef.current
    const epoch = getBrowserSessionEpoch()
    const isCurrent = () => requestGeneration === requestGenerationRef.current && epoch === getBrowserSessionEpoch() && identity === getBrowserSessionContextIdentity()
    setError(undefined)
    try {
      await agentHost.close(id)
      if (!isCurrent()) return
      setThreadHistory((current) => current.filter((thread) => thread.session_id !== id))
      if (id === sessionId) startNewThread()
    } catch (reason) {
      if (isCurrent()) setError(reason instanceof Error ? reason.message : 'Phoenix could not close that thread')
    }
  }

  const interruptTurn = async () => {
    // While a new chat starts, a turn in the chat it leaves is not the one to stop.
    if (!sessionId || !sending || interrupting || pendingSend(sessionId)?.starting) return
    const requestGeneration = requestGenerationRef.current
    const isCurrent = () => requestGeneration === requestGenerationRef.current
    setInterrupting(true)
    setError(undefined)
    try {
      const updated = await agentHost.interrupt(sessionId)
      if (!isCurrent()) return
      setWorkflowNotice(updated.status === 'interrupting' ? 'Stopping the active turn' : undefined)
    } catch (reason) {
      if (!isCurrent()) return
      setError(reason instanceof Error ? reason.message : 'Phoenix could not stop the turn')
    } finally {
      letGo(sessionId)
      if (isCurrent()) setInterrupting(false)
    }
  }

  // The agent host never approves on its own; the operator answers here.
  const answerApproval = async (approval: PhoenixPendingApproval, option: PhoenixApprovalOption) => {
    if (!sessionId) return
    const requestGeneration = requestGenerationRef.current
    setError(undefined)
    const id = askId(sessionId, approval)
    setAnswering((current) => [...current, id])
    try {
      await agentHost.confirm(sessionId, approval, option)
      setListed((current) => current.filter((entry) => askId(sessionId, entry) !== id))
    } catch (reason) {
      if (requestGeneration === requestGenerationRef.current) setError(reason instanceof Error ? reason.message : 'Phoenix could not answer that approval')
    } finally {
      letGo(sessionId)
      setAnswering((current) => current.filter((entry) => entry !== id))
    }
  }

  // Why an answer was not taken, said at its question.
  const [unanswered, setUnanswered] = useState<{ id: string; reason: string }>()
  const answerInput = async (request: PhoenixPendingInput, response: 'accept' | 'decline', answers?: PhoenixAnswers) => {
    if (!sessionId) return
    setError(undefined)
    setUnanswered(undefined)
    const requestGeneration = requestGenerationRef.current
    try {
      // The question stays, with what was typed, until the agent host has the answer.
      await agentHost.answerInput(sessionId, request.requestId, response, answers, request.asker)
      // The turn goes on with the answer.
      if (requestGeneration === requestGenerationRef.current) setSending(true)
    } catch (reason) {
      if (requestGeneration === requestGenerationRef.current) setUnanswered({ id: askId(sessionId, request), reason: reason instanceof Error ? reason.message : 'Phoenix could not answer that question' })
    } finally {
      letGo(sessionId)
    }
  }

  const leaveThread = useCallback(() => {
    requestGenerationRef.current += 1
    setSending(false)
    setInterrupting(false)
    setSteering(false)
    setWorkflowNotice(undefined)
    setError(undefined)
    setSessionId(undefined)
    sessionIdRef.current = undefined
    setTitle('Phoenix')
    setEditingTitle(false)
    setNewThreadOnSend(false)
    setMessages([])
    setEvents([])
    setListed([])
    setInputs([])
    setUnread(undefined)
    setThreadMenuOpen(false)
  }, [])

  const startNewThread = useCallback(() => {
    leaveThread()
    setAttachments([])
    setInput('')
  }, [leaveThread])

  const retryFrom = useCallback((index: number) => {
    if (sending || steering) return
    const userIndex = messages.slice(0, index + 1).findLastIndex((message) => message.role === 'user')
    if (userIndex < 0) return
    const text = messages[userIndex].text
    startNewThread()
    setAttachments([])
    setInput(text)
    setWorkflowNotice(ONLY_THE_PROMPT)
  }, [messages, sending, steering, startNewThread])

  const editFrom = useCallback((index: number, text: string) => {
    // What the agent did in the turns that go away goes with them.
    const cut = new Set(messages.slice(index).map((message) => message.turn_id).filter(Boolean))
    setInput(text)
    setMessages(messages.slice(0, index))
    setEvents(events.filter((event) => !cut.has((event.params as { turnId?: string } | undefined)?.turnId)))
    setNewThreadOnSend(true)
    setWorkflowNotice(ONLY_THE_PROMPT)
  }, [messages, events])

  const copyMessage = useCallback(async (text: string, index: number) => {
    const refusal = 'Your browser did not let Phoenix copy this message. Select its text to copy it yourself.'
    try {
      // Browsers have no clipboard on a page that came over plain HTTP.
      await navigator.clipboard.writeText(text)
    } catch {
      setError(refusal)
      return
    }
    setError((current) => current === refusal ? undefined : current)
    setCopiedIndex(index)
    window.setTimeout(() => setCopiedIndex((current) => current === index ? undefined : current), 1_500)
  }, [])

  const switchThread = async (id: string) => {
    const requestGeneration = ++requestGenerationRef.current
    setOpening(requestGeneration)
    setSending(false)
    setInterrupting(false)
    setSteering(false)
    setWorkflowNotice(undefined)
    setError(undefined)
    try {
      const thread = await agentHost.read(id)
      if (requestGeneration !== requestGenerationRef.current) {
        abandon(id)
        return
      }
      setSessionId(id)
      setNewThreadOnSend(false)
      if (thread.provider) setModel(thread.provider)
      setAttachments([])
      setMarked((current) => ({ ...current, mentions: [] }))
      setTitle(threadHistory.find((item) => item.session_id === id)?.title || 'Phoenix')
      // A title half typed for the chat that is left is not one for this chat.
      setEditingTitle(false)
      showSession(thread)
      if (thread.running) setSending(true)
      setThreadMenuOpen(false)
    } catch (reason) {
      if (requestGeneration !== requestGenerationRef.current) return
      setError(reason instanceof Error ? reason.message : 'Phoenix could not open that thread')
    } finally {
      setOpening((current) => current === requestGeneration ? undefined : current)
    }
  }

  const editTitle = () => {
    titleBeforeEditRef.current = title
    setEditingTitle(true)
  }

  /** The chat that the notice says has moved, to go on with on its machine. */
  const [movedChat, setMovedChat] = useState<{ notice: string; machine: string; sessionId: string; title: string }>()
  const allMoves = usePhoenixMoves(agentHost, open && session.status === 'authenticated' && status?.available === true, String(identity ?? ''), ({ session: moved, from = '', to = '' }) => {
    // One between two other machines changes nothing that shows here.
    if (from !== machine && to !== machine) return
    const name = threadHistory.find((thread) => thread.session_id === moved)?.title
    // A chat that is set up to move meanwhile keeps its menu.
    if (!sessionIdRef.current || moved === sessionIdRef.current) setMoveOpen(false)
    if (from === machine) {
      setThreadHistory((current) => current.filter((thread) => thread.session_id !== moved))
      // What is typed stays.
      if (moved === sessionIdRef.current) leaveThread()
    } else {
      void agentHost.list().then((result) => { if (identity === getBrowserSessionContextIdentity()) setThreadHistory(result.sessions ?? []) }, () => undefined)
    }
    const notice = `${name ? `“${name}”` : 'The chat'} now runs ${to === machine ? 'here' : `on ${to || 'this machine'}`}.`
    setWorkflowNotice(notice)
    setMovedChat(to === machine ? undefined : { notice, machine: to, sessionId: moved, title: name ?? 'Phoenix' })
  })
  // The threads known here can be from before a move broke off, so they are read again.
  const unfinished = allMoves.open.filter((move) => move.state === 'unfinished').map((move) => move.id).join(' ')
  const [readSince, setReadSince] = useState('')
  useEffect(() => {
    if (!unfinished) return
    let isCurrent = true
    void agentHost.list().then((result) => {
      if (!isCurrent) return
      setThreadHistory(result.sessions ?? [])
      setReadSince(unfinished)
    }, () => undefined)
    return () => { isCurrent = false }
  }, [agentHost, unfinished])
  // One that is here again needs no finishing.
  const isBack = (move: { id: string; session: string; from?: string }) => (!machine || move.from === machine) && readSince.split(' ').includes(move.id) && threadHistory.some((thread) => thread.session_id === move.session)
  const moves = { ...allMoves, open: allMoves.open.filter((move) => move.state === 'moving' || !isBack(move)) }

  const commitTitle = async () => {
    const requestGeneration = requestGenerationRef.current
    const activeSessionId = sessionId
    const isCurrent = () => requestGeneration === requestGenerationRef.current
    const nextTitle = title.trim() || 'Phoenix'
    const before = titleBeforeEditRef.current
    const priorTitle = threadHistory.find((thread) => thread.session_id === sessionId)?.title || 'Phoenix'
    setTitle(nextTitle)
    setEditingTitle(false)
    if (!activeSessionId || nextTitle === before) return
    try {
      const renamed = await agentHost.rename(activeSessionId, nextTitle)
      if (!isCurrent()) return
      setThreadHistory((current) => current.map((thread) => thread.session_id === activeSessionId ? renamed : thread))
    } catch (reason) {
      if (!isCurrent()) return
      setTitle(priorTitle)
      setError(reason instanceof Error ? reason.message : 'Phoenix could not rename that thread')
    } finally {
      letGo(activeSessionId)
    }
  }

  /** Shows the chats of another machine, with one of them open if it is named. */
  const showMachine = (name: string, chat?: { sessionId: string; title: string }) => {
    const pending = pendingSendRef.current
    // Leaving ends the connection to a linked machine, and what has not gone over it yet would be lost.
    if ((pending && (pending.starting || !agentHost.online())) || (machine && steering)) return setWorkflowNotice('Your message is still on its way. Choose another machine once the agent has it.')
    onMachine(name, chat)
  }

  const typeMessage = (field: HTMLTextAreaElement) => {
    const inside = intoFolder(draft, field.value, field.selectionStart)
    if (inside) {
      flushSync(() => setInput(inside.text))
      field.setSelectionRange(inside.cursor, inside.cursor)
    } else setInput(field.value)
    completions.edited(field)
  }

  const available = session.status === 'authenticated' && status?.available === true
  const names = sessionId && !newThreadOnSend && agentHost.completionTriggers().includes('@')
  const canInterrupt = status?.capabilities?.turn_lifecycle?.includes('interrupt') === true
  const canSteer = phoenixSupports(status, 'steer')
  const connecting = session.status === 'authenticated' && status === undefined && error === undefined && away === undefined
  const suggestions = ['Say how everything is doing', 'What changed in the last hour?', 'Which servers are offline?']
  const access = accessMode(agentChoices)
  const selectedModel = models.find((entry) => entry.model === model)
  // The meter shows only once the session reports token usage.
  const usedTokens = phoenixTotalTokens(events)
  const contextWindow = phoenixContextWindow(events) ?? selectedModel?.contextWindow
  const contextUsage = usedTokens !== undefined && contextWindow ? Math.min(100, Math.max(0, Math.round(usedTokens / contextWindow * 100))) : undefined
  const contextLabel = contextUsage === undefined ? undefined : `Context usage ${contextUsage}% (${usedTokens?.toLocaleString()} / ${contextWindow?.toLocaleString()} tokens)`
  const noThreads = !available ? 'Threads show once Phoenix is available' : threadsRead ? 'No previous Phoenix threads' : 'Loading threads…'
  const wayOut = !error && status?.needsAccount ? { href: '/settings/accounts/', label: 'Open Agent accounts' } : { href: '/agents', label: 'View agents' }
  if (!open) return null
  return <aside ref={panelRef} tabIndex={-1} data-phoenix-panel aria-label="Phoenix session" className="orbit-glass phoenix-panel outline-none" onKeyDown={(event) => { if (event.key === 'Escape' && !event.defaultPrevented && !isComposing(event)) { event.preventDefault(); if (threadMenuOpen || settingsOpen || moveOpen || modelMenuOpen) { setThreadMenuOpen(false); setSettingsOpen(false); setMoveOpen(false); setModelMenuOpen(false) } else void closePanel() } }}>
    <header className="phoenix-head">
      <span className="orbit-icon-box phoenix-icon-box"><MessageSquareText aria-hidden/><span aria-label={available && !down ? 'Phoenix available' : 'Phoenix can’t be reached'} data-available={available && !down} className="phoenix-status-dot"/></span>
      <div className="min-w-0 flex-1">{editingTitle ? <input autoFocus aria-label="Conversation title" value={title} onChange={(event) => setTitle(event.target.value)} onBlur={() => void commitTitle()} onKeyDown={(event) => { if (isComposing(event)) return; if (event.key === 'Enter') event.currentTarget.blur(); if (event.key === 'Escape') { event.preventDefault(); setTitle(titleBeforeEditRef.current ?? title); setEditingTitle(false) } }} className="phoenix-title-input"/> : <h2 onClick={editTitle} title="Click to rename" className="phoenix-title">{title}</h2>}{machine ? <p data-phoenix-machine className="phoenix-meta truncate">On {machine}</p> : null}</div>
      {contextUsage !== undefined ? <span aria-label={contextLabel} title={contextLabel} className="phoenix-meta phoenix-ctx-meter"><span className="phoenix-ctx"><span style={{ width: `${contextUsage}%` }}/></span>{contextUsage}%</span> : null}
      <div className="phoenix-head-actions">
        <button ref={threadToggleRef} type="button" aria-expanded={threadMenuOpen} aria-label="Switch Phoenix thread" title="Threads" onClick={() => { setThreadMenuOpen(!threadMenuOpen); setSettingsOpen(false); setMoveOpen(false) }} className="orbit-icon-btn"><MessagesSquare size={15}/></button>
        {available && (sessionId || moves.open.length > 0) ? <button ref={moveToggleRef} type="button" aria-expanded={moveOpen} aria-label={moves.open.some((move) => move.state === 'unfinished') ? 'Move chat, a move is not finished' : 'Move chat to another machine'} title="Move to another machine" data-unfinished={moves.open.some((move) => move.state === 'unfinished') || undefined} onClick={() => { setMoveOpen(!moveOpen); setThreadMenuOpen(false); setSettingsOpen(false) }} className="orbit-icon-btn"><ArrowRightLeft size={15}/></button> : null}
        <button ref={settingsToggleRef} type="button" aria-expanded={settingsOpen} aria-label="Phoenix settings" title="Phoenix settings" onClick={() => { setSettingsOpen(!settingsOpen); setThreadMenuOpen(false); setMoveOpen(false) }} className="orbit-icon-btn"><Settings size={15}/></button>
        <Button data-visible-label variant="ghost" size="icon" className="size-11 min-w-11 sm:size-8 sm:min-w-8" aria-label="Close Phoenix panel" title="Close — ⌘J" onClick={() => void closePanel()}><X size={17}/></Button>
      </div>
    </header>
    {threadMenuOpen && <section ref={headerMenuRef} aria-label="Phoenix threads" className="phoenix-menu max-h-[calc(100%-80px)] overflow-y-auto"><div className="flex items-center justify-between px-2 py-1.5"><h3 className="text-[10px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">Threads</h3><button type="button" onClick={startNewThread} className="inline-flex items-center gap-1 rounded-md px-2 py-1 text-[10.5px] font-bold text-aurora-accent-strong hover:bg-aurora-hover-bg"><span aria-hidden>+</span>New</button></div>{session.status === 'authenticated' ? <PhoenixMachinePicker machine={machine} onMachine={(name) => showMachine(name)}/> : null}{threadsRead?.error ? <p role="alert" className="px-2 py-2 text-xs text-aurora-status-error">{threadsRead.error}</p> : null}{available && threadHistory.length > 0 ? <PhoenixThreadSearch key={JSON.stringify([identity, machine, hostFolder])} host={agentHost} workspace={hostFolder} threads={threadHistory} empty={noThreads} renderThread={(thread, detail) => <div key={thread.session_id} className="group/thread flex items-center rounded-lg hover:bg-aurora-hover-bg"><button type="button" aria-current={thread.session_id === sessionId ? 'true' : undefined} onClick={() => void switchThread(thread.session_id)} className="flex min-w-0 flex-1 items-center gap-2 rounded-lg px-2.5 py-2 text-left aria-[current=true]:bg-aurora-accent-pink/10"><span className="grid size-7 shrink-0 place-items-center rounded-lg border border-aurora-accent-pink/30 text-aurora-accent-pink"><PhoenixMark/></span><span className="min-w-0 flex-1"><span className="block truncate text-xs font-semibold">{thread.title}</span>{detail ? <span className="block truncate text-xs text-aurora-text-muted" title={detail}>{detail}</span> : <ThreadDetails thread={summaries.get(thread.session_id)}/>}</span></button><button type="button" aria-label={`Close ${thread.title}`} title="Close thread" disabled={sending && thread.session_id === sessionId} onClick={() => void closeThread(thread.session_id)} className="mr-1 grid size-7 place-items-center rounded-lg text-aurora-text-muted opacity-0 hover:bg-aurora-hover-bg hover:text-aurora-status-error group-hover/thread:opacity-100 focus-visible:opacity-100 disabled:opacity-30"><X size={13}/></button></div>}/> : threadsRead?.error ? null : <p className="px-2 py-2 text-xs text-aurora-text-muted">{noThreads}</p>}</section>}
    {moveOpen && available && (sessionId || moves.open.length > 0) ? <PhoenixMoveMenu key={sessionId ?? ''} menuRef={headerMenuRef} session={sessionId} title={threadHistory.find((thread) => thread.session_id === sessionId)?.title || 'This chat'} working={sending || approvals.length > 0 || inputs.length > 0} from={machine} moves={moves}/> : null}
    {settingsOpen && <section ref={headerMenuRef} aria-label="Phoenix settings menu" className="phoenix-menu p-3"><h3 className="mb-2 text-[10px] font-bold uppercase tracking-[.14em] text-aurora-text-muted">Phoenix settings</h3><div className="space-y-2 text-xs"><div className="flex justify-between gap-4"><span className="text-aurora-text-muted">Runs on</span><strong>{machine ? `Agent service on ${machine}` : 'Labby agent service'}</strong></div>{access ? <div className="flex justify-between gap-4"><span className="text-aurora-text-muted">Access</span><strong className="min-w-0 text-right [overflow-wrap:anywhere]">{access}</strong></div> : null}<label className="flex flex-col gap-1"><span className="text-aurora-text-muted">Working folder on {machine || 'this machine'}</span><Input aria-label={`Working folder on ${machine || 'this machine'}`} placeholder="/path/to/project" value={hostFolder} onChange={(event) => { setHostFolder(event.target.value); setAgentHostWorkingFolder(event.target.value, machine) }}/></label></div>{mayOpenPage(session, '/settings/') ? <Link href="/settings/" onClick={() => { setSettingsOpen(false); if (!docks) setOpen(false) }} className="mt-3 inline-flex w-full items-center justify-center gap-1.5 rounded-lg border border-aurora-border-default bg-aurora-control-surface px-3 py-2 text-xs font-bold text-aurora-text-primary hover:border-aurora-accent-primary"><Settings size={13}/>Open Labby settings</Link> : null}</section>}
    {connecting ? <div role="status" className="m-auto flex items-center gap-2 rounded-[11px] border border-aurora-accent-pink/30 bg-aurora-accent-pink/[.06] px-4 py-3 text-[11.5px] font-bold text-aurora-accent-pink"><span className="motion-safe:animate-pulse"><PhoenixMark/></span>Connecting to Phoenix</div> : available ? <>
      <div ref={scrollRef} role="log" aria-live="polite" className="aurora-scrollbar phoenix-chat">
        {unread ? <p role="status" className="phoenix-notice">{unread}</p> : messages.length === 0 && <p className="phoenix-meta">Connected to {machine ? `the agent service on ${machine}` : "this Labby's agent service"}. Ask a question, or start with a suggestion below.</p>}
        <PhoenixConversation messages={messages} events={events} copiedIndex={copiedIndex} onRetry={retryFrom} onCopy={copyMessage} onEdit={editFrom}/>
        {approvals.map((approval) => <PhoenixApprovalCard key={askId(sessionId, approval)} approval={approval} onAnswer={(option) => void answerApproval(approval, option)}/>)}
        {inputs.map((request) => <PhoenixAgentQuestion key={askId(sessionId, request)} request={request} problem={unanswered?.id === askId(sessionId, request) ? unanswered.reason : undefined} onAnswer={(response, answers) => void answerInput(request, response, answers)}/>)}
        {down && error !== AGENT_HOST_LOST ? <p role="status" className="phoenix-notice">The connection to {machine || 'the agent service'} is down, so this chat may be out of date.</p> : null}
        {workflowNotice && <p role="status" className="phoenix-notice">{workflowNotice}</p>}
        {movedChat && movedChat.notice === workflowNotice ? <Button data-visible-label size="sm" variant="outline" className="self-start" onClick={() => showMachine(movedChat.machine, { sessionId: movedChat.sessionId, title: movedChat.title })}>{`Open it on ${movedChat.machine || 'this machine'}`}</Button> : null}
        {sending && <div role="status" className="flex shrink-0 items-center gap-[9px] text-aurora-accent-pink"><span className="motion-safe:animate-pulse"><PhoenixMark/></span><span className="min-w-0 truncate text-[11.5px] font-bold">Working{activity ? <span className="font-medium text-aurora-text-muted"> · {visible(activity)}</span> : null}</span><span className="flex gap-[3px]">{[0, 1, 2].map((dot) => <span key={dot} className="size-1 rounded-full bg-aurora-accent-pink motion-safe:animate-[phoenixDot_1.1s_ease-in-out_infinite]" style={{ animationDelay: `${dot * .18}s` }}/>)}</span></div>}
      </div>
      {missed >= 0 && <Button data-visible-label size="sm" variant="outline" className="mx-3.5 mb-2 shrink-0 self-center" onClick={showMissed}><ArrowDownUp aria-hidden size={13}/>{cards[missed].label}</Button>}
      <div aria-label="Suggested prompts" className="phoenix-suggest">{suggestions.map((suggestion) => <button key={suggestion} type="button" disabled={sending} onClick={() => void sendTurn(suggestion)} className="phoenix-chip">{suggestion}</button>)}</div>
      {sessionId ? <PhoenixChanges key={sessionId} host={agentHost} sessionId={sessionId}/> : null}
      <form ref={composerRef} onSubmit={submit} className="phoenix-composer">
        {error && <p role="alert" className="text-xs text-aurora-status-error">{error}</p>}
        {agentChoices.live && agentChoices.error && !modelMenuOpen && <p role="alert" className="text-xs text-aurora-status-error">{agentChoices.error}</p>}
        <PhoenixCompletionMenu completions={completions}/>
        {attachments.length + draft.mentions.length > 0 && <div aria-label="Phoenix attachments" className="flex gap-1 overflow-x-auto">{draft.mentions.map((mention) => <button type="button" title={`Remove ${visible(mention.name)}`} aria-label={`Remove ${visible(mention.name)} from this message`} key={`@${mention.start}`} onClick={() => dropMention(mention)} className="phoenix-mention"><CompletionIcon kind={mention.kind} size={12}/><span>{visible(mention.name)}</span><X aria-hidden size={11}/></button>)}{attachments.map((attachment, index) => <button type="button" title="Remove attachment" key={`${attachment.name}-${index}`} onClick={() => setAttachments((current) => current.filter((_, itemIndex) => itemIndex !== index))} className="max-w-[150px] truncate rounded-md border border-aurora-accent-pink/30 bg-aurora-accent-pink/[.07] px-2 py-1 text-[9.5px] text-aurora-text-primary">{visible(attachment.name)} ×</button>)}</div>}
        <Textarea aria-label="Message Phoenix" value={input} onChange={(event) => typeMessage(event.target)} onSelect={(event) => completions.moved(event.currentTarget)} onPaste={(event) => { if (event.clipboardData.files.length) { event.preventDefault(); void addAttachments(event.clipboardData.files) } }} aria-controls={completions.items.length ? completions.menuId : undefined} aria-activedescendant={completions.chosen && completions.optionId(completions.items.indexOf(completions.chosen))} onKeyDown={(event) => { if (isComposing(event)) return; if (completions.onKey(event)) event.preventDefault(); else if (event.key === 'Enter' && !event.shiftKey) { event.preventDefault(); event.currentTarget.form?.requestSubmit() } }} placeholder={sending ? 'Message Phoenix while it works…' : names ? 'Ask a follow-up, / for commands, @ for files and chats' : 'Ask a follow-up, / for commands'}/>
        <div className="phoenix-composer-bar">
          <label title="Attach image or file" className="orbit-icon-btn"><Paperclip size={14}/><input aria-label="Attach image or file" type="file" accept="image/png,image/jpeg,image/webp,audio/mpeg,audio/wav,audio/mp4,audio/webm,text/*,application/json,application/javascript,application/xml,application/yaml,.md,.jsonl,.toml,.yaml,.yml,.ts,.tsx,.js,.jsx,.rs,.py,.go,.java,.kt,.sh,.sql,.graphql" multiple className="sr-only" onChange={(event) => { void addAttachments(event.target.files); event.currentTarget.value = '' }}/></label>
          <span className="phoenix-meta">{newThreadOnSend ? 'New chat on send' : machine || 'Agent service'}</span>
          {models.length > 0 && <PhoenixAgentPicker agents={models} agent={model} choices={agentChoices} leavesChat={newThreadOnSend} composer={composerRef} open={modelMenuOpen} onOpenChange={setModelMenuOpen} onAgent={(agent) => { setModel(agent); setNewThreadOnSend(sessionId ? agentHost.agentOf(sessionId) !== agent : false) }}/>}
          {sending && canSteer && !newThreadOnSend && <button type="submit" data-variant="steer" aria-label="Steer Phoenix" disabled={(!input.trim() && attachments.length === 0) || steering} className="phoenix-send"><Send size={14}/></button>}
          {sending && canInterrupt ? <button type="button" className="phoenix-send" disabled={!sessionId || interrupting} aria-label={interrupting ? 'Stopping Phoenix' : 'Stop Phoenix'} onClick={() => void interruptTurn()}><Square size={12} fill="currentColor"/></button> : <button type="submit" className="phoenix-send" disabled={sending || (!input.trim() && attachments.length === 0)} aria-label="Send message"><ArrowUp size={16}/></button>}
        </div>
      </form>
    </> : <>
      {machine && session.status === 'authenticated' ? <PhoenixMachineAway machine={machine} reason={away?.reason ?? error ?? status?.reason ?? 'It did not say why.'} signIn={away?.signIn === true} onTry={() => { panelRef.current?.focus(); setStatus(undefined); setAttempt((count) => count + 1) }} onBack={() => showMachine('')}/>
      : <PhoenixUnavailableNotice reason={error ?? status?.reason ?? "Phoenix runs on the computer that runs this Labby’s agents. Sign in as an admin to use it."} wayOut={wayOut} onClose={() => setOpen(false)} />}
      <div className="phoenix-composer"><p className="phoenix-meta">You can write here once the agent service is connected.</p></div>
    </>}
  </aside>
}

export function ConsoleGlobalTools() {
  return <PhoenixAvailability/>
}
