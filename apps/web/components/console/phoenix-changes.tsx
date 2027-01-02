'use client'

import { useCallback, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { ChevronRight, Folder } from 'lucide-react'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { DISCARD, type PhoenixHost } from '@/lib/api/phoenix-agent-host'
import { MOST_READ, PhoenixDiscardError, changeTotals, changedFiles, isOutsideGit, type PhoenixChangedFile, type PhoenixContent, type PhoenixFolderChanges } from '@/lib/api/phoenix-changes'
import { diffLines, foldUnchanged, type DiffLine } from '@/lib/line-diff'
import { visible } from './phoenix-approval-card'

/** Lines drawn at once. More come when they are asked for. */
const ROWS = 800
/** Characters of one line that are drawn. */
const LONGEST_LINE = 2_000

const KINDS = { new: 'New', deleted: 'Deleted', changed: 'Changed' } as const
const count = (many: number, one: string) => `${many.toLocaleString()} ${one}${many === 1 ? '' : 's'}`
const sizeText = (bytes: number) => bytes < 1_048_576 ? `${Math.ceil(bytes / 1_024).toLocaleString()} KB` : `${(bytes / 1_048_576).toFixed(1)} MB`

/** Why the changes of a folder are not known. */
function reasonOf({ state, error }: PhoenixFolderChanges): string | undefined {
  return error ?? (state?.status === 'error' ? state.error?.message ?? 'The agent service gave no reason.' : undefined)
}

const isLooking = (folder: PhoenixFolderChanges) => !reasonOf(folder) && (!folder.state || ['computing', 'recomputing'].includes(folder.state.status))

/** What to say where the agent host is there, and has no changes to follow, as for a chat that was closed. */
const NO_LIST = 'The agent service keeps no file changes of this chat any more.'

/** Whether somebody can see this page. */
function usePageVisible(): boolean {
  return useSyncExternalStore(
    useCallback((listener: () => void) => {
      document.addEventListener('visibilitychange', listener)
      return () => document.removeEventListener('visibilitychange', listener)
    }, []),
    () => !document.hidden,
    () => true,
  )
}

/** The lines that came and went, with their signs. */
export function ChangedLines({ added, removed }: { added: number; removed: number }) {
  return <span className="phoenix-change-lines">
    <span data-line="added"><span aria-hidden>+{added.toLocaleString()}</span><span className="sr-only">{count(added, 'line')} added, </span></span>
    <span data-line="removed"><span aria-hidden>−{removed.toLocaleString()}</span><span className="sr-only">{removed.toLocaleString()} removed</span></span>
  </span>
}

/** A plus and a minus in a square, as in the desktop app. Lucide has no such icon, and its own ones read as pull requests. */
function ChangesIcon() {
  return <svg viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 7v6M9 10h6M9 17h6"/></svg>
}

/** Over the composer: how many files differ in the folders of the open chat. It opens the list of them. */
export function PhoenixChanges({ host, sessionId }: { host: PhoenixHost; sessionId: string }) {
  const subscribe = useCallback((listener: () => void) => host.onChange(listener), [host])
  const folders = useSyncExternalStore(subscribe, () => host.fileChanges(sessionId), () => undefined)
  const online = useSyncExternalStore(subscribe, () => host.online(), () => true)
  const seen = usePageVisible()
  const [open, setOpen] = useState(false)
  // The host looks at the folders again and again for this, so nobody follows what nobody sees.
  useEffect(() => seen ? host.followChanges(sessionId) : undefined, [host, seen, sessionId])
  // A connection that is made again has no list for a moment, which does not close the one that is open.
  const compared = folders?.filter((folder) => !isOutsideGit(folder))
  if (!compared?.length && !open) return null
  const totals = changeTotals(compared ?? [])
  return <>
    <button type="button" aria-haspopup="dialog" onClick={() => setOpen(true)} className="phoenix-changes-entry">
      <ChangesIcon/>
      {totals.files > 0
        ? <><span>{count(totals.files, 'file')} changed</span><ChangedLines {...totals}/></>
        : <span>{!compared || compared.some(isLooking) ? 'Looking for file changes…' : compared.some(reasonOf) ? 'File changes could not be read' : 'No file changes'}</span>}
    </button>
    <ChangesDialog host={host} folders={folders} online={online} open={open} onOpenChange={setOpen}/>
  </>
}

/** A change that is about to be discarded, as it was when the person asked for it. */
interface Asked { folder: PhoenixFolderChanges; file: PhoenixChangedFile & { nonce: string }; label: string; question: string; /** Its contents could not be read. */ unseen: boolean }

function ChangesDialog({ host, folders, online, open, onOpenChange }: { host: PhoenixHost; folders?: PhoenixFolderChanges[]; online: boolean; open: boolean; onOpenChange: (open: boolean) => void }) {
  const [shown, setShown] = useState<string>()
  const [asked, setAsked] = useState<Asked>()
  const [notice, setNotice] = useState<string>()
  const change = (next: boolean) => {
    setNotice(undefined)
    onOpenChange(next)
  }
  return <Dialog open={open} onOpenChange={change}>
    <DialogContent className="phoenix-changes">
      <DialogHeader className="phoenix-changes-head">
        <DialogTitle className="text-base text-aurora-text-primary">File changes</DialogTitle>
        <DialogDescription className="text-xs text-aurora-text-muted">What differs from the last commit in the folders of this chat, whoever changed it.</DialogDescription>
      </DialogHeader>
      <div className="phoenix-changes-body aurora-scrollbar">
        {online ? null : <p role="status" className="phoenix-notice">The connection to the agent service is down, so this list may be out of date.</p>}
        <p role="status" className={notice ? 'phoenix-notice' : 'sr-only'}>{notice}</p>
        {folders?.map((folder) => <FolderChanges key={folder.uri} host={host} folder={folder} online={online} shown={shown} onShow={setShown} onDiscard={(next) => { setNotice(undefined); setAsked(next) }}/>)}
        {folders ? null : <p role="status" className="phoenix-meta">{online ? NO_LIST : 'Looking for file changes…'}</p>}
      </div>
      {asked ? <DiscardDialog host={host} asked={asked} online={online} folders={folders} onClose={(done) => {
        setAsked(undefined)
        if (done) setNotice(`Discarded the changes in ${visible(asked.file.path)}.`)
      }}/> : null}
    </DialogContent>
  </Dialog>
}

function FolderChanges({ host, folder, online, shown, onShow, onDiscard }: { host: PhoenixHost; folder: PhoenixFolderChanges; online: boolean; shown?: string; onShow: (file?: string) => void; onDiscard: (asked: Asked) => void }) {
  const outside = isOutsideGit(folder)
  const files = useMemo(() => outside ? [] : changedFiles(folder), [folder, outside])
  const reason = reasonOf(folder)
  const discard = folder.state?.operations?.find(({ id, scopes }) => id === DISCARD && scopes.some((scope) => String(scope) === 'resource'))
  const ready = online && !reason && discard && !['running', 'disabled'].includes(discard.status)
  const question = typeof discard?.confirmation === 'string' ? discard.confirmation : discard?.confirmation?.markdown
  return <section aria-label={`Changes in ${visible(folder.folder || folder.label)}`} className="phoenix-changes-folder">
    <h3><Folder aria-hidden/><span>{visible(folder.folder || folder.label)}</span></h3>
    {outside ? <p className="phoenix-meta">This is not a git repository, so there is nothing to compare its files with.</p>
      : reason ? <p role="alert" className="phoenix-agent-error">The changes here could not be read: {reason}</p>
      : isLooking(folder) ? <p role="status" className="phoenix-meta">Looking for file changes…</p>
        : files.length === 0 ? <p className="phoenix-meta">Nothing differs from the last commit.</p> : null}
    {files.length > 0 ? <ul>{files.map((file) => {
      const isShown = shown === file.id
      const { nonce } = file
      return <li key={file.id}>
        <button type="button" aria-expanded={isShown} onClick={() => onShow(isShown ? undefined : file.id)} className="phoenix-change">
          <ChevronRight aria-hidden/>
          <FilePath path={file.path}/>
          <span className="phoenix-change-kind" data-kind={file.kind}>{KINDS[file.kind]}</span>
          {file.added === undefined || file.removed === undefined ? null : <ChangedLines added={file.added} removed={file.removed}/>}
        </button>
        {isShown ? <ChangeDetail host={host} file={file}>{({ drawn, error }) => discard && nonce
          ? <Button type="button" data-visible-label size="sm" variant="outline" className="self-start" disabled={!ready || !drawn} onClick={() => onDiscard({ folder, file: { ...file, nonce }, label: discard.label, question: question ?? 'Discard the uncommitted changes in this file? This cannot be undone.', unseen: error !== undefined })}>{`${discard.label}…`}</Button>
          : null}</ChangeDetail> : null}
      </li>
    })}</ul> : null}
  </section>
}

/** The name of a file stays readable where its folders have no room. */
function FilePath({ path }: { path: string }) {
  const at = path.lastIndexOf('/') + 1
  return <span className="phoenix-change-path" title={visible(path)}>
    {at ? <span>{visible(path.slice(0, at))}</span> : null}<strong>{visible(path.slice(at))}</strong>
  </span>
}

/** Asks once more before one file loses its changes for good. */
function DiscardDialog({ host, asked: { folder, file, label, question, unseen }, folders, online, onClose }: { host: PhoenixHost; asked: Asked; folders?: PhoenixFolderChanges[]; online: boolean; onClose: (done: boolean) => void }) {
  const [busy, setBusy] = useState(false)
  const [problem, setProblem] = useState<string>()
  const current = folders?.find(({ uri }) => uri === folder.uri)
  const unread = current && reasonOf(current)
  const now = current?.state?.files.find(({ id }) => id === file.id)
  // While the list is read again nobody knows yet, so nothing can be confirmed either.
  const known = current !== undefined && !isLooking(current)
  const changed = busy ? undefined
    : online && !current ? folders ? 'The list of changes was read again while this question was open. Look at the file again before you discard anything.' : NO_LIST
    : unread ? `The changes in this folder cannot be read now: ${unread}`
    : !known || now?.nonce === file.nonce ? undefined
    : now ? 'This file changed while this question was open. Look at it again before you discard anything.' : 'This file has no changes here any more.'
  const stop = problem ?? changed
  const discard = async () => {
    setBusy(true)
    try {
      await host.discardChange(folder.uri, file)
      onClose(true)
    } catch (reason) {
      const why = reason instanceof Error ? reason.message : 'The agent service did not say why.'
      setProblem(reason instanceof PhoenixDiscardError && reason.unknown ? why : `Not discarded: ${why}`)
      setBusy(false)
    }
  }
  return <AlertDialog open onOpenChange={(open) => { if (!open && !busy) onClose(false) }}>
    <AlertDialogContent className="max-h-[calc(100svh-1rem)] overflow-y-auto border-aurora-border-strong bg-aurora-panel-strong text-aurora-text-primary">
      <AlertDialogHeader>
        <AlertDialogTitle className="text-base wrap-anywhere">Discard the changes in {visible(file.path.slice(file.path.lastIndexOf('/') + 1))}?</AlertDialogTitle>
        <AlertDialogDescription className="text-aurora-text-muted">{question}{file.kind === 'new' && !/\bdeleted?\b/i.test(question) ? ' It is a new file, so it is deleted.' : ''}{unseen ? ' Phoenix could not show its contents.' : ''}</AlertDialogDescription>
      </AlertDialogHeader>
      <dl className="phoenix-discard-place">
        <dt>File</dt><dd>{visible(file.path)}</dd>
        <dt>Folder</dt><dd>{visible(folder.folder || folder.label)}</dd>
      </dl>
      {stop ? <p role="alert" className="phoenix-agent-error">{stop}</p> : online ? null : <p role="status" className="phoenix-meta">Wait until the connection to the agent service is back.</p>}
      <AlertDialogFooter>
        <AlertDialogCancel disabled={busy}>{stop ? 'Go back' : 'Cancel'}</AlertDialogCancel>
        {stop ? null : <AlertDialogAction disabled={busy || !online || !known} onClick={(event) => { event.preventDefault(); void discard() }} className="bg-destructive text-destructive-foreground hover:bg-destructive/90 focus-visible:ring-destructive/30">{busy ? 'Discarding…' : label}</AlertDialogAction>}
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>
}

const NOTHING: PhoenixContent = { kind: 'text', text: '' }

/** Reads both sides of a file for as long as it is the one shown. */
function useSides(host: PhoenixHost, { before, after, nonce, size }: PhoenixChangedFile) {
  // A file that changes has another nonce, and what was read of it is out of date.
  const [attempt, setAttempt] = useState(0)
  const wanted = JSON.stringify([before, after, nonce, attempt])
  const isLarge = size !== undefined && size > MOST_READ
  const [read, setRead] = useState<{ host: PhoenixHost; wanted: string; before?: PhoenixContent; after?: PhoenixContent; error?: string }>()
  useEffect(() => {
    if (isLarge) return
    let stale = false
    Promise.all([before ? host.readContent(before) : NOTHING, after ? host.readContent(after) : NOTHING]).then(
      ([before, after]) => { if (!stale) setRead({ host, wanted, before, after }) },
      (reason: unknown) => { if (!stale) setRead({ host, wanted, error: reason instanceof Error ? reason.message : 'The agent service did not say why.' }) },
    )
    return () => { stale = true }
  }, [host, wanted, isLarge, before, after])
  // What was read before the file changed again counts as nothing.
  const { before: old, after: now, error } = read?.host === host && read.wanted === wanted ? read : {}
  // There is no more to see of one that cannot be read, such as a link that leads nowhere.
  return { before: old, after: now, error, drawn: isLarge || error !== undefined || Boolean(old && now), again: () => setAttempt((count) => count + 1) }
}

/** An opened file: what differs in it, and what can be done once that shows as the file is now. */
function ChangeDetail({ host, file, children }: { host: PhoenixHost; file: PhoenixChangedFile; children: (sides: ReturnType<typeof useSides>) => React.ReactNode }) {
  const sides = useSides(host, file)
  return <div className="phoenix-change-detail">
    <ChangedText file={file} sides={sides}/>
    {children(sides)}
  </div>
}

/** What differs in one file. */
function ChangedText({ file, sides: { before, after, error, again } }: { file: PhoenixChangedFile; sides: ReturnType<typeof useSides> }) {
  if (error) return <><p role="alert" className="phoenix-agent-error">This file could not be read: {error}</p><Button type="button" data-visible-label size="sm" variant="ghost" className="self-start" onClick={again}>Read it again</Button></>
  const large = file.size !== undefined && file.size > MOST_READ ? { size: file.size } : [before, after].find((side) => side?.kind === 'large')
  if (large) return <p className="phoenix-meta">This file is too large to show here{'size' in large && large.size ? ` (${sizeText(large.size)})` : ''}. Phoenix shows files of up to {sizeText(MOST_READ)}.</p>
  if (!before || !after) return <p role="status" className="phoenix-meta">Reading the change…</p>
  if (before.kind !== 'text' || after.kind !== 'text') return <p className="phoenix-meta">This is no text file, so its lines cannot be shown.</p>
  return <DiffTable path={file.path} before={before.text} after={after.text}/>
}

const SIGNS = { same: { sign: '', said: 'Unchanged' }, added: { sign: '+', said: 'Added' }, removed: { sign: '−', said: 'Removed' } } as const

function DiffRow({ line, ends }: { line: DiffLine; /** Show which line breaks the line has. */ ends: boolean }) {
  const { sign, said } = SIGNS[line.kind]
  const isWindows = line.text.endsWith('\r')
  const text = isWindows ? line.text.slice(0, -1) : line.text
  const cut = text.length > LONGEST_LINE
  return <tr data-line={line.kind}>
    <td className="phoenix-diff-number">{line.before}</td>
    <td className="phoenix-diff-number">{line.after}</td>
    <td className="phoenix-diff-sign"><span aria-hidden>{sign}</span><span className="sr-only">{said}</span></td>
    <td className="phoenix-diff-text" dir="ltr">{visible(cut ? text.slice(0, LONGEST_LINE) : text)}
      {cut ? <em> … {(text.length - LONGEST_LINE).toLocaleString()} more characters</em> : null}
      {ends && isWindows ? <em> CRLF</em> : null}
      {line.open ? <em> No line break at the end</em> : null}
    </td>
  </tr>
}

function DiffTable({ path, before, after }: { path: string; before: string; after: string }) {
  const region = useRef<HTMLDivElement>(null)
  const note = useId()
  const [unfolded, setUnfolded] = useState<ReadonlySet<number>>(new Set())
  const [most, setMost] = useState(ROWS)
  const diff = useMemo(() => diffLines(before, after), [before, after])
  const parts = useMemo(() => foldUnchanged(diff.lines), [diff])
  // Line breaks only matter to a reader where the two kinds meet.
  const ends = useMemo(() => new Set(diff.lines.map(({ text }) => text.endsWith('\r'))).size > 1, [diff])
  if (diff.added + diff.removed === 0) return <p className="phoenix-meta">{after || before ? 'The text is the same. Something else about the file differs, such as whether it can be run, or what is staged.' : 'This file is empty.'}</p>
  const rows: React.ReactNode[] = []
  let left = most
  let cut = 0
  for (const { folded, from, lines } of parts) {
    if (folded && !unfolded.has(from)) {
      if (left > 0) rows.push(<tr key={from} data-line="fold"><td colSpan={4}><button type="button" onClick={() => {
        setUnfolded((known) => new Set(known).add(from))
        // The button goes away, and the keyboard goes on from the text.
        region.current?.focus()
      }}>Show {count(lines.length, 'unchanged line')}</button></td></tr>)
      continue
    }
    const drawn = lines.slice(0, Math.max(0, left))
    left -= drawn.length
    cut += lines.length - drawn.length
    drawn.forEach((line, index) => rows.push(<DiffRow key={from + index} line={line} ends={ends}/>))
  }
  return <>
    {diff.coarse ? <p id={note} className="phoenix-meta">So much of this file differs that Phoenix shows the part between its first and last change as replaced.</p> : null}
    <div ref={region} role="region" aria-label={`What changed in ${visible(path)}`} aria-describedby={diff.coarse ? note : undefined} tabIndex={0} className="phoenix-diff aurora-scrollbar">
      <table>
        <thead className="sr-only"><tr><th scope="col">Line before</th><th scope="col">Line after</th><th scope="col">Change</th><th scope="col">Text</th></tr></thead>
        <tbody>{rows}</tbody>
      </table>
    </div>
    {cut > 0 ? <Button type="button" data-visible-label size="sm" variant="ghost" className="self-start" onClick={() => setMost((known) => known + ROWS)}>{`Show more, ${count(cut, 'line')} left`}</Button> : null}
  </>
}
