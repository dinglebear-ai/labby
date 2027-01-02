import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { installPhoenixTestHost, phoenixTestHost } from '../../lib/testing/phoenix-test-host.ts'
import type { PhoenixCompletion } from '../../lib/api/phoenix-completions.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
installPhoenixTestHost()

const CHAT = 'ahp-session:/1'
const pause = (ms = 5) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })

/** Answers as the agent host does: a leading `/`, names that start with the typed text before names that contain it. */
function complete(commands: string[], text: string, offset: number): PhoenixCompletion[] {
  const word = /^\/\S*/.exec(text)?.[0]
  if (!word || offset === 0 || offset > word.length) return []
  const typed = text.slice(1, offset).toLowerCase()
  const at = (name: string) => name.toLowerCase().indexOf(typed)
  return [...commands.filter((name) => at(name) === 0), ...commands.filter((name) => at(name) > 0)].map((name) => ({
    label: `/${name}`, detail: `about ${name}`, kind: 'command', insert: `/${name}${word.length === text.length ? ' ' : ''}`, start: 0, end: word.length,
  }))
}

/** Phoenix with a chat open on an agent that has `commands`. */
async function openChat(commands: string[], answer = async (text: string, offset: number) => complete(commands, text, offset)) {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const original = { ...phoenixTestHost }
  const sent: string[] = []
  const asked: Array<[string, string, number]> = []
  const session = { session_id: CHAT, status: 'ready', messages: [], running: false }
  Object.assign(phoenixTestHost, {
    status: async () => ({ available: true, capabilities: { turn_lifecycle: ['interrupt', 'steer'] } }),
    models: async () => ({ models: ['claude', 'codex'].map((id) => ({ id, model: id, displayName: id === 'claude' ? 'Claude' : 'Codex', description: '', isDefault: id === 'claude' })) }),
    list: async () => ({ sessions: [{ session_id: CHAT, title: 'Open chat', preview: '', model: 'claude', message_count: 0, turn_status: 'ready' }] }),
    agentOf: () => 'claude',
    read: async () => session,
    start: async () => session,
    send: async (_id: string, text: string) => { sent.push(text); return session },
    completions: async (id: string, text: string, offset: number) => { asked.push([id, text, offset]); return answer(text, offset) },
  })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability/>)
  await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await pause()
  const field = () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
  const click = async (element: Element | null | undefined) => { assert.ok(element); await act(async () => (element as HTMLElement).click()); await pause() }
  const type = async (text: string, cursor = text.length) => {
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(field(), text)
      field().setSelectionRange(cursor, cursor)
      field().dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
    })
  }
  const press = async (key: string, init: { isComposing?: boolean; keyCode?: number } = {}, target: Element = field()) => {
    const event = new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key, ...init })
    await act(async () => { target.dispatchEvent(event as unknown as Event) })
    await pause()
    return event.defaultPrevented
  }
  return {
    sent, asked, field, click, type, press,
    openThread: async () => {
      await click(document.querySelector('[aria-label="Switch Phoenix thread"]'))
      await click(document.querySelector('[aria-label="Phoenix threads"] button[aria-current], [aria-label="Phoenix threads"] .group\\/thread button'))
    },
    options: () => [...document.querySelectorAll('[role=listbox] [role=option] strong')].map((option) => option.textContent),
    chosen: () => document.querySelector('[role=option][aria-selected=true] strong')?.textContent,
    option: (label: string) => [...document.querySelectorAll('[role=option]')].find((option) => option.querySelector('strong')?.textContent === label),
    panel: () => document.querySelector('[aria-label="Phoenix session"]'),
    close: async () => { await view.unmount(); Object.assign(phoenixTestHost, original); __setBrowserSessionStateForTests({ status: 'unauthenticated' }) },
  }
}

for (const text of ['/compact', 'what is in /tmp', 'explain @src/auth.rs', '/usr/local/bin', '@']) {
  test(`Enter sends “${text}” as it was typed`, async () => {
    const chat = await openChat(['compact', 'compact-all', 'review'])
    try {
      await chat.openThread()
      await chat.type(text)
      await pause()
      await chat.press('Enter')
      assert.deepEqual(chat.sent, [text])
      assert.equal(chat.field().value, '')
    } finally { await chat.close() }
  })
}

test('the menu lists the commands of the open chat that match what was typed, and Enter inserts the first', async () => {
  const chat = await openChat(['web', 'Review', 'preview'])
  try {
    await chat.openThread()
    await chat.type('/')
    await pause()
    assert.deepEqual(chat.options(), ['/web', '/Review', '/preview'])
    assert.match(document.querySelector('[role=listbox]')?.textContent ?? '', /about web/)
    await chat.type('/re')
    await pause()
    assert.deepEqual(chat.options(), ['/Review', '/preview'])
    assert.equal(chat.chosen(), '/Review')
    assert.deepEqual(chat.asked, [[CHAT, '/', 1], [CHAT, '/re', 3]])
    await chat.press('Enter')
    assert.equal(chat.field().value, '/Review ')
    assert.deepEqual(chat.options(), [])
    assert.deepEqual(chat.sent, [])
    await chat.press('Enter')
    assert.deepEqual(chat.sent, ['/Review'])
  } finally { await chat.close() }
})

