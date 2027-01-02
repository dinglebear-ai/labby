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
  if (!(error instanceof StashError)) return { title: 'Stash is offline', detail: 'Labby did not answer. Check that it is running and try again.' }
  if (error.kind === STASH_WORKSPACE_UNSUPPORTED) return { title: 'There is no Stash here', detail: error.message }
  if (error.kind === 'quota_exceeded' || error.status === 413) return { title: 'Your Stash is full', detail: 'Remove some files, or ask an admin for more room.' }
  if (error.kind === 'busy' || error.status === 429) return { title: 'Stash is busy', detail: 'It is still working on another file. Wait a moment and try again.' }
  if (error.kind === 'conflict' || error.status === 409) return { title: 'That name is already used', detail: 'Rename the other file or pick another name.' }
  return { title: 'That did not work', detail: error.message }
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
