'use client'

import { useEffect } from 'react'

import { getBrowserSessionState } from '@/lib/auth/session-store'

/**
 * Text typed but not saved, held in this tab's memory so that opening another
 * page and coming back finds it. It is never written to browser storage: the
 * text may hold a credential.
 */
const drafts = new Map<string, unknown>()
let owner: string | undefined

/** The drafts of the signed-in person. Those of whoever was here before are dropped. */
function ownDrafts(): Map<string, unknown> | undefined {
  const session = getBrowserSessionState()
  if (session.status !== 'authenticated') return undefined
  if (session.user.sub !== owner) {
    drafts.clear()
    owner = session.user.sub
  }
  return drafts
}

export function readKeptDraft<T>(key: string): T | undefined {
  return ownDrafts()?.get(key) as T | undefined
}

/** Change the draft kept under `key`, if there is one; `null` lets it go. For what ends after the page was left. */
export function updateKeptDraft<T>(key: string, update: (draft: T) => T | null): void {
  const own = ownDrafts()
  if (!own?.has(key)) return
  const next = update(own.get(key) as T)
  if (next === null) own.delete(key)
  else own.set(key, next)
}

/** Let go of the draft that was just saved, unless something else was typed since. Also works after the page was left. */
export function forgetKeptDraft<T>(key: string, saved: T): void {
  updateKeptDraft<T>(key, (draft) => JSON.stringify(draft) === JSON.stringify(saved) ? null : draft)
}

/**
 * Whether text of an ordinary field may be kept. Fields for a credential never
 * are; this is for one that was pasted into the field next to it: a token, a
 * join code, or an address with a password in it.
 */
export function mayKeepText(...texts: string[]): boolean {
  return !texts.some((text) => /^\s*(?:sk-|op:)|[#?]|:[^/@\s]*@|[\w-]{40}/i.test(text))
}

/**
 * Keep `draft` under `key` for the next visit, or nothing when it is `null`.
 * While there is a draft, closing or reloading the tab, which would lose it,
 * makes the browser ask first.
 */
export function useKeptDraft<T>(key: string, draft: T | null): void {
  useEffect(() => {
    if (draft === null) ownDrafts()?.delete(key)
    else ownDrafts()?.set(key, draft)
  }, [draft, key])

  const unsaved = draft !== null
  useEffect(() => {
    if (!unsaved) return
    const warnBeforeUnload = (event: BeforeUnloadEvent) => event.preventDefault()
    window.addEventListener('beforeunload', warnBeforeUnload)
    return () => window.removeEventListener('beforeunload', warnBeforeUnload)
  }, [unsaved])
}
