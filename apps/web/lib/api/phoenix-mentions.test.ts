import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'

import { scriptedAgentHost } from '../testing/agent-host-script.ts'
import { PhoenixAgentHost, STEER_UNANSWERED, agentHostAttachments } from './phoenix-agent-host.ts'
import { canComplete, phoenixCompletions, type PhoenixCompletion } from './phoenix-completions.ts'
import { NO_MESSAGE, completedMessage, completedText, editedMessage, intoFolder, messageAhead, messageWithout, trimmedMessage, type MarkedMessage } from './phoenix-mentions.ts'
import { projectAgentHostChat } from './phoenix-agent-host-projection.ts'

const file = (path: string) => ({ type: 'resource', uri: `file:///work/${path}`, label: path, displayKind: 'document' })
const item = (path: string, start: number, end: number): PhoenixCompletion => ({ label: path, detail: '', kind: 'document', insert: `@${path}`, start, end, attachment: file(path) as never })
const folder = (path: string, start: number, end: number): PhoenixCompletion => ({ ...item(path, start, end), kind: 'directory' })
const names = (message: MarkedMessage) => message.mentions.map(({ text, start }) => [text, start])

/** “look at @a.rs and @b/c.rs ”, picked from the menu. */
const two = () => completedMessage(editedMessage(completedMessage(editedMessage(NO_MESSAGE, 'look at @a'), item('a.rs', 8, 10)), 'look at @a.rs and @b'), item('b/c.rs', 18, 20))

test('a picked file goes with the message for as long as its name stands in it', () => {
  const message = two()
  assert.equal(message.text, 'look at @a.rs and @b/c.rs ')
  assert.deepEqual(names(message), [['@a.rs', 8], ['@b/c.rs', 18]])
  assert.deepEqual(names(editedMessage(message, 'please look at @a.rs and @b/c.rs ')), [['@a.rs', 15], ['@b/c.rs', 25]])
  assert.deepEqual(names(editedMessage(message, 'look at @a.rs and @b/c.rs, now.')), [['@a.rs', 8], ['@b/c.rs', 18]])
  assert.deepEqual(names(editedMessage(message, 'look at and @b/c.rs ')), [['@b/c.rs', 12]])
  assert.deepEqual(names(editedMessage(message, 'look at @a.r and @b/c.rs ')), [['@b/c.rs', 17]])
  assert.deepEqual(names(editedMessage(message, 'look at @a.rs and @b/c.rs.bak ')), [['@a.rs', 8]], 'a longer name is another file')
  for (const end of ['..', '...', '.)', '.”', '…']) assert.deepEqual(names(editedMessage(message, `look at @a.rs and @b/c.rs${end}`)), [['@a.rs', 8], ['@b/c.rs', 18]], end)
  for (const more of ['..bak', './x', '.-1']) assert.deepEqual(names(editedMessage(message, `look at @a.rs and @b/c.rs${more}`)), [['@a.rs', 8]], more)
  assert.deepEqual(names(editedMessage(message, 'look at@a.rs and @b/c.rs ')), [['@b/c.rs', 17]])
  assert.deepEqual(names(editedMessage(message, '')), [])
})

test('a name that comes back by typing brings nothing back, and picking it does', () => {
  const gone = editedMessage(editedMessage(two(), 'look at '), 'look at @a.rs')
  assert.deepEqual(names(gone), [])
  assert.deepEqual(names(completedMessage(gone, item('a.rs', 8, 13))), [['@a.rs', 8]])
})

test('a file that is named twice is attached once, and one picked over another replaces it', () => {
  const message = two()
  const again = completedMessage(editedMessage(message, message.text + '@a'), item('a.rs', 26, 28))
  assert.deepEqual([again.text, names(again)], ['look at @a.rs and @b/c.rs @a.rs ', [['@a.rs', 8], ['@b/c.rs', 18]]])
  assert.deepEqual(names(completedMessage(message, item('d.rs', 8, 13))), [['@d.rs', 8], ['@b/c.rs', 18]])
})

