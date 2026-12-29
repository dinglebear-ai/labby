// What Phoenix shows of a changeset: the files of one working directory that
// differ from their last commit. The agent host looks at the folder and keeps the
// list; this only reads it.
import type { ChangesetState } from '@microsoft/agent-host-protocol'

/** The changes in one working directory of a session. */
export interface PhoenixFolderChanges {
  /** Its changeset, by which a change is discarded. */
  uri: string
  label: string
  /** The path of the folder. */
  folder: string
  /** Missing until the agent host has answered. */
  state?: ChangesetState
  /** Why there is no answer. */
  error?: string
}

export interface PhoenixChangedFile {
  id: string
  /** Below its folder, or whole when it is somewhere else. */
  path: string
  kind: 'new' | 'deleted' | 'changed'
  /** How many lines differ. Missing for what is no text. */
  added?: number
  removed?: number
  /** Which state of the file this is. Without it Phoenix cannot say what to discard. */
  nonce?: string
  /** Where its contents before and after are read. */
  before?: string
  after?: string
  size?: number
}

export type PhoenixContent = { kind: 'text'; text: string } | { kind: 'binary' } | { kind: 'large'; size?: number }

/** What Phoenix reads of a file at most. A larger one is not compared in the browser. */
export const MOST_READ = 512 << 10

/** A change that was not discarded. */
export class PhoenixDiscardError extends Error {
  /** The file is not as it was shown any more. */
  readonly changed: boolean
  /** The host did not answer, so nobody knows whether it was discarded after all. */
  readonly unknown: boolean

  constructor(message: string, why?: 'changed' | 'unknown') {
    super(message)
    this.name = 'PhoenixDiscardError'
    this.changed = why === 'changed'
    this.unknown = why === 'unknown'
  }
}

function pathOf(uri: string): string {
  if (!uri.startsWith('file://')) return uri
  const path = uri.slice('file://'.length)
  try {
    return decodeURIComponent(path)
  } catch {
    return path
  }
}

/** Whether the folder is in no git repository, so there is nothing to compare it with. */
export function isOutsideGit({ state, error }: PhoenixFolderChanges): boolean {
  return !error && state?.status === 'error' && state.error?.errorType === 'notARepository'
}

/** The changed files of a folder, by path. */
export function changedFiles({ folder, state }: PhoenixFolderChanges): PhoenixChangedFile[] {
  const top = folder.endsWith('/') ? folder : folder + '/'
  const files = (state?.files ?? []).map(({ id, nonce, edit: { before, after, diff } }): PhoenixChangedFile => {
    const path = pathOf(id)
    const size = after?.content.sizeHint
    return {
      id,
      path: path.startsWith(top) ? path.slice(top.length) : path,
      kind: !before ? 'new' : !after ? 'deleted' : 'changed',
      ...(diff ? { added: diff.added ?? 0, removed: diff.removed ?? 0 } : {}),
      ...(nonce ? { nonce } : {}),
      ...(before ? { before: before.content.uri } : {}),
      ...(after ? { after: after.content.uri } : {}),
      ...(typeof size === 'number' ? { size } : {}),
    }
  })
  return files.sort((left, right) => left.path < right.path ? -1 : left.path > right.path ? 1 : 0)
}

/** All the changes of a chat taken together. */
export function changeTotals(folders: PhoenixFolderChanges[]): { files: number; added: number; removed: number } {
  const total = { files: 0, added: 0, removed: 0 }
  for (const { state } of folders) {
    for (const { edit } of state?.files ?? []) {
      total.files += 1
      total.added += edit.diff?.added ?? 0
      total.removed += edit.diff?.removed ?? 0
    }
  }
  return total
}

/** The answer to a read of at most `MOST_READ` bytes. A host that does not know of parts sends the whole file. */
export function contentOf({ data, encoding, size }: { data: string; encoding: string; size?: number }): PhoenixContent {
  if (encoding !== 'utf-8') return { kind: 'binary' }
  if ((size ?? data.length) > MOST_READ) return { kind: 'large', size: size ?? data.length }
  return { kind: 'text', text: data }
}
