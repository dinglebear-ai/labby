import test from 'node:test'
import assert from 'node:assert/strict'

import type { SessionConfigSchema } from '@microsoft/agent-host-protocol'
import { agentSettings, changeableSettings, isEffortScale, offeredPicks, reasonText, withPicks } from './phoenix-agent-settings.ts'

const schema = {
  type: 'object',
  properties: {
    web_search: { type: 'boolean', title: 'Web search', sessionMutable: true },
    mode: { type: 'string', title: 'Mode', enum: ['ask', 'code'], enumLabels: ['Ask first', 'Write code'], sessionMutable: true },
    reasoning_effort: { type: 'string', title: 'Reasoning effort', enum: ['low', 'high'], sessionMutable: true },
    budget: { type: 'number', title: 'Budget' },
    free: { type: 'string', title: 'Anything' },
    model: { type: 'string', title: 'Model', description: 'Which model answers', enum: ['m-1', 'm-2'], enumLabels: ['Model One', ''], sessionMutable: true },
    account: { type: 'string', title: 'Account', enum: ['id-1'], enumLabels: ['work'], sessionMutable: false },
  },
} as unknown as SessionConfigSchema

test('every setting with choices is offered, the usual ones first, whatever order the host sends', () => {
  const settings = agentSettings(schema, { account: 'id-1', web_search: false, mode: 'ask' })
  assert.deepEqual(settings.map((setting) => setting.id), ['account', 'model', 'reasoning_effort', 'mode', 'web_search'])
  assert.deepEqual(settings[1], {
    id: 'model', title: 'Model', description: 'Which model answers',
    choices: [{ value: 'm-1', label: 'Model One' }, { value: 'm-2', label: 'm-2' }],
  })
  assert.deepEqual(settings[4], { id: 'web_search', title: 'Web search', choices: [{ value: true, label: 'On' }, { value: false, label: 'Off' }], value: false })
})

test('a running session offers only what can still change', () => {
  assert.deepEqual(changeableSettings(schema, {}).map((setting) => setting.id), ['model', 'reasoning_effort', 'mode', 'web_search'])
})

test('a pick the agent no longer offers is neither shown nor sent', () => {
  const settings = agentSettings(schema, { mode: 'ask' })
  const picks = { mode: 'gone', model: 'm-2', removed: true }
  assert.deepEqual(withPicks(settings, picks).filter((setting) => setting.value !== undefined).map((setting) => [setting.id, setting.value]), [['model', 'm-2'], ['mode', 'ask']])
  assert.deepEqual(offeredPicks(settings, picks), { model: 'm-2' })
  assert.deepEqual(offeredPicks(undefined, picks), picks)
})

test('a refusal reads the same from text or an agent error', () => {
  assert.equal(reasonText('not now'), 'not now')
  assert.equal(reasonText({ code: -32000, message: 'not now' }), 'not now')
  assert.equal(reasonText(null), 'the agent gave no reason')
})

test('what the agent says about a choice comes along, and a choice it says nothing about has none', () => {
  const [model] = agentSettings({ type: 'object', properties: { model: { type: 'string', title: 'Model', enum: ['a', 'b'], enumDescriptions: ['Fast', ''] } } })
  assert.deepEqual(model.choices, [{ value: 'a', label: 'a', description: 'Fast' }, { value: 'b', label: 'b' }])
})

test('only known efforts that go up in order are drawn as a level', () => {
  const effort = (id: string, ...values: string[]) => isEffortScale({ id, title: id, choices: values.map((value) => ({ value, label: value })) })
  assert.equal(effort('reasoning_effort', 'minimal', 'low', 'medium', 'high', 'xhigh'), true)
  assert.equal(effort('effort', 'high', 'low'), false)
  assert.equal(effort('effort', 'low', 'turbo'), false)
  assert.equal(effort('effort', 'low'), false)
  assert.equal(effort('mode', 'low', 'high'), false)
})