test('a space ends the name of a file, and not that of a folder, which can go on', () => {
  const typed = 'see @a now'
  assert.deepEqual(completedText(typed, item('a.rs', 4, 6)), { text: 'see @a.rs now', cursor: 10 }, 'the one that is there')
  assert.deepEqual(completedText('see @a', item('a.rs', 4, 6)), { text: 'see @a.rs ', cursor: 10 })
  assert.deepEqual(completedText('see @a\nnow', item('a.rs', 4, 6)), { text: 'see @a.rs \nnow', cursor: 10 })
  assert.deepEqual(completedText('see @s', folder('src', 4, 6)), { text: 'see @src', cursor: 8 })
  assert.deepEqual(completedText(typed, folder('src', 4, 6)), { text: 'see @src now', cursor: 8 })
  const command: PhoenixCompletion = { label: '/web', detail: '', kind: 'command', insert: '/web ', start: 0, end: 2 }
  assert.deepEqual(completedText('/w', command), { text: '/web ', cursor: 5 }, 'a command brings its own')
  // An older host puts the space into the name.
  assert.equal(completedText(typed, { ...item('a.rs', 4, 6), insert: '@a.rs ' }).text, 'see @a.rs now')
  assert.equal(completedText('see @s', { ...folder('src', 4, 6), insert: '@src ' }).text, 'see @src')

  const named = completedMessage(editedMessage(NO_MESSAGE, 'see @s'), folder('src', 4, 6))
  assert.deepEqual(names(named), [['@src', 4]])
  const inside = editedMessage(named, 'see @src/a')
  assert.deepEqual(names(inside), [], 'something in the folder is not the folder')
  assert.deepEqual(names(completedMessage(inside, item('src/a.rs', 4, 10))), [['@src/a.rs', 4]])
})

test('a folder in quotes goes on inside them', () => {
  const quoted = { ...folder('my docs', 4, 7), insert: '@"my docs"' }
  const picked = completedMessage(editedMessage(NO_MESSAGE, 'see @my now'), quoted)
  assert.deepEqual([picked.text, names(picked)], ['see @"my docs" now', [['@"my docs"', 4]]])
  const on = intoFolder(picked, 'see @"my docs"/ now', 15)
  assert.deepEqual(on, { text: 'see @"my docs/" now', cursor: 14 })
  assert.deepEqual(names(editedMessage(picked, on!.text)), [])
  assert.equal(intoFolder(picked, 'see @"my docs" now/', 19), undefined)
  assert.equal(intoFolder(NO_MESSAGE, 'see @"my docs"/', 15), undefined, 'one that was only typed is left alone')
  const file = completedMessage(NO_MESSAGE, { ...item('my notes', 0, 0), insert: '@"my notes"' })
  assert.equal(intoFolder(file, '@"my notes"/', 12), undefined)
})

test('taking a chip away takes the name out of the text', () => {
  const message = two()
  const without = messageWithout(message, message.mentions[0])
  assert.deepEqual([without.text, names(without)], ['look at and @b/c.rs ', [['@b/c.rs', 12]]])
  const last = editedMessage(without, 'look at and @b/c.rs')
  assert.deepEqual(messageWithout(last, last.mentions[0]), { text: 'look at and', mentions: [] })
})

test('a message keeps what it names when it is trimmed, or comes back in front of a newer one', () => {
  const message = trimmedMessage(editedMessage(two(), '  ' + two().text))
  assert.deepEqual([message.text, names(message)], ['look at @a.rs and @b/c.rs', [['@a.rs', 8], ['@b/c.rs', 18]]])
  const both = messageAhead(message, completedMessage(NO_MESSAGE, item('new.rs', 0, 0)))
  assert.deepEqual([both.text, names(both)], ['look at @a.rs and @b/c.rs\n@new.rs ', [['@a.rs', 8], ['@b/c.rs', 18], ['@new.rs', 26]]])
  assert.equal(messageAhead(NO_MESSAGE, message), message)
  assert.equal(messageAhead(message, NO_MESSAGE), message)
})

