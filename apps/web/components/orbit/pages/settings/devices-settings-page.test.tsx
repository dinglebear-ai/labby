import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install'

installTestDom()
Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
globalThis.ResizeObserver ??= class { observe() {} unobserve() {} disconnect() {} } as unknown as typeof ResizeObserver

const originalFetch = globalThis.fetch
test.afterEach(() => {
  globalThis.fetch = originalFetch
})

type Call = { url: string; action: string; params: Record<string, unknown> }
type Reply = (call: Call) => Response | Promise<Response> | undefined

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
    if (call.action === 'agent_host.devices.hosts') return Response.json({ hosts: ['dev'] })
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
      // The accounts' form comes before the one for a device.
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
    assert.match(page.text(), /Step 5 of 8: Installing Node\.js/)
    assert.match(page.container.querySelector('[role=status]')?.textContent ?? '', /dev: Step 5 of 8/)
    assert.ok(page.button('Remove dev') === undefined)
    assert.equal(page.input('device-ssh').value, '')
    listed = [{ name: 'dev', ssh: 'dev', state: 'ready' }]
    await page.settle(2100)
    assert.match(page.text(), /Checking/)
    assert.ok(page.button('Forget dev') === undefined)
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

test('a machine that Labby has already is named and not added', async () => {
  let already: unknown = { as: 'linked', name: 'macpoo' }
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.check') return Response.json({ ...known, already })
    return undefined
  })
  try {
    await page.type('device-ssh', 'me@mac')
    await page.submit()
    assert.match(page.alert(), /me@mac is already linked to this Labby, as macpoo\./)
    already = { as: 'device', name: 'box' }
    await page.submit()
    assert.match(page.alert(), /me@mac is already a device of yours, as box\./)
    already = { as: 'this' }
    await page.submit()
    assert.match(page.alert(), /me@mac is the machine this Labby runs on\./)
    assert.equal(page.input('device-ssh').value, 'me@mac')
    assert.equal(page.sent('devices.add').length, 0)
  } finally { await page.unmount() }
})

test('the suggested hosts follow the devices', async () => {
  let listed: unknown[] = [ready]
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: listed })
    if (call.action === 'agent_host.devices.hosts') return Response.json({ hosts: listed.length ? ['nas'] : ['nas', 'dev'] })
    if (call.action === 'agent_host.devices.remove') { listed = []; return Response.json({}) }
    return undefined
  })
  const suggested = () => [...document.querySelectorAll('datalist option')].map((option) => option.getAttribute('value'))
  try {
    assert.deepEqual(suggested(), ['nas'])
    await page.click('Remove dev')
    await page.click('Remove device')
    assert.deepEqual(suggested(), ['nas', 'dev'])
    assert.equal(page.sent('devices.hosts').length, 2, 'asked only when the devices change')
  } finally { await page.unmount() }
})

