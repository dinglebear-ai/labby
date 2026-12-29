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

type Call = { action: string; params: Record<string, unknown> }
type Relay = Record<string, unknown> & { machine_id: string }

const relay = (machine_id: string, more: object = {}): Relay => ({
  machine_id,
  source: 'registry',
  target: `${machine_id}@100.99.0.1`,
  target_url: `http://100.99.0.1:38935/callback/${machine_id}`,
  callback_url: `https://labby.example.com/callback/${machine_id}`,
  disabled: false,
  description: null,
  ...more,
})
const laptop = relay('laptop', { source: 'config', callback_url: undefined })
const refused = (kind: string, message: string, status = 422) => Response.json({ kind, message }, { status })

async function open(machines: Relay[], reply: (call: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = []
  let listed = machines
  globalThis.fetch = async (_url, init) => {
    const call = JSON.parse(String(init?.body)) as Call
    calls.push(call)
    const answer = reply(call)
    if (answer) return answer
    const id = call.params.machine_id as string
    if (call.action === 'oauth_relay.add') listed = [...listed, relay(id)]
    if (call.action === 'oauth_relay.remove') listed = listed.filter((item) => item.machine_id !== id)
    if (/\.(?:enable|disable)$/.test(call.action)) listed = listed.map((item) => item.machine_id === id ? { ...item, disabled: call.action.endsWith('disable') } : item)
    return Response.json({ machines: listed })
  }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { RelaySettingsPage } = await import('./relay-settings-page')
  const view = await renderClient(<RelaySettingsPage />)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  await settle()
  const button = (name: string) => [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name)
  return {
    ...view,
    button,
    text: () => view.container.textContent ?? '',
    alert: () => view.container.querySelector('[role=alert]')?.textContent ?? '',
    value: (id: string) => (document.getElementById(id) as HTMLInputElement | null)?.value,
    sent: (action: string) => calls.filter((call) => call.action === `oauth_relay.${action}`).map((call) => call.params),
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

test('without relays the page says what one is for, and the first can be added', async () => {
  const page = await open([])
  try {
    assert.match(page.text(), /No relays yet\..*over SSH.*You need none/)
    assert.doesNotMatch(page.text(), /Set in config\.toml/)
    await page.type('relay-name', ' devhost ')
    await page.type('relay-target', ' 100.99.0.1 ')
    await page.submit()
    assert.deepEqual(page.sent('add'), [{ machine_id: 'devhost', target: '100.99.0.1' }])
    assert.match(page.text(), /https:\/\/labby\.example\.com\/callback\/devhost/)
    assert.equal(page.value('relay-name'), '')
  } finally { await page.unmount() }
})

test('a refused relay says why and keeps what was typed', async () => {
  const page = await open([], (call) => call.action === 'oauth_relay.add' ? refused('invalid_param', 'that is not a Tailscale IP') : undefined)
  try {
    await page.type('relay-name', 'devhost')
    await page.type('relay-target', '10.0.0.5')
    await page.submit()
    assert.match(page.alert(), /not a Tailscale IP/)
    assert.equal(page.value('relay-target'), '10.0.0.5')
  } finally { await page.unmount() }
})

test('a relay from config.toml stands apart and can only be checked', async () => {
  const page = await open([relay('devhost'), laptop], (call) => call.action === 'oauth_relay.check'
    ? Response.json({ machine_id: call.params.machine_id, source: call.params.source, status: 'answering', message: 'It answers at 100.99.0.1, port 38935.' })
    : undefined)
  try {
    assert.match(page.text(), /Set in config\.toml/)
    for (const name of ['Edit laptop', 'Remove laptop', 'laptop is on']) assert.equal(page.button(name), undefined, name)
    await page.click('Check laptop')
    assert.deepEqual(page.sent('check'), [{ machine_id: 'laptop', source: 'config' }])
    assert.match(page.text(), /It answers at 100\.99\.0\.1/)
  } finally { await page.unmount() }
})

test('a check that finds nothing says so on its own row, until the target changes', async () => {
  const page = await open([relay('devhost'), relay('build')], (call) => call.action === 'oauth_relay.check'
    ? Response.json({ machine_id: 'devhost', source: 'registry', status: 'unreachable', message: '100.99.0.1 did not answer within 3 seconds.' })
    : undefined)
  try {
    await page.click('Check devhost')
    assert.match(page.text(), /did not answer within 3 seconds/)
    await page.click('Edit devhost')
    assert.equal(page.value('relay-target'), '100.99.0.1')
    assert.equal(page.value('relay-name'), undefined)
    await page.type('relay-target', '100.99.0.2')
    await page.submit()
    assert.deepEqual(page.sent('update'), [{ machine_id: 'devhost', target: '100.99.0.2', description: '' }])
    assert.doesNotMatch(page.text(), /did not answer/)
    assert.ok(page.button('Add relay'))
  } finally { await page.unmount() }
})

test('turning a relay off keeps it, and a failed change is said on its row', async () => {
  let broken = false
  const page = await open([relay('devhost')], () => broken ? refused('relay_registry_unavailable', 'registry unavailable: no space', 503) : undefined)
  const state = () => page.button('devhost is on')?.getAttribute('aria-checked')
  try {
    assert.equal(state(), 'true')
    await page.click('devhost is on')
    assert.deepEqual(page.sent('disable'), [{ machine_id: 'devhost' }])
    assert.equal(state(), 'false')
    broken = true
    await page.click('devhost is on')
    assert.equal(state(), 'false')
    assert.match(page.alert(), /no space/)
  } finally { await page.unmount() }
})

test('a removal asks first', async () => {
  const page = await open([relay('devhost')])
  try {
    await page.click('Remove devhost')
    assert.deepEqual(page.sent('remove'), [])
    assert.match(document.body.textContent ?? '', /Remove devhost\?.*stop working/)
    await page.click('Remove relay')
    assert.deepEqual(page.sent('remove'), [{ machine_id: 'devhost' }])
    assert.match(page.text(), /No relays yet/)
  } finally { await page.unmount() }
})

test('a gateway without sign-in says why there is nothing to manage', async () => {
  const page = await open([], () => refused('not_found', 'no route', 404))
  try {
    assert.match(page.alert(), /only once this gateway asks people to sign in/)
    assert.match(page.alert(), /needs a newer Labby/)
    assert.equal(document.querySelector('form'), null)
  } finally { await page.unmount() }
})

test('one relay machine choice fills in the name and address', async () => {
  const page = await open([], call => {
    if (call.action === 'settings.suggest' && call.params.key === 'oauth_relay.target') {
      return Response.json({ choices: [{ value: '100.99.0.42', label: 'devhost' }] })
    }
  })
  try {
    const select = document.querySelector<HTMLSelectElement>('form select')
    assert.ok(select)
    await act(async () => {
      select.value = '0'
      select.dispatchEvent(new Event('change', { bubbles: true }))
    })
    assert.equal(page.value('relay-name'), 'devhost')
    assert.equal(page.value('relay-target'), '100.99.0.42')
    await page.submit()
    assert.deepEqual(page.sent('add'), [{ machine_id: 'devhost', target: '100.99.0.42' }])
  } finally { await page.unmount() }
})
