import test from 'node:test'
import assert from 'node:assert/strict'

import type { SkillSource } from '../../../../lib/api/skill-sources-client.ts'
import { skillSourceFormError, skillSourceStatus, suggestSourceName } from './skill-sources-page.tsx'

const source = (overrides: Partial<SkillSource>): SkillSource => ({
  name: 'team', url: 'https://github.com/acme/skills.git', interval_secs: 300, skills: [], syncing: false, ...overrides,
})

test('skill source status reflects sync, error and commit state', () => {
  assert.equal(skillSourceStatus(source({})).label, 'Pending')
  assert.equal(skillSourceStatus(source({ commit: 'abc' })).label, 'Synced')
  assert.equal(skillSourceStatus(source({ syncing: true, last_error: 'x' })).label, 'Syncing')
  assert.equal(skillSourceStatus(source({ last_error: 'boom' })).label, 'Failing')
  const stale = skillSourceStatus(source({ commit: 'abc', last_error: 'boom' }))
  assert.equal(stale.label, 'Fetch failing')
  assert.equal(stale.failing, true)
})

test('a source name is suggested from common remote forms', () => {
  assert.equal(suggestSourceName('https://github.com/acme/Agent_Skills.git'), 'agent-skills')
  assert.equal(suggestSourceName('git@github.com:acme/team-skills.git'), 'team-skills')
  assert.equal(suggestSourceName('/srv/git/skills/'), 'skills')
  assert.equal(suggestSourceName(''), '')
})

test('the add form mirrors the server validation', () => {
  const form = { name: 'team', url: 'https://github.com/acme/skills.git', ref: '', path: '', interval: '' }
  assert.equal(skillSourceFormError(form, []), null)
  assert.match(skillSourceFormError({ ...form, url: '' }, []) ?? '', /URL/)
  assert.match(skillSourceFormError({ ...form, url: '--upload-pack=x' }, []) ?? '', /cannot start/)
  assert.match(skillSourceFormError({ ...form, name: 'Team' }, []) ?? '', /lowercase/)
  assert.match(skillSourceFormError(form, ['team']) ?? '', /already exists/)
  assert.match(skillSourceFormError({ ...form, interval: '5' }, []) ?? '', /at least 30/)
  assert.equal(skillSourceFormError({ ...form, interval: '600' }, []), null)
})