test('what is kept for devices, and why a device downloads by itself, are said', async () => {
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') {
      return Response.json({
        devices: [{ name: 'dev', ssh: 'dev', state: 'installing', step: 'downloads', note: 'The device downloads some of it itself, because this Labby could not: npm is away' }],
        downloads: { bytes: 405_686_354, limit_bytes: 2 ** 31 },
      })
    }
    return undefined
  })
  try {
    assert.match(page.text(), /Step 2 of 8: Downloading Node\.js, Claude and Codex to this Labby/)
    assert.match(page.text(), /because this Labby could not: npm is away/)
    assert.match(page.text(), /keeps 406 MB of downloads to set up devices with, and never more than 2\.1 GB/)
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

test('a failed device says why and can be set up again under its own name', async () => {
  let check = refused('unreachable', 'me@dev does not answer', 502)
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: [{ name: 'box', ssh: 'me@dev', state: 'failed', step: 'node', error: { kind: 'missing_tool', message: 'curl is not installed on me@dev' } }] })
    if (call.action === 'agent_host.devices.check') return check
    if (call.action === 'agent_host.devices.add') return Response.json({ name: 'box', ssh: 'me@dev', state: 'installing', step: 'checking' })
    return undefined
  })
  try {
    assert.match(page.alert(), /curl is not installed/)
    const steps = () => [...page.container.querySelectorAll('ol li')].map((step) => step.textContent)
    assert.deepEqual(steps().slice(3, 6), ['Installing Labby, done', 'Installing Node.js, stopped here', 'Installing the Claude and Codex adapters, not started'])
    assert.match(page.text(), /keeps what is already installed/)
    await page.click('Set up box again')
    assert.match(page.alert(), /me@dev does not answer/)
    assert.equal(page.container.querySelectorAll('[role=alert]').length, 1, 'said once, on the device')
    check = Response.json(known)
    await page.click('Set up box again')
    assert.deepEqual(page.sent('devices.add').map((call) => call.params), [{ ssh: 'me@dev', name: 'box' }])
    assert.match(page.text(), /Step 1 of 8/)
    assert.equal(steps()[0], 'Checking the device, under way')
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
    assert.ok(page.button('Forget dev') === undefined)
    assert.ok(page.button('Accounts on old') === undefined)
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

const old = { name: 'old', ssh: 'old', state: 'ready', online: true, version: '3.0.0' }
const claude = { id: 'id-1', provider: 'claude', label: 'work', is_default: false, created_at: '2026-12-01T09:00:00Z' }
const signIn = { expires_at: new Date(Date.now() + 900_000).toISOString(), sign_in_id: 's-1', provider: 'claude', url: 'https://claude.example/oauth', needs_code: true }

test('every account action, and the token, goes to the open device and never to this gateway', async () => {
  let listed: unknown[] = []
  const answers: Record<string, () => unknown> = {
    'devices.list': () => ({ devices: [ready, old] }),
    'accounts.list': () => listed,
    'accounts.sign_in': () => signIn,
    'accounts.sign_in_finish': () => { listed = [claude]; return { status: 'done', account: claude } },
    'accounts.sign_in_cancel': () => ({}),
    'accounts.add': () => ({ account: claude }),
    'accounts.check': () => ({ account_id: 'id-1', ready: true, message: 'ready' }),
    'accounts.set_default': () => claude,
    'accounts.remove': () => claude,
  }
  const page = await open((call) => {
    const answer = answers[call.action.replace('agent_host.', '')]
    return answer && Response.json(answer())
  })
  const signInFromForm = async () => { await page.type('agent-account-label', 'work'); await page.submit() }
  try {
    await page.click('Accounts on dev')
    await signInFromForm()
    await page.type('agent-sign-in-code', 'made-up#code')
    await page.submit()
    assert.match(page.text(), /Signed in to Claude work/)
    await page.click('Check Claude work')
    await page.click('Make Claude work the default')
    await signInFromForm()
    await page.click('Cancel')
    await page.click('Paste a token instead')
    await page.type('agent-account-label', 'work')
    await page.type('agent-account-token', 'made-up-token-for-tests')
    await page.submit()
    await page.click('Remove Claude work')
    await page.click('Remove account')
    for (const action of Object.keys(answers).filter((name) => name.startsWith('accounts.'))) {
      const sent = page.sent(action)
      assert.ok(sent.length > 0, `${action} was not sent`)
      for (const call of sent) assert.match(call.url, /\/v1\/agent-host\/peers\/dev$/, action)
    }
    await page.click('Accounts on old')
    assert.match(page.sent('accounts.list').at(-1)?.url ?? '', /\/peers\/old$/)
    assert.match(page.text(), /Accounts on old/)
    assert.doesNotMatch(page.text(), /Accounts on dev/)
  } finally { await page.unmount() }
})

test('closing the accounts stops a sign-in that is still waiting, also one that only just started', async () => {
  let start: (reply: Response) => void = () => undefined
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: [ready] })
    if (call.action === 'agent_host.accounts.sign_in') return new Promise<Response>((resolve) => { start = resolve })
    if (call.action === 'agent_host.accounts.sign_in_cancel') return Response.json({})
    return undefined
  })
  const begin = async () => { await page.click('Accounts on dev'); await page.type('agent-account-label', 'work'); await page.submit() }
  try {
    await begin()
    start(Response.json(signIn))
    await page.settle()
    assert.ok(page.input('agent-sign-in-code'))
    await page.click('Accounts on dev')
    assert.equal(page.sent('accounts.sign_in_cancel').length, 1)
    await begin()
    await page.click('Accounts on dev')
    start(Response.json(signIn))
    await page.settle()
    assert.equal(page.sent('accounts.sign_in_cancel').length, 2)
  } finally { await page.unmount() }
})

