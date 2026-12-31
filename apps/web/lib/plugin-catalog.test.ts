import test from 'node:test'
import assert from 'node:assert/strict'

import type { PluginServer, SkillSource, SourceAgent, SourceSkill } from './api/skill-sources-client.ts'
import { catalogPlugins, exposeList, remotePlugins, serverHost, serverParams, serverTarget, serverUpdate, sourceNameFor } from './plugin-catalog.ts'

const skill = (plugin: string, name: string, status: SourceSkill['status'] = 'served'): SourceSkill => ({ plugin, name, status, uri: `skill://labby/${name}/SKILL.md` })
const agent = (plugin: string, name: string, status: SourceAgent['status'] = 'off'): SourceAgent => ({ plugin, name, status, path: `agents/${name}.md`, description: name, codex_native: false })
const source = (overrides: Partial<SkillSource>): SkillSource => ({ name: 'team', url: 'https://git.example/team.git', interval_secs: 300, skills: [], syncing: false, ...overrides })

test('a repository is shown by plugin, with what is on', () => {
  const plugins = catalogPlugins([source({
    skills: [skill('kit', 'one'), skill('kit', 'two', 'unlisted'), { ...skill('team', 'loose', 'shadowed'), exposed: true, reason: 'taken' }],
    agents: [{ ...agent('kit', 'sec', 'exposed'), codex_lost: ['tools'] }],
  })])
  assert.deepEqual(plugins.map((plugin) => [plugin.name, plugin.items.map((item) => `${item.kind} ${item.name} ${item.on}`)]), [
    ['kit', ['skill one true', 'skill two false', 'agent sec true']],
    ['team', ['skill loose true']],
  ])
  assert.deepEqual(plugins[0].items[2].notes, ['Codex does not hold it to its tools.'])
  assert.deepEqual(plugins[1].items[0].notes, ['Not listed: taken.'])
})

test('a switch changes one plugin and keeps the rest of the repository', () => {
  const plugins = catalogPlugins([source({
    skills: [skill('kit', 'one'), skill('kit', 'two'), skill('web', 'css')],
    agents: [agent('kit', 'sec'), agent('kit', 'perf')],
  }), source({ name: 'other', skills: [skill('kit', 'three', 'unlisted')] })])
  const off = (names: string[]) => exposeList(plugins, 'team', 'skill', { plugin: 'kit', names: new Set(names), on: false })
  assert.deepEqual(off(['one']), ['kit:two', 'web:*'])
  assert.deepEqual(off(['one', 'two']), ['web:*'])
  assert.equal(exposeList(plugins, 'team', 'skill', { plugin: 'kit', names: new Set(['one']), on: true }), null)
  const agents = (names: string[]) => exposeList(plugins, 'team', 'agent', { plugin: 'kit', names: new Set(names), on: true })
  assert.deepEqual(agents(['sec']), ['kit:sec'])
  assert.deepEqual(agents(['sec', 'perf']), ['kit:*'])
  assert.deepEqual(exposeList(plugins, 'team', 'agent', { plugin: 'kit', names: new Set(['sec']), on: false }), [])
})

test('a server is added with its answers where they belong', () => {
  const server: PluginServer = {
    plugin: 'kit', name: 'near',
    spec: { name: 'near', command: 'node', args: ['/kept/server.js', '--team=${TEAM}'], env: { LEVEL: '3' } },
    asks: [{ name: 'KEY', goes_to: 'secret_env' }, { name: 'TEAM', goes_to: 'text' }],
  }
  assert.equal(serverTarget(server), 'node /kept/server.js --team=${TEAM}')
  assert.deepEqual(serverParams(server, { 'secret_env/KEY': 'k', 'text/TEAM': '$&' }), {
    spec: { name: 'near', command: 'node', args: ['/kept/server.js', '--team=$&'], env: { LEVEL: '3' } },
    secret_env_values: { KEY: 'k' },
  })
})

test('plugins of other repositories come once, with a free name to add them under', () => {
  const plugin = { name: 'Beads', url: 'https://git.example/beads.git', root: 'plugins/beads' }
  const listed = remotePlugins([source({ remote_plugins: [plugin] }), source({ name: 'b', remote_plugins: [plugin, { ...plugin, name: 'Again', root: undefined }] })])
  assert.deepEqual(listed.map((item) => `${item.name} ${item.marketplace}`), ['Again b', 'Beads team'])
  assert.equal(sourceNameFor('Beads', []), 'beads')
  assert.equal(sourceNameFor('My Plugin!', ['my-plugin', 'my-plugin-2']), 'my-plugin-3')
})

