'use client'

import { useEffect, useState } from 'react'
import { RefreshCw, RotateCcw } from 'lucide-react'

import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import * as api from '@/lib/stash/client'
import { addedLabel, bytes, errorCopy } from '@/lib/stash/format'
import type { StashFile, StashVersion } from '@/lib/stash/types'

/** What a file held before, each of which can become its content again. It stays open after a restore, with the list as it is then. */
export function StashVersionsDialog({ file, onClose, onRestored }: { file: StashFile; onClose: () => void; onRestored: (file: StashFile, message: string) => Promise<void> }) {
  const { file_id: id } = file
  const [versions, setVersions] = useState<StashVersion[]>()
  const [reading, setReading] = useState(true)
  const [readError, setReadError] = useState<unknown>()
  const [restoreError, setRestoreError] = useState<unknown>()
  const [restoring, setRestoring] = useState<number>()
  const [done, setDone] = useState('')
  const [read, setRead] = useState(0)
  useEffect(() => {
    const controller = new AbortController()
    setReading(true)
    setReadError(undefined)
    api.listVersions(id, controller.signal)
      .then(found => { if (!controller.signal.aborted) setVersions(found) })
      .catch(error => { if (!controller.signal.aborted) { setVersions(undefined); setReadError(error) } })
      .finally(() => { if (!controller.signal.aborted) setReading(false) })
    return () => controller.abort()
  }, [id, read])

  const restore = async (version: StashVersion) => {
    setRestoring(version.version)
    setRestoreError(undefined)
    setDone('')
    try {
      const restored = await api.restoreVersion(id, version.version)
      const message = `${file.display_name} is back to the copy from ${addedLabel(version.created_at)}.`
      setDone(message)
      setRead(count => count + 1)
      await onRestored(restored, message)
    } catch (error) { setRestoreError(error) } finally { setRestoring(undefined) }
  }

  const failure = readError ? errorCopy(readError) : restoreError ? errorCopy(restoreError) : undefined
  return <Dialog open onOpenChange={open => { if (!open) onClose() }}>
    <DialogContent className="border-aurora-border-strong bg-aurora-panel-medium">
      <DialogTitle className="pr-6 leading-normal [overflow-wrap:anywhere]">Older copies of {file.display_name}</DialogTitle>
      <DialogDescription>Restoring one keeps what the file holds now as the newest older copy.</DialogDescription>
      <p role="status" className={done ? 'text-sm text-aurora-success' : 'sr-only'}>{done}</p>
      {failure ? <div role="alert" className="rounded-aurora-1 border border-aurora-error/35 bg-aurora-error/5 p-3">
        <strong className="text-sm text-aurora-error">{failure.title}</strong>
        <p className="mt-1 text-xs text-aurora-text-muted">{failure.detail}</p>
        {readError ? <Button size="sm" variant="outline" className="mt-2 [@media(pointer:coarse)]:min-h-11" onClick={() => setRead(count => count + 1)}><RefreshCw/>Try again</Button> : null}
      </div> : null}
      {versions?.length ? <ul aria-label="Older copies" tabIndex={0} className="aurora-scrollbar min-h-0 divide-y divide-aurora-border-subtle overflow-y-auto overscroll-contain pr-1 focus-visible:outline-2 focus-visible:outline-aurora-accent-primary">
        {versions.map(version => {
          const saved = new Date(version.created_at * 1000)
          const about = [bytes(version.size_bytes), version.content_type !== file.content_type && version.content_type, version.saved_by && `Saved by ${version.saved_by}`].filter(Boolean).join(' · ')
          return <li key={version.version} className="flex items-center justify-between gap-3 py-2">
            <span className="min-w-0">
              <time className="block text-sm text-aurora-text-primary" dateTime={saved.toISOString()} title={addedLabel(version.created_at)}>{saved.toLocaleString()}</time>
              <span className="block text-xs text-aurora-text-muted [overflow-wrap:anywhere]">{about}</span>
            </span>
            <Button size="sm" variant="outline" className="[@media(pointer:coarse)]:min-h-11" aria-label={`Restore the copy from ${saved.toLocaleString()}`} disabled={reading || restoring !== undefined} onClick={() => void restore(version)}><RotateCcw/>{restoring === version.version ? 'Restoring…' : 'Restore'}</Button>
          </li>
        })}
      </ul> : versions ? <p className="text-sm text-aurora-text-muted">This file has no older copies.</p> : reading ? <p role="status" className="text-sm text-aurora-text-muted">Loading older copies…</p> : null}
    </DialogContent>
  </Dialog>
}
