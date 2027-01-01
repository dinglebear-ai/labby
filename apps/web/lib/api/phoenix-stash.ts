// Files of the stash that a message being typed names with "@". The agent host
// does not know them, so the menu asks the stash itself and puts them after
// what the host offers.
import { downloadFile, listFiles } from '@/lib/stash/client'
import { bytes } from '@/lib/stash/format'
import type { StashFile } from '@/lib/stash/types'
import type { PhoenixCompletion, TypedMessage } from './phoenix-completions.ts'

/** What the menu and the message call a file of the stash. */
export const STASH_KIND = 'stash'

/** Enough to find a file by a little more of its name, and few enough to leave the host's items in view. */
const MOST_OFFERED = 8

/** As much of one file as goes into a message, which the agent host takes up to 4 MiB of, encoded. */
const MOST_SENT = 2.75 * 1024 * 1024

/** The name that is typed after "@" at the cursor, and the part of the message it takes, read as the agent host reads it. */
export function stashWord({ text, offset }: TypedMessage): { name: string; start: number; end: number } | undefined {
  const before = text.slice(0, offset)
  const bare = /(?:^|\s)@([^\s"]*)$/.exec(before)
  if (bare) return { name: bare[1], start: offset - bare[1].length - 1, end: offset }
  const quoted = /(?:^|\s)@"([^"\n]{0,256})$/.exec(before)
  return quoted ? { name: quoted[1], start: offset - quoted[1].length - 2, end: text[offset] === '"' ? offset + 1 : offset } : undefined
}

/** The files of the stash whose names have the word at the cursor. */
export async function stashCompletions(typed: TypedMessage, signal: AbortSignal): Promise<PhoenixCompletion[]> {
  const word = stashWord(typed)
  if (!word) return []
  const { files } = await listFiles(undefined, signal, word.name.trim() || undefined)
  return files.slice(0, MOST_OFFERED).map((file) => ({
    label: file.display_name,
    detail: [file.folder || 'Unfiled', bytes(file.size_bytes)].join(' · '),
    kind: STASH_KIND,
    insert: /[\s"]/.test(file.display_name) ? `@"${file.display_name}"` : `@${file.display_name}`,
    start: word.start,
    end: word.end,
    // Any agent that has Labby can open the link.
    attachment: { type: 'resource', uri: file.uri, label: file.display_name, displayKind: STASH_KIND, contentType: stashFileType(file) } as unknown as PhoenixCompletion['attachment'],
    stash: file,
  }))
}

const TYPES_BY_NAME: Record<string, string> = { png: 'image/png', jpg: 'image/jpeg', jpeg: 'image/jpeg', webp: 'image/webp', gif: 'image/gif', mp3: 'audio/mpeg', wav: 'audio/wav', m4a: 'audio/mp4', pdf: 'application/pdf' }

/** What a file is. One that came without a type of its own is told by its name. */
export function stashFileType({ content_type: type, display_name: name }: StashFile): string {
  if (type && type !== 'application/octet-stream') return type
  return TYPES_BY_NAME[name.split('.').at(-1)?.toLowerCase() ?? ''] ?? 'application/octet-stream'
}

/** A file of the stash as if it was picked from this computer, or nothing when it is too large to go into a message. */
export async function readStashFile(file: StashFile): Promise<File | undefined> {
  if (file.size_bytes > MOST_SENT) return undefined
  try {
    const content = await (await downloadFile(file.file_id)).arrayBuffer()
    return new File([content], file.display_name, { type: stashFileType(file) })
  } catch (cause) {
    throw new Error(`Phoenix could not read ${file.display_name} from the stash. Send the message again, or take the file out of it.`, { cause })
  }
}
