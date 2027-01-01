import test from 'node:test'
import assert from 'node:assert/strict'

import {
  sessionPrimaryEmail,
} from '../auth/session-presenter.ts'

test('sessionPrimaryEmail prefers email over subject', () => {
  assert.equal(
    sessionPrimaryEmail({
      sub: 'user-123',
      email: 'person@example.com',
    }),
    'person@example.com',
  )
})

test('sessionPrimaryEmail falls back to subject when email is absent', () => {
  assert.equal(
    sessionPrimaryEmail({
      sub: 'user-123',
      email: null,
    }),
    'user-123',
  )
})
