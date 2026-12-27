import test from 'node:test'
import assert from 'node:assert/strict'

import { consoleSpaces } from './nav-model.ts'
import { ORBIT_SHORTCUTS, resolveShortcut, type ShortcutContext, type ShortcutKeyEvent } from './orbit-shortcuts.ts'

const key = (overrides: Partial<ShortcutKeyEvent>): ShortcutKeyEvent => ({
  key: '', metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, defaultPrevented: false, ...overrides,
})
const ctx = (overrides: Partial<ShortcutContext> = {}): ShortcutContext => ({
  spaces: consoleSpaces, editable: false, overlay: false, sheetOpen: true, mapAvailable: false, logsOpen: false, inspectorOpen: false, phoenixOpen: false, ...overrides,
})

test('meta+2 and ctrl+2 resolve to the gateway space', () => {
  assert.deepEqual(resolveShortcut(key({ key: '2', metaKey: true }), ctx()), { kind: 'space', id: 'gateway' })
  assert.deepEqual(resolveShortcut(key({ key: '2', ctrlKey: true }), ctx()), { kind: 'space', id: 'gateway' })
})

test('meta+5 resolves to nothing when Observe is hidden', () => {
  const spaces = consoleSpaces.filter((space) => space.id !== 'observe')
  assert.equal(resolveShortcut(key({ key: '5', metaKey: true }), ctx({ spaces })), null)
})

test('ctrl+backquote toggles the logs drawer, ? opens the shortcuts, meta+j toggles Phoenix', () => {
  assert.deepEqual(resolveShortcut(key({ key: '`', ctrlKey: true }), ctx()), { kind: 'toggleLogs' })
  assert.deepEqual(resolveShortcut(key({ key: '`', ctrlKey: true }), ctx({ logsOpen: true })), { kind: 'toggleLogs' })
  assert.equal(resolveShortcut(key({ key: '`', metaKey: true }), ctx()), null)
  assert.deepEqual(resolveShortcut(key({ key: '?', shiftKey: true }), ctx()), { kind: 'shortcuts' })
  assert.deepEqual(resolveShortcut(key({ key: 'j', metaKey: true }), ctx()), { kind: 'phoenix' })
})

test('nothing resolves while typing, inside an overlay, or after another handler', () => {
  const event = key({ key: '2', metaKey: true })
  assert.equal(resolveShortcut(event, ctx({ editable: true })), null)
  assert.equal(resolveShortcut(event, ctx({ overlay: true })), null)
  assert.equal(resolveShortcut({ ...event, defaultPrevented: true }, ctx()), null)
  assert.equal(resolveShortcut(key({ key: 'Escape', defaultPrevented: true }), ctx({ mapAvailable: true })), null)
})

test('Escape reveals the map where there is one and goes back to the space map elsewhere', () => {
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ mapAvailable: true })), { kind: 'closeSheet' })
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ mapAvailable: false })), { kind: 'backToMap' })
  assert.equal(resolveShortcut(key({ key: 'Escape' }), ctx({ mapAvailable: true, sheetOpen: false })), null)
})

test('Escape closes an open logs drawer before the sheet', () => {
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ logsOpen: true, mapAvailable: true })), { kind: 'closeLogs' })
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ logsOpen: true, mapAvailable: false })), { kind: 'closeLogs' })
  assert.equal(resolveShortcut(key({ key: 'Escape' }), ctx({ logsOpen: true, editable: true })), null)
})

test('the palette keeps meta+k', () => {
  assert.equal(resolveShortcut(key({ key: 'k', metaKey: true }), ctx()), null)
  assert.ok(ORBIT_SHORTCUTS.some((row) => row.keys === '⌘K'))
})

test('meta+comma opens Settings', () => {
  assert.deepEqual(resolveShortcut(key({ key: ',', metaKey: true }), ctx()), { kind: 'settings' })
})

test('Escape closes the inspector, then Phoenix, then the logs drawer, then returns to the map', () => {
  const esc = key({ key: 'Escape' })
  assert.deepEqual(resolveShortcut(esc, ctx({ inspectorOpen: true, phoenixOpen: true, logsOpen: true })), { kind: 'closeInspector' })
  assert.deepEqual(resolveShortcut(esc, ctx({ phoenixOpen: true, logsOpen: true })), { kind: 'phoenix' })
  assert.deepEqual(resolveShortcut(esc, ctx({ logsOpen: true })), { kind: 'closeLogs' })
  assert.deepEqual(resolveShortcut(esc, ctx({ mapAvailable: true })), { kind: 'closeSheet' })
  assert.deepEqual(resolveShortcut(esc, ctx({ mapAvailable: false })), { kind: 'backToMap' })
  assert.equal(resolveShortcut(esc, ctx({ sheetOpen: false, mapAvailable: true })), null)
})

test('the shortcuts dialog lists the prototype rows', () => {
  assert.deepEqual(ORBIT_SHORTCUTS.map((row) => row.label), [
    'Command palette', 'Run an action', 'Home map', 'Gateway', 'Catalog', 'Workspace', 'Observe',
    'Settings', 'Phoenix', 'Logs drawer', 'Next / previous row', 'Inspect from palette', 'Back to the map', 'Shortcuts',
  ])
})

test('a held Escape cannot close the next layer after its menu has closed', () => {
  const held = { ...key({ key: 'Escape' }), repeat: true }
  for (const state of [ctx({ inspectorOpen: true }), ctx({ phoenixOpen: true }), ctx({ logsOpen: true }), ctx({ mapAvailable: true }), ctx()]) {
    assert.equal(resolveShortcut(held, state), null)
  }
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ mapAvailable: true })), { kind: 'closeSheet' })
})