test('a device that gets ready leaves the open accounts alone, and one that moved to another host does not', async () => {
  let listed: unknown[] = [ready]
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: listed })
    if (call.action === 'agent_host.devices.check') return Response.json(known)
    if (call.action === 'agent_host.devices.add') return Response.json({ name: 'old', ssh: 'old', state: 'installing' })
    return undefined
  })
  try {
    await page.click('Accounts on dev')
    await page.type('agent-account-label', 'half typed')
    await page.type('device-ssh', 'old')
    await act(async () => { document.getElementById('device-ssh')!.closest('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
    listed = [ready, old]
    await page.settle(2100)
    assert.ok(page.button('Accounts on old'))
    assert.match(page.text(), /Accounts on dev/)
    assert.equal(page.input('agent-account-label').value, 'half typed')
    listed = [{ ...ready, ssh: 'other' }, old]
    document.dispatchEvent(new Event('visibilitychange'))
    await page.settle()
    assert.equal(page.input('agent-account-label').value, '')
  } finally { await page.unmount() }
})

test('a failed removal is only removed again, never installed again', async () => {
  let listed: unknown[] = [ready]
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: listed })
    if (call.action === 'agent_host.devices.remove') {
      listed = [{ ...ready, online: undefined, state: 'failed', error: { kind: 'device_unreachable', message: 'dev does not answer' } }]
      return Response.json({ ...ready, state: 'removing' })
    }
    return undefined
  })
  try {
    await page.click('Remove dev')
    await page.click('Remove device')
    assert.match(page.alert(), /dev does not answer/)
    assert.ok(page.button('Set up dev again') === undefined)
    assert.ok(page.button('Remove dev'))
    assert.ok(page.button('Forget dev'))
  } finally { await page.unmount() }
})

test('a device that is ready is not installed again from the form', async () => {
  const page = await open((call) => call.action === 'agent_host.devices.list' ? Response.json({ devices: [ready] }) : undefined)
  try {
    await page.type('device-ssh', 'dev')
    await page.submit()
    assert.match(page.alert(), /already have a device named dev/)
    assert.equal(page.sent('devices.check').length, 0)
  } finally { await page.unmount() }
})

test('a list asked for before an add does not hide the new device', async () => {
  let slow: ((reply: Response) => void) | undefined
  let lists = 0
  // Another one is installing, so the page keeps asking at the same pace.
  const devices = [{ name: 'other', ssh: 'other', state: 'installing' }]
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return ++lists === 2 ? new Promise<Response>((resolve) => { slow = resolve }) : Response.json({ devices })
    if (call.action === 'agent_host.devices.check') return Response.json(known)
    if (call.action === 'agent_host.devices.add') return Response.json({ name: 'dev', ssh: 'dev', state: 'installing' })
    return undefined
  })
  try {
    await page.type('device-ssh', 'dev')
    document.dispatchEvent(new Event('visibilitychange'))
    await page.submit()
    assert.match(page.text(), /dev: Connecting/)
    slow!(Response.json({ devices }))
    await page.settle()
    assert.match(page.text(), /dev: Connecting/)
  } finally { await page.unmount() }
})

