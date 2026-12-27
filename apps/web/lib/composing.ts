import type { KeyboardEvent as ReactKeyboardEvent } from 'react'

/**
 * Whether a key belongs to an input method, as when Enter accepts a Japanese,
 * Chinese or Korean suggestion. A field that acts on a key ignores it then.
 * Safari ends the composition before its last key, and marks that key only
 * with the key code 229.
 */
export function isComposing(event: ReactKeyboardEvent | KeyboardEvent): boolean {
  return ('nativeEvent' in event ? event.nativeEvent : event).isComposing || event.keyCode === 229
}

/**
 * `onEscapeKeyDown` for a Radix layer, such as a dialog or popover, that stays
 * open when Escape only cancels a composition. The caller's own handler gets
 * every other Escape.
 */
export function keepOpenWhileComposing(onEscapeKeyDown?: (event: KeyboardEvent) => void) {
  return (event: KeyboardEvent) => {
    if (isComposing(event)) event.preventDefault()
    else onEscapeKeyDown?.(event)
  }
}
