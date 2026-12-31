import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { installPhoenixTestHost, phoenixTestHost } from '../../lib/testing/phoenix-test-host.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
installPhoenixTestHost()

const pause = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)) })

/** The panel with the chat “Old chat” listed; its agent is Claude. */
async function openPanel(sendFails = false) {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const original = { ...phoenixTestHost }
  const sent: Array<[string, string]> = []
  const sentWith: string[][] = []
  const renamed: string[] = []
  const session = (id: string) => ({ session_id: id, status: 'ready', provider: 'claude', messages: [{ role: 'user' as const, text: 'first question' }, { role: 'assistant' as const, text: 'first answer' }], running: false })
  Object.assign(phoenixTestHost, {
    status: async () => ({ available: true, capabilities: { turn_lifecycle: ['interrupt', 'steer'] } }),
    models: async () => ({ models: ['claude', 'codex'].map((id) => ({ id, model: id, displayName: id === 'claude' ? 'Claude' : 'Codex', description: '', isDefault: id === 'claude' })) }),
    list: async () => ({ sessions: [{ session_id: 'old', title: 'Old chat', preview: '', model: 'claude', message_count: 1, turn_status: 'ready' }] }),
    agentOf: () => 'claude',
    read: async (id: string) => session(id),
    start: async () => session('new'),
    send: async (id: string, text: string, attachments: Array<{ name: string }> = []) => { if (sendFails) throw new Error('refused'); sent.push([id, text]); sentWith.push(attachments.map(({ name }) => name)); return session(id) },
    rename: async (id: string, title: string) => { renamed.push(title); return { session_id: id, title, preview: '', message_count: 1, turn_status: 'ready' } },
  })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability/>)
  await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await pause()
  const field = () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
  const button = (scope: string, label: string) => [...document.querySelectorAll<HTMLElement>(`${scope} button`)].find((entry) => entry.textContent?.endsWith(label))
  const click = async (element: Element | null | undefined) => { assert.ok(element); await act(async () => (element as HTMLElement).click()); await pause() }
  const type = async (element: HTMLInputElement | HTMLTextAreaElement, text: string) => act(async () => {
    const prototype = element.tagName === 'INPUT' ? window.HTMLInputElement.prototype : window.HTMLTextAreaElement.prototype
    Object.getOwnPropertyDescriptor(prototype, 'value')!.set!.call(element, text)
    element.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
  })
  return {
    sent, sentWith, renamed, field, button, click, type,
    attach: async (name: string) => {
      const picker = document.querySelector<HTMLInputElement>('[aria-label="Attach image or file"]')!
      Object.defineProperty(picker, 'files', { configurable: true, value: [new window.File(['x'], name, { type: 'text/plain' })] })
      await act(async () => { picker.dispatchEvent(new window.Event('change', { bubbles: true }) as unknown as Event); await new Promise((resolve) => setTimeout(resolve, 50)) })
    },
    attached: () => [...document.querySelectorAll('[aria-label="Phoenix attachments"] button')].map((chip) => chip.textContent),
    title: () => document.querySelector('[title="Click to rename"]')?.textContent,
    editTitle: async (text: string) => {
      await click(document.querySelector('[title="Click to rename"]'))
      const input = document.querySelector<HTMLInputElement>('[aria-label="Conversation title"]')!
      await type(input, text)
      return input
    },
    openThreads: () => click(document.querySelector('[aria-label="Switch Phoenix thread"]')),
    openOldChat: async () => {
      await click(document.querySelector('[aria-label="Switch Phoenix thread"]'))
      await click(button('[aria-label="Phoenix threads"]', 'Old chat'))
    },
    send: async (text: string) => { await type(field(), text); await click(document.querySelector('[aria-label="Send message"]')) },
    close: async () => { await view.unmount(); Object.assign(phoenixTestHost, original); __setBrowserSessionStateForTests({ status: 'unauthenticated' }) },
  }
}

