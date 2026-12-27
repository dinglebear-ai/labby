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
  assert.deepEqual(smokeRouteSummary(2, 1, 1), { tone: 'error', message: '1 of 2 routes failed the proxy smoke check; 1 disabled route skipped' })
  assert.deepEqual(smokeRouteSummary(1, 0, 2), { tone: 'success', message: '1 route passed the proxy smoke check; 2 disabled routes skipped' })
  assert.deepEqual(smokeRouteSummary(0, 0, 1), { tone: 'info', message: 'No enabled routes to check; 1 disabled route skipped' })
  assert.equal(smokeRouteSummary(2, 0, 0).message, '2 routes passed the proxy smoke check')
  assert.equal(smokeRouteSummary(2, 2, 0).message, '2 of 2 routes failed the proxy smoke check')
})
