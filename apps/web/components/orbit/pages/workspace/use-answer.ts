import { useCallback, useEffect, useRef, useState } from 'react'

import { AgentAccountsApiError } from '@/lib/api/agent-accounts-client'
import { isAbortError } from '@/lib/api/service-action-client'
import { getErrorMessage } from '@/lib/utils'
import { FRESH_MS } from './agent-usage-parts'

export interface Answered<T> {
  /** The last one that was read, also while another is read or after one failed. */
  answer: T | undefined
  error: string | undefined
  loading: boolean
  load: () => Promise<void>
}

/**
 * Reads whenever `read` changes, when the reader comes back to the page, and
 * with `every` again after that many milliseconds while the page is seen.
 */
export function useAnswer<T>(read: (signal: AbortSignal) => Promise<T>, fallback: string, every?: number): Answered<T> {
  const [answer, setAnswer] = useState<T>()
  const [error, setError] = useState<string>()
  const [loading, setLoading] = useState(true)
  const reading = useRef<AbortController>(undefined)
  const readAt = useRef(0)

  const load = useCallback(async (): Promise<void> => {
    reading.current?.abort()
    const controller = new AbortController()
    reading.current = controller
    readAt.current = Date.now()
    setLoading(true)
    try {
      const got = await read(controller.signal)
      if (controller.signal.aborted) return
      setAnswer(got)
      setError(undefined)
    } catch (reason) {
      if (controller.signal.aborted || isAbortError(reason)) return
      setError(reason instanceof AgentAccountsApiError && reason.status === 404 && reason.code !== 'not_found'
        ? 'This gateway does not run agent chats, so there is nothing to show.'
        : getErrorMessage(reason, fallback))
    }
    reading.current = undefined
    setLoading(false)
  }, [read, fallback])

  useEffect(() => {
    void load()
    return () => { reading.current?.abort(); reading.current = undefined }
  }, [load])

  useEffect(() => {
    const again = (after: number): void => {
      // One that is still on its way is not asked for twice.
      if (document.visibilityState !== 'hidden' && !reading.current && Date.now() - readAt.current >= after) void load()
    }
    const onFocus = (): void => again(every ?? FRESH_MS)
    const timer = every ? window.setInterval(() => again(0), every) : undefined
    window.addEventListener('focus', onFocus)
    return () => { window.removeEventListener('focus', onFocus); window.clearInterval(timer) }
  }, [load, every])

  return { answer, error, loading, load }
}