test('a suggested prompt leaves the message being written in the composer', async () => {
  for (const fails of [false, true]) {
    const panel = await openPanel(fails)
    try {
      await panel.type(panel.field(), 'half a thought')
      await panel.click(panel.button('[aria-label="Suggested prompts"]', 'Which servers are offline?'))
      if (!fails) assert.deepEqual(panel.sent, [['new', 'Which servers are offline?']])
      assert.equal(panel.field().value, fails ? 'Which servers are offline?\nhalf a thought' : 'half a thought')
      if (fails) continue
      await panel.send('half a thought')
      assert.equal(panel.field().value, '', 'a message that is sent leaves the composer')
    } finally { await panel.close() }
  }
})

test('a suggested prompt leaves the attachments of the message being written too', async (t) => {
  const had = globalThis.FileReader
  globalThis.FileReader = window.FileReader as never
  t.after(() => { globalThis.FileReader = had })
  const panel = await openPanel()
  try {
    await panel.type(panel.field(), 'look at this')
    await panel.attach('notes.txt')
    await panel.click(panel.button('[aria-label="Suggested prompts"]', 'Which servers are offline?'))
    assert.deepEqual([panel.sentWith, panel.field().value, panel.attached()], [[[]], 'look at this', ['notes.txt ×']])
    await panel.send('look at this')
    assert.deepEqual([panel.sentWith, panel.attached()], [[[], ['notes.txt']], []])
  } finally { await panel.close() }
})

test('a message that is edited says what does not come along, until it is sent', async () => {
  const panel = await openPanel()
  try {
    await panel.openOldChat()
    await panel.click(document.querySelector('[aria-label="Edit message"]'))
    assert.equal(panel.field().value, 'first question')
    assert.match(document.body.textContent ?? '', /Earlier messages and attachments are not included/)
    await panel.click(document.querySelector('[aria-label="Send message"]'))
    assert.deepEqual(panel.sent, [['new', 'first question']])
    assert.doesNotMatch(document.body.textContent ?? '', /attachments are not included/)
  } finally { await panel.close() }
})

test('a new chat does not carry the name of the chat before it', async () => {
  const panel = await openPanel()
  try {
    await panel.openOldChat()
    assert.equal(panel.title(), 'Old chat')
    await panel.openThreads()
    await panel.click(panel.button('[aria-label="Phoenix threads"]', 'New'))
    assert.equal(panel.title(), 'Phoenix')
    await panel.openOldChat()
    await panel.click(document.querySelector('.phoenix-agent-button'))
    await panel.click([...document.querySelectorAll('.phoenix-agent-menu [role=radio]')].find((entry) => entry.textContent?.endsWith('Codex')))
    assert.equal(panel.title(), 'Old chat', 'the old chat is open until the message goes')
    await panel.send('hello')
    assert.deepEqual(panel.sent, [['new', 'hello']])
    assert.equal(panel.title(), 'Phoenix')
  } finally { await panel.close() }
})

test('a new chat does not show what went wrong in the chat before it', async () => {
  const panel = await openPanel(true)
  try {
    await panel.openOldChat()
    await panel.send('second question')
    assert.equal(document.querySelector('.phoenix-composer [role=alert]')?.textContent, 'refused')
    await panel.openThreads()
    await panel.click(panel.button('[aria-label="Phoenix threads"]', 'New'))
    assert.equal(document.querySelector('.phoenix-composer [role=alert]')?.textContent, undefined)
  } finally { await panel.close() }
})

test('Escape in the chat’s name brings the old name back', async () => {
  const panel = await openPanel()
  try {
    await panel.openOldChat()
    const input = await panel.editTitle('Half a na')
    await act(async () => { input.dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Escape' }) as unknown as Event) })
    await pause()
    assert.equal(panel.title(), 'Old chat')
    assert.deepEqual(panel.renamed, [])
    assert.ok(document.querySelector('[aria-label="Phoenix session"]'), 'the panel stays open')
  } finally { await panel.close() }
})
