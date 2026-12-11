/**
 * Window event that opens the app command palette. Lives outside the palette
 * component so the console topbar (and any other trigger) can dispatch it
 * without importing the palette's module graph.
 */
export const OPEN_COMMAND_PALETTE_EVENT = 'labby:open-command-palette'

export function isCommandK(event: KeyboardEvent): boolean {
  return (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k'
}

/** Window event that toggles the Phoenix panel (dock-free trigger for ⌘J). */
export const OPEN_PHOENIX_EVENT = 'labby:toggle-phoenix'
