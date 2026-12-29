// What Phoenix offers for the word being typed: only what the agent host
// answered, never a list of its own.
import type { CompletionItem, MessageAttachment } from '@microsoft/agent-host-protocol'

export interface PhoenixCompletion {
  label: string
  detail: string
  /** What the item is, such as `command`. */
  kind: string
  insert: string
  /** The part of the message that `insert` replaces, in UTF-16 units. */
  start: number
  end: number
  /** What goes with the message once this is picked: a file, a folder or a chat. */
  attachment?: MessageAttachment
}

/** A message being typed, and where its cursor is. */
export interface TypedMessage {
  text: string
  offset: number
}

/** Longer messages are not completed: each key would send the whole text to the host. */
const LONGEST_COMPLETED = 16_384

/** Whether the cursor is in or after a word that starts with one of `triggers`, which the host may complete. */
export function canComplete({ text, offset }: TypedMessage, triggers: string[] = ['/', '@']): boolean {
  if (text.length > LONGEST_COMPLETED) return false
  const word = /(?:^|\s)(\S+)$/.exec(text.slice(0, offset))?.[1]
  return word !== undefined && triggers.some((trigger) => trigger && word.startsWith(trigger))
}

const word = (value: unknown) => (typeof value === 'string' ? value : '')

/** A host's completions as the menu shows them. An item without a range goes in at the cursor. */
export function phoenixCompletions(items: CompletionItem[], offset: number): PhoenixCompletion[] {
  return items.map((item) => {
    const { attachment } = item
    const type = String(attachment.type)
    const command = attachment._meta?.acpCommand as { description?: unknown; input?: { hint?: unknown } | null } | undefined
    return {
      label: attachment.label || item.insertText.trim(),
      detail: word(command?.description) || word(command?.input?.hint),
      kind: attachment.displayKind ?? (type === 'chat' ? type : ''),
      insert: item.insertText,
      start: item.rangeStart ?? offset,
      end: item.rangeEnd ?? item.rangeStart ?? offset,
      ...(type === 'resource' || type === 'chat' ? { attachment } : {}),
    }
  })
}

/** Whether the word that `item` replaces is that item already, so nothing is left to insert. */
export function isWholeWord(item: PhoenixCompletion, text: string): boolean {
  return item.end > item.start && text.slice(item.start, item.end) === item.insert.trimEnd()
}

/** Whether `item` only adds to the whole word it replaces. A host also lists items that merely contain what was typed. */
export function continuesWord(item: PhoenixCompletion, text: string): boolean {
  return item.insert.toLowerCase().startsWith(text.slice(item.start, item.end).toLowerCase())
}

/**
 * The items of an answer for `asked` that still fit `now`, so the menu stays
 * up between a key and its own answer. They fit while only their word changed
 * and still names them, in the host's order: names that start with it first,
 * and files that only have its letters in that order last.
 */
export function stillFitting(items: PhoenixCompletion[], asked: TypedMessage, now: TypedMessage): PhoenixCompletion[] {
  if (asked.text === now.text && asked.offset === now.offset) return items
  const delta = now.text.length - asked.text.length
  const name = (text: string) => text.toLowerCase().replace(/^[/@]/, '')
  const place = (item: PhoenixCompletion) => {
    const typed = name(now.text.slice(item.start, now.offset))
    const at = name(item.label).indexOf(typed)
    return at < 0 && item.attachment?.type === 'resource' && hasInOrder(name(item.label), typed) ? Infinity : at
  }
  const fitting = items
    .filter((item) => now.offset > item.start && now.offset <= item.end + delta
      && now.text.slice(0, item.start) === asked.text.slice(0, item.start)
      && now.text.slice(item.end + delta) === asked.text.slice(item.end)
      && place(item) >= 0)
    .map((item) => ({ ...item, end: item.end + delta }))
  const rank = (item: PhoenixCompletion) => [0, Infinity].indexOf(place(item))
  return [0, -1, 1].flatMap((wanted) => fitting.filter((item) => rank(item) === wanted))
}

/** Whether `text` has every letter of `letters`, in their order. */
function hasInOrder(text: string, letters: string): boolean {
  let at = 0
  return [...letters].every((letter) => (at = text.indexOf(letter, at) + 1) > 0)
}
