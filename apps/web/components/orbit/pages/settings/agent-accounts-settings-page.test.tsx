import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install'

installTestDom()
Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
})

const MADE_UP_TOKEN = 'made-up-token-for-tests'
type Call = { url: string; action: string; params: Record<string, string> }
type Reply = (call: Call) => Response

const claude = { id: 'id-1', provider: 'claude', label: 'personal', is_default: true, created_at: '2026-12-01T09:00:00Z' }
const codex = { id: 'id-2', provider: 'codex', label: 'work', is_default: false, created_at: '2026-12-02T09:00:00Z' }

async function open(reply: Reply) {
  const calls: Call[] = []
  globalThis.fetch = async (url, init) => {
    const call = { url: String(url), ...JSON.parse(String(init?.body)) } as Call
    calls.push(call)
    return reply(call)
  }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { AgentAccountsSettingsPage } = await import('./agent-accounts-settings-page')
  const view = await renderClient(<AgentAccountsSettingsPage />)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  await settle()
  const button = (name: string) => [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name)
  return {
    ...view,
    calls,
    button,
    click: async (name: string) => {
      const found = button(name)
      assert.ok(found, `no button named ${name}`)
      await act(async () => found.click())
      await settle()
    },
    type: async (id: string, value: string) => {
      const input = document.getElementById(id) as HTMLInputElement
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(input, value)
        input.dispatchEvent(new Event('input', { bubbles: true }))
        input.dispatchEvent(new Event('change', { bubbles: true }))
      })
    },
    submit: async () => {
      await act(async () => { document.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
      await settle()
    },
    token: () => document.getElementById('agent-account-token') as HTMLInputElement,
  }
}

test('a Claude token goes to the server once and leaves the page', async () => {
  let listed: unknown[] = []
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json(listed)
    listed = [claude]
    return Response.json({ account: claude })
  })
  try {
    assert.match(page.container.textContent ?? '', /No accounts yet/)
    assert.equal(page.token().type, 'password')
    assert.equal(page.button('Add account')?.disabled, true)
    await page.type('agent-account-label', ' personal ')
    await page.type('agent-account-token', MADE_UP_TOKEN)
    assert.equal(page.button('Add account')?.disabled, false)
    await page.submit()
    const added = page.calls.find((call) => call.action === 'agent_host.accounts.add')
    assert.match(added?.url ?? '', /\/v1\/agent-host$/)
    assert.deepEqual(added?.params, { provider: 'claude', label: 'personal', token: MADE_UP_TOKEN })
    assert.equal(page.token().value, '')
    assert.doesNotMatch(document.body.innerHTML, new RegExp(MADE_UP_TOKEN))
    assert.match(page.container.textContent ?? '', /personal Default/)
  } finally { await page.unmount() }
})

test('a refused token says why and can be sent again', async () => {
  const page = await open((call) => call.action === 'agent_host.accounts.list'
    ? Response.json([])
    : Response.json({ kind: 'conflict', message: 'you already have a claude account named personal' }, { status: 409 }))
  try {
    await page.type('agent-account-label', 'personal')
    await page.type('agent-account-token', MADE_UP_TOKEN)
    await page.submit()
    assert.match(page.container.querySelector('[role=alert]')?.textContent ?? '', /already have a claude account/)
    assert.equal(page.button('Add account')?.disabled, false)
  } finally { await page.unmount() }
})

test('removing an account asks first', async () => {
  let listed = [claude, codex]
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json(listed)
    listed = [claude]
    return Response.json(codex)
  })
  try {
    await page.click('Remove Codex work')
    assert.equal(page.calls.some((call) => call.action === 'agent_host.accounts.remove'), false)
    await page.click('Remove account')
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.remove')?.params, { account_id: 'id-2' })
    assert.equal(page.button('Remove Codex work'), undefined)
    assert.ok(page.button('Remove Claude personal'))
  } finally { await page.unmount() }
})

test('checking and choosing a default act on that account', async () => {
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([claude, codex])
    if (call.action === 'agent_host.accounts.check') return Response.json({ account_id: 'id-2', ready: false, message: 'not signed in; run `codex login`' })
    return Response.json({ ...codex, is_default: true })
  })
  try {
    assert.equal(page.button('Make Claude personal the default'), undefined)
    await page.click('Check Codex work')
    assert.match(page.container.querySelector('[role=alert]')?.textContent ?? '', /not signed in/)
    await page.click('Make Codex work the default')
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.set_default')?.params, { account_id: 'id-2' })
  } finally { await page.unmount() }
})

test('a gateway without agent sessions says so and offers no form', async () => {
  const page = await open(() => new Response('', { status: 404 }))
  try {
    assert.match(page.container.querySelector('[role=alert]')?.textContent ?? '', /does not run agent sessions/)
    assert.equal(document.querySelector('form'), null)
  } finally { await page.unmount() }
})