test('a skill that is not exposed is off, also when its name is taken', () => {
  const plugins = catalogPlugins([source({
    skills: [{ ...skill('kit', 'taken', 'shadowed'), exposed: false }, { ...skill('kit', 'broken', 'invalid'), exposed: false }, { ...skill('kit', 'new', 'unlisted'), exposed: false }],
  })])
  assert.deepEqual(plugins[0].items.map((item) => item.on), [false, false, false])
  assert.deepEqual(exposeList(plugins, 'team', 'skill', { plugin: 'kit', names: new Set(['new']), on: true }), ['kit:new'])
})

test('a skill that is turned off is not replaced by another plugin\'s copy', () => {
  const twice = { ...skill('team', 'x'), copies: [{ folder: 'plugins/kit/skills', plugin: 'kit', same_skill_md: false }] }
  const plugins = catalogPlugins([source({ skills: [twice, skill('kit', 'y'), skill('web', 'css')] })])
  const change = (on: boolean) => exposeList(plugins, 'team', 'skill', { plugin: 'team', names: new Set(['x']), on })
  assert.deepEqual(change(false), ['kit:y', 'web:*'])
  assert.equal(change(true), null)
})

test('one name can go to two places, and a value is not filled in again', () => {
  const server: PluginServer = {
    plugin: 'kit', name: 'far', spec: { name: 'far', url: 'https://a.example/${KEY}/${TEAM}' },
    asks: [{ name: 'KEY', goes_to: 'text' }, { name: 'KEY', goes_to: 'bearer_token' }, { name: 'TEAM', goes_to: 'text' }],
  }
  assert.deepEqual(serverParams(server, { 'text/KEY': '${TEAM}', 'bearer_token/KEY': 'secret', 'text/TEAM': 'red' }), {
    spec: { name: 'far', url: 'https://a.example/${TEAM}/red' }, bearer_token_value: 'secret',
  })
  assert.equal(serverHost(server), 'https://a.example/${KEY}/${TEAM}')
  assert.equal(serverHost({ ...server, spec: { name: 'far', url: 'https://a.example:8443/mcp' } }), 'a.example:8443')
})

test('an update replaces the whole launch and keeps what is stored unless the address moved', () => {
  const server: PluginServer = {
    plugin: 'kit', name: 'far', spec: { name: 'far', url: 'https://b.example/mcp', headers: { 'X-Team': 'red' } },
    asks: [{ name: 'KEY', goes_to: 'bearer_token' }],
  }
  const made = { name: 'far-one', enabled: true, target: 'https://a.example/mcp', outdated: true, moved: false, asks: [] }
  const patch = { command: null, args: [], url: 'https://b.example/mcp', env: {}, headers: { 'X-Team': 'red' }, headers_env: {} }
  assert.deepEqual(serverUpdate(server, made, {}), { name: 'far-one', patch })
  assert.deepEqual(serverUpdate(server, { ...made, moved: true, asks: server.asks }, { 'bearer_token/KEY': 'k' }), {
    name: 'far-one', patch: { ...patch, bearer_token_env: 'LABBY_GW_FAR_ONE_AUTH_HEADER', oauth: null }, bearer_token_value: 'k',
  })
  assert.deepEqual(serverUpdate(server, { ...made, moved: true }, {}).patch, { ...patch, bearer_token_env: null, oauth: null })
})

test('a skill that is turned off says so and keeps its place in what the source exposes', () => {
  const plugins = catalogPlugins([source({
    skills: [{ ...skill('kit', 'one', 'off'), agent_access: false, exposed: true }, { ...skill('kit', 'two'), exposed: true }],
  })])
  const [one, two] = plugins[0].items
  assert.deepEqual([one.on, one.off, two.on, two.off], [true, true, true, false])
  assert.match(one.notes[0], /^Turned off: no agent gets it/)
  assert.deepEqual(exposeList(plugins, plugins[0].source, 'skill', { plugin: 'kit', names: new Set(['two']), on: false }), ['kit:one'])
})
