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

type Call = { url: string; action: string; params: Record<string, unknown> }
type Reply = (call: Call) => Response | undefined

const FINGERPRINT = 'SHA256:made-up-fingerprint'
const known = { host_key: { known: true }, signed_in: true }
const unknown = { host_key: { known: false, type: 'ssh-ed25519', fingerprint: FINGERPRINT }, signed_in: false }
const ready = { name: 'dev', ssh: 'dev', state: 'ready', online: true, version: '3.0.0' }

async function open(reply: Reply) {
  const calls: Call[] = []
  globalThis.fetch = async (url, init) => {
    const call = { url: String(url), ...JSON.parse(String(init?.body)) } as Call
    calls.push(call)
    const answer = reply(call)
    if (answer) return answer
    if (call.action === 'gateway.ssh_hosts.list') return Response.json(['dev'])
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: [] })
    if (call.action === 'agent_host.accounts.list') return Response.json([])
    throw new Error(`no reply for ${call.action}`)
  }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { DevicesSettingsPage } = await import('./devices-settings-page')
  const view = await renderClient(<DevicesSettingsPage />)
  const settle = (ms = 20) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  await settle()
  const button = (name: string) => [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name)
  return {
    ...view,
    settle,
    button,
    input: (id: string) => document.getElementById(id) as HTMLInputElement,
    text: () => view.container.textContent ?? '',
    alert: () => view.container.querySelector('[role=alert]')?.textContent ?? '',
    sent: (action: string) => calls.filter((call) => call.action === `agent_host.${action}`),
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
  }
}

const refused = (kind: string, message: string, status = 422) => Response.json({ kind, message }, { status })

test('a known host is added with nothing but its name, shows its step, then opens its accounts', async () => {
  let listed: unknown[] = []
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: listed })
    if (call.action === 'agent_host.devices.check') return Response.json(known)
    if (call.action === 'agent_host.devices.add') return Response.json({ name: 'dev', ssh: 'dev', state: 'installing', step: 'node' })
    return undefined
  })
  try {
    assert.match(page.text(), /No devices yet/)
    assert.deepEqual([...document.querySelectorAll('datalist option')].map((option) => option.getAttribute('value')), ['dev'])
    await page.type('device-ssh', ' dev ')
    await page.submit()
    assert.deepEqual(page.sent('devices.check').map((call) => call.params), [{ ssh: 'dev' }])
    assert.deepEqual(page.sent('devices.add').map((call) => call.params), [{ ssh: 'dev', name: 'dev' }])
    assert.match(page.text(), /Step 3 of 6: Installing Node\.js/)
    assert.equal(page.button('Remove dev'), undefined)
    assert.equal(page.input('device-ssh').value, '')
    listed = [{ name: 'dev', ssh: 'dev', state: 'ready' }]
    await page.settle(2100)
    assert.match(page.text(), /Checking/)
    assert.equal(page.button('Forget dev'), undefined)
    assert.equal(page.sent('accounts.list').length, 0)
    listed = [ready]
    await page.settle(2100)
    assert.match(page.text(), /Online/)
    const accounts = page.sent('accounts.list')
    assert.equal(accounts.length, 1)
    assert.match(accounts[0].url, /\/v1\/agent-host\/peers\/dev$/)
    assert.match(page.text(), /Accounts on dev/)
  } finally { await page.unmount() }
})

test('a new host key is shown and only a confirmed one is sent', async () => {
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.check') return Response.json(unknown)
    if (call.action === 'agent_host.devices.add') return Response.json({ name: 'build', ssh: 'me@build.example.com', state: 'installing' })
    return undefined
  })
  try {
    await page.type('device-ssh', 'me@build.example.com')
    assert.equal(page.input('device-name').value, 'build')
    await page.submit()
    assert.match(page.text(), new RegExp(`ssh-ed25519 ${FINGERPRINT}`))
    assert.equal(page.sent('devices.add').length, 0)
    await page.click('Cancel')
    assert.equal(page.sent('devices.add').length, 0)
    assert.equal(page.input('device-ssh').value, 'me@build.example.com')
    await page.submit()
    await page.click('Trust it and add')
    assert.deepEqual(page.sent('devices.add').map((call) => call.params), [{ ssh: 'me@build.example.com', name: 'build', host_key_fingerprint: FINGERPRINT }])
    assert.match(page.text(), /Connecting…/)
  } finally { await page.unmount() }
})

test('a host that refuses the key, or whose key changed, is not added', async () => {
  let check: () => Response = () => Response.json({ host_key: { known: true }, signed_in: false })
  const page = await open((call) => call.action === 'agent_host.devices.check' ? check() : undefined)
  try {
    await page.type('device-ssh', 'dev')
    await page.submit()
    assert.match(page.alert(), /cannot sign in to dev/)
    check = () => refused('host_key_changed', 'the host key of dev changed')
    await page.submit()
    assert.match(page.alert(), /the host key of dev changed/)
    check = () => Response.json({ host_key: { known: false }, signed_in: false })
    await page.submit()
    assert.match(page.alert(), /did not show its SSH host key/)
    assert.equal(page.sent('devices.add').length, 0)
    assert.equal(page.button('Add device')?.disabled, false)
  } finally { await page.unmount() }
})

