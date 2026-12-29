import test from 'node:test'
import assert from 'node:assert/strict'

import { PhoenixAgentHost, type AgentHostClient } from './phoenix-agent-host.ts'
import { canComplete, phoenixCompletions, stillFitting, type PhoenixCompletion } from './phoenix-completions.ts'

const typed = (text: string, offset = text.length) => ({ text, offset })

test('Phoenix asks the agent host about a chat’s message, and shows the commands as the host answered', async () => {
  const requests: Array<{ method: string; params: unknown }> = []
  const none = (async function* () {})()
  const client = {
    connectionState: { status: 'connected' },
    initialize: async () => ({ protocolVersion: '1.1.0', serverSeq: 0, snapshots: [{ resource: 'ahp-root://', fromSeq: 0, state: { agents: [] } }] }),
    attachSubscription: () => none,
    subscribe: async (uri: string) => ({
      result: { snapshot: { resource: uri, fromSeq: 0, state: uri.startsWith('ahp-chat:') ? { resource: uri, turns: [] } : { provider: 'claude', lifecycle: 'ready', chats: [], defaultChat: 'ahp-chat:/c1' } } },
      subscription: none,
    }),
    request: async (method: string, params: unknown) => {
      requests.push({ method, params })
      return { items: [
        { insertText: '/web ', rangeStart: 0, rangeEnd: 2, attachment: { type: 'simple', label: '/web', displayKind: 'command', _meta: { acpCommand: { name: 'web', description: 'Search the web', input: { hint: 'query' } } } } },
        { insertText: '/wait ', rangeStart: 0, rangeEnd: 2, attachment: { type: 'simple', label: '/wait', displayKind: 'command', _meta: { acpCommand: { name: 'wait', input: { hint: 'seconds' } } } } },
      ] }
    },
  }
  const phoenix = new PhoenixAgentHost(async () => client as unknown as AgentHostClient, async () => [])
  await phoenix.read('ahp-session:/s1')
  const items = await phoenix.completions('ahp-session:/s1', '/w', 2)
  assert.deepEqual(requests, [{ method: 'completions', params: { channel: 'ahp-chat:/c1', kind: 'userMessage', text: '/w', offset: 2 } }])
  assert.deepEqual(items, [
    { label: '/web', detail: 'Search the web', kind: 'command', insert: '/web ', start: 0, end: 2 },
    { label: '/wait', detail: 'seconds', kind: 'command', insert: '/wait ', start: 0, end: 2 },
  ])
})

test('an item without a range goes in at the cursor, and one without details still shows', () => {
  const item = { insertText: '@notes.md', attachment: { type: 'simple', label: '' } } as never
  assert.deepEqual(phoenixCompletions([item], 4), [{ label: '@notes.md', detail: '', kind: '', insert: '@notes.md', start: 4, end: 4 }])
  const odd = { insertText: '/x', attachment: { type: 'simple', label: '/x', _meta: { acpCommand: { description: 7, input: null } } } } as never
  assert.equal(phoenixCompletions([odd], 0)[0].detail, '')
})

test('only a word that starts with / or @ is asked about, and no very long message', () => {
  for (const message of [typed('/'), typed('/plugin:skill'), typed('what is in /tmp'), typed('ask @ada'), typed('one\n/two'), typed('/re the diff', 3)]) assert.equal(canComplete(message), true, message.text)
  for (const message of [typed(''), typed('and/or'), typed('a@b.c'), typed('/web cats'), typed('/web', 0), typed('x'.repeat(20_000) + ' /')]) assert.equal(canComplete(message), false, message.text.slice(0, 20))
})

test('an answer stays only while the rest of the message is unchanged and the word still names its items', () => {
  const item = (name: string): PhoenixCompletion => ({ label: `/${name}`, detail: '', kind: 'command', insert: `/${name}`, start: 0, end: 2 })
  const items = [item('preview'), item('Review')]
  const fits = (asked: string, now: ReturnType<typeof typed>) => stillFitting(items, typed(asked, 2), now).map(({ label, end }) => [label, end])
  assert.deepEqual(fits('/r it', typed('/re it', 3)), [['/Review', 3], ['/preview', 3]])
  assert.deepEqual(fits('/r it', typed('/r it', 2)), [['/preview', 2], ['/Review', 2]])
  assert.deepEqual(fits('/r it', typed('/rx it', 3)), [])
  assert.deepEqual(fits('/r it', typed('/re them', 3)), [])
  assert.deepEqual(fits('/r it', typed('/r it', 5)), [])
  assert.deepEqual(fits('/r', typed('see /r', 6)), [])
  assert.deepEqual(fits('/r', typed('')), [])
  // The host also finds a file by letters of its name, after all others.
  const file = (label: string) => ({ ...item(label), label, kind: 'document', attachment: { type: 'resource', uri: `file:///${label}`, label } as never })
  const files = [file('src/attached_tests.rs'), file('src/attst.rs'), file('src/other.rs')]
  assert.deepEqual(stillFitting(files, typed('@a'), typed('@attst')).map(({ label }) => label), ['src/attst.rs', 'src/attached_tests.rs'])
})
