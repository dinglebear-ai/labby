'use client'

import { memo, useMemo } from 'react'
import { Clipboard, Pencil, RefreshCw } from 'lucide-react'
import type { PhoenixEvent, PhoenixMessage } from '@/lib/api/phoenix-client'
import { visible } from './phoenix-approval-card'
import { CompletionIcon } from './phoenix-completions'
import { PhoenixEventTimeline, formatPhoenixDuration, isPhoenixAgentDelta, isPhoenixToolCallEvent, phoenixAgentDelta, phoenixEventTime, phoenixToolCalls } from './phoenix-event-timeline'

type MessageEntry = { kind: 'message'; time: number; order: number; index: number; message: PhoenixMessage }
type EventEntry = { kind: 'event'; time: number; order: number; event: PhoenixEvent }
type Entry = MessageEntry | EventEntry

type Chunk =
  | { kind: 'message'; id: string; index: number; message: PhoenixMessage }
  | { kind: 'assistant-stream'; id: string; text: string; turnKey: string; messageIndex?: number }
  | { kind: 'events'; id: string; events: PhoenixEvent[] }

function eventTurnKey(event: PhoenixEvent): string {
  const params = event.params && typeof event.params === 'object' ? event.params as Record<string, unknown> : {}
  const turn = params.turn && typeof params.turn === 'object' ? params.turn as Record<string, unknown> : {}
  return String(params.turnId ?? params.turn_id ?? turn.id ?? 'active')
}

function buildChunks(messages: PhoenixMessage[], events: PhoenixEvent[]): Chunk[] {
  const timedEvents = events.filter((event) => phoenixEventTime(event) !== undefined)
  const legacyEvents = events.filter((event) => phoenixEventTime(event) === undefined)
  const entries: Entry[] = []
  messages.forEach((message, index) => {
    entries.push({ kind: 'message', time: message.created_at_ms ?? Number.MAX_SAFE_INTEGER - messages.length + index, order: index * 10, index, message })
  })
  timedEvents.forEach((event, index) => entries.push({ kind: 'event', time: phoenixEventTime(event) ?? 0, order: typeof event.sequence === 'number' ? event.sequence : index, event }))
  entries.sort((left, right) => left.time - right.time || left.order - right.order)

  const chunks: Chunk[] = []
  type StreamChunk = Extract<Chunk, { kind: 'assistant-stream' }>
  let pendingStreams: StreamChunk[] = []
  const replacedStreams = new Set<StreamChunk>()
  const flushEvent = (event: PhoenixEvent) => {
    const previous = chunks.at(-1)
    if (previous?.kind === 'events') previous.events.push(event)
    else chunks.push({ kind: 'events', id: 'events-' + String(chunks.length), events: [event] })
  }
  for (const entry of entries) {
    if (entry.kind === 'message') {
      const messageTurn = entry.message.turn_id
      if (messageTurn) pendingStreams = pendingStreams.filter(chunk => chunk.turnKey === messageTurn)
      if (entry.message.role === 'assistant' && typeof entry.message.created_at_ms === 'number') {
        const completeStream = pendingStreams.length > 0
          && pendingStreams.every(chunk => chunk.turnKey === pendingStreams[0].turnKey)
          && pendingStreams.map(chunk => chunk.text).join('') === entry.message.text
        if (completeStream) {
          // Same-turn steering can separate deltas from their final message.
          pendingStreams[pendingStreams.length - 1].messageIndex = entry.index
          pendingStreams = []
          continue
        }
        // Persisted text wins if events are partial or final wording changed.
        // Keep intervening tool activity while replacing incomplete deltas.
        pendingStreams.forEach(chunk => replacedStreams.add(chunk))
      }
      if (entry.message.role !== 'user' || !messageTurn) pendingStreams = []
      chunks.push({ kind: 'message', id: 'message-' + String(entry.index), index: entry.index, message: entry.message })
      continue
    }
    if (isPhoenixAgentDelta(entry.event)) {
      const delta = phoenixAgentDelta(entry.event)
      if (!delta) continue
      const turnKey = eventTurnKey(entry.event)
      const previous = chunks.at(-1)
      if (previous?.kind === 'assistant-stream' && previous.turnKey === turnKey && previous.messageIndex === undefined) previous.text += delta
      else {
        const chunk: StreamChunk = { kind: 'assistant-stream', id: 'stream-' + String(chunks.length), text: delta, turnKey }
        chunks.push(chunk)
        pendingStreams.push(chunk)
      }
      continue
    }
    flushEvent(entry.event)
  }
  if (legacyEvents.length) chunks.push({ kind: 'events', id: 'legacy-events', events: legacyEvents })

  return chunks.filter(chunk => chunk.kind !== 'assistant-stream' || !replacedStreams.has(chunk))
}

