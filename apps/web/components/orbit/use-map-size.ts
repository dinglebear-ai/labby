'use client'

import * as React from 'react'

/** Track an element's size; starts from the viewport so the first paint is laid out. */
export function useMapSize(): [React.RefCallback<HTMLElement>, { width: number; height: number }] {
  const [size, setSize] = React.useState(() => ({
    width: typeof window === 'undefined' ? 0 : window.innerWidth,
    height: typeof window === 'undefined' ? 0 : window.innerHeight,
  }))
  const observer = React.useRef<ResizeObserver | null>(null)
  const ref = React.useCallback((node: HTMLElement | null) => {
    observer.current?.disconnect()
    observer.current = null
    if (!node || typeof ResizeObserver === 'undefined') return
    observer.current = new ResizeObserver(([entry]) => {
      const { width, height } = entry.contentRect
      setSize((current) => (current.width === width && current.height === height ? current : { width, height }))
    })
    observer.current.observe(node)
  }, [])
  return [ref, size]
}
