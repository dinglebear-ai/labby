import test from 'node:test'
import assert from 'node:assert/strict'

import { PhoenixAgentHost, type AgentHostClient } from './phoenix-agent-host.ts'
import { canComplete, continuesWord, phoenixCompletions, stillFitting, type PhoenixCompletion } from './phoenix-completions.ts'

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

test('a name in quotes is asked about with its spaces, up to its second quote', () => {
  for (const message of [typed('@"my fi'), typed('see @"my docs/a b'), typed('see @"my docs/"', 14), typed('see @"')]) assert.equal(canComplete(message), true, message.text)
  for (const message of [typed('@"my file" and'), typed('@"my\nfile here'), typed('a@"my fi'), typed('"my fi'), typed('@"' + 'long '.repeat(60))]) assert.equal(canComplete(message), false, message.text)
  assert.equal(canComplete(typed('@"my fi'), ['/']), false)
})

test('a file or folder also goes on from the last part of its path, and a quote does not matter', () => {
  const named = (label: string, type = 'resource', start = 0): PhoenixCompletion => ({ label, detail: '', kind: '', insert: /\s/.test(label) ? `@"${label}"` : `@${label}`, start, end: 99, attachment: { type, label } as never })
  for (const [label, text] of [['src/main.rs', '@main'], ['src/main.rs', '@SRC/m'], ['docs/my notes.md', '@my'], ['docs/my notes.md', '@"my no'], ['docs/my notes.md', '@"docs/my"'], ['src', '@']]) assert.equal(continuesWord(named(label), text), true, text)
  for (const [label, text] of [['src/main.rs', '@ain'], ['src/main.rs', '@src/x'], ['src/main.rs', '@rs']]) assert.equal(continuesWord(named(label), text), false, text)
  assert.deepEqual(['@ear', '@"earlier t', '@or'].map((text) => continuesWord(named('Earlier talk and/or more', 'chat'), text)), [true, true, false], 'a title has no path')
  assert.equal(continuesWord({ ...named('/fetch/etc'), insert: '/fetch/etc', attachment: undefined }, '/etc'), false)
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

test('an answer for a name in quotes stays while the name goes on', () => {
  const item: PhoenixCompletion = { label: 'my notes.md', detail: '', kind: 'document', insert: '@"my notes.md"', start: 0, end: 4, attachment: { type: 'resource' } as never }
  assert.deepEqual(stillFitting([item], typed('@"my'), typed('@"my no')).map(({ end }) => end), [7])
  assert.deepEqual(stillFitting([item], typed('@"my'), typed('@"my x')), [])
})
