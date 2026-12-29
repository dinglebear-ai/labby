import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { scriptedAgentHost } from '../../lib/testing/agent-host-script.ts'
import { PhoenixAgentHost, __setPhoenixHostForTests } from '../../lib/api/phoenix-agent-host.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

const MAIN = { type: 'resource', uri: 'file:///work/src/main.rs', label: 'src/main.rs', displayKind: 'document' }
const FOLDER = { type: 'resource', uri: 'file:///work/src', label: 'src', displayKind: 'directory' }
const EARLIER = { type: 'chat', resource: 'ahp-chat:/s2', label: 'Earlier talk' }

/** Phoenix on a chat whose host offers a file, a folder and a chat for a word that starts with “@”. */
async function openChat(t: TestContext, triggers = ['/', '@']) {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const host = scriptedAgentHost()
  host.hello = { completionTriggerCharacters: triggers }
  host.answers.completions = (params) => {
    const { text, offset } = params as unknown as { text: string; offset: number }
    const start = text.lastIndexOf('@', offset - 1)
    const typed = text.slice(start + 1, offset).toLowerCase()
    return { items: [MAIN, FOLDER, EARLIER].filter(({ label }) => label.toLowerCase().includes(typed)).map((attachment) => ({ insertText: `@${attachment.label}`, rangeStart: start, rangeEnd: offset, attachment })) }
  }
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
  assert.deepEqual([chat.field().value, chat.chips()], ['explain @src/main.rs like in @Earlier talk ', ['src/main.rs', 'Earlier talk']])
  await chat.enter()
  assert.deepEqual(chat.said(), { text: 'explain @src/main.rs like in @Earlier talk', origin: { kind: 'user' }, attachments: [MAIN, EARLIER] })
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
  assert.deepEqual([chat.field().value, chat.chips()], ['go on with @Earlier talk\nnewer words', ['Earlier talk']])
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
  assert.equal(chat.field().value, '@Earlier talk ')
})

test('a host that does not announce “@” is not asked, and the composer does not offer it', async (t) => {
  const chat = await openChat(t, ['/'])
  await chat.write('see @src')
  assert.deepEqual([chat.options(), chat.host.requests.filter(({ method }) => method === 'completions')], [[], []])
  assert.equal(chat.field().placeholder, 'Ask a follow-up, / for commands')
})
