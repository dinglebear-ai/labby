'use client'

import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from 'react'

/** The control a dialog was opened from. `parent` is the opener of the dialog that control sat in, if any. */
interface Opener {
  element: HTMLElement
  parent: Opener | null
}

/** The dialogs on screen, topmost last. One that closes stays until the current task ends, so its successor can find it. */
const openDialogs: { opener: Opener | null }[] = []

/**
 * Focus return for Radix dialogs that are opened from page state.
 *
 * Radix only returns focus to a `Trigger`. A dialog driven by an `open` prop has
 * none, so closing it would leave keyboard focus on `<body>`. Render `marker`
 * inside the content and pass `onCloseAutoFocus` to it. A dialog that was opened
 * from another dialog, now closed, returns focus to where that one was opened.
 * Radix still handles every case this one does not: a caller that prevents the
 * default, a real `Trigger`, openers that are gone, and focus that has already
 * moved on.
 */
export function useReturnFocus(onCloseAutoFocus?: (event: Event) => void) {
  const openerRef = useRef<Opener | null>(null)
  const handleCloseAutoFocus = useCallback((event: Event) => {
    onCloseAutoFocus?.(event)
    if (event.defaultPrevented) return
    if (document.activeElement && document.activeElement !== document.body) return
    // A control that is gone, hidden or disabled does not take focus.
    for (let opener = openerRef.current; opener; opener = opener.parent) {
      opener.element.focus()
      if (document.activeElement === opener.element) {
        event.preventDefault()
        return
      }
    }
  }, [onCloseAutoFocus])
  return { marker: <OpenerMarker openerRef={openerRef} />, onCloseAutoFocus: handleCloseAutoFocus }
}

/** Reads the focused element while the content first renders, before an `autoFocus` field inside it takes over. */
function OpenerMarker({ openerRef }: { openerRef: RefObject<Opener | null> }) {
  const [opener] = useState(focusedOpener)
  useLayoutEffect(() => {
    openerRef.current = opener
    const entry = { opener }
    openDialogs.push(entry)
    return () => { queueMicrotask(() => { openDialogs.splice(openDialogs.indexOf(entry), 1) }) }
  }, [opener, openerRef])
  return null
}

/** The focused control. A menu item closes with its menu, so the menu's own button stands in for it. */
function focusedOpener(): Opener | null {
  if (typeof document === 'undefined') return null
  let node = document.activeElement
  for (let menu = node?.closest('[role="menu"]'); menu; menu = node?.closest('[role="menu"]')) {
    const trigger = document.getElementById(menu.getAttribute('aria-labelledby') ?? '')
    if (!trigger || menu.contains(trigger)) return null
    node = trigger
  }
  const previous = openDialogs.at(-1)?.opener ?? null
  // Without an exit animation the dialog that held the control is gone before this one renders.
  if (!node || node === document.body) return previous
  if (!(node instanceof HTMLElement)) return null
  return { element: node, parent: node.closest('[role="dialog"],[role="alertdialog"]') ? previous : null }
}
