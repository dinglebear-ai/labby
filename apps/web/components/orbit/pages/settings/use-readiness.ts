'use client'

import { useEffect, useState } from 'react'

import { useBrowserSession } from '@/lib/auth/session'
import { readinessApi, type ReadinessState } from '@/lib/settings/readiness'

/** The signed-in account's saved first-use checks; undefined while unread or unavailable. */
export function useReadinessState(): ReadinessState | undefined {
  const session = useBrowserSession()
  const signedIn = session.status === 'authenticated'
  const [state, setState] = useState<ReadinessState>()
  useEffect(() => {
    setState(undefined)
    if (!signedIn) return
    const controller = new AbortController()
    readinessApi.state(controller.signal).then((next) => {
      if (!controller.signal.aborted) setState(next)
    }, () => undefined)
    return () => controller.abort()
  }, [signedIn])
  return state
}