test('a finished command can be sent while longer ones are listed', async () => {
  const chat = await openChat(['web', 'web-search'])
  try {
    await chat.openThread()
    await chat.type('/web')
    await pause()
    assert.deepEqual(chat.options(), ['/web', '/web-search'])
    assert.equal(chat.chosen(), undefined)
    assert.match(document.querySelector('[role=listbox]')?.textContent ?? '', /↵ send/)
    await chat.click(chat.option('/web-search'))
    assert.equal(chat.field().value, '/web-search ')
    assert.ok(document.activeElement === chat.field(), 'typing goes on after a click')
  } finally { await chat.close() }
})

test('Escape closes the menu and keeps the message, which Enter then sends', async () => {
  const chat = await openChat(['review'])
  try {
    await chat.openThread()
    await chat.type('/re')
    await pause()
    assert.deepEqual(chat.options(), ['/review'])
    await chat.press('Escape')
    assert.ok(chat.panel(), 'the panel stays open')
    assert.deepEqual(chat.options(), [])
    assert.equal(chat.field().value, '/re')
    await chat.press('Enter')
    assert.deepEqual(chat.sent, ['/re'])
    await chat.type('/rev')
    await pause()
    assert.deepEqual(chat.options(), ['/review'], 'typing brings the menu back')
  } finally { await chat.close() }
})

test('a command completed before other text replaces its word alone and leaves the cursor after it', async () => {
  const chat = await openChat(['review'])
  try {
    await chat.openThread()
    await chat.type('/re the diff', 3)
    await pause()
    await chat.press('Enter')
    assert.equal(chat.field().value, '/review the diff')
    assert.equal(chat.field().selectionStart, '/review'.length)
  } finally { await chat.close() }
})

test('the menu follows the keys while the host is slow, and a late answer changes nothing', async () => {
  const waiting: Array<() => void> = []
  const commands = ['preview', 'review', 'web']
  const chat = await openChat(commands, (text, offset) => new Promise((resolve) => { waiting.push(() => resolve(complete(commands, text, offset))) }))
  const answer = async (index: number) => { await act(async () => waiting[index]()); await pause() }
  try {
    await chat.openThread()
    await chat.type('/')
    await answer(0)
    await chat.type('/re')
    assert.deepEqual(chat.options(), ['/review', '/preview'], 'what is listed still matches what was typed')
    await chat.type('/web')
    assert.equal(chat.chosen(), undefined, 'a finished command is not replaced')
    await answer(1)
    assert.deepEqual(chat.options(), ['/web'], 'the answer for /re came late')
    await chat.press('Enter')
    assert.deepEqual(chat.sent, ['/web'])
    await answer(2)
    assert.deepEqual(chat.options(), [])
  } finally { await chat.close() }
})

test('a message is sent as typed when the host fails, has not answered, or there is no chat to ask about', async () => {
  for (const [answer, open] of [
    [async () => { throw new Error('The agent service connection closed') }, true],
    [() => new Promise<PhoenixCompletion[]>(() => undefined), true],
    [async () => complete(['ship'], '/', 1), false],
  ] as const) {
    const chat = await openChat([], answer)
    try {
      if (open) await chat.openThread()
      await chat.type('/')
      await pause()
      assert.deepEqual(chat.options(), [])
      assert.equal(chat.asked.length, open ? 1 : 0)
      await chat.press('Enter')
      assert.deepEqual(chat.sent, ['/'])
      assert.doesNotMatch(chat.panel()?.textContent ?? '', /connection closed/)
    } finally { await chat.close() }
  }
})

test('the open chat’s commands are not offered for a message that starts a chat with another agent', async () => {
  const chat = await openChat(['review'])
  try {
    await chat.openThread()
    await chat.type('/re')
    await pause()
    assert.deepEqual(chat.options(), ['/review'])
    await chat.click(document.querySelector('.phoenix-agent-button'))
    await chat.click([...document.querySelectorAll('.phoenix-agent-menu [role=radio]')].find((entry) => entry.textContent?.endsWith('Codex')))
    assert.deepEqual(chat.options(), [])
  } finally { await chat.close() }
})

test('Enter completes only what goes on from the typed word, and sends the message when every match merely contains it', async () => {
  const chat = await openChat(['fetch-docs', 'release'])
  try {
    await chat.openThread()
    await chat.type('/etc')
    await pause()
    assert.deepEqual(chat.options(), ['/fetch-docs'], 'the host lists names that contain the word')
    assert.equal(chat.chosen(), undefined)
    await chat.press('Enter')
    assert.deepEqual(chat.sent, ['/etc'])
    await chat.type('/review', 3)
    await pause()
    assert.deepEqual(chat.options(), ['/release'], 'the host looks at the word up to the cursor')
    await chat.press('Enter')
    assert.deepEqual(chat.sent, ['/etc', '/review'])
  } finally { await chat.close() }
})

