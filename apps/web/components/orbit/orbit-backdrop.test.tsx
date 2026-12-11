import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { CoreHeartbeat, OrbitBackdrop } from './orbit-backdrop.tsx'

test('the heartbeat pulse is drawn at the core a map passes in', () => {
  assert.doesNotMatch(renderToStaticMarkup(<OrbitBackdrop />), /orbit-heartbeat/)
  assert.match(renderToStaticMarkup(<CoreHeartbeat x={120} y={80} />), /left:120px;top:80px/)
})

test('the backdrop is aria-hidden and has no focusable children', () => {
  const markup = renderToStaticMarkup(<OrbitBackdrop />)
  assert.match(markup, /^<div class="orbit-backdrop" aria-hidden="true">/)
  assert.doesNotMatch(markup, /<(a|button|input|select|textarea)\b|tabindex/)
})

test('all backdrop motion is CSS, reduced motion stops it, and the light theme hides it', () => {
  const source = readFileSync(new URL('./orbit-backdrop.tsx', import.meta.url), 'utf8')
  assert.doesNotMatch(source, /<animate/)
  const css = readFileSync(new URL('../../app/globals.css', import.meta.url), 'utf8')
  assert.match(css, /@media \(prefers-reduced-motion: reduce\) \{\n {2}\.orbit-backdrop \* \{\n {4}animation: none !important;/)
  assert.match(css, /\.light \.orbit-backdrop \{\n {2}display: none;/)
})
