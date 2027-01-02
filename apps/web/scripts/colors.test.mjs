import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import test from 'node:test'

test('every copy of the colors is the same as docs/design/colors.json', () => {
  const script = fileURLToPath(new URL('../../../scripts/colors.py', import.meta.url))
  const { status, stderr } = spawnSync('python3', [script, '--check'], { encoding: 'utf8' })
  assert.equal(status, 0, stderr)
})
