import type { SWRConfiguration } from 'swr'

const MAX_RETRY_MS = 15_000

/** Whether reading again can help: not after a refusal, nor after a request that was called off. */
export function isTemporaryReadError(error: unknown): boolean {
  if (!(error instanceof Error) || error.name === 'AbortError') return false
  const status = (error as Error & { status?: number }).status
  return status === undefined || status === 408 || status === 429 || status >= 500
}

/**
 * For a read with a `refreshInterval`. SWR skips its interval while the last
 * read failed, so without this one failure stops the refresh for good. A hidden
 * tab waits until it is shown again.
 */
export const retryFailedRead = {
  shouldRetryOnError: isTemporaryReadError,
  onErrorRetry: (_error, _key, config, revalidate, options) => {
    const interval = typeof config.refreshInterval === 'number' && config.refreshInterval > 0 ? config.refreshInterval : MAX_RETRY_MS
    const wait = () => setTimeout(() => {
      if (config.isVisible()) void revalidate(options)
      else wait()
    }, Math.min(interval, MAX_RETRY_MS))
    wait()
  },
} satisfies SWRConfiguration
