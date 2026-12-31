import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { scriptedAgentHost, type ScriptedAgentHost } from '../../lib/testing/agent-host-script.ts'
import { PhoenixAgentHost, __setPhoenixHostForTests } from '../../lib/api/phoenix-agent-host.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

const MAIN = { type: 'resource', uri: 'file:///work/src/main.rs', label: 'src/main.rs', displayKind: 'document' }
const FOLDER = { type: 'resource', uri: 'file:///work/src', label: 'src', displayKind: 'directory' }
const EARLIER = { type: 'chat', resource: 'ahp-chat:/s2', label: 'Earlier talk' }

/** Phoenix on a chat whose host offers `items`, a file, a folder and a chat, for a word that starts with “@”. */
async function openChat(t: TestContext, { triggers = ['/', '@'], items = [MAIN, FOLDER, EARLIER], prepare = () => {} }: { triggers?: string[]; items?: Array<{ type: string; label: string }>; prepare?: (host: ScriptedAgentHost) => void } = {}) {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const host = scriptedAgentHost()
  host.hello = { completionTriggerCharacters: triggers }
  host.answers.completions = (params) => {
    // As Labby reads it: a name with spaces is in quotes, and ends at the cursor without a second one.
    const { text, offset } = params as unknown as { text: string; offset: number }
    const word = /(?:^|\s)@([^\s"]\S*|)$/.exec(text.slice(0, offset)) ?? /(?:^|\s)@"([^"\n]*)$/.exec(text.slice(0, offset))
    if (!word) return { items: [] }
    const typed = word[1].toLowerCase()
    const quoted = text[offset - word[1].length - 1] === '"'
    const start = offset - word[1].length - (quoted ? 2 : 1)
    const end = quoted && text[offset] === '"' ? offset + 1 : offset
    return { items: items.filter(({ label }) => label.toLowerCase().includes(typed)).map((attachment) => ({ insertText: /\s/.test(attachment.label) ? `@"${attachment.label}"` : `@${attachment.label}`, rangeStart: start, rangeEnd: end, attachment })) }
  }
  prepare(host)
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  __setPhoenixHostForTests(phoenix)
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability/>)
  t.after(async () => {
    await view.unmount()
    await phoenix.shutdown()
    __setPhoenixHostForTests(undefined)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  })
  const settle = (ms = 40) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  const field = () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
  const press = async (label: string) => {
    const button = [...document.querySelectorAll<HTMLButtonElement>('button')].find((entry) => (entry.getAttribute('aria-label') ?? entry.textContent?.trim()) === label)
    assert.ok(button, `no button ${label}`)
    await act(async () => button.click())
    await settle()
  }
  await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await settle()
  await press('Switch Phoenix thread')
  await press('Shared chat')
  return {
    host, settle, field, press,
    write: async (text: string) => {
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(field(), text)
        field().setSelectionRange(text.length, text.length)
        field().dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
      })
      await settle()
    },
    enter: async () => {
      await act(async () => { field().dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Enter' }) as unknown as Event) })
      await settle()
    },
    alert: () => document.querySelector('.phoenix-composer [role=alert]')?.textContent ?? '',
    options: () => [...document.querySelectorAll('[role=listbox] [role=option]')].map((option) => option.textContent),
    chips: () => [...document.querySelectorAll('.phoenix-mention')].map((chip) => chip.textContent),
    sentWith: () => [...document.querySelectorAll('.phoenix-sent-with li')].map((chip) => chip.textContent),
    said: () => (host.dispatched.at(-1)?.action.message as { text: string; attachments?: unknown[] } | undefined),
  }
}

test('“@” lists files, folders and earlier chats, and what is picked goes with the message', async (t) => {
  const chat = await openChat(t)
  await chat.write('explain @')
  assert.deepEqual(chat.options(), ['src/main.rsfile', 'srcfolder', 'Earlier talkchat'])
  await chat.write('explain @main')
  assert.deepEqual(chat.options(), ['src/main.rsfile'])
  await act(async () => document.querySelector<HTMLElement>('[role=option]')?.click())
  await chat.settle()
  assert.equal(chat.field().value, 'explain @src/main.rs ')
  assert.deepEqual(chat.chips(), ['src/main.rs'])
  await chat.write('explain @src/main.rs like in @ear')
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.chips()], ['explain @src/main.rs like in @"Earlier talk" ', ['src/main.rs', 'Earlier talk']])
  await chat.enter()
  assert.deepEqual(chat.said(), { text: 'explain @src/main.rs like in @"Earlier talk"', origin: { kind: 'user' }, attachments: [MAIN, EARLIER] })
  assert.deepEqual([chat.field().value, chat.chips(), chat.sentWith()], ['', [], ['src/main.rs', 'Earlier talk']])
  chat.host.take()
  await chat.settle(150)
  assert.deepEqual(chat.sentWith(), ['src/main.rs', 'Earlier talk'], 'as the host has it')
})

test('taking the name out of the text or pressing its chip takes the attachment away', async (t) => {
  const chat = await openChat(t)
  await chat.write('see @src/m')
  await chat.enter()
  await chat.write('see @src/main.rs and @src')
  assert.deepEqual(chat.chips(), ['src/main.rs'])
  await chat.write('see @src/main.r')
  assert.deepEqual(chat.chips(), [])
  await chat.write('see @src/m')
  await chat.enter()
  await chat.press('Remove src/main.rs from this message')
  assert.deepEqual([chat.field().value, chat.chips()], ['see ', []])
  assert.equal(document.activeElement === chat.field(), true)
  await chat.press('Send message')
  assert.deepEqual(chat.said(), { text: 'see', origin: { kind: 'user' } })
})

test('a folder that is picked can go on with what is in it', async (t) => {
  const chat = await openChat(t)
  await chat.write('see @sr')
  await act(async () => [...document.querySelectorAll<HTMLElement>('[role=option]')].find((option) => option.textContent === 'srcfolder')?.click())
  await chat.settle()
  assert.deepEqual([chat.field().value, chat.field().selectionStart, chat.chips()], ['see @src', 8, ['src']])
  await chat.write('see @src/')
  assert.deepEqual([chat.options(), chat.chips()], [['src/main.rsfile'], []])
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.field().selectionStart, chat.chips()], ['see @src/main.rs ', 17, ['src/main.rs']])
})

