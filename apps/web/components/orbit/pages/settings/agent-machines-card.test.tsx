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

const CODE = 'https://main.example/#relay=madeupcode'
type Call = { action: string; params: Record<string, unknown> }

const laptop = {
  id: 'm1', name: 'laptop', connected: true, accounts_only: false, joined_at: '2026-12-20T09:00:00Z', seen_at: '2026-12-25T09:00:00Z',
  loans: [{ account_id: 'a', label: 'personal', expires_at: '2026-12-25T21:00:00Z' }],
}
const desk = { ...laptop, id: 'm2', name: 'desk', connected: false, accounts_only: true, loans: [] }
const joined = { labby: 'tower', url: 'https://tower.example', machine: 'mac', state: 'waiting', reason: 'tower did not answer', retry_in_seconds: 9, loans: [] }

async function open(status: () => unknown, reply: (call: Call) => Response = (call) => { throw new Error(call.action) }) {
  const calls: Call[] = []
  globalThis.fetch = async (_url, init) => {
    const call = JSON.parse(String(init?.body)) as Call
    calls.push(call)
    if (call.action === 'agent_host.relay.status') return Response.json(status())
    return reply(call)
  }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { AgentMachinesCard } = await import('./agent-machines-card')
  let changes = 0
  const view = await renderClient(<AgentMachinesCard onChanged={() => { changes++ }} />)
  const settle = (ms = 20) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  await settle()
  const button = (name: string) => [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name)
  return {
    ...view,
    settle,
    button,
    changes: () => changes,
    text: () => view.container.textContent ?? '',
    dialog: () => document.querySelector('[role=alertdialog]')?.textContent ?? '',
    sent: (action: string) => calls.filter((call) => call.action === `agent_host.relay.${action}`).map((call) => call.params),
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
    toggle: async (id: string) => {
      await act(async () => document.getElementById(id)!.click())
    },
    submit: async () => {
      await act(async () => { document.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
      await settle()
    },
  }
}

const refused = (message: string) => Response.json({ kind: 'internal_error', message }, { status: 500 })

test('machines show what they use and when they were seen, and one is removed after a yes', async () => {
  let machines = [laptop, desk]
  let fails = true
  const page = await open(() => ({ name: 'main', machines, joined: null }), (call) => {
    if (fails) { fails = false; return refused('the store is busy') }
    machines = machines.filter((machine) => machine.name !== call.params.machine)
    return Response.json({})
  })
  try {
    assert.match(page.text(), /laptop Connecteduses personal · can open chats here · joined/)
    assert.match(page.text(), /desk Awayuses no account now · last seen .* · accounts only/)
    await page.click('Remove laptop')
    assert.deepEqual(page.sent('remove'), [])
    assert.match(page.dialog(), /loses access at once/)
    await page.click('Remove machine')
    assert.match(page.dialog(), /the store is busy/)
    await page.click('Remove machine')
    assert.deepEqual(page.sent('remove'), [{ machine: 'laptop' }, { machine: 'laptop' }])
    assert.equal(page.dialog(), '')
    assert.ok(page.button('Remove laptop') === undefined)
    assert.ok(page.button('Remove desk'))
  } finally { await page.unmount() }
})

test('a join code is shown until its machine is in', async () => {
  let machines: unknown[] = []
  const expires = new Date(Date.now() + 600_000).toISOString()
  const page = await open(() => ({ name: 'main', machines, joined: null }), () => Response.json({ code: CODE, machine: 'laptop', expires_at: expires, needs_url: false }))
  try {
    await page.click('Add a machine')
    await page.type('agent-machine-name', ' laptop ')
    await page.submit()
    // It only borrows until the person says otherwise, for each machine anew.
    await page.click('Hide code')
    await page.click('Add a machine')
    await page.type('agent-machine-name', 'desk')
    await page.toggle('agent-machine-opens-chats')
    await page.submit()
    await page.click('Hide code')
    await page.click('Add a machine')
    await page.type('agent-machine-name', 'laptop')
    await page.submit()
    assert.deepEqual(page.sent('invite'), [{ machine: 'laptop', accounts_only: true }, { machine: 'desk', accounts_only: false }, { machine: 'laptop', accounts_only: true }])
    assert.match(page.text(), /Join code for laptop/)
    assert.ok(page.text().includes(CODE))
    assert.match(page.text(), /do not post it/)
    machines = [laptop]
    await page.settle(3200)
    assert.ok(!page.text().includes(CODE))
    assert.match(page.text(), /laptop Connected/)
  } finally { await page.unmount() }
})

test('this Labby joins another one, says why it is away, and leaves it', async () => {
  let now: unknown = null
  const page = await open(() => ({ name: 'main', machines: [], joined: now }), (call) => {
    if (call.action === 'agent_host.relay.join') { now = joined; return Response.json({}) }
    if (call.action === 'agent_host.relay.retry') return Response.json({})
    now = null
    return Response.json({ message: 'Left tower, which could not be told.' })
  })
  try {
    await page.click('Join another Labby')
    assert.equal((document.getElementById('agent-join-code') as HTMLInputElement).type, 'password')
    await page.type('agent-join-code', CODE)
    await page.submit()
    assert.deepEqual(page.sent('join'), [{ code: CODE, accounts_only: true }])
    assert.equal(page.changes(), 1)
    assert.match(page.text(), /tower Trying again/)
    assert.match(page.text(), /tower did not answer/)
    assert.ok(page.button('Join another Labby') === undefined)
    await page.click('Try tower now')
    assert.equal(page.sent('retry').length, 1)
    await page.click('Leave tower')
    await page.click('Leave')
    assert.match(page.text(), /Left tower, which could not be told\./)
    assert.equal(page.changes(), 2)
    assert.ok(page.button('Join another Labby'))
  } finally { await page.unmount() }
})

test('this Labby uses the settings of the one it joined only when told to', async () => {
  let following = false
  let problem: string | null = null
  const status = () => ({ name: 'mac', machines: [], joined: { ...joined, state: 'connected', reason: null, settings: { following, taken_at: null, problem, needs_restart: following ? ['agent_host.idle_stop_minutes'] : [] } } })
  const page = await open(status, (call) => {
    if (call.params.follow === false) return refused('the store is busy')
    following = true
    return Response.json({})
  })
  const choice = () => document.getElementById('agent-follow-settings')!
  try {
    assert.equal(choice().getAttribute('aria-checked'), 'false')
    assert.doesNotMatch(page.text(), /Restart this Labby/)
    await page.toggle('agent-follow-settings')
    await page.settle()
    assert.deepEqual(page.sent('follow_settings'), [{ follow: true }])
    assert.equal(choice().getAttribute('aria-checked'), 'true')
    assert.match(page.text(), /Restart this Labby to use agent_host\.idle_stop_minutes too\./)
    problem = 'tower gives no settings'
    await page.toggle('agent-follow-settings')
    await page.settle()
    assert.match(page.text(), /the store is busy/)
    assert.equal(choice().getAttribute('aria-checked'), 'true')
  } finally { await page.unmount() }
})

test('a Labby that is too old to share settings offers no choice of them', async () => {
  const page = await open(() => ({ name: 'mac', machines: [], joined }))
  try {
    assert.equal(document.getElementById('agent-follow-settings'), null)
  } finally { await page.unmount() }
})
