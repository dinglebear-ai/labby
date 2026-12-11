'use client'

import * as React from 'react'

/**
 * Degrees the live map has turned about its core: one revolution every
 * `periodSeconds`, advanced about twenty times a second. It holds while
 * `paused` (a node is hovered or selected, so it stays easy to click) and
 * never moves under reduced motion.
 */
export function useOrbitDrift(paused: boolean, periodSeconds = 360): number {
  const [drift, setDrift] = React.useState(0)
  React.useEffect(() => {
    if (paused || typeof window === 'undefined' || typeof window.requestAnimationFrame !== 'function') return
    if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return
    let frame = 0
    let last = performance.now()
    let pending = 0
    const tick = (now: number) => {
      pending += now - last
      last = now
      if (pending >= 50) {
        const elapsed = pending
        pending = 0
        setDrift((current) => (current + (elapsed / 1000) * (360 / periodSeconds)) % 360)
      }
      frame = window.requestAnimationFrame(tick)
    }
    frame = window.requestAnimationFrame(tick)
    return () => window.cancelAnimationFrame(frame)
  }, [paused, periodSeconds])
  return drift
}
