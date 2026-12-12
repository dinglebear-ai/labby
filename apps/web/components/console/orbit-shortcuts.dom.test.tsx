import assert from 'node:assert/strict'
import test from 'node:test'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()

test('editable and overlay targets are recognised', async () => {
  const { isEditableTarget, isInsideOverlay } = await import('./orbit-shortcuts.ts')
  document.body.innerHTML = '<input id="field"><div role="menu"><button id="item">x</button></div><button id="plain">y</button><div contenteditable="true" id="rich"></div>'
  assert.equal(isEditableTarget(document.getElementById('field')), true)
  assert.equal(isEditableTarget(document.getElementById('rich')), true)
  assert.equal(isEditableTarget(document.getElementById('plain')), false)
  assert.equal(isInsideOverlay(document.getElementById('item')), true)
  assert.equal(isInsideOverlay(document.getElementById('plain')), false)
  assert.equal(isEditableTarget(null), false)
})
