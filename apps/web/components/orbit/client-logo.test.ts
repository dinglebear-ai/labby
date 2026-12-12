import assert from 'node:assert/strict'
import test from 'node:test'

import { clientLogoSlug } from './client-logo-slug.ts'

test('client names map to their brand icon', () => {
  assert.equal(clientLogoSlug('Claude Code'), 'claudecode-color')
  assert.equal(clientLogoSlug('claude-ai'), 'claude-color')
  assert.equal(clientLogoSlug('Codex CLI'), 'codex-color')
  assert.equal(clientLogoSlug('codex-mcp-client'), 'codex-color')
  assert.equal(clientLogoSlug('Gemini CLI'), 'geminicli-color')
  assert.equal(clientLogoSlug('Antigravity'), 'antigravity-color')
  assert.equal(clientLogoSlug('opencode'), 'opencode')
  assert.equal(clientLogoSlug('Cursor'), 'cursor')
  assert.equal(clientLogoSlug('GitHub Copilot'), 'copilot-color')
})

test('a client without a known brand gets no icon', () => {
  assert.equal(clientLogoSlug('Zed ACP'), undefined)
  assert.equal(clientLogoSlug('Unknown client'), undefined)
})
