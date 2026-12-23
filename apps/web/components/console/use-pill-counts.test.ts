import assert from 'node:assert/strict'
import test from 'node:test'

import { pillCounts } from './use-pill-counts.ts'

test('pill counts come from the queue each pill names', () => {
  assert.deepEqual(pillCounts({
    attention: 2,
    pairings: [{ status: 'pending' }, { status: 'approved' }, { status: 'pending' }],
    pendingImports: [{}, {}],
    quarantined: [{}],
  }), { Attention: 2, Requests: 2, Imports: 2, Virtual: 1 })
})

test('an unloaded queue shows no count rather than zero', () => {
  assert.deepEqual(pillCounts({ attention: 0 }), { Attention: 0 })
})
