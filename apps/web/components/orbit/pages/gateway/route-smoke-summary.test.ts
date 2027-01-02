import test from 'node:test'
import assert from 'node:assert/strict'
import { smokeRoutePlan, smokeRouteSummary } from './route-smoke-summary.ts'

test('explicitly disabled routes are skipped but unresolved state remains eligible for the existing check', () => {
  const enabled = { enabled: true, name: 'one' }
  const disabled = { enabled: false, name: 'two' }
  const unknown = { enabled: undefined, name: 'three' }
  assert.deepEqual(smokeRoutePlan([enabled, disabled, unknown]), { checked: [enabled, unknown], skipped: 1 })
  assert.deepEqual(smokeRoutePlan([disabled]), { checked: [], skipped: 1 })
})

test('smoke summary names actual failures and skipped rows, never a pass for zero checks', () => {
  assert.deepEqual(smokeRouteSummary(2, 1, 1), { tone: 'error', message: '1 of 2 addresses did not pass the check; 1 address skipped, turned off' })
  assert.deepEqual(smokeRouteSummary(1, 0, 2), { tone: 'success', message: '1 address passed the check; 2 addresses skipped, turned off' })
  assert.deepEqual(smokeRouteSummary(0, 0, 1), { tone: 'info', message: 'No addresses are on, so there is nothing to check; 1 address skipped, turned off' })
  assert.equal(smokeRouteSummary(2, 0, 0).message, '2 addresses passed the check')
  assert.equal(smokeRouteSummary(2, 2, 0).message, '2 of 2 addresses did not pass the check')
})
