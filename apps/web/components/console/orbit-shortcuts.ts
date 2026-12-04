import type { ConsoleSpace, SpaceId } from '@/components/console/nav-model'

export type ShortcutAction =
  | { kind: 'space'; id: SpaceId }
  | { kind: 'toggleLogs' }
  | { kind: 'closeLogs' }
  | { kind: 'phoenix' }
  | { kind: 'shortcuts' }
  | { kind: 'closeSheet' }

export type ShortcutKeyEvent = Pick<KeyboardEvent, 'key' | 'metaKey' | 'ctrlKey' | 'shiftKey' | 'altKey' | 'defaultPrevented'>

export type ShortcutContext = {
  spaces: ConsoleSpace[]
  editable: boolean
  overlay: boolean
  sheetOpen: boolean
  mapAvailable: boolean
  /** The logs drawer above the dock; Escape closes it before the sheet. */
  logsOpen: boolean
}

/** Rows the shortcuts dialog renders, in order. ⌘K stays with the palette. */
export const ORBIT_SHORTCUTS: ReadonlyArray<{ keys: string; label: string }> = [
  { keys: '⌘K', label: 'Search or run an action' },
  { keys: '⌘1 – ⌘5', label: 'Home, Gateway, Catalog, Workspace, Observe' },
  { keys: '⌘J', label: 'Ask Phoenix' },
  { keys: 'Ctrl `', label: 'Logs' },
  { keys: 'Esc', label: 'Back to the map (Home)' },
  { keys: '?', label: 'Show these shortcuts' },
]

/** Text-entry targets where keystrokes belong to the field, not the shell. */
export function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof (target as Element).closest !== 'function') return false
  const element = target as HTMLElement
  if (element.isContentEditable) return true
  return Boolean(element.closest('input, textarea, select, [contenteditable=""], [contenteditable="true"]'))
}

/** Dialogs, menus, listboxes and popovers own their own keys, Escape included. */
export function isInsideOverlay(target: EventTarget | null): boolean {
  if (!target || typeof (target as Element).closest !== 'function') return false
  return Boolean((target as Element).closest('[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"], [data-radix-popper-content-wrapper]'))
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
  if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === '`') return { kind: 'toggleLogs' }
  if (!mod && !event.altKey && event.key === '?') return { kind: 'shortcuts' }
  if (!mod && !event.altKey && !event.shiftKey && event.key === 'Escape') {
    if (ctx.logsOpen) return { kind: 'closeLogs' }
    return ctx.sheetOpen && ctx.mapAvailable ? { kind: 'closeSheet' } : null
  }
  return null
}
