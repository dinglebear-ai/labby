'use client'

import { useState } from 'react'
import { ArrowLeftRight, Image } from 'lucide-react'

import { StashThumbnail, canPreview, usePicture } from '@/components/orbit/pages/workspace/stash-preview'
import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import { bytes } from '@/lib/stash/format'
import type { StashFile } from '@/lib/stash/types'

/** Two pictures side by side: `file`, and one that is chosen here from the pictures among `files`. */
export function StashCompareDialog({ file, files, onClose }: { file: StashFile; files: StashFile[]; onClose: () => void }) {
  const [other, setOther] = useState<StashFile>()
  const [swapped, setSwapped] = useState(false)
  const pair = other ? swapped ? [other, file] : [file, other] : undefined
  return <Dialog open onOpenChange={open => { if (!open) onClose() }}>
    <DialogContent className={`border-aurora-border-strong bg-aurora-panel-medium ${pair ? 'sm:max-w-6xl' : ''}`}>
      <DialogTitle className="pr-6 leading-normal [overflow-wrap:anywhere]">{pair ? 'Compare pictures' : `Compare ${file.display_name} with…`}</DialogTitle>
      <DialogDescription>{pair ? 'Swap them if the later one is on the wrong side.' : 'Choose a picture from the files in the list.'}</DialogDescription>
      {pair ? <>
        <div role="region" aria-label="Pictures" tabIndex={0} className="aurora-scrollbar grid min-h-0 gap-4 overflow-y-auto overscroll-contain md:grid-cols-2 focus-visible:outline-2 focus-visible:outline-aurora-accent-primary">
          {pair.map((picture, side) => <Side key={picture.file_id} file={picture} label={side === 0 ? 'Before' : 'After'}/>)}
        </div>
        <div className="flex flex-wrap gap-2">
          <Button size="sm" variant="outline" className="[@media(pointer:coarse)]:min-h-11" onClick={() => setSwapped(value => !value)}><ArrowLeftRight/>Swap</Button>
          <Button size="sm" variant="ghost" className="[@media(pointer:coarse)]:min-h-11" onClick={() => { setOther(undefined); setSwapped(false) }}>Choose another picture</Button>
        </div>
      </> : <Choices files={files.filter(item => item.file_id !== file.file_id && canPreview(item))} onChoose={setOther}/>}
    </DialogContent>
  </Dialog>
}

function Choices({ files, onChoose }: { files: StashFile[]; onChoose: (file: StashFile) => void }) {
  if (!files.length) return <p className="text-sm text-aurora-text-muted">No other picture is in the list. Load more files, or open another folder, and try again.</p>
  return <ul aria-label="Pictures to compare with" className="aurora-scrollbar min-h-0 overflow-y-auto overscroll-contain">
    {files.map(file => <li key={file.file_id}>
      <button type="button" onClick={() => onChoose(file)} className="flex w-full items-center gap-3 rounded-aurora-1 p-2 text-left hover:bg-aurora-hover-bg focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-aurora-accent-primary">
        <span className="grid size-10 shrink-0 place-items-center overflow-hidden rounded-lg border border-aurora-border-default text-aurora-accent-primary [&_img]:size-10 [&_img]:object-cover"><StashThumbnail file={file} icon={<Image aria-hidden="true" size={16}/>}/></span>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm text-aurora-text-primary">{file.display_name}</span>
          <span className="block truncate text-xs text-aurora-text-muted">{[file.folder, bytes(file.size_bytes)].filter(Boolean).join(' · ')}</span>
        </span>
      </button>
    </li>)}
  </ul>
}

function Side({ file, label }: { file: StashFile; label: string }) {
  const { url, failed } = usePicture(file, true, false)
  const [broken, setBroken] = useState(false)
  const [pixels, setPixels] = useState<string>()
  return <figure aria-label={label} className="m-0 flex min-w-0 flex-col gap-2">
    <figcaption className="min-w-0">
      <strong className="block text-sm text-aurora-text-primary">{label}</strong>
      <span className="block text-xs text-aurora-text-muted [overflow-wrap:anywhere]">{[file.display_name, bytes(file.size_bytes), pixels].filter(Boolean).join(' · ')}</span>
    </figcaption>
    {failed || broken ? <p role="alert" className="text-sm text-aurora-text-muted">This picture could not be shown.</p>
      : !url ? <p role="status" className="text-sm text-aurora-text-muted">Loading the picture…</p>
        // eslint-disable-next-line @next/next/no-img-element -- a local blob has nothing for next/image to optimize
        : <img src={url} alt={file.display_name} onError={() => setBroken(true)} onLoad={({ currentTarget: { naturalWidth, naturalHeight } }) => setPixels(`${naturalWidth} × ${naturalHeight} px`)} className="max-h-[60vh] w-auto max-w-full self-start object-contain"/>}
  </figure>
}
