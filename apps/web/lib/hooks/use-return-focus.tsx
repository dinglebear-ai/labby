'use client'

import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from 'react'

/**
 * Focus return for Radix dialogs that are opened from page state.
 *
 * Radix only returns focus to a `Trigger`. A dialog driven by an `open` prop has
 * none, so closing it would leave keyboard focus on `<body>`. Render `marker`
 * inside the content and pass `onCloseAutoFocus` to it. Radix still handles
 * every case this one does not: a caller that prevents the default, a real
 * `Trigger`, an opener that is gone, and focus that has already moved on.
 */
export function useReturnFocus(onCloseAutoFocus?: (event: Event) => void) {
  const openerRef = useRef<HTMLElement | null>(null)
  const handleCloseAutoFocus = useCallback((event: Event) => {
    onCloseAutoFocus?.(event)
    if (event.defaultPrevented) return
    const opener = openerRef.current
    if (!opener?.isConnected) return
    const active = document.activeElement
    const content = event.currentTarget
    const focusIsLoose = !active || active === document.body || (content instanceof Node && content.contains(active))
    if (!focusIsLoose) return
    event.preventDefault()
    opener.focus()
  }, [onCloseAutoFocus])
  return { marker: <OpenerMarker openerRef={openerRef} />, onCloseAutoFocus: handleCloseAutoFocus }
}

/** Reads the focused element while the content first renders, before an `autoFocus` field inside it takes over. */
function OpenerMarker({ openerRef }: { openerRef: RefObject<HTMLElement | null> }) {
  const [opener] = useState(focusedOpener)
  useLayoutEffect(() => { openerRef.current = opener }, [opener, openerRef])
  return null
}

/** The focused control. A menu item closes with its menu, so the menu's own button stands in for it. */
function focusedOpener(): HTMLElement | null {
  if (typeof document === 'undefined') return null
  let node = document.activeElement
  for (let menu = node?.closest('[role="menu"]'); menu; menu = node?.closest('[role="menu"]')) {
    const trigger = document.getElementById(menu.getAttribute('aria-labelledby') ?? '')
    if (!trigger || menu.contains(trigger)) return null
    node = trigger
  }
  return node instanceof HTMLElement && node !== document.body ? node : null
}
