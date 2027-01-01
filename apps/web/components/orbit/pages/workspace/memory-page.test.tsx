import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install'

installTestDom()
Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const originalFetch = globalThis.fetch
test.afterEach(() => { globalThis.fetch = originalFetch })

type Call = { action: string; params: Record<string, unknown> }
type Fact = { id: string; text: string; at: string }
const fact = (id: string, text: string): Fact => ({ id, text, at: '2026-12-01T10:00:00.000Z' })
const refused = (kind: string, message: string, status: number) => Response.json({ kind, message }, { status })

/** A memory of one person, as the server keeps it. */
function server(facts: Fact[], reply: (call: Call) => Response | undefined = () => undefined) {
  const state = { facts, on: true, calls: [] as Call[] }
  const settings = () => ({ on: state.on, facts: state.facts.length, max_facts: 2000 })
  globalThis.fetch = async (_url, init) => {
    const call = JSON.parse(String(init?.body)) as Call
    state.calls.push(call)
    const own = reply(call)
    if (own) return own
    const { id, text, previous_text: previous, query, on } = call.params as Record<string, string> & { on?: boolean }
    const known = state.facts.find((one) => one.id === id)
    switch (call.action) {
      case 'memory.settings':
        if (typeof on === 'boolean') state.on = on
        return Response.json(settings())
      case 'memory.list': return Response.json({ facts: state.facts, next_before: null })
      case 'memory.search': return Response.json({ facts: state.facts.filter((one) => one.text.includes(query)) })
      case 'memory.save': {
        const made = fact(String(state.facts.length + 1), text)
        state.facts = [made, ...state.facts]
        return Response.json({ saved: true, fact: made })
      }
      case 'memory.edit':
        if (known?.text !== previous) return refused('conflict', 'The fact changed since you read it.', 409)
        state.facts = state.facts.map((one) => one.id === id ? { ...one, text } : one)
        return Response.json({ fact: { ...known, text } })
      case 'memory.forget':
        state.facts = state.facts.filter((one) => one.id !== id)
        return Response.json({ forgotten: true })
      default: throw new Error(`unexpected ${call.action}`)
    }
  }
  return state
}