test('a name that is typed in full is still picked, once', async (t) => {
  const chat = await openChat(t)
  await chat.write('@src/main.rs')
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.chips(), chat.host.dispatched.length], ['@src/main.rs ', ['src/main.rs'], 0])
  await chat.enter()
  assert.deepEqual(chat.said()?.attachments, [MAIN])
})

test('a message with a chat that the host refuses comes back with what it named', async (t) => {
  const chat = await openChat(t)
  await chat.write('go on with @ear')
  await chat.enter()
  await chat.enter()
  await chat.write('newer words')
  chat.host.take('chat not found: ahp-chat:/s2')
  await chat.settle(100)
  assert.match(document.querySelector('.phoenix-composer [role=alert]')?.textContent ?? '', /refused the turn: chat not found/)
  assert.deepEqual([chat.field().value, chat.chips()], ['go on with @"Earlier talk"\nnewer words', ['Earlier talk']])
})

test('an answer for an older word does not replace what is typed since', async (t) => {
  const chat = await openChat(t)
  const answer = chat.host.answers.completions
  let late = () => {}
  chat.host.answers.completions = (params) => new Promise((resolve) => { late = () => resolve(answer(params)) })
  await chat.write('@m')
  chat.host.answers.completions = answer
  await chat.write('@ear')
  late()
  await chat.settle()
  assert.deepEqual(chat.options(), ['Earlier talkchat'])
  await chat.enter()
  assert.equal(chat.field().value, '@"Earlier talk" ')
})

test('a host that does not announce “@” is not asked, and the composer does not offer it', async (t) => {
  const chat = await openChat(t, { triggers: ['/'] })
  await chat.write('see @src')
  assert.deepEqual([chat.options(), chat.host.requests.filter(({ method }) => method === 'completions')], [[], []])
  assert.equal(chat.field().placeholder, 'Ask a follow-up, / for commands')
})

