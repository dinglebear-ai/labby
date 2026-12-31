// Files, folders and chats that a message being typed names with "@". Each is an
// attachment that goes with the message for as long as its name stands in it.
import type { MessageAttachment } from '@microsoft/agent-host-protocol'
import type { StashFile } from '../stash/types.ts'
import type { PhoenixCompletion } from './phoenix-completions.ts'

export interface PhoenixMention {
  type: 'mention'
  /** How the message names it, such as `@src/main.rs`. */
  text: string
  /** Where that stands in the message, in UTF-16 units. */
  start: number
  name: string
  /** `document`, `directory` or `chat`, or what else the host calls it. */
  kind: string
  /** What the host offered, which goes back to it unchanged. */
  attachment: MessageAttachment
  /** Set for a file of the stash: its content can go in place of the link. */
  stash?: StashFile
}

/** A message being typed, with what it names. */
export interface MarkedMessage {
  text: string
  mentions: PhoenixMention[]
}

export const NO_MESSAGE: MarkedMessage = { text: '', mentions: [] }

/** Whether a name stands at `start` by itself, and is not a part of a longer one such as `@src/main.rs.bak`. */
function standsAt(text: string, start: number, name: string): boolean {
  return text.startsWith(name, start)
    && /(?:^|\s)$/.test(text.slice(0, start))
    && /^\.*(?:$|[^\p{L}\p{N}_/.@-])/u.test(text.slice(start + name.length))
}

/** The message after its text became `text`. A name that was changed, or went, takes its attachment along. */
export function editedMessage(message: MarkedMessage, text: string): MarkedMessage {
  const { text: before, mentions } = message
  if (before === text) return message
  const shorter = Math.min(before.length, text.length)
  let head = 0
  while (head < shorter && before[head] === text[head]) head++
  let tail = 0
  while (tail < shorter - head && before[before.length - 1 - tail] === text[text.length - 1 - tail]) tail++
  const moved = text.length - before.length
  return {
    text,
    mentions: mentions.flatMap((mention) => {
      const { start, text: name } = mention
      if (start < before.length - tail && start + name.length > head) return []
      const at = start >= before.length - tail ? start + moved : start
      return standsAt(text, at, name) ? [{ ...mention, start: at }] : []
    }),
  }
}

/**
 * `text` with a completion in place of the word that was typed, and where the
 * cursor goes. A space ends the name of a file or a chat, which is no part of
 * the name. A folder gets none, as it can go on with what is in it.
 */
export function completedText(text: string, { start, end, insert, kind, attachment }: PhoenixCompletion): { text: string; cursor: number } {
  const rest = text.slice(end)
  const ends = attachment !== undefined && kind !== 'directory'
  const name = attachment ? insert.trimEnd() : insert
  const space = ends && !rest.startsWith(' ') ? ' ' : ''
  return { text: text.slice(0, start) + name + space + rest, cursor: start + name.length + (ends ? 1 : 0) }
}

/**
 * The message once a “/” was typed, before `offset` of `text`, right after a
 * picked folder in quotes. The folder then goes on inside them.
 */
export function intoFolder({ mentions }: MarkedMessage, text: string, offset: number): { text: string; cursor: number } | undefined {
  const goesOn = mentions.some(({ kind, text: name, start }) => kind === 'directory' && name.endsWith('"') && start + name.length + 1 === offset && text.startsWith(`${name}/`, start))
  return goesOn ? { text: `${text.slice(0, offset - 2)}/"${text.slice(offset)}`, cursor: offset - 1 } : undefined
}

/** The message with a completion in place of the word that was typed. */
export function completedMessage(message: MarkedMessage, completion: PhoenixCompletion): MarkedMessage {
  const { start, insert, label, kind, attachment, stash } = completion
  const edited = editedMessage(message, completedText(message.text, completion).text)
  const name = insert.trimEnd()
  // Naming a thing again attaches it once more only when its first name is gone.
  if (!attachment) return edited
  const others = edited.mentions.filter((mention) => mention.start !== start)
  const known = others.some((mention) => mention.text === name && JSON.stringify(mention.attachment) === JSON.stringify(attachment))
  return { text: edited.text, mentions: known ? others : [...others, { type: 'mention' as const, text: name, start, name: label, kind, attachment, ...(stash ? { stash } : {}) }].sort((left, right) => left.start - right.start) }
}

/** The message without a mention and its name. */
export function messageWithout(message: MarkedMessage, { start, text: name }: PhoenixMention): MarkedMessage {
  const end = start + name.length
  // One space goes with it, so that the words around it do not run together.
  const [from, to] = message.text[end] === ' ' ? [start, end + 1] : message.text[start - 1] === ' ' ? [start - 1, end] : [start, end]
  return editedMessage(message, message.text.slice(0, from) + message.text.slice(to))
}

/** The message without the space around it, as it is sent. */
export function trimmedMessage({ text, mentions }: MarkedMessage): MarkedMessage {
  const lead = text.length - text.trimStart().length
  return { text: text.trim(), mentions: mentions.map((mention) => ({ ...mention, start: mention.start - lead })) }
}

/** A message that was not taken, in front of what was typed since. */
export function messageAhead(first: MarkedMessage, then: MarkedMessage): MarkedMessage {
  if (!first.text || !then.text) return first.text ? first : then
  const ahead = first.text.length + 1
  return { text: `${first.text}\n${then.text}`, mentions: [...first.mentions, ...then.mentions.map((mention) => ({ ...mention, start: mention.start + ahead }))] }
}