test('an attachment goes back to the host as it was offered', () => {
  const chat = { type: 'chat', resource: 'ahp-chat:/x', label: 'Earlier', _meta: { labby: { any: 1 } } }
  const [offered] = phoenixCompletions([{ insertText: '@Earlier', rangeStart: 0, rangeEnd: 1, attachment: chat } as never], 1)
  assert.deepEqual([offered.kind, offered.attachment], ['chat', chat])
  assert.deepEqual(agentHostAttachments(completedMessage(NO_MESSAGE, offered).mentions), [chat])
  const [command] = phoenixCompletions([{ insertText: '/web ', attachment: { type: 'simple', label: '/web', displayKind: 'command' } } as never], 1)
  assert.equal('attachment' in command, false, 'a command is all in its text')
})

test('only the characters that the host announces are asked about', () => {
  const typed = (text: string) => ({ text, offset: text.length })
  assert.deepEqual([canComplete(typed('@a'), ['/']), canComplete(typed('/a'), ['/']), canComplete(typed('see #1'), ['#']), canComplete(typed('a'), [])], [false, true, true, false])
})

async function openHost(t: TestContext, hello: object) {
  const host = scriptedAgentHost()
  host.hello = { ...hello }
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  t.after(() => phoenix.shutdown())
  await phoenix.read('ahp-session:/s1')
  return { host, phoenix }
}

test('a host that announces nothing completes commands', async (t) => {
  assert.deepEqual((await openHost(t, {})).phoenix.completionTriggers(), ['/'])
  assert.deepEqual((await openHost(t, { completionTriggerCharacters: ['/', '@'] })).phoenix.completionTriggers(), ['/', '@'])
})

test('guidance with a chat that the host refuses is not lost without a word', async (t) => {
  const { host, phoenix } = await openHost(t, {})
  const { mentions } = completedMessage(NO_MESSAGE, item('a.rs', 0, 0))
  const send = async (reason?: string) => {
    const steering = phoenix.steer('ahp-session:/s1', '@a.rs', mentions).then(({ status }) => status, (reason: Error) => reason.message)
    const { length } = host.dispatched
    await t.waitFor(() => assert.ok(host.dispatched.length > length))
    host.take(reason)
    return steering
  }
  assert.equal(await send(), 'steered')
  assert.deepEqual((host.dispatched[0].action.message as { attachments: unknown }).attachments, [file('a.rs')])
  assert.match(await send('that chat is not yours'), /refused this message: that chat is not yours/)
})

test('guidance that the host does not answer is not said to have arrived', async (t) => {
  const { host, phoenix } = await openHost(t, {})
  const { mentions } = completedMessage(NO_MESSAGE, item('a.rs', 0, 0))
  t.mock.timers.enable({ apis: ['setTimeout'] })
  let said: string | undefined
  const steering = phoenix.steer('ahp-session:/s1', '@a.rs', mentions).then(({ status }) => { said = status }, (reason: Error) => { said = reason.message })
  const settle = async () => { for (let turn = 0; turn < 20; turn += 1) await new Promise(setImmediate) }
  await settle()
  assert.equal(host.dispatched.length, 1)
  // The host waits ten seconds for the chat before it refuses the message.
  t.mock.timers.tick(11_000)
  await settle()
  assert.equal(said, undefined)
  t.mock.timers.tick(4_000)
  await steering
  assert.equal(said, STEER_UNANSWERED)
})

test('a sent message lists what went with it, once', () => {
  const message = (text: string) => projectAgentHostChat({ resource: 'c', turns: [{ id: 't', message: { text, attachments: [file('a.rs'), { type: 'chat', label: 'Earlier' }] as never }, responseParts: [] }] }).messages[0]
  assert.deepEqual(message('see @a.rs').attachments, [{ name: 'a.rs', kind: 'document' }, { name: 'Earlier', kind: 'chat' }])
  assert.deepEqual([message('').text, message('').attachments], ['Attached: a.rs, Earlier', undefined])
})
