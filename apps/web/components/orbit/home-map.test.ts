import test from 'node:test'
import assert from 'node:assert/strict'

import { mapModeFromSearch } from './home-map.tsx'

test('the fleet mode is selected only by ?map=fleet', () => {
  assert.equal(mapModeFromSearch(new URLSearchParams('map=fleet')), 'fleet')
  assert.equal(mapModeFromSearch(new URLSearchParams('map=other')), 'gateway')
  assert.equal(mapModeFromSearch(new URLSearchParams('')), 'gateway')
  assert.equal(mapModeFromSearch(null), 'gateway')
})