test('Enter takes a file by its name alone, and leaves a word that a name only contains', async (t) => {
  const chat = await openChat(t)
  await chat.write('explain @main')
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.chips(), chat.host.dispatched.length], ['explain @src/main.rs ', ['src/main.rs'], 0])
  await chat.write('explain @ain')
  assert.deepEqual(chat.options(), ['src/main.rsfile'])
  await chat.enter()
  assert.deepEqual(chat.said(), { text: 'explain @ain', origin: { kind: 'user' } })
})

test('a name with spaces is completed in quotes, and a folder goes on inside them', async (t) => {
  const items = [{ type: 'resource', uri: 'file:///work/my%20docs', label: 'my docs', displayKind: 'directory' }, { type: 'resource', uri: 'file:///work/my%20docs/a%20b.txt', label: 'my docs/a b.txt', displayKind: 'document' }]
  const chat = await openChat(t, { items })
  await chat.write('see @"my d')
  assert.deepEqual(chat.options(), ['my docsfolder', 'my docs/a b.txtfile'])
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.chips()], ['see @"my docs"', ['my docs']])
  await chat.write('see @"my docs"/')
  assert.deepEqual([chat.field().value, chat.field().selectionStart, chat.chips()], ['see @"my docs/"', 14, []])
  assert.deepEqual(chat.options(), ['my docs/a b.txtfile'])
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.chips()], ['see @"my docs/a b.txt" ', ['my docs/a b.txt']])
})

test('a name that could read as another one shows its hidden characters', async (t) => {
  const chat = await openChat(t, { items: [{ type: 'resource', label: 'a\u202esr.exe' }] })
  await chat.write('@a')
  assert.deepEqual(chat.options(), ['a[U+202E]sr.exe'])
  await chat.enter()
  assert.deepEqual(chat.chips(), ['a[U+202E]sr.exe'])
  assert.equal(document.querySelector('.phoenix-mention')?.getAttribute('aria-label'), 'Remove a[U+202E]sr.exe from this message')
  await chat.write(`${chat.field().value}please`)
  await chat.enter()
  assert.deepEqual(chat.sentWith(), ['a[U+202E]sr.exe'])
  assert.equal(document.querySelector('.phoenix-sent-with li')?.getAttribute('title'), 'a[U+202E]sr.exe')
})

test('“@” is offered only where there is a chat to complete it', async (t) => {
  const chat = await openChat(t)
  assert.match(chat.field().placeholder, /@ for files and chats/)
  await chat.press('Switch Phoenix thread')
  await chat.press('+New')
  assert.equal(chat.field().placeholder, 'Ask a follow-up, / for commands')
})

for (const back of [false, true]) test(`guidance that the host refuses after another chat was opened ${back ? 'comes back to its own chat, which is open again' : 'waits in its own chat'}`, async (t) => {
  const chat = await openChat(t, { prepare: (host) => {
    host.sessions.push({ resource: 'ahp-session:/s3', title: 'Another chat', provider: 'claude', status: 1 })
    host.chat['ahp-chat:/s1'] = { activeTurn: { id: 't1', startedAt: '2026-12-19T10:00:00.000Z', message: { text: 'go', origin: { kind: 'user' } }, responseParts: [] } }
  } })
  await chat.write('use @ear')
  await chat.enter()
  await chat.press('Steer Phoenix')
  assert.equal(chat.host.dispatched.at(-1)?.action.type, 'chat/pendingMessageSet')
  await chat.press('Switch Phoenix thread')
  await chat.press('Another chat')
  await chat.write('for this one')
  if (!back) {
    chat.host.take('chat not found: ahp-chat:/s2')
    await chat.settle(100)
    assert.deepEqual([chat.field().value, chat.alert()], ['for this one', ''])
  }
  await chat.press('Switch Phoenix thread')
  await chat.press('Shared chat')
  if (back) {
    chat.host.take('chat not found: ahp-chat:/s2')
    await chat.settle(100)
  }
  assert.deepEqual([chat.field().value, chat.chips()], ['use @"Earlier talk"\nfor this one', ['Earlier talk']])
  assert.match(chat.alert(), /refused this message: chat not found/)
  assert.equal(chat.host.watched('ahp-chat:').join(), 'ahp-chat:/s1')
})

