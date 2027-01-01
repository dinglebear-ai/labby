'use client'

import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Download, Link2 } from 'lucide-react'

import { OrbitButton } from '@/components/orbit/orbit-page'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import * as api from '@/lib/stash/client'
import type { StashFile } from '@/lib/stash/types'

const PICTURE_TYPES = new Set(['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'image/avif'])
/** A row's picture is only a hint, so a large file keeps its icon there. */
const MAX_THUMBNAIL_BYTES = 8 * 1024 * 1024
const MAX_PREVIEW_BYTES = 64 * 1024 * 1024
/** Twice the 32px icon box, for dense screens. */
const THUMBNAIL_WIDTH = 64
/** The service limits downloads across all its users; rows leave it room. */
const THUMBNAIL_WORKERS = 2

export function canPreview(file: StashFile): boolean {
  return PICTURE_TYPES.has(file.content_type ?? '') && file.size_bytes > 0 && file.size_bytes <= MAX_PREVIEW_BYTES
}

const MAX_TEXT_BYTES = 512 * 1024
const MAX_PAGE_BYTES = 16 * 1024 * 1024
const TEXT_TYPES = new Set(['application/json', 'application/javascript', 'application/xml', 'application/yaml', 'application/toml'])

type Shown = 'picture' | 'page' | 'text'

/** How a file is shown here, or nothing for one that can only be downloaded. */
export function shownAs(file: StashFile): Shown | undefined {
  if (canPreview(file)) return 'picture'
  const type = (file.content_type ?? '').split(';')[0]!.trim().toLowerCase()
  if (type === 'text/html') return file.size_bytes <= MAX_PAGE_BYTES ? 'page' : undefined
  if (type.startsWith('text/') || TEXT_TYPES.has(type)) return file.size_bytes <= MAX_TEXT_BYTES ? 'text' : undefined
  return undefined
}

/**
 * A saved page may hold any script. Its frame has no origin, so it reaches
 * neither this session nor Labby. As for a page behind a public link, this
 * policy lets it load pictures, fonts, styles and chart libraries over https
 * but make no other request.
 */
const PAGE_POLICY = "default-src 'none'; script-src 'unsafe-inline' 'unsafe-eval' https:; style-src 'unsafe-inline' https:; img-src data: blob: https:; font-src data: https:; media-src data: blob: https:; connect-src 'none'; form-action 'none'; base-uri 'none'"

const SANDBOX = 'allow-scripts allow-popups allow-popups-to-escape-sandbox'

const attribute = (value: string) => value.replaceAll('&', '&amp;').replaceAll('"', '&quot;')

/**
 * The page in a second frame: a policy on a page does not stop it from sending
 * its own frame to another site, but the policy of the document around it does.
 */
export function framedPage(html: string, title = ''): string {
  const policy = `<!doctype html><meta http-equiv="Content-Security-Policy" content="${PAGE_POLICY}">`
  return `${policy}<style>html,body,iframe{margin:0;border:0;width:100%;height:100%;display:block}</style><iframe title="${attribute(title)}" sandbox="${SANDBOX}" referrerpolicy="no-referrer" srcdoc="${attribute(policy + html)}"></iframe>`
}

let working = 0
const waiting: Array<() => void> = []

async function inTurn<T>(work: () => Promise<T>): Promise<T> {
  if (working >= THUMBNAIL_WORKERS) await new Promise<void>(resolve => waiting.push(resolve))
  else working += 1
  try { return await work() } finally {
    // The next one takes over this worker, so the count stays the same.
    const next = waiting.shift()
    if (next) next(); else working -= 1
  }
}

/** A small copy, so that a long list doesn't hold every full picture in memory. */
async function shrink(picture: Blob): Promise<Blob> {
  if (typeof createImageBitmap !== 'function') return picture
  const bitmap = await createImageBitmap(picture, { resizeWidth: THUMBNAIL_WIDTH, resizeQuality: 'medium' })
  const canvas = document.createElement('canvas')
  canvas.width = bitmap.width
  canvas.height = bitmap.height
  canvas.getContext('2d')?.drawImage(bitmap, 0, 0)
  bitmap.close()
  return new Promise((resolve, reject) => canvas.toBlob(small => small ? resolve(small) : reject(new Error('no thumbnail')), 'image/png'))
}

/** A file's picture as a local URL, which is let go once it is no longer shown. */
export function usePicture(file: StashFile, wanted: boolean, thumbnail: boolean): { url?: string; failed: boolean } {
  const [state, setState] = useState<{ url?: string; failed: boolean }>({ failed: false })
  // The same file can hold another picture later.
  const { file_id: id, content_type: type, updated_at: updated } = file
  useEffect(() => {
    if (!wanted) return
    const controller = new AbortController()
    let url: string | undefined
    const read = async () => {
      controller.signal.throwIfAborted()
      const picture = new Blob([await api.downloadFile(id, controller.signal)], { type })
      return thumbnail ? shrink(picture) : picture
    }
    void (thumbnail ? inTurn(read) : read()).then(picture => {
      if (controller.signal.aborted) return
      url = URL.createObjectURL(picture)
      setState({ url, failed: false })
    }).catch(() => { if (!controller.signal.aborted) setState({ failed: true }) })
    return () => {
      controller.abort()
      if (url) URL.revokeObjectURL(url)
      setState({ failed: false })
    }
  }, [id, type, updated, wanted, thumbnail])
  return state
}

/** A picture's own thumbnail once its row is near the screen, and `icon` until then. */
export function StashThumbnail({ file, icon }: { file: StashFile; icon: ReactNode }) {
  const box = useRef<HTMLSpanElement>(null)
  const [seen, setSeen] = useState(false)
  useEffect(() => {
    if (!box.current || typeof IntersectionObserver !== 'function') { setSeen(true); return }
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) { setSeen(true); observer.disconnect() }
    }, { rootMargin: '200px' })
    observer.observe(box.current)
    return () => observer.disconnect()
  }, [])
  const { url } = usePicture(file, seen && canPreview(file) && file.size_bytes <= MAX_THUMBNAIL_BYTES, true)
  // eslint-disable-next-line @next/next/no-img-element -- a local blob has nothing for next/image to optimize
  return <span ref={box} className="ws-thumb">{url ? <img src={url} alt="" /> : icon}</span>
}

