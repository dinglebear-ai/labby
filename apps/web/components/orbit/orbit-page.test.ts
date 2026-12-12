import assert from 'node:assert/strict'
import test from 'node:test'

import { orbitTableTemplate } from './orbit-page'

test('fr tracks ignore cell content so every row shares the header grid', () => {
  assert.equal(orbitTableTemplate(['1.5fr', '.7fr', '100px']), 'minmax(0, 1.5fr) minmax(0, .7fr) 100px 40px')
})

test('a table can widen its trailing action column', () => {
  assert.equal(orbitTableTemplate(['1fr'], '92px'), 'minmax(0, 1fr) 92px')
})
