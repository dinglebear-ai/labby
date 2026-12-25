'use client'

import { useCallback } from 'react'

import { allowsProjectBoundSessionFallback, capabilityForPath } from '@/components/console/nav-model'
import { useBrowserSession, type BrowserSessionState } from '@/lib/auth/session'

/**
 * Whether the route boundary renders the page at `href` for this session. The
 * boundary and every link to a page share this one answer, so a link never
 * leads to "This page is not available in the selected workspace". Before a
 * session is known (and in mock data mode, which has none) nothing is refused.
 */
export function mayOpenPage(session: BrowserSessionState, href: string): boolean {
  if (session.status !== 'authenticated') return true
  const pathname = href.split(/[?#]/, 1)[0]
  const required = capabilityForPath(pathname)
  if (required === null) return true
  if (!session.authority && session.projectId && allowsProjectBoundSessionFallback(pathname)) return true
  return required !== undefined && Boolean(session.authority?.capabilities.includes(required))
}

/** `mayOpenPage` for the current session: hide a link, or show its text plainly, when it answers false. */
export function useMayOpenPage(): (href: string) => boolean {
  const session = useBrowserSession()
  return useCallback((href: string) => mayOpenPage(session, href), [session])
}