test('a hidden or closed page asks for nothing', async () => {
  const page = await open((call) => call.action === 'agent_host.devices.list' ? Response.json({ devices: [{ name: 'dev', ssh: 'dev', state: 'installing' }] }) : undefined)
  const hide = (hidden: boolean) => { Object.defineProperty(document, 'hidden', { configurable: true, value: hidden }); document.dispatchEvent(new Event('visibilitychange')) }
  try {
    hide(true)
    await page.settle(2300)
    assert.equal(page.sent('devices.list').length, 1)
    hide(false)
    await page.settle()
    assert.equal(page.sent('devices.list').length, 2)
  } finally {
    await page.unmount()
    hide(false)
  }
  await new Promise((resolve) => setTimeout(resolve, 2300))
  assert.equal(page.sent('devices.list').length, 2)
})

test('a gateway without agent sessions says so and offers no form', async () => {
  const page = await open(() => new Response('', { status: 404 }))
  try {
    assert.match(page.alert(), /does not run agent sessions/)
    assert.ok(document.querySelector('form') === null)
  } finally { await page.unmount() }
})

test('a name is suggested from the host', async () => {
  const { suggestedName } = await import('./devices-settings-page')
  assert.deepEqual(
    ['dev', 'me@Build-1.example.com', '10.0.0.5', 'me@', 'my_host'].map(suggestedName),
    ['dev', 'build-1', '10-0-0-5', '', 'my-host'],
  )
})

const lent = { connected: true, seen_at: '2026-12-25T09:00:00Z', loans: [{ account_id: 'a', label: 'personal', expires_at: '2026-12-25T21:00:00Z' }] }

test('sharing accounts is off when a device is added, and asks first when it is turned on later', async () => {
  let device: Record<string, unknown> = ready
  const page = await open((call) => {
    if (call.action === 'agent_host.devices.list') return Response.json({ devices: [device] })
    if (call.action === 'agent_host.devices.share') {
      if (call.params.shared && page.sent('devices.share').length === 1) return refused('device_join_failed', 'the Labby on `dev` did not join this one')
      device = call.params.shared ? { ...ready, sharing: lent } : ready
      return Response.json({})
    }
    return undefined
  })
  try {
    assert.equal(page.input('device-share').getAttribute('aria-checked'), 'false')
    await page.click('Share accounts with dev')
    assert.equal(page.sent('devices.share').length, 0)
    assert.match(document.querySelector('[role=alertdialog]')?.textContent ?? '', /anybody who uses that machine as the SSH user, and the agents/)
    await page.click('Share accounts')
    assert.match(document.querySelector('[role=alertdialog]')?.textContent ?? '', /did not join this one/)
    await page.click('Share accounts')
    assert.ok(document.querySelector('[role=alertdialog]') === null)
    assert.match(page.text(), /uses personal/)
    await page.click('Stop sharing accounts with dev')
    assert.deepEqual(page.sent('devices.share').map((call) => call.params.shared), [true, true, false])
    assert.ok(page.button('Share accounts with dev'))
  } finally { await page.unmount() }
})

for (const wanted of [false, true]) {
  test(`a new device ${wanted ? 'shares accounts once it is ready when that was turned on, and says when it could not' : 'shares nothing by itself'}`, async () => {
    let listed: unknown[] = []
    const page = await open((call) => {
      if (call.action === 'agent_host.devices.list') return Response.json({ devices: listed })
      if (call.action === 'agent_host.devices.check') return Response.json(known)
      if (call.action === 'agent_host.devices.add') return Response.json({ name: 'dev', ssh: 'dev', state: 'installing' })
      if (call.action === 'agent_host.devices.share') return refused('invalid_param', 'this Labby has no public address')
      return undefined
    })
    try {
      await page.type('device-ssh', 'dev')
      if (wanted) await act(async () => page.input('device-share').click())
      await page.submit()
      assert.equal(page.input('device-share').getAttribute('aria-checked'), 'false')
      assert.equal(page.sent('devices.share').length, 0)
      listed = [ready]
      await page.settle(2100)
      assert.deepEqual(page.sent('devices.share').map((call) => call.params), wanted ? [{ name: 'dev', shared: true }] : [])
      assert.equal(/It shares no accounts yet\. this Labby has no public address/.test(page.text()), wanted)
    } finally { await page.unmount() }
  })
}
