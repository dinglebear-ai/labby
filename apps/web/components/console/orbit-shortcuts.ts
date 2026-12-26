import type { ConsoleSpace, SpaceId } from '@/components/console/nav-model'

export type ShortcutAction =
  | { kind: 'space'; id: SpaceId }
  | { kind: 'toggleLogs' }
  | { kind: 'closeLogs' }
  | { kind: 'phoenix' }
  | { kind: 'shortcuts' }
  | { kind: 'closeSheet' }
  | { kind: 'backToMap' }
  | { kind: 'closeInspector' }
  | { kind: 'settings' }

export type ShortcutKeyEvent = Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey' | 'defaultPrevented'> & Partial<Pick<KeyboardEvent, 'repeat'>>

export type ShortcutContext = {
  spaces: ConsoleSpace[]
  editable: boolean
  overlay: boolean
  sheetOpen: boolean
  mapAvailable: boolean
  /** The logs drawer above the dock; Escape closes it before the sheet. */
  logsOpen: boolean
  /** A map or table inspector is open; Escape closes it first. */
  inspectorOpen: boolean
  /** Phoenix is docked open; Escape closes it before the drawer. */
  phoenixOpen: boolean
}

/** Rows the shortcuts dialog renders, in order. ⌘K stays with the palette. */
export const ORBIT_SHORTCUTS: ReadonlyArray<{ keys: string; label: string }> = [
  { keys: '⌘K', label: 'Command palette' },
  { keys: '⌘K then >', label: 'Run an action' },
  { keys: '⌘1', label: 'Home map' },
  { keys: '⌘2', label: 'Gateway' },
  { keys: '⌘3', label: 'Catalog' },
  { keys: '⌘4', label: 'Workspace' },
  { keys: '⌘5', label: 'Observe' },
  { keys: '⌘,', label: 'Settings' },
  { keys: '⌘J', label: 'Phoenix' },
  { keys: '⌃`', label: 'Logs drawer' },
  { keys: 'J / K', label: 'Next / previous row' },
  { keys: '⌘↵', label: 'Inspect from palette' },
  { keys: 'Esc', label: 'Back to the map' },
  { keys: '?', label: 'Shortcuts' },
]

/** Text-entry targets where keystrokes belong to the field, not the shell. */
export function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof (target as Element).closest !== 'function') return false
  const element = target as HTMLElement
  if (element.isContentEditable) return true
  return Boolean(element.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"]'))
}

/**
 * Dialogs, menus, listboxes and popovers own their own keys, Escape included.
 * A menu marked `data-shell-keys` takes only the keys it handles itself.
 */
export function isInsideOverlay(target: EventTarget | null): boolean {
  if (!target || typeof (target as Element).closest !== 'function') return false
  return Boolean((target as Element).closest('[role="dialog"], [role="alertdialog"], [role="menu"]:not([data-shell-keys]), [role="listbox"], [data-radix-popper-content-wrapper]'))
}

/**
 * Map a keydown to a shell action. Space keys are fixed per space, so a key
 * whose space is hidden resolves to nothing rather than shifting to another.
 */
export function resolveShortcut(event: ShortcutKeyEvent, ctx: ShortcutContext): ShortcutAction | null {
  if (event.defaultPrevented || ctx.editable || ctx.overlay) return null
  const mod = event.metaKey || event.ctrlKey
  if (mod && !event.altKey && !event.shiftKey && /^[1-5]$/.test(event.key)) {
    const space = ctx.spaces.find((candidate) => candidate.key === event.key)
    return space ? { kind: 'space', id: space.id } : null
  }
  if (mod && !event.altKey && !event.shiftKey && event.key.toLowerCase() === 'j') return { kind: 'phoenix' }
  if (mod && !event.altKey && !event.shiftKey && event.key === ',') return { kind: 'settings' }
  if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === '`') return { kind: 'toggleLogs' }
  if (!mod && !event.altKey && event.key === '?') return { kind: 'shortcuts' }
  if (!mod && !event.altKey && !event.shiftKey && event.key === 'Escape') {
    if (event.repeat) return null // A held key must not close another layer.
    // The prototype's order: inspector, Phoenix, logs drawer, then back to the map.
    if (ctx.inspectorOpen) return { kind: 'closeInspector' }
    if (ctx.phoenixOpen) return { kind: 'phoenix' }
    if (ctx.logsOpen) return { kind: 'closeLogs' }
    if (!ctx.sheetOpen) return null
    return ctx.mapAvailable ? { kind: 'closeSheet' } : { kind: 'backToMap' }
  }
  return null
}
