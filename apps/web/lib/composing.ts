import type { KeyboardEvent } from 'react'

/**
 * Whether a key belongs to an input method, as when Enter accepts a Japanese,
 * Chinese or Korean suggestion. A field that acts on a key ignores it then.
 * Safari ends the composition before its last key, and marks that key only
 * with the key code 229.
 */
export function isComposing(event: KeyboardEvent): boolean {
  return event.nativeEvent.isComposing || event.keyCode === 229
}