export function StashPreviewDialog({ file, onClose, onDownload, onCopyLink }: { file?: StashFile; onClose: () => void; onDownload: (file: StashFile) => void; onCopyLink: (file: StashFile) => void }) {
  if (!file) return null
  const shown = shownAs(file)
  return <Dialog open onOpenChange={open => { if (!open) onClose() }}>
    <DialogContent className="border-aurora-border-strong bg-aurora-panel-medium sm:max-w-4xl">
      <DialogTitle className="truncate pr-6 leading-normal">{file.display_name}</DialogTitle>
      <DialogDescription>{[file.folder || 'Unfiled', file.saved_by && `saved by ${file.saved_by}`].filter(Boolean).join(' · ')}</DialogDescription>
      {shown === 'picture' ? <Picture key={file.file_id} file={file} /> : shown ? <Written key={file.file_id} file={file} page={shown === 'page'} /> : <p className="text-sm text-aurora-text-muted">This kind of file is not shown here. Download it to open it.</p>}
      <div className="flex flex-wrap gap-2">
        <OrbitButton icon={<Download />} onClick={() => onDownload(file)}>Download</OrbitButton>
        {file.open_url ? <OrbitButton icon={<Link2 />} onClick={() => onCopyLink(file)}>Copy link to this page</OrbitButton> : null}
      </div>
    </DialogContent>
  </Dialog>
}

function Picture({ file }: { file: StashFile }) {
  const { url, failed } = usePicture(file, true, false)
  const [broken, setBroken] = useState(false)
  if (failed || broken) return <p role="alert" className="text-sm text-aurora-text-muted">This picture could not be shown. Download it instead.</p>
  if (!url) return <p role="status" className="text-sm text-aurora-text-muted">Loading the picture…</p>
  // eslint-disable-next-line @next/next/no-img-element -- a local blob has nothing for next/image to optimize
  return <img src={url} alt={file.display_name} onError={() => setBroken(true)} className="mx-auto max-h-[65vh] w-auto max-w-full object-contain" />
}

/** A page in a frame of its own, or the text of any other file. */
function Written({ file, page }: { file: StashFile; page: boolean }) {
  const { file_id: id } = file
  const [text, setText] = useState<string>()
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    const controller = new AbortController()
    void api.downloadFile(id, controller.signal).then(content => content.text())
      .then(found => { if (!controller.signal.aborted) setText(found) })
      .catch(() => { if (!controller.signal.aborted) setFailed(true) })
    return () => controller.abort()
  }, [id])
  if (failed) return <p role="alert" className="text-sm text-aurora-text-muted">This file could not be read. Download it instead.</p>
  if (text === undefined) return <p role="status" className="text-sm text-aurora-text-muted">Loading the file…</p>
  if (page) return <iframe title={file.display_name} sandbox={SANDBOX} referrerPolicy="no-referrer" srcDoc={framedPage(text, file.display_name)} className="h-[65vh] w-full rounded-aurora-1 border border-aurora-border-default bg-white" />
  return <pre tabIndex={0} aria-label={`Contents of ${file.display_name}`} className="aurora-scrollbar max-h-[65vh] overflow-auto whitespace-pre-wrap rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface p-3 text-xs text-aurora-text-primary [overflow-wrap:anywhere]">{text}</pre>
}
