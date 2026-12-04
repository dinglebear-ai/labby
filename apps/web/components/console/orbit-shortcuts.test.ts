import test from 'node:test'
import assert from 'node:assert/strict'

import { consoleSpaces } from './nav-model.ts'
import { ORBIT_SHORTCUTS, resolveShortcut, type ShortcutContext, type ShortcutKeyEvent } from './orbit-shortcuts.ts'

const key = (overrides: Partial<ShortcutKeyEvent>): ShortcutKeyEvent => ({
  key: '', metaKey: false, ctrlKey: false, shiftKey: false, altKey: false, defaultPrevented: false, ...overrides,
})
const ctx = (overrides: Partial<ShortcutContext> = {}): ShortcutContext => ({
  spaces: consoleSpaces, editable: false, overlay: false, sheetOpen: true, mapAvailable: false, logsOpen: false, ...overrides,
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

test('Escape closes the sheet only where a map is available', () => {
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ mapAvailable: true })), { kind: 'closeSheet' })
  assert.equal(resolveShortcut(key({ key: 'Escape' }), ctx({ mapAvailable: false })), null)
  assert.equal(resolveShortcut(key({ key: 'Escape' }), ctx({ mapAvailable: true, sheetOpen: false })), null)
})

test('Escape closes an open logs drawer before the sheet', () => {
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ logsOpen: true, mapAvailable: true })), { kind: 'closeLogs' })
  assert.deepEqual(resolveShortcut(key({ key: 'Escape' }), ctx({ logsOpen: true, mapAvailable: false })), { kind: 'closeLogs' })
  assert.equal(resolveShortcut(key({ key: 'Escape' }), ctx({ logsOpen: true, editable: true })), null)
})

test('meta+comma is left to the browser and the palette keeps meta+k', () => {
  assert.equal(resolveShortcut(key({ key: ',', metaKey: true }), ctx()), null)
  assert.equal(resolveShortcut(key({ key: 'k', metaKey: true }), ctx()), null)
  assert.ok(ORBIT_SHORTCUTS.some((row) => row.keys === '⌘K'))
})
