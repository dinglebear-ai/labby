'use client'

import { useEffect, useRef, useState, type FormEvent } from 'react'
import { Copy, Globe, RefreshCw } from 'lucide-react'

import { Button } from '@/components/ui/button'
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog'
import * as api from '@/lib/stash/client'
import { errorCopy } from '@/lib/stash/format'
import type { StashFile, StashPublicLink } from '@/lib/stash/types'

const DAY = 86_400
const ENDS = [[String(DAY), 'After 1 day'], [String(7 * DAY), 'After 7 days'], [String(30 * DAY), 'After 30 days'], ['', 'Never']] as const
const FIELD = 'mt-2 h-10 w-full rounded-aurora-1 border border-aurora-border-default bg-aurora-control-surface px-3 text-sm text-aurora-text-primary'

/** Who can open a link, and until when. */
function about(link: StashPublicLink): string {
  return [
    link.email_domains.length ? `Sign-in at ${link.email_domains.join(', ')}` : link.has_password ? 'Anyone with the password' : 'Anyone with the link',
    link.email_domains.length && link.has_password ? 'password' : '',
    link.max_uses ? `opened ${link.uses ?? 0} of ${link.max_uses} times` : '',
    link.expires_at ? `ends ${new Date(link.expires_at * 1000).toLocaleString()}` : 'stays on',
  ].filter(Boolean).join(' · ')
}

/** The addresses at which a file is open to others: make one, copy one, turn one off. */
export function StashPublicLinksDialog({ file, onClose }: { file: StashFile; onClose: () => void }) {
  const { file_id: id } = file
  const [links, setLinks] = useState<StashPublicLink[]>()
  const [readError, setReadError] = useState<unknown>()
  const [actionError, setActionError] = useState<unknown>()
  const [read, setRead] = useState(0)
  /** Turned off here. A list that was on its way then can still have them. */
  const off = useRef(new Set<string>())
  const [busy, setBusy] = useState(false)
  const [done, setDone] = useState('')
  const [ends, setEnds] = useState<string>(String(7 * DAY))
  const [password, setPassword] = useState('')
  const [domains, setDomains] = useState('')
  useEffect(() => {
    const controller = new AbortController()
    setReadError(undefined)
    api.listPublicLinks(id, controller.signal)
      .then(found => { if (controller.signal.aborted) return
        // One made while this list was on its way may not be in it.
        const on = found.filter(link => !off.current.has(link.link_id))
        setLinks(made => [...(made ?? []).filter(link => !on.some(item => item.link_id === link.link_id)), ...on])
      })
      .catch(error => { if (!controller.signal.aborted) setReadError(error) })
    return () => controller.abort()
  }, [id, read])

  const run = async (work: () => Promise<string>) => {
    setBusy(true); setActionError(undefined); setDone('')
    try { setDone(await work()) } catch (error) { setActionError(error) } finally { setBusy(false) }
  }
  const copy = async (url: string, made: boolean) => {
    try { await navigator.clipboard.writeText(url); return made ? 'Link created and copied.' : 'Link copied.' }
    catch { return made ? 'Link created. Copy it from the list.' : 'The browser did not allow copying. Select the address instead.' }
  }
  const create = (event: FormEvent) => {
    event.preventDefault()
    void run(async () => {
      const emails = domains.split(/[\s,]+/).filter(Boolean)
      const link = await api.createPublicLink(id, {
        ...(ends ? { expires_in_seconds: Number(ends) } : {}),
        ...(password ? { password } : {}),
        ...(emails.length ? { email_domains: emails } : {}),
      })
      setLinks(current => [link, ...current ?? []])
      setPassword('')
      return copy(link.url, true)
    })
  }
  const revoke = (link: StashPublicLink) => void run(async () => {
    await api.revokePublicLink(id, link.link_id)
    off.current.add(link.link_id)
    setLinks(current => current?.filter(item => item.link_id !== link.link_id))
    return 'Link turned off.'
  })

  const failure = actionError ? errorCopy(actionError) : readError ? errorCopy(readError) : undefined
  return <Dialog open onOpenChange={open => { if (!open && !busy) onClose() }}>
    <DialogContent className="border-aurora-border-strong bg-aurora-panel-medium">
      <DialogTitle className="pr-6 leading-normal [overflow-wrap:anywhere]">Public links to {file.display_name}</DialogTitle>
      <DialogDescription>A public link opens the newest version of this file without a Labby account.</DialogDescription>
      <p role="status" className={done ? 'text-sm text-aurora-success' : 'sr-only'}>{done}</p>
      {failure ? <div role="alert" className="rounded-aurora-1 border border-aurora-error/35 bg-aurora-error/5 p-3">
        <strong className="text-sm text-aurora-error">{failure.title}</strong>
        <p className="mt-1 text-xs text-aurora-text-muted">{failure.detail}</p>
        {readError && !actionError ? <Button size="sm" variant="outline" className="mt-2" onClick={() => setRead(count => count + 1)}><RefreshCw/>Try again</Button> : null}
      </div> : null}
      <div className="aurora-scrollbar flex min-h-0 flex-col gap-4 overflow-y-auto overscroll-contain pr-1 [&>*]:shrink-0">
        {links?.length ? <ul aria-label="Public links" className="divide-y divide-aurora-border-subtle">
          {links.map(link => <li key={link.link_id} className="flex items-center justify-between gap-3 py-2">
            <span className="min-w-0">
              <a href={link.url} target="_blank" rel="noreferrer" className="block truncate text-sm text-aurora-accent-primary" title={link.url}>{link.url}</a>
              <span className="block text-xs text-aurora-text-muted">{about(link)}</span>
            </span>
            <span className="flex shrink-0 gap-1">
              <Button size="sm" variant="outline" disabled={busy} aria-label={`Copy ${link.url}`} onClick={() => void run(() => copy(link.url, false))}><Copy/>Copy</Button>
              <Button size="sm" variant="ghost" disabled={busy} aria-label={`Turn off ${link.url}`} onClick={() => revoke(link)}>Turn off</Button>
            </span>
          </li>)}
        </ul> : links ? <p className="text-sm text-aurora-text-muted">This file has no public links.</p> : readError ? null : <p role="status" className="text-sm text-aurora-text-muted">Loading public links…</p>}
        <form onSubmit={create} className="grid gap-4 border-t border-aurora-border-subtle pt-4">
          <label className="text-xs font-semibold text-aurora-text-muted">Link ends<select value={ends} onChange={event => setEnds(event.target.value)} className={FIELD}>{ENDS.map(([value, label]) => <option key={label} value={value}>{label}</option>)}</select></label>
          <label className="text-xs font-semibold text-aurora-text-muted">Password (optional)<input type="password" autoComplete="new-password" minLength={6} maxLength={256} value={password} onChange={event => setPassword(event.target.value)} className={FIELD}/></label>
          <label className="text-xs font-semibold text-aurora-text-muted">Only people who sign in at these email domains (optional)<input value={domains} onChange={event => setDomains(event.target.value)} placeholder="example.com" className={FIELD}/></label>
          <Button type="submit" data-visible-label="true" disabled={busy}><Globe/>Create public link</Button>
        </form>
      </div>
    </DialogContent>
  </Dialog>
}
