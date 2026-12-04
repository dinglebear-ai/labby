import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const css = readFileSync(new URL('../../app/globals.css', import.meta.url), 'utf8')

function rule(selector: string): string {
  const start = css.indexOf(`\n${selector} {`)
  assert.ok(start !== -1, `${selector} rule exists`)
  return css.slice(start, css.indexOf('}', start))
}

test('the sheet floats between the chrome and the dock with token radii', () => {
  const sheet = rule('.orbit-sheet')
  assert.match(sheet, /top: 84px;/)
  assert.match(sheet, /bottom: 96px;/)
  assert.match(sheet, /left: clamp\(24px, 15vw, 240px\);/)
  assert.match(sheet, /right: 24px;/)
  assert.match(sheet, /border-radius: var\(--radius-3\);/)
  assert.match(sheet, /transition: right 500ms var\(--motion-ease-out\)/)
  const sheetSource = readFileSync(new URL('./orbit-sheet.tsx', import.meta.url), 'utf8')
  assert.match(sheetSource, /PHOENIX_DOCKED_RIGHT = 'calc\(min\(420px, 36vw\) \+ 24px\)'/)
})

test('the dock is centred above the bottom edge with 44px buttons', () => {
  const dock = rule('.orbit-dock')
  assert.match(dock, /bottom: 24px;/)
  assert.match(dock, /transform: translateX\(-50%\);/)
  assert.match(dock, /border-radius: var\(--radius-2\);/)
  assert.match(dock, /z-index: var\(--z-popover\);/)
  const button = rule('.orbit-dock-btn')
  assert.match(button, /height: 44px;/)
  assert.match(button, /min-width: 44px;/)
})

test('the command pill is centred by equal rails and opens the palette', () => {
  const chrome = rule('.orbit-chrome')
  assert.match(chrome, /grid-template-columns: minmax\(0, 1fr\) auto minmax\(0, 1fr\);/)
  assert.match(rule('.orbit-command'), /height: 46px;/)
  const topbar = readFileSync(new URL('./console-topbar.tsx', import.meta.url), 'utf8')
  const left = topbar.indexOf('data-chrome-rail="left"')
  const pill = topbar.indexOf('data-searchbar="1"')
  const right = topbar.indexOf('data-chrome-rail="right"')
  assert.ok(left !== -1 && left < pill && pill < right, 'command pill sits between the two rails')
  assert.match(topbar.slice(pill, right), /onClick={openPalette}/)
  assert.match(topbar.slice(right), /<ConsoleNotifications/)
  assert.match(topbar.slice(right), /<AccountMenu/)
})

test('no sidebar geometry or persisted rail state survives', () => {
  const shellContext = readFileSync(new URL('./console-shell-context.tsx', import.meta.url), 'utf8')
  assert.doesNotMatch(shellContext, /labby-sidebar-collapsed/)
  assert.doesNotMatch(css, /SIDEBAR_WIDTH|aside\[data-console-sidebar\]/)
})