test('guidance that the host refuses while another chat is still opening is not lost', async (t) => {
  const chat = await openChat(t, { prepare: (host) => {
    host.sessions.push({ resource: 'ahp-session:/s3', title: 'Another chat', provider: 'claude', status: 1 })
    host.mute.push('ahp-session:/s3')
    host.chat['ahp-chat:/s1'] = { activeTurn: { id: 't1', startedAt: '2026-12-19T10:00:00.000Z', message: { text: 'go', origin: { kind: 'user' } }, responseParts: [] } }
  } })
  await chat.write('use @ear')
  await chat.enter()
  await chat.press('Steer Phoenix')
  await chat.press('Switch Phoenix thread')
  await chat.press('Another chat')
  chat.host.take('chat not found: ahp-chat:/s2')
  await chat.settle(100)
  assert.deepEqual([chat.field().value, chat.alert()], ['', ''], 'the composer goes along to the chat that opens')
  await chat.press('Shared chat')
  assert.deepEqual([chat.field().value, chat.chips()], ['use @"Earlier talk"', ['Earlier talk']])
  assert.match(chat.alert(), /refused this message: chat not found/)
})

/** A stash with `files`, and what was asked of it. */
function serveStash(t: TestContext, files: Array<{ display_name: string; content_type?: string }>, content: () => Response | Promise<Response> = () => new Response('bytes')) {
  const had = { fetch: globalThis.fetch, FileReader: globalThis.FileReader, File: globalThis.File }
  t.after(() => { Object.assign(globalThis, had) })
  const asked: string[] = []
  Object.assign(globalThis, { FileReader: window.FileReader, File: window.File, fetch: async (input: unknown) => {
    const url = new URL(String(input), 'http://labby.test')
    asked.push(url.pathname + url.search)
    if (url.pathname.endsWith('/content')) return content()
    if (url.pathname !== '/v1/stash') return Response.json({}, { status: 404 })
    const query = (url.searchParams.get('query') ?? '').toLowerCase()
    return Response.json({ files: files.filter(({ display_name }) => display_name.toLowerCase().includes(query)).map((file) => ({ file_id: file.display_name, uri: `stash://me/files/${file.display_name}`, folder: 'shots', size_bytes: 5, created_at: 1, updated_at: 1, owned: true, ...file })), next_cursor: null })
  } })
  return asked
}
const option = (text: string) => [...document.querySelectorAll<HTMLElement>('[role=option]')].find((item) => item.textContent?.startsWith(text))!

test('files of the stash come after what the host offers, and a picture goes with the message itself', async (t) => {
  serveStash(t, [{ display_name: 'main.png', content_type: 'application/octet-stream' }])
  const chat = await openChat(t)
  await chat.write('see @main')
  assert.deepEqual(chat.options(), ['src/main.rsfile'], 'the host is not waited for')
  await chat.settle(250)
  assert.deepEqual(chat.options(), ['src/main.rsfile', 'main.pngshots · 5 BStash file'])
  await act(async () => option('main.png').click())
  await chat.settle()
  assert.deepEqual([chat.field().value, chat.chips()], ['see @main.png ', ['main.png']])
  await chat.press('Send message')
  await chat.settle(100)
  assert.deepEqual(chat.said(), { text: 'see @main.png', origin: { kind: 'user' }, attachments: [{ type: 'embeddedResource', label: 'main.png', data: 'Ynl0ZXM=', contentType: 'image/png' }] })
})

