import { STASH_WORKSPACE_UNSUPPORTED, StashError } from './client'

/** A size in the largest unit that leaves at least one of it. */
export function bytes(value: number): string {
  if (value < 1024) return `${value} B`
  const units = ['KB', 'MB', 'GB', 'TB']
  let size = value / 1024
  let unit = 0
  while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit += 1 }
  return `${size >= 10 ? size.toFixed(0) : size.toFixed(1)} ${units[unit]}`
}

/** What a failed File Stash request says to the person, and what they can do. */
export function errorCopy(error: unknown): { title: string; detail: string } {
  if (!(error instanceof StashError)) return { title: 'Stash is offline', detail: 'The service did not respond. Check the Labby connection and retry.' }
  if (error.kind === STASH_WORKSPACE_UNSUPPORTED) return { title: 'Stash is not available in this workspace', detail: error.message }
  if (error.kind === 'quota_exceeded' || error.status === 413) return { title: 'Storage quota reached', detail: 'Remove files or ask an administrator to increase your File Stash quota.' }
  if (error.kind === 'busy' || error.status === 429) return { title: 'Stash is busy', detail: 'Another file operation is in progress. Wait a moment and retry.' }
  if (error.kind === 'conflict' || error.status === 409) return { title: 'That name is already used', detail: 'Rename the existing file or choose a different filename.' }
  return { title: 'File operation failed', detail: error.message }
}

/** How long ago a Unix time in seconds was. */
export function addedLabel(seconds: number) {
  const minutes = Math.round((Date.now() - seconds * 1000) / 60_000)
  if (minutes < 1) return 'just now'
  if (minutes < 60) return `${minutes} min ago`
  if (minutes < 1440) return `${Math.round(minutes / 60)} h ago`
  if (minutes < 10080) return `${Math.round(minutes / 1440)} d ago`
  return new Date(seconds * 1000).toLocaleDateString(undefined, { month: 'short', day: 'numeric' })
}
