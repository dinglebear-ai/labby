'use client'

import * as React from 'react'

import { getStats, StashError } from '@/lib/stash/client'
import type { AuthoritySnapshot } from '@/lib/auth/authority'

/**
 * Whether this gateway serves Stash. Only an explicit 404 from the stats probe
 * hides it; any other failure keeps the destination so a transient error never
 * removes navigation.
 */
export function useStashSupported(authority: AuthoritySnapshot | undefined): boolean {
  const [supported, setSupported] = React.useState(true)
  React.useEffect(() => {
    const controller = new AbortController()
    setSupported(true)
    if (authority?.capabilities.includes('scope.read')) {
      getStats(controller.signal).catch((error) => {
        if (!controller.signal.aborted && error instanceof StashError && error.status === 404) setSupported(false)
      })
    }
    return () => controller.abort()
  }, [authority])
  return supported
}
