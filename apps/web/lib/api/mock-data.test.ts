import test from 'node:test'
import assert from 'node:assert/strict'

import { mockSupportedServices } from './mock-data.ts'

test('mockSupportedServices exposes selectable Labby services', () => {
  assert.ok(mockSupportedServices.length > 0)
  assert.deepEqual(
    mockSupportedServices.map((service) => service.key),
    ['filesystem', 'github', 'slack', 'memory'],
  )
})
