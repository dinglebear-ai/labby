import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { OrbitBackdrop } from './orbit-backdrop.tsx'

test('the heartbeat pulse only renders while a map is showing', () => {
  assert.doesNotMatch(renderToStaticMarkup(<OrbitBackdrop />), /orbit-heartbeat/)
  assert.match(renderToStaticMarkup(<OrbitBackdrop pulse />), /orbit-heartbeat/)
})

test('the backdrop is aria-hidden and has no focusable children', () => {
  const markup = renderToStaticMarkup(<OrbitBackdrop pulse />)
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
