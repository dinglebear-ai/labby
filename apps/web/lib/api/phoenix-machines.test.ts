import test from 'node:test'
import assert from 'node:assert/strict'

import { scriptedAgentHost } from '../testing/agent-host-script.ts'
import { PhoenixAgentHost, PhoenixMachineAwayError, agentHostWorkingFolder, openBrowserClient, openPhoenixHost, phoenixAgentHost, setAgentHostWorkingFolder } from './phoenix-agent-host.ts'
import { PhoenixApiError } from './phoenix-client.ts'
import { signInToLinkedLabby } from './agent-moves-client.ts'

test('a linked machine is reached through this Labby, by its name', async (t) => {
  const asked: string[] = []
  const { WebSocket: had } = globalThis
  t.after(() => { globalThis.WebSocket = had; Reflect.deleteProperty(globalThis, 'window') })
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { location: { href: 'https://labby.example/library/' } } })
  globalThis.WebSocket = class { constructor(url: string) { asked.push(url); throw new Error('no network here') } } as never
  await assert.rejects(openBrowserClient())
  await assert.rejects(openBrowserClient('my den/2'))
  assert.deepEqual(asked, ['wss://labby.example/v1/agent-host', 'wss://labby.example/v1/agent-host/peers/my%20den%2F2'])
})

test('each machine has a connection and a working folder of its own', () => {
  const stored = new Map([['labby.phoenix.agentHostFolder', '/here']])
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: (key: string) => stored.get(key) ?? null, setItem: (key: string, value: string) => stored.set(key, value), removeItem: (key: string) => stored.delete(key) } })
  setAgentHostWorkingFolder('/there', 'attic')
  assert.deepEqual([agentHostWorkingFolder(), agentHostWorkingFolder('attic'), agentHostWorkingFolder('den')], ['/here', '/there', ''])
  const attic = phoenixAgentHost('operator', 'attic')
  assert.equal(phoenixAgentHost('operator', 'attic'), attic)
  assert.notEqual(phoenixAgentHost('operator'), attic)
  assert.notEqual(phoenixAgentHost('somebody else', 'attic'), attic)
})

test('a chat on a linked machine starts in the folder chosen for it', async (t) => {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: (key: string) => key.endsWith(':attic') ? '/srv/there' : '/here' } })
  const host = scriptedAgentHost()
  const phoenix = new PhoenixAgentHost(host.open, undefined, [], 'attic')
  t.after(() => phoenix.shutdown())
  await phoenix.start('claude')
  assert.deepEqual(host.requests.find(({ method }) => method === 'createSession')?.params.workingDirectories, ['file:///srv/there'])
})

test('which agents have an account on a linked machine is asked of its own agent host', async (t) => {
  const host = scriptedAgentHost()
  host.agents = ['claude', 'codex', 'happier'].map((provider) => ({ provider, displayName: provider, description: '', models: [] }))
  host.answers.resolveSessionConfig = ({ provider }) => ({ schema: { type: 'object', properties: provider === 'codex' ? { account: { type: 'string', title: 'Account', enum: ['a'] } } : {} }, values: {} })
  const never = async () => { throw new Error('this Labby has other accounts') }
  const phoenix = new PhoenixAgentHost(host.open, never, [], 'attic')
  t.after(() => phoenix.shutdown())
  assert.deepEqual((await phoenix.models()).models.map(({ model }) => model), ['codex', 'happier'])
  host.agents = [{ provider: 'claude', displayName: 'Claude', description: '', models: [] }]
  const without = new PhoenixAgentHost(host.open, never, [], 'attic')
  t.after(() => without.shutdown())
  const status = await without.status()
  assert.equal(status.available, false)
  assert.match(status.reason ?? '', /no Claude or Codex account on attic yet/)
  assert.equal(status.needsAccount, undefined, 'the accounts page here is for this Labby')
})

test('a machine that cannot be opened says why, and whether to sign in to it', async () => {
  const refused = { status: async () => { throw new Error('socket closed') } }
  const why = (accounts: () => Promise<string[]>, host: { status: () => Promise<never> } = refused, wait = 1_000) => openPhoenixHost(host, accounts, wait, 'attic').then(() => undefined, (reason: PhoenixMachineAwayError) => [reason instanceof PhoenixMachineAwayError, reason.message, reason.signIn])
  const failing = (status: number, code: string, message: string) => async () => { throw new PhoenixApiError(status, message, code) }
  // The answer for a name that is no device: it is a linked Labby.
  const linked = await why(failing(400, 'unknown_instance', 'you have no device named `attic`'))
  assert.match(String(linked?.[1]), /your own sign-in/)
  assert.equal(linked?.[2], true)
  assert.deepEqual(await why(failing(502, 'device_unreachable', 'ssh: connect to host attic: No route to host')), [true, 'Phoenix could not reach attic: ssh: connect to host attic: No route to host', false])
  assert.match(String((await why(async () => []))?.[1]), /passes WebSocket connections/)
  assert.match(String((await why(async () => [], { status: () => new Promise(() => undefined) }, 20))?.[1]), /attic did not answer within 0\.02 seconds/)
})

test('a sign-in to a linked Labby opens only a web address', async (t) => {
  const { fetch: had } = globalThis
  t.after(() => { globalThis.fetch = had })
  const calls: object[] = []
  let address = 'https://den.example/authorize?x=1'
  globalThis.fetch = (async (url: string, init: RequestInit) => { calls.push([url, JSON.parse(String(init.body))]); return Response.json({ authorization_url: address }) }) as typeof fetch
  assert.equal(await signInToLinkedLabby('den'), address)
  assert.deepEqual(calls, [['/v1/agent-host', { action: 'agent_host.peers.sign_in', params: { upstream: 'den' } }]])
  address = 'javascript:alert(1)'
  await assert.rejects(signInToLinkedLabby('den'), /no web address/)
})
