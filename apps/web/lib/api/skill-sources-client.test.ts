import test from 'node:test'
import assert from 'node:assert/strict'

import { __setBrowserSessionStateForTests } from '../auth/session-store.ts'

process.env.NEXT_PUBLIC_MOCK_DATA = 'false'

test('skill source actions post to /v1/skill_sources and omit blank optional fields', async () => {
  __setBrowserSessionStateForTests({
    status: 'authenticated',
    user: { sub: 'admin' },
    expiresAt: Date.now() + 60_000,
    csrfToken: 'csrf',
    isAdmin: true,
  })
  const requests: Array<{ url: string; body: { action: string; params: Record<string, unknown> } }> = []
  const previousFetch = globalThis.fetch
  globalThis.fetch = async (input, init) => {
    requests.push({ url: String(input), body: JSON.parse(String(init?.body)) })
    return new Response(JSON.stringify({ sources: [{ name: 'team', url: 'u', interval_secs: 300, skills: [{ name: 'a', uri: 'skill://labby/a/SKILL.md', status: 'served' }], syncing: false }] }), { status: 200 })
  }

  try {
    const { addSkillSource, listSkillSources, removeSkillSource, syncSkillSources } = await import('./skill-sources-client.ts')
    const listed = await listSkillSources()
    assert.deepEqual(listed.map((source) => source.skills.map((skill) => skill.name)), [['a']])
    await addSkillSource({ name: ' team ', url: ' https://x/y.git ', ref: ' ', path: 'skills', interval_secs: 600 })
    await syncSkillSources('team')
    await syncSkillSources()
    await removeSkillSource('team')

    assert.ok(requests.every((request) => request.url.endsWith('/skill_sources')))
    assert.deepEqual(requests.map((request) => request.body.action), [
      'skill_sources.list', 'skill_sources.add', 'skill_sources.sync', 'skill_sources.sync', 'skill_sources.remove',
    ])
    assert.deepEqual(requests[1]?.body.params, { name: 'team', url: 'https://x/y.git', path: 'skills', interval_secs: 600 })
    assert.deepEqual(requests[2]?.body.params, { name: 'team' })
    assert.deepEqual(requests[3]?.body.params, {})
  } finally {
    globalThis.fetch = previousFetch
  }
})

test('server errors keep their kind', async () => {
  const previousFetch = globalThis.fetch
  globalThis.fetch = async () => new Response(JSON.stringify({ kind: 'forbidden', message: 'action requires lab:admin' }), { status: 403 })
  try {
    const { listSkillSources, SkillSourcesApiError } = await import('./skill-sources-client.ts')
    await assert.rejects(listSkillSources(), (error: unknown) => error instanceof SkillSourcesApiError && error.status === 403 && error.code === 'forbidden')
  } finally {
    globalThis.fetch = previousFetch
  }
})

test('reading a skill sends the source and skill names', async () => {
  const bodies: Array<{ action: string; params: Record<string, unknown> }> = []
  const previousFetch = globalThis.fetch
  globalThis.fetch = async (_input, init) => {
    bodies.push(JSON.parse(String(init?.body)))
    return new Response(JSON.stringify({ source: 'team', skill: { name: 'a', uri: 'u', status: 'served' }, files: ['SKILL.md'], skill_md: '# a' }), { status: 200 })
  }
  try {
    const { readSourceSkill } = await import('./skill-sources-client.ts')
    const readout = await readSourceSkill('team', 'a')
    assert.equal(readout.skill_md, '# a')
    assert.deepEqual(bodies[0], { action: 'skill_sources.read', params: { name: 'team', skill: 'a' } })
  } finally {
    globalThis.fetch = previousFetch
  }
})
