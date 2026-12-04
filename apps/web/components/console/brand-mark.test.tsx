import assert from 'node:assert/strict'
import test from 'node:test'

import { realmTone } from './brand-mark.tsx'

test('the realm badge reflects catalog, team workspace and personal context', () => {
  assert.equal(realmTone('/library', false).color, 'var(--aurora-accent-strong)')
  assert.equal(realmTone('/depot', true).color, 'var(--aurora-accent-strong)')
  assert.equal(realmTone('/agents', true).color, 'var(--aurora-success)')
  assert.equal(realmTone('/agents', false).color, 'var(--aurora-accent-pink)')
  assert.equal(realmTone('/', true).color, 'var(--aurora-accent-pink)')
})
