import assert from 'node:assert/strict'
import test, { type TestContext } from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install'

installTestDom()
for (const name of ['HTMLInputElement', 'HTMLFormElement', 'NodeFilter'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: window[name] })
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
globalThis.ResizeObserver ??= class { observe() {} unobserve() {} disconnect() {} } as unknown as typeof ResizeObserver

const personal = { id: 'id-1', provider: 'claude', label: 'personal', is_default: true, created_at: '2026-12-01T09:00:00Z' }
const main = { id: 'p-1', provider: 'claude', label: 'main', accounts: ['id-1'], active: 'id-1', switch_at_limit: false }
const SECRET = 'made-up-secret'

// Each test is another person, so none starts with the text of the one before.
let people = 0

/** Opens Settings pages the way navigation does: each is a fresh mount, and leaving it is an unmount. */
async function settings(t: TestContext, reply: (action: string) => Response | Promise<Response> | undefined = () => undefined) {
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { __setBrowserSessionStateForTests: signIn } = await import('@/lib/auth/session-store')
  const as = (sub: string) => signIn({ status: 'authenticated', user: { sub }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  const sent: Array<{ action: string; params: unknown }> = []
  globalThis.fetch = async (url, init) => {
    const { action, params } = init?.body ? JSON.parse(String(init.body)) as { action?: string; params?: unknown } : {}
    const called = action ?? `${init?.method ?? 'GET'} ${url}`
    sent.push({ action: called, params })
    const answers: Record<string, unknown> = {
      'agent_host.accounts.list': [personal], 'agent_host.pools.list': [main], 'agent_host.devices.list': { devices: [] },
      'agent_host.relay.status': { name: 'main', machines: [], joined: null }, 'agent_host.devices.hosts': { hosts: [] },
      'agent_host.accounts.usage': { account_id: 'id-1', windows: [], message: 'not known yet' },
    }
    return await reply(called) ?? Response.json(answers[called] ?? { entries: [] })
  }
  as(`person-${people += 1}`)
  let leave: () => Promise<void> = async () => {}
  t.after(async () => { await leave(); globalThis.fetch = originalFetch; signIn({ status: 'unauthenticated' }) })
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  const element = <T extends HTMLElement>(id: string) => document.getElementById(id) as T | null
  return {
    as, sent, settle,
    leave: async () => { await leave(); leave = async () => {} },
    /** Leaves the open page and opens this one. */
    async go(page: React.ReactElement) {
      await leave()
      const view = await renderClient(page)
      leave = async () => { await view.unmount() }
      await settle()
    },
    value: (id: string) => element<HTMLInputElement>(id)?.value,
    element,
    async type(id: string, value: string) {
      const input = element<HTMLInputElement>(id)
      assert.ok(input, id)
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(input, value)
        input.dispatchEvent(new Event('input', { bubbles: true }))
        input.dispatchEvent(new Event('change', { bubbles: true }))
      })
    },
    async click(name: string) {
      const found = [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name)
      assert.ok(found, `no button named ${name}`)
      await act(async () => found.click())
      await settle()
    },
    async submit(id: string) {
      await act(async () => { element(id)!.closest('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
      await settle()
    },
  }
}

const accounts = async () => { const { AgentAccountsSettingsPage } = await import('./agent-accounts-settings-page'); return <AgentAccountsSettingsPage /> }
const devices = async () => { const { DevicesSettingsPage } = await import('./devices-settings-page'); return <DevicesSettingsPage /> }
const users = async () => { const { AllowedUsersPanel } = await import('@/components/allowed-users-panel'); return <AllowedUsersPanel /> }

test('what is typed in a Settings form is there after another page was open', async (t) => {
  const page = await settings(t)
  await page.go(await accounts())
  await page.type('agent-account-label', 'work')
  await page.click('Edit Claude pool main')
  await page.type('agent-pool-label', 'evening')
  await page.click('Add a machine')
  await page.type('agent-machine-name', 'laptop')
  await page.go(await devices())
  await page.type('device-ssh', 'me@build.example.com')
  await page.type('device-name', 'builder')
  await page.go(await users())
  await page.type('allowed-email-input', 'new@example.com')

  await page.go(await accounts())
  assert.deepEqual([page.value('agent-account-label'), page.value('agent-pool-label'), page.value('agent-machine-name')], ['work', 'evening', 'laptop'])
  assert.equal(document.activeElement, document.body, 'a form that was open before takes no focus')
  await page.go(await devices())
  assert.deepEqual([page.value('device-ssh'), page.value('device-name')], ['me@build.example.com', 'builder'])
  await page.go(await users())
  assert.equal(page.value('allowed-email-input'), 'new@example.com')

  page.as('someone-else')
  await page.go(await accounts())
  assert.deepEqual([page.value('agent-account-label'), page.value('agent-pool-label'), page.value('agent-machine-name')], ['', undefined, undefined])
  assert.equal(window.localStorage.length + window.sessionStorage.length, 0)
})

test('no token, join code or permission is kept, also when it was pasted into the field next to it', async (t) => {
  const page = await settings(t)
  await page.go(await accounts())
  await page.type('agent-account-label', 'work')
  await page.click('Paste a token instead')
  await page.type('agent-account-token', SECRET)
  await page.click('Join another Labby')
  await page.type('agent-join-code', SECRET)
  await page.type('agent-join-address', 'https://main.example')
  await act(async () => page.element('agent-join-opens-chats')!.click())
  assert.equal(page.element('agent-join-opens-chats')!.getAttribute('aria-checked'), 'true')

  await page.go(await accounts())
  assert.deepEqual([page.value('agent-account-label'), page.value('agent-account-token')], ['work', ''])
  assert.deepEqual([page.value('agent-join-address'), page.value('agent-join-code')], ['https://main.example', ''])
  assert.equal(page.element('agent-join-opens-chats')!.getAttribute('aria-checked'), 'false')

  await page.type('agent-account-label', 'sk-ant-made-up')
  await page.type('agent-join-address', `https://main.example/#relay=${SECRET}`)
  await page.go(await accounts())
  assert.deepEqual([page.value('agent-account-label'), page.value('agent-join-address')], ['', undefined])
})

test('a form that was saved or cancelled is not kept, also when its answer comes after the page was left', async (t) => {
  let answer: (response: Response) => void = () => {}
  const page = await settings(t, (action) => action.startsWith('POST') || action === 'agent_host.relay.invite' ? new Promise<Response>((resolve) => { answer = resolve }) : undefined)
  await page.go(await accounts())
  await page.click('Edit Claude pool main')
  await page.type('agent-pool-label', 'evening')
  await page.click('Cancel')
  await page.click('Add a machine')
  await page.type('agent-machine-name', 'laptop')
  await page.submit('agent-machine-name')
  await page.go(await users())
  answer(Response.json({ code: 'made-up', machine: 'laptop', expires_at: new Date(Date.now() + 60_000).toISOString() }))
  await page.settle()
  await page.type('allowed-email-input', 'new@example.com')
  await page.submit('allowed-email-input')
  await page.go(await accounts())
  answer(Response.json({ entry: { email: 'new@example.com', role: 'member' } }))
  await page.settle()
  assert.deepEqual([page.value('agent-pool-label'), page.value('agent-machine-name')], [undefined, undefined])
  await page.go(await users())
  assert.equal(page.value('allowed-email-input'), '')
})