async function open() {
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { MemoryPage } = await import('./memory-page')
  const view = await renderClient(<MemoryPage />)
  const settle = (ms = 20) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  await settle()
  const field = (label: string) => document.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[aria-label="${label}"]`)
  return {
    ...view,
    settle,
    field,
    text: () => view.container.textContent ?? '',
    alert: () => document.querySelector('[role=alert]')?.textContent ?? '',
    listed: () => [...view.container.querySelectorAll('li p')].map((item) => item.textContent),
    click: async (name: string) => {
      const found = [...document.querySelectorAll('button')].filter((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name).at(-1)
      assert.ok(found, `no button named ${name}`)
      await act(async () => found.click())
      await settle()
    },
    type: async (label: string, value: string) => {
      const input = field(label)
      assert.ok(input, `no field ${label}`)
      const proto = input.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype
      await act(async () => {
        Object.getOwnPropertyDescriptor(proto, 'value')!.set!.call(input, value)
        input.dispatchEvent(new Event('input', { bubbles: true }))
        input.dispatchEvent(new Event('change', { bubbles: true }))
      })
    },
    submit: async (label: string) => {
      await act(async () => { field(label)!.closest('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
      await settle()
    },
  }
}

const NEW = 'Something to remember'

test('a fact is added and found again', async () => {
  const memory = server([])
  const page = await open()
  try {
    assert.match(page.text(), /Nothing yet/)
    await page.type(NEW, '  Use pnpm, never npm ')
    await page.submit(NEW)
    assert.deepEqual(page.listed(), ['Use pnpm, never npm'])
    assert.match(page.text(), /1 memory/)
    assert.equal(page.field(NEW)?.value, '')

    await page.type('Search memories', 'billing')
    await page.settle(300)
    assert.match(page.text(), /Nothing fits this search/)
    assert.deepEqual(memory.calls.at(-1), { action: 'memory.search', params: { query: 'billing', limit: 10 } })
  } finally { await page.unmount() }
})

test('a refused secret stays in the field with the reason', async () => {
  server([], (call) => call.action === 'memory.save' ? refused('invalid_param', 'This looks like it holds a password.', 422) : undefined)
  const page = await open()
  try {
    await page.type(NEW, 'made-up words')
    await page.submit(NEW)
    assert.match(page.alert(), /looks like it holds a password/)
    assert.equal(page.field(NEW)?.value, 'made-up words')
  } finally { await page.unmount() }
})

test('an edit never overwrites a newer text unseen', async () => {
  const memory = server([fact('1', 'Deploy on Tuesday')])
  const page = await open()
  try {
    await page.click('Edit: Deploy on Tuesday')
    await page.type('Memory', 'Deploy on Friday')
    memory.facts = [fact('1', 'Deploy on Monday')]
    await page.submit('Memory')
    assert.match(page.alert(), /now says: “Deploy on Monday”/)
    assert.equal(page.field('Memory')?.value, 'Deploy on Friday')
    await page.submit('Memory')
    assert.deepEqual(page.listed(), ['Deploy on Friday'])
    assert.equal(memory.calls.at(-1)?.params.previous_text, 'Deploy on Monday')
  } finally { await page.unmount() }
})

test('an edit of a fact that was forgotten meanwhile is kept as a new one', async () => {
  const memory = server([fact('2', 'Keep'), fact('1', 'Deploy on Tuesday')], (call) => call.action === 'memory.edit' && !memory.facts.some((one) => one.id === call.params.id) ? refused('not_found', 'That fact was forgotten', 404) : undefined)
  const page = await open()
  try {
    await page.click('Edit: Deploy on Tuesday')
    await page.type('Memory', 'Deploy on Friday')
    memory.facts = [fact('2', 'Keep')]
    await page.submit('Memory')
    assert.match(page.alert(), /forgotten meanwhile/)
    assert.equal(page.field('Memory')?.value, 'Deploy on Friday')
    await page.submit('Memory')
    assert.deepEqual(page.listed(), ['Deploy on Friday', 'Keep'])
  } finally { await page.unmount() }
})

test('a fact is forgotten only after the question', async () => {
  const memory = server([fact('2', 'Keep'), fact('1', 'Drop')])
  const page = await open()
  try {
    await page.click('Forget: Drop')
    assert.equal(memory.facts.length, 2)
    await page.click('Forget')
    assert.deepEqual(page.listed(), ['Keep'])
    const sent = memory.calls.find((call) => call.action === 'memory.forget')
    assert.equal(sent?.params.id, '1')
    assert.equal(sent?.params.previous_text, 'Drop')
  } finally { await page.unmount() }
})

test('memory can be turned off, and its facts stay', async () => {
  server([fact('1', 'Keep')])
  const page = await open()
  try {
    await page.click('Turn off')
    assert.match(page.text(), /Memory is off/)
    assert.equal(page.field(NEW), null)
    assert.equal(page.field('Search memories'), null)
    assert.deepEqual(page.listed(), ['Keep'])
    await page.click('Turn on')
    assert.ok(page.field(NEW))
  } finally { await page.unmount() }
})

test('a list that could not be read is not shown as empty', async () => {
  let down = true
  server([fact('1', 'Keep')], (call) => down && call.action === 'memory.list' ? refused('service_unavailable', 'The store could not be read.', 503) : undefined)
  const page = await open()
  try {
    assert.match(page.alert(), /store could not be read/)
    assert.doesNotMatch(page.text(), /Nothing yet/)
    down = false
    await page.click('Retry')
    assert.deepEqual(page.listed(), ['Keep'])
  } finally { await page.unmount() }
})