function Reactions({ message, index, copiedIndex, onRetry, onCopy, onEdit }: { message: PhoenixMessage; index: number; copiedIndex?: number; onRetry: (index: number) => void; onCopy: (text: string, index: number) => void; onEdit?: (index: number, text: string) => void }) {
  const sentAt = message.time_unknown ? undefined : message.sent_at_ms ?? message.created_at_ms
  return <div data-phoenix-reactions className="flex min-h-8 items-center gap-1 opacity-0 transition-opacity duration-150 group-hover:opacity-100 group-focus-within:opacity-100">
    {sentAt ? <time dateTime={new Date(sentAt).toISOString()} className="mr-1 text-[10.5px] tabular-nums text-aurora-text-muted">{new Date(sentAt).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}</time> : null}
    {onEdit && <button type="button" onClick={() => onEdit(index, message.text)} aria-label="Edit message" title="Edit in a new thread" className="grid size-7 place-items-center rounded-lg text-aurora-text-muted transition-colors hover:bg-aurora-hover-bg hover:text-aurora-text-primary"><Pencil size={13}/></button>}
    <button type="button" onClick={() => onRetry(index)} aria-label={message.role === 'assistant' ? 'Copy preceding prompt to new conversation' : 'Copy prompt to new conversation'} title="Copy prompt to a new conversation without earlier context or attachments" className="grid size-7 place-items-center rounded-lg text-aurora-text-muted transition-colors hover:bg-aurora-hover-bg hover:text-aurora-accent-pink"><RefreshCw size={13}/></button>
    <button type="button" onClick={() => onCopy(message.text, index)} aria-label={message.role === 'assistant' ? 'Copy answer' : 'Copy message'} title="Copy" className="grid size-7 place-items-center rounded-lg text-aurora-text-muted transition-colors hover:bg-aurora-hover-bg hover:text-aurora-text-primary">{copiedIndex === index ? <span aria-hidden>✓</span> : <Clipboard size={13}/>}</button>
  </div>
}

function PhoenixToolCalls({ events }: { events: PhoenixEvent[] }) {
  const calls = phoenixToolCalls(events)
  if (calls.length === 0) return null
  return <section aria-label="Phoenix tool calls" data-phoenix-calls className="phoenix-calls">
    <span className="phoenix-eyebrow">{calls.length} {calls.length === 1 ? 'CALL' : 'CALLS'}</span>
    {calls.map((call) => {
      const failed = call.status === 'failed'
      const timing = call.durationMs !== undefined ? formatPhoenixDuration(call.durationMs) : call.status === 'inProgress' ? 'running' : undefined
      return <div key={call.id} data-phoenix-call={call.status ?? 'unknown'} className="phoenix-call" title={call.server ? call.server + ' · ' + call.name : call.name}>
        <span aria-hidden className={failed ? 'orbit-dot orbit-dot-error' : 'orbit-dot orbit-dot-pink'}/>
        <span className="phoenix-call-name">{call.name}{call.args ? ' ' + call.args : ''}</span>
        <span className="phoenix-meta">{[failed ? 'failed' : undefined, call.exitCode ? `exit ${call.exitCode}` : undefined, timing].filter(Boolean).join(' · ')}</span>
      </div>
    })}
  </section>
}

export const PhoenixConversation = memo(function PhoenixConversation({ messages, events, copiedIndex, onRetry, onCopy, onEdit }: { messages: PhoenixMessage[]; events: PhoenixEvent[]; copiedIndex?: number; onRetry: (index: number) => void; onCopy: (text: string, index: number) => void; onEdit: (index: number, text: string) => void }) {
  const chunks = useMemo(() => buildChunks(messages, events), [messages, events])
  return <>
    {chunks.map((chunk) => {
      if (chunk.kind === 'events') return <div key={chunk.id} className="phoenix-msg-bot">
        <PhoenixToolCalls events={chunk.events}/>
        <PhoenixEventTimeline events={chunk.events.filter((event) => !isPhoenixToolCallEvent(event))}/>
      </div>
      if (chunk.kind === 'assistant-stream') {
        const finalMessage = chunk.messageIndex === undefined ? undefined : messages[chunk.messageIndex]
        return <div data-phoenix-message="assistant-stream" key={chunk.id} className="phoenix-msg-bot group">
          <p>{chunk.text}</p>
          {finalMessage && chunk.messageIndex !== undefined ? <Reactions message={finalMessage} index={chunk.messageIndex} copiedIndex={copiedIndex} onRetry={onRetry} onCopy={onCopy}/> : null}
        </div>
      }
      const message = chunk.message
      if (message.role === 'user') return <div data-phoenix-message="user" key={chunk.id} className="group flex shrink-0 flex-col items-end gap-[3px]"><div className="phoenix-msg-user">{message.text}</div>{message.attachments?.length ? <ul aria-label="Sent with this message" className="phoenix-sent-with">{message.attachments.map(({ name, kind }, place) => <li key={place} title={visible(name)}><CompletionIcon kind={kind} size={12}/><span>{visible(name)}</span></li>)}</ul> : null}<Reactions message={message} index={chunk.index} copiedIndex={copiedIndex} onRetry={onRetry} onCopy={onCopy} onEdit={onEdit}/></div>
      return <div data-phoenix-message="assistant" key={chunk.id} className="phoenix-msg-bot group"><p>{message.text}</p><Reactions message={message} index={chunk.index} copiedIndex={copiedIndex} onRetry={onRetry} onCopy={onCopy}/></div>
    })}
  </>
})