test('a refused name keeps what was typed', async () => {
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.check') return Response.json(known)
    if (call.action === 'agent_host.devices.add') return refused('conflict', 'github is already a server here', 409)
    return undefined
  })
  try {
    await page.type('device-ssh', 'dev')
    await page.type('device-name', 'github')
    await page.submit()
    assert.match(page.alert(), /github is already a server here/)
    assert.equal(page.input('device-name').value, 'github')
    assert.equal(page.input('device-ssh').value, 'dev')
  } finally { await page.unmount() }
})

test('a failed device says why and can be tried again under its own name', async () => {
  let check = refused('unreachable', 'me@dev does not answer', 502)
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: [{ name: 'box', ssh: 'me@dev', state: 'failed', step: 'node', error: { kind: 'missing_tool', message: 'curl is not installed on me@dev' } }] })
    if (call.action === 'agent_host.devices.check') return check
    if (call.action === 'agent_host.devices.add') return Response.json({ name: 'box', ssh: 'me@dev', state: 'installing', step: 'checking' })
    return undefined
  })
  try {
    assert.match(page.alert(), /curl is not installed/)
    await page.click('Try box again')
    assert.match(page.alert(), /me@dev does not answer/)
    assert.equal(page.container.querySelectorAll('[role=alert]').length, 1, 'said once, on the device')
    check = Response.json(known)
    await page.click('Try box again')
    assert.deepEqual(page.sent('devices.add').map((call) => call.params), [{ ssh: 'me@dev', name: 'box' }])
    assert.match(page.text(), /Step 1 of 6/)
  } finally { await page.unmount() }
})

test('removing asks first, and only an unreachable device can be forgotten', async () => {
  let listed: Array<Record<string, unknown>> = [ready, { name: 'old', ssh: 'old', state: 'ready', online: false }]
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: listed })
    if (call.action === 'agent_host.devices.remove') {
      if (call.params.name === 'old' && !call.params.forget) return refused('unreachable', 'old does not answer', 502)
      listed = listed.filter((device) => device.name !== call.params.name)
      return Response.json({ name: call.params.name, ssh: call.params.name, state: 'removing' })
    }
    return undefined
  })
  try {
    assert.equal(page.button('Forget dev'), undefined)
    assert.equal(page.button('Accounts on old'), undefined)
    await page.click('Remove old')
    assert.equal(page.sent('devices.remove').length, 0)
    await page.click('Remove device')
    assert.match(document.body.textContent ?? '', /old does not answer/)
    await page.click('Cancel')
    await page.click('Forget old')
    await page.click('Forget device')
    await page.click('Remove dev')
    await page.click('Remove device')
    assert.deepEqual(page.sent('devices.remove').map((call) => call.params), [{ name: 'old' }, { name: 'old', forget: true }, { name: 'dev' }])
    assert.match(page.text(), /No devices yet/)
  } finally { await page.unmount() }
})

test('signing in on a device never touches this gateway’s accounts', async () => {
  const later = new Date(Date.now() + 900_000).toISOString()
  const account = { id: 'id-1', provider: 'claude', label: 'work', is_default: true, created_at: '2026-12-01T09:00:00Z' }
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: [ready] })
    if (call.action === 'agent_host.accounts.sign_in') return Response.json({ expires_at: later, sign_in_id: 's-1', provider: 'claude', url: 'https://claude.example/oauth', needs_code: true })
    if (call.action === 'agent_host.accounts.sign_in_finish') return Response.json({ status: 'done', account })
    return undefined
  })
  try {
    await page.click('Accounts on dev')
    await page.type('agent-account-label', 'work')
    await page.submit()
    await page.type('agent-sign-in-code', 'made-up#code')
    await page.submit()
    assert.match(page.text(), /Signed in to Claude work|No accounts yet/)
    const calls = ['accounts.list', 'accounts.sign_in', 'accounts.sign_in_finish'].flatMap(page.sent)
    assert.ok(calls.length >= 4)
    for (const call of calls) assert.match(call.url, /\/v1\/agent-host\/peers\/dev$/)
  } finally { await page.unmount() }
})

test('a gateway without agent sessions says so and offers no form', async () => {
  const page = await open(() => new Response('', { status: 404 }))
  try {
    assert.match(page.alert(), /does not run agent sessions/)
    assert.equal(document.querySelector('form'), null)
  } finally { await page.unmount() }
})

test('a name is suggested from the host', async () => {
  const { suggestedName } = await import('./devices-settings-page')
  assert.deepEqual(
    ['dev', 'me@Build-1.example.com:2222', 'ssh://me@box', '10.0.0.5', 'me@', 'my_host'].map(suggestedName),
    ['dev', 'build-1', 'box', '10-0-0-5', '', 'my-host'],
  )
})