test('another file of the stash goes as a link, and taking its name out leaves nothing of it', async (t) => {
  const asked = serveStash(t, [{ display_name: 'the plan.pdf', content_type: 'application/pdf' }])
  const chat = await openChat(t, { items: [] })
  await chat.write('read @"the p')
  await chat.settle(250)
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.chips()], ['read @"the plan.pdf" ', ['the plan.pdf']])
  await chat.write('read ')
  assert.deepEqual(chat.chips(), [])
  await chat.write('read @the')
  await chat.settle(250)
  await chat.enter()
  await chat.enter()
  await chat.settle(100)
  assert.deepEqual(chat.said()?.attachments, [{ type: 'resource', uri: 'stash://me/files/the plan.pdf', label: 'the plan.pdf', displayKind: 'stash', contentType: 'application/pdf' }])
  assert.ok(!asked.some((path) => path.endsWith('/content')))
})

test('a file of the stash that cannot be read gives the message back with its name', async (t) => {
  serveStash(t, [{ display_name: 'notes.md' }], () => Response.json({ kind: 'not_found', message: 'gone' }, { status: 404 }))
  const chat = await openChat(t, { items: [] })
  await chat.write('read @notes')
  await chat.settle(250)
  await chat.enter()
  await chat.enter()
  await chat.settle(100)
  assert.match(chat.alert(), /could not read notes\.md from the stash/)
  assert.deepEqual([chat.field().value, chat.chips(), chat.host.dispatched.length], ['read @notes.md', ['notes.md'], 0])
})

test('a message whose chat is left while its file is read is not sent, and is there again with the chat', async (t) => {
  let answer: (response: Response) => void = () => {}
  serveStash(t, [{ display_name: 'notes.md' }], () => new Promise((resolve) => { answer = resolve }))
  const chat = await openChat(t, { items: [] })
  await chat.write('read @notes')
  await chat.settle(250)
  await chat.enter()
  await chat.enter()
  await chat.press('Switch Phoenix thread')
  await chat.press('+New')
  await act(async () => answer(new Response('bytes')))
  await chat.settle(100)
  assert.deepEqual([chat.host.dispatched.length, chat.field().value], [0, ''])
  await chat.press('Switch Phoenix thread')
  await chat.press('Shared chat')
  assert.match(chat.alert(), /left before the message could go/)
  assert.deepEqual([chat.field().value, chat.chips()], ['read @notes.md', ['notes.md']])
})

test('the first message of a chat can name a file of the stash', async (t) => {
  serveStash(t, [{ display_name: 'the plan.pdf', content_type: 'application/pdf' }])
  const chat = await openChat(t)
  await chat.press('Switch Phoenix thread')
  await chat.press('+New')
  await chat.write('read @the')
  await chat.settle(250)
  assert.equal(chat.options().length, 1, 'the host offers nothing without a chat')
  await chat.enter()
  assert.deepEqual([chat.field().value, chat.chips()], ['read @"the plan.pdf" ', ['the plan.pdf']])
})

test('a stash that fails leaves what the host offers as it is, and one that is not there is asked once', async (t) => {
  const had = globalThis.fetch
  t.after(() => { globalThis.fetch = had })
  let asked = 0
  let status = 500
  globalThis.fetch = async (input) => { if (String(input).startsWith('/v1/stash')) asked += 1; return Response.json({ message: 'no' }, { status }) }
  const chat = await openChat(t)
  await chat.write('see @m')
  await chat.settle(250)
  assert.deepEqual([chat.options(), chat.alert(), asked], [['src/main.rsfile'], '', 1])
  status = 404
  for (const text of ['see @ma', 'see @mai']) { await chat.write(text); await chat.settle(250) }
  assert.deepEqual([chat.options(), asked], [['src/main.rsfile'], 2])
})

test('the arrow keys tell a file of the stash from one of the host with the same name', async (t) => {
  serveStash(t, [{ display_name: 'a.pdf', content_type: 'application/pdf' }])
  const chat = await openChat(t, { items: [{ type: 'resource', label: 'a.pdf' }] })
  await chat.write('@a')
  await chat.settle(250)
  await act(async () => { chat.field().dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'ArrowDown' }) as unknown as Event) })
  assert.match(document.querySelector('[role=option][aria-selected=true]')?.textContent ?? '', /Stash file/)
  await chat.enter()
  await chat.enter()
  await chat.settle(100)
  assert.equal((chat.said()?.attachments?.[0] as { uri?: string }).uri, 'stash://me/files/a.pdf')
})
