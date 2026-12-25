import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { ControlsSection } from './controls-section'

test('controls section renders primary controls plus fake async and destructive states', () => {
  const markup = renderToStaticMarkup(React.createElement(ControlsSection))

  assert.match(markup, /Button hierarchy/)
  assert.match(markup, /data-selected glow/)
  assert.match(markup, /Pill filters/)
  assert.match(markup, /Loading state/)
  assert.match(markup, /Destructive action/)
})

test('the focused-looking input wears the border and ring a focused input gets', () => {
  const markup = renderToStaticMarkup(React.createElement(ControlsSection))
  const classes = markup.match(/<input[^>]*id="design-input-focused"[^>]*>/)?.[0].match(/class="([^"]*)"/)?.[1].split(' ') ?? []
  const focused = classes.filter((name) => name.startsWith('focus-visible:'))
  assert.ok(focused.length >= 3)
  for (const name of focused) assert.ok(classes.includes(name.slice('focus-visible:'.length)), name)
})