test('the arrow keys mark any listed item for Enter, and go round at the ends', async () => {
  const chat = await openChat(['web', 'web-search', 'cobweb'])
  const marked = () => {
    const id = chat.field().getAttribute('aria-activedescendant')
    return id ? document.getElementById(id)?.querySelector('strong')?.textContent : undefined
  }
  try {
    await chat.openThread()
    assert.equal(chat.field().getAttribute('aria-controls'), null)
    await chat.type('/web')
    await pause()
    assert.ok(document.querySelector('[role=listbox]')?.id)
    assert.equal(chat.field().getAttribute('aria-controls'), document.querySelector('[role=listbox]')?.id)
    assert.equal(marked(), undefined, 'the word is an item in full')
    for (const [key, label] of [['ArrowDown', '/web'], ['ArrowDown', '/web-search'], ['ArrowDown', '/cobweb'], ['ArrowDown', '/web'], ['ArrowUp', '/cobweb']]) {
      assert.equal(await chat.press(key), true, 'the cursor stays')
      assert.equal(marked(), label)
      assert.equal(chat.chosen(), label)
    }
    await chat.type('/we')
    await pause()
    assert.equal(marked(), '/web', 'typing starts again from the first match')
    await chat.press('ArrowUp')
    await chat.press('Enter')
    assert.equal(chat.field().value, '/cobweb ')
    assert.deepEqual(chat.sent, [])
    assert.equal(await chat.press('ArrowUp'), false, 'without a menu the arrows move the cursor')
  } finally { await chat.close() }
})

test('Escape on an item closes the menu alone and goes back to the message', async () => {
  const chat = await openChat(['review'])
  try {
    await chat.openThread()
    await chat.type('/re')
    await pause()
    const option = chat.option('/review') as HTMLElement
    option.focus()
    await act(async () => { option.dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Escape' }) as unknown as Event) })
    assert.ok(chat.panel(), 'the panel stays open')
    assert.deepEqual(chat.options(), [])
    assert.ok(document.activeElement === chat.field(), 'Escape returns focus to the message field')
    assert.equal(chat.field().value, '/re')
  } finally { await chat.close() }
})

test('a word that already is what an item inserts is sent, whatever the item is called', async () => {
  const chat = await openChat([], async (text, offset) => text.startsWith('@') ? [{ label: 'auth.rs', detail: '', kind: 'document', insert: '@src/auth.rs', start: 0, end: offset }] : [])
  try {
    await chat.openThread()
    await chat.type('@src')
    await pause()
    assert.equal(document.querySelector('[role=listbox]')?.getAttribute('aria-label'), 'Phoenix mentions')
    await chat.press('Enter')
    assert.equal(chat.field().value, '@src/auth.rs')
    await chat.type('')
    await chat.type('@src/auth.rs')
    await pause()
    await chat.press('Enter')
    assert.deepEqual(chat.sent, ['@src/auth.rs'])
  } finally { await chat.close() }
})

// Safari ends the composition before its last key, and marks that key only with 229.
for (const [name, composing] of [['during a composition', { isComposing: true, keyCode: 229 }], ['marked only as composing', { isComposing: true }], ['that ends a composition', { keyCode: 229 }]] as const) {
  test(`Enter ${name} does not send, and the next Enter does`, async () => {
    const chat = await openChat([])
    try {
      await chat.openThread()
      await chat.type('日本語')
      assert.equal(await chat.press('Enter', composing), false, 'the key stays with the input method')
      assert.deepEqual(chat.sent, [])
      assert.equal(chat.field().value, '日本語')
      await chat.press('Enter')
      assert.deepEqual(chat.sent, ['日本語'])
    } finally { await chat.close() }
  })

  test(`a key ${name} leaves the menu, the panel and the chat name as they are`, async () => {
    const chat = await openChat(['compact', 'compact-all'])
    try {
      await chat.openThread()
      await chat.type('/com')
      await pause()
      for (const key of ['ArrowDown', 'Enter', 'Escape']) {
        assert.equal(await chat.press(key, composing), false, key)
        assert.equal(chat.field().value, '/com', key)
        assert.equal(chat.chosen(), '/compact', key)
        assert.ok(chat.panel(), key)
      }
      await chat.click(document.querySelector('[title="Click to rename"]'))
      const title = () => document.querySelector('[aria-label="Conversation title"]')
      for (const key of ['Enter', 'Escape']) {
        await chat.press(key, composing, title()!)
        assert.ok(title(), `${key} keeps the name open`)
      }
      await chat.press('Escape', {}, title()!)
      assert.ok(!title())
      assert.ok(chat.panel())
    } finally { await chat.close() }
  })
}
