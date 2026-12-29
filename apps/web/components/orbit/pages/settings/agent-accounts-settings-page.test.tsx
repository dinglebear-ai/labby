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

const MADE_UP_TOKEN = 'made-up-token-for-tests'
type Call = { url: string; action: string; params: Record<string, string> }
type Reply = (call: Call) => Response

const claude = { id: 'id-1', provider: 'claude', label: 'personal', is_default: true, created_at: '2026-12-01T09:00:00Z' }
const codex = { id: 'id-2', provider: 'codex', label: 'work', is_default: false, created_at: '2026-12-02T09:00:00Z' }

/** What the server has as pools. */
let machines: unknown[] = []
let pools: unknown[] = []
test.beforeEach(() => { pools = []; machines = [] })

async function open(reply: Reply, usageReply: (call: Call) => Response | Promise<Response> = (call) => Response.json({ account_id: call.params.account_id, windows: [], message: 'not known yet' }), poolsFailOnce = false) {
  const calls: Call[] = []
  globalThis.fetch = async (url, init) => {
    const call = { url: String(url), ...JSON.parse(String(init?.body)) } as Call
    calls.push(call)
    if (call.action === 'agent_host.accounts.usage') return usageReply(call)
    // The machines have their own test file.
    if (call.action === 'agent_host.relay.status') return Response.json({ name: 'main', machines, joined: null })
    if (call.action === 'agent_host.pools.list') {
      if (!poolsFailOnce) return Response.json(pools)
      poolsFailOnce = false
      return Response.json({ kind: 'internal_error', message: 'no pools now' }, { status: 500 })
    }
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
    await page.click('Paste a token instead')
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
    await page.click('Paste a token instead')
    await page.type('agent-account-label', 'personal')
    await page.type('agent-account-token', MADE_UP_TOKEN)
    await page.submit()
    assert.match(page.container.querySelector('[role=alert]')?.textContent ?? '', /already have a claude account/)
    assert.equal(page.button('Add account')?.disabled, false)
  } finally { await page.unmount() }
})

const later = new Date(Date.now() + 900_000).toISOString()
const claudeSignIn = { expires_at: later, sign_in_id: 's-1', provider: 'claude', url: 'https://claude.example/oauth/authorize?x=1', needs_code: true }

test('signing in to Claude opens its page, takes the code once and never shows it', async () => {
  let listed: unknown[] = []
  let answers: Response[] = []
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json(listed)
    if (call.action === 'agent_host.accounts.sign_in') return Response.json(claudeSignIn)
    return answers.shift()!
  })
  const submitCode = async (code: string) => { await page.type('agent-sign-in-code', code); await page.submit() }
  try {
    await page.type('agent-account-label', ' personal ')
    await page.click('Sign in to Claude')
    if (!document.getElementById('agent-sign-in-code')) await page.submit()
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.sign_in')?.params, { provider: 'claude', label: 'personal' })
    const link = page.container.querySelector<HTMLAnchorElement>('a[target=_blank]')
    assert.equal(link?.href, claudeSignIn.url)
    assert.equal(link?.rel, 'noopener noreferrer')

    answers = [Response.json({ kind: 'invalid_param', message: 'that is not the whole code' }, { status: 422 })]
    await submitCode('half')
    assert.match(page.container.querySelector('[role=alert]')?.textContent ?? '', /not the whole code/)

    listed = [claude]
    answers = [Response.json({ status: 'done', account: claude })]
    await submitCode('half#whole')
    assert.deepEqual(page.calls.filter((call) => call.action === 'agent_host.accounts.sign_in_finish').map((call) => call.params), [{ sign_in_id: 's-1', code: 'half' }, { sign_in_id: 's-1', code: 'half#whole' }])
    assert.match(page.container.textContent ?? '', /Signed in to Claude personal/)
    assert.doesNotMatch(document.body.innerHTML, /half/)
  } finally { await page.unmount() }
})

test('Codex continues with ChatGPT once, and takes the address its page ends on', async () => {
  const plan = { ...codex, chatgpt: true, shared: true }
  let listed: unknown[] = []
  machines = [{ name: 'laptop', id: 'm1', connected: true, accounts_only: true, codex_sign_in: true, loans: [], joined_at: later, seen_at: later }]
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json(listed)
    if (call.action === 'agent_host.accounts.sign_in') return Response.json({ expires_at: later, sign_in_id: 's-4', provider: 'codex', url: 'https://openai.example/authorize', needs_code: true })
    return Response.json({ status: 'done', account: plan })
  })
  try {
    const mouse = (kind: string) => new window.PointerEvent(kind, { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event
    await act(async () => { document.getElementById('agent-account-provider')!.dispatchEvent(mouse('pointerdown')) })
    await act(async () => [...document.querySelectorAll<HTMLElement>('[role="option"]')].find((item) => item.textContent?.trim() === 'Codex')!.click())
    await page.type('agent-account-label', 'work')
    assert.ok(page.button('Sign in to Codex on one machine'))
    await page.click('Continue with ChatGPT')
    if (!document.getElementById('agent-sign-in-code')) await page.submit()
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.sign_in')?.params, { provider: 'codex', label: 'work', method: 'chatgpt' })
    assert.match(page.container.textContent ?? '', /Paste the address/)

    listed = [plan]
    const address = 'http://127.0.0.1:1455/auth/callback?code=made-up&state=x'
    await page.type('agent-sign-in-code', address)
    await page.submit()
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.sign_in_finish')?.params, { sign_in_id: 's-4', code: address })
    assert.match(page.container.textContent ?? '', /Signed in to Codex work/)
    // Nothing is left to do on the other machine.
    assert.equal(page.button('Check and sign in to Codex work on laptop'), undefined)
  } finally { await page.unmount() }
})

test('signing in to Codex again shows its code and waits until it is approved', async () => {
  const statuses = [{ status: 'waiting' }, { status: 'done', account: codex }]
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([codex])
    if (call.action === 'agent_host.accounts.sign_in') return Response.json({ expires_at: later, sign_in_id: 's-2', provider: 'codex', url: 'https://codex.example/device', user_code: 'ABCD-12345', needs_code: false })
    return Response.json(statuses.shift())
  })
  try {
    await page.click('Sign in to Codex work again')
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.sign_in')?.params, { account_id: 'id-2' })
    assert.match(page.container.textContent ?? '', /ABCD-12345/)
    assert.match(page.container.textContent ?? '', /Waiting for you to approve it/)
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 1100)) })
    assert.match(page.container.textContent ?? '', /Signed in to Codex work/)
  } finally { await page.unmount() }
})

test('a dropped wait keeps the sign-in and its code on the page', async () => {
  const waits: Array<() => Response> = [
    () => { throw new TypeError('Load failed') },
    () => new Response('<html>', { status: 504 }),
    () => Response.json({ kind: 'device_unreachable', message: 'dev cannot be reached' }, { status: 500 }),
    () => Response.json({ status: 'done', account: codex }),
  ]
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([codex])
    if (call.action === 'agent_host.accounts.sign_in') return Response.json({ expires_at: later, sign_in_id: 's-3', provider: 'codex', url: 'https://codex.example/device', user_code: 'WXYZ-98765', needs_code: false })
    return waits.shift()!()
  })
  const pass = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 1100)) })
  try {
    await page.click('Sign in to Codex work again')
    await pass()
    assert.match(page.container.textContent ?? '', /WXYZ-98765/)
    assert.ok(page.container.querySelector('[role=alert]') === null)
    await pass()
    await pass()
    assert.match(page.container.textContent ?? '', /Signed in to Codex work/)
  } finally { await page.unmount() }
})

test('a code Claude does not answer can be pasted again', async () => {
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([claude])
    if (call.action === 'agent_host.accounts.sign_in') return Response.json(claudeSignIn)
    return Response.json({ status: 'waiting' })
  })
  try {
    await page.click('Paste a token instead')
    await page.type('agent-account-token', MADE_UP_TOKEN)
    await page.click('Sign in to Claude personal again')
    await page.type('agent-sign-in-code', 'whole#code')
    await page.submit()
    assert.match(page.container.querySelector('[role=alert]')?.textContent ?? '', /Paste the code again/)
    assert.equal((document.getElementById('agent-sign-in-code') as HTMLInputElement).disabled, false)
    await page.click('Cancel')
    await page.type('agent-account-label', 'home')
    assert.equal(page.button('Add account')?.disabled, true, 'the token went with the form')
  } finally { await page.unmount() }
})

test('a sign-in that ends says why, and a cancelled one is stopped on the server', async () => {
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([claude])
    if (call.action === 'agent_host.accounts.sign_in') return Response.json(claudeSignIn)
    if (call.action === 'agent_host.accounts.sign_in_cancel') return Response.json({ cancelled: true })
    return Response.json({ kind: 'provider_error', message: 'Claude refused the sign-in' }, { status: 502 })
  })
  try {
    await page.click('Sign in to Claude personal again')
    await page.click('Cancel')
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.sign_in_cancel')?.params, { sign_in_id: 's-1' })
    assert.ok(document.getElementById('agent-sign-in-code') === null)

    await page.click('Sign in to Claude personal again')
    await page.type('agent-sign-in-code', 'whole#code')
    await page.submit()
    assert.match(page.container.querySelector('[role=alert]')?.textContent ?? '', /Claude refused the sign-in/)
    assert.ok(document.getElementById('agent-sign-in-code') === null)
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
    assert.ok(page.button('Remove Codex work') === undefined)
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
    assert.ok(page.button('Make Claude personal the default') === undefined)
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
    assert.ok(document.querySelector('form') === null)
  } finally { await page.unmount() }
})

test('each account shows its own plan use, and one that cannot be read says so', async () => {
  const resets = new Date(Date.now() + 86_400_000).toISOString()
  const page = await open(
    () => Response.json([claude, codex]),
    (call) => call.params.account_id === codex.id
      ? Response.json({
          account_id: codex.id,
          windows: [
            { name: '5-hour', used_percent: 100, limit_reached: true, resets_at: resets, read_at: new Date().toISOString() },
            { name: 'Weekly', used_percent: null, limit_reached: false, resets_at: null, read_at: '2026-01-01T00:00:00Z' },
          ],
        })
      : Response.json({ kind: 'internal_error', message: 'no answer from the host' }, { status: 500 }),
  )
  try {
    const [first, second] = [...page.container.querySelectorAll('[aria-label^="Plan use of "]')].map((item) => item.textContent ?? '')
    assert.match(first, /Plan use: .*no answer from the host/)
    assert.doesNotMatch(first, /%/)
    assert.match(second, /5-hour: limit reached, resets /)
    assert.doesNotMatch(second, /0%/)
    assert.match(second, /Weekly: use not given \(as of /)
    assert.ok(page.container.querySelector('[aria-label="Plan use of Codex work"]'))
  } finally { await page.unmount() }
})

test('a new login does not show the old one\u2019s plan use, and only what changed is read again', async () => {
  let answer: (() => void) | undefined
  let used = 80
  const reading = (id: string, percent: number) => Response.json({
    account_id: id,
    windows: [{ name: 'Weekly', used_percent: percent, limit_reached: false, resets_at: null, read_at: new Date().toISOString() }],
  })
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([claude, codex])
    if (call.action === 'agent_host.accounts.sign_in') return Response.json({ expires_at: new Date(Date.now() + 600_000).toISOString(), sign_in_id: 's-9', provider: 'codex', url: 'https://codex.example/device', user_code: 'ABCD-12345', needs_code: false })
    if (call.action === 'agent_host.accounts.sign_in_finish') return Response.json({ status: 'done', account: codex })
    return Response.json(codex)
  }, (call) => {
    const id = call.params.account_id
    if (id !== codex.id || used === 80) return reading(id, 80)
    return new Promise((resolve) => { answer = () => resolve(reading(id, used)) })
  })
  const reads = (id: string) => page.calls.filter((call) => call.action === 'agent_host.accounts.usage' && call.params.account_id === id).length
  const shown = () => page.container.querySelector('[aria-label="Plan use of Codex work"]')?.textContent
  try {
    assert.match(shown() ?? '', /80% used/)
    await page.click('Make Codex work the default')
    assert.deepEqual([reads(claude.id), reads(codex.id)], [1, 1])
    used = 5
    await page.click('Sign in to Codex work again')
    for (let tries = 0; !answer && tries < 200; tries += 1) await act(async () => { await new Promise((resolve) => setTimeout(resolve, 50)) })
    assert.equal(shown(), undefined)
    await act(async () => { answer?.(); await new Promise((resolve) => setTimeout(resolve, 20)) })
    assert.match(shown() ?? '', /5% used/)
    assert.deepEqual([reads(claude.id), reads(codex.id)], [1, 2])

    // Coming back later reads again; coming straight back does not.
    await act(async () => { window.dispatchEvent(new Event('focus')) })
    assert.equal(reads(claude.id), 1)
    const now = Date.now
    Date.now = () => now() + 120_000
    try {
      await act(async () => { window.dispatchEvent(new Event('focus')); await new Promise((resolve) => setTimeout(resolve, 20)) })
    } finally { Date.now = now }
    assert.equal(reads(claude.id), 2)
  } finally { await page.unmount() }
})

test('the machine’s own login is added by name, without a token or a sign-in', async () => {
  const machine = { ...codex, id: 'machine-1', label: 'this mac', machine_login: true }
  let listed: unknown[] = []
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json(listed)
    listed = [machine]
    return Response.json({ account: machine })
  })
  try {
    await page.click('Use the machine’s login')
    assert.ok(page.token() === null)
    await page.type('agent-account-label', 'this mac')
    await page.submit()
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.accounts.add')?.params, { provider: 'claude', label: 'this mac', machine_login: true })
    assert.match(page.container.textContent ?? '', /the machine’s own login/)
    assert.ok(page.button('Sign in to Codex this mac again') === undefined)
    await page.click('Remove Codex this mac')
    assert.match(document.body.textContent ?? '', /machine itself stays signed in/)
  } finally { await page.unmount() }
})

test('accounts of one agent are grouped, and one is picked', async () => {
  const second = { ...claude, id: 'id-3', label: 'second', is_default: false }
  const pool = { id: 'p-1', provider: 'claude', label: 'main', accounts: ['id-3', 'id-1'], active: 'id-3', switch_at_limit: false }
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([claude, second, codex])
    pools = call.action === 'agent_host.pools.remove' ? [] : [pool]
    return Response.json(pool)
  })
  const box = (id: string) => document.getElementById(`agent-pool-${id}`) as HTMLButtonElement | null
  const check = (id: string) => act(async () => box(id)!.click())
  const sent = (action: string) => page.calls.filter((call) => call.action === `agent_host.pools.${action}`).map((call) => call.params)
  try {
    await page.click('New pool')
    // Only the agent's own accounts are offered.
    assert.ok(box('id-2') === null)
    await page.type('agent-pool-label', ' main ')
    assert.equal(page.button('Create pool')?.disabled, true)
    await check('id-3')
    await check('id-1')
    await page.click('Create pool')
    assert.deepEqual(sent('create'), [{ label: 'main', account_ids: ['id-3', 'id-1'] }])
    assert.match(page.container.textContent ?? '', /Claude · second, personal/)
    assert.equal(document.querySelector('[aria-label="Active account of Claude pool main"]')?.textContent, 'second')

    // An account is in one pool at most.
    await page.click('New pool')
    assert.equal(box('id-1')?.disabled, true)
    await page.click('Cancel')
    await page.click('Edit Claude pool main')
    await check('id-3')
    await page.click('Save pool')
    assert.deepEqual(sent('update'), [{ pool_id: 'p-1', label: 'main', account_ids: ['id-1'] }])

    // Moving chats at a limit is off until it is turned on here.
    await page.click('Edit Claude pool main')
    const move = document.getElementById('agent-pool-switch') as HTMLButtonElement
    assert.equal(move.getAttribute('aria-checked'), 'false')
    await act(async () => move.click())
    pool.switch_at_limit = true
    await page.click('Save pool')
    assert.deepEqual(sent('update')[1], { pool_id: 'p-1', label: 'main', switch_at_limit: true })
    assert.match(page.container.textContent ?? '', /moves chats at a limit/)
    await page.click('Remove Claude pool main')
    assert.deepEqual(sent('remove'), [])
    await page.click('Remove pool')
    assert.deepEqual(sent('remove'), [{ pool_id: 'p-1' }])
    assert.ok(page.button('Edit Claude pool main') === undefined)
  } finally { await page.unmount() }
})

test('a pool left with only the machine’s own login asks for a pick', async () => {
  const machine = { ...claude, id: 'machine-1', label: 'this mac', is_default: false, machine_login: true }
  pools = [{ id: 'p-1', provider: 'claude', label: 'main', accounts: ['machine-1'], active: null, switch_at_limit: false }]
  const page = await open(() => Response.json([machine]))
  try {
    assert.equal(document.querySelector('[aria-label="Active account of Claude pool main"]')?.textContent, 'Pick one')
    assert.match(page.container.textContent ?? '', /until then no new session starts/)
  } finally { await page.unmount() }
})

test('a pool that could not be made says why and keeps what was filled in', async () => {
  const page = await open((call) => call.action === 'agent_host.accounts.list'
    ? Response.json([claude])
    : Response.json({ kind: 'conflict', message: 'a pool named `main` already exists' }, { status: 409 }))
  try {
    await page.click('New pool')
    await page.type('agent-pool-label', 'main')
    await act(async () => document.getElementById('agent-pool-id-1')!.click())
    await page.click('Create pool')
    assert.match(document.querySelector('[role=alert]')?.textContent ?? '', /already exists/)
    assert.equal((document.getElementById('agent-pool-label') as HTMLInputElement).value, 'main')
  } finally { await page.unmount() }
})

test('removing any account says that running chats go on until their agent stops', async () => {
  const machine = { ...codex, id: 'id-9', label: 'here', machine_login: true }
  const page = await open(() => Response.json([claude, codex, machine]))
  try {
    for (const name of ['Claude personal', 'Codex work', 'Codex here']) {
      await page.click(`Remove ${name}`)
      const dialog = document.querySelector('[role=alertdialog], [role=dialog]')?.textContent ?? ''
      assert.match(dialog, new RegExp(`Remove ${name}\\?`))
      assert.match(dialog, /Chats that are running go on with the login until their agent stops/)
      await page.click('Cancel')
    }
  } finally { await page.unmount() }
})

test('an open pool form keeps up with what happens around it', async () => {
  const second = { ...claude, id: 'id-3', label: 'second', is_default: false }
  const main = { id: 'p-1', provider: 'claude', label: 'main', accounts: ['id-1', 'id-3'], active: 'id-1', switch_at_limit: false }
  const other = { id: 'p-2', provider: 'codex', label: 'other', accounts: ['id-2'], active: 'id-2', switch_at_limit: false }
  let listed = [claude, second, codex]
  let failing = true
  pools = [main, other]
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json(listed)
    if (call.action === 'agent_host.accounts.remove') { listed = [second, codex]; return Response.json(claude) }
    if (call.action === 'agent_host.pools.remove') { pools = [main]; return Response.json(other) }
    if (failing) { failing = false; return Response.json({ kind: 'internal_error', message: 'try later' }, { status: 500 }) }
    return Response.json(main)
  })
  const sent = () => page.calls.filter((call) => call.action === 'agent_host.pools.update').map((call) => call.params)
  try {
    await page.click('Edit Claude pool main')
    await page.type('agent-pool-label', 'new name')
    // Work on another pool leaves the form alone.
    await page.click('Remove Codex pool other')
    await page.click('Remove pool')
    assert.equal((document.getElementById('agent-pool-label') as HTMLInputElement).value, 'new name')
    // A rename sends no accounts, and one that failed can be sent again.
    await page.click('Save pool')
    assert.deepEqual(sent(), [{ pool_id: 'p-1', label: 'new name' }])
    assert.match(document.querySelector('[role=alert]')?.textContent ?? '', /try later/)
    // An account that is removed meanwhile is no longer asked for.
    await page.click('Remove Claude personal')
    await page.click('Remove account')
    await page.click('Save pool')
    assert.deepEqual(sent()[1], { pool_id: 'p-1', label: 'new name', account_ids: ['id-3'] })
    assert.ok(document.getElementById('agent-pool-label') === null)
  } finally { await page.unmount() }
})

test('a pool list that loads after a failure takes the message away', async () => {
  const page = await open((call) => call.action === 'agent_host.accounts.list' ? Response.json([claude, codex]) : Response.json(codex), undefined, true)
  try {
    assert.match(document.querySelector('[role=alert]')?.textContent ?? '', /no pools now/)
    await page.click('Make Codex work the default')
    assert.ok(document.querySelector('[role=alert]') === null)
    assert.ok(page.button('New pool'))
  } finally { await page.unmount() }
})

test('an own account is shared or not, and a borrowed one is changed where it belongs', async () => {
  let shared = false
  const borrowed = { ...claude, id: 'id-3', label: 'team', is_default: false, borrowed: { labby: 'x', name: 'tower', withdrawn: false } }
  const gone = { ...borrowed, id: 'id-4', label: 'old', borrowed: { ...borrowed.borrowed, withdrawn: true } }
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([{ ...claude, shared }, borrowed, gone])
    if (call.action === 'agent_host.relay.share') {
      shared = call.params.shared as unknown as boolean
      return Response.json({})
    }
    throw new Error(call.action)
  })
  try {
    await page.click('Share Claude personal with your machines')
    await page.click('Stop sharing Claude personal')
    assert.deepEqual(page.calls.filter((call) => call.action === 'agent_host.relay.share').map((call) => call.params), [{ id: 'id-1', shared: true }, { id: 'id-1', shared: false }])
    const text = page.container.textContent ?? ''
    assert.match(text, /borrowed from tower/)
    assert.match(text, /no longer shared by tower/)
    assert.ok(page.button('Remove Claude team') === undefined)
    assert.ok(page.button('Sign in to Claude team again') === undefined)
    assert.ok(page.button('Share Claude team with your machines') === undefined)
    assert.ok(page.button('Remove Claude old'))
  } finally { await page.unmount() }
})

test('a rename keeps an account that was added to the pool elsewhere', async () => {
  const second = { ...claude, id: 'id-3', label: 'second', is_default: false }
  const main = { id: 'p-1', provider: 'claude', label: 'main', accounts: ['id-1'], active: 'id-1', switch_at_limit: false }
  const other = { ...main, id: 'p-2', label: 'other', accounts: ['id-3'], active: 'id-3' }
  let listed = [claude]
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json(listed)
    if (call.action === 'agent_host.pools.create') {
      // Meanwhile another page adds an account and puts it in the first pool.
      listed = [claude, second]
      pools = [{ ...main, accounts: ['id-1', 'id-3'] }]
      return Response.json({ kind: 'conflict', message: 'already in a pool' }, { status: 409 })
    }
    return Response.json(other)
  })
  try {
    await page.click('New pool')
    await page.type('agent-pool-label', 'mine')
    await act(async () => document.getElementById('agent-pool-id-1')!.click())
    await page.click('Create pool')
    // The refusal stays, and the lists are the new ones all the same.
    assert.match(document.querySelector('[role=alert]')?.textContent ?? '', /already in a pool/)
    assert.match(page.container.textContent ?? '', /personal, second/)
    await page.click('Cancel')
    await page.click('Edit Claude pool main')
    await page.type('agent-pool-label', 'renamed')
    await page.click('Save pool')
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.pools.update')?.params, { pool_id: 'p-1', label: 'renamed' })
  } finally { await page.unmount() }
})

test('coming back to the page shows the account a pool has moved on to', async () => {
  const second = { ...claude, id: 'id-3', label: 'second', is_default: false }
  const main = { id: 'p-1', provider: 'claude', label: 'main', accounts: ['id-1', 'id-3'], active: 'id-1', switch_at_limit: true }
  pools = [main]
  const page = await open(() => Response.json([claude, second]))
  const active = () => document.querySelector('[aria-label="Active account of Claude pool main"]')?.textContent
  try {
    assert.equal(active(), 'personal')
    pools = [{ ...main, active: 'id-3' }]
    await act(async () => { window.dispatchEvent(new Event('focus')); await new Promise((resolve) => setTimeout(resolve, 20)) })
    assert.equal(active(), 'second')
  } finally { await page.unmount() }
})

test('a pool without accounts can still be renamed and removed', async () => {
  pools = [{ id: 'p-1', provider: 'claude', label: 'main', accounts: [], active: null, switch_at_limit: false }]
  const page = await open((call) => call.action === 'agent_host.accounts.list' ? Response.json([]) : Response.json(pools[0]))
  try {
    assert.ok(page.button('New pool') === undefined)
    await page.click('Edit Claude pool main')
    await page.type('agent-pool-label', 'renamed')
    await page.click('Save pool')
    assert.deepEqual(page.calls.find((call) => call.action === 'agent_host.pools.update')?.params, { pool_id: 'p-1', label: 'renamed' })
    assert.ok(page.button('Remove Claude pool main'))
  } finally { await page.unmount() }
})

test('the pool form takes the focus and gives it back', async () => {
  const main = { id: 'p-1', provider: 'claude', label: 'main', accounts: ['id-1'], active: 'id-1', switch_at_limit: false }
  pools = [main]
  const page = await open((call) => call.action === 'agent_host.accounts.list' ? Response.json([claude]) : Response.json(main))
  try {
    for (const name of ['New pool', 'Edit Claude pool main']) {
      await page.click(name)
      assert.equal(document.activeElement?.id, 'agent-pool-label')
      await page.click('Cancel')
      assert.ok(document.activeElement === page.button(name), `Cancel returns focus to ${name}`)
    }
  } finally { await page.unmount() }
})

test('plan use that cannot be read again keeps what was read before', async () => {
  let failing = false
  const page = await open(
    () => Response.json([claude]),
    () => failing
      ? Response.json({ kind: 'internal_error', message: 'no answer from the host' }, { status: 500 })
      : Response.json({ account_id: claude.id, windows: [{ name: 'Weekly', used_percent: 40, limit_reached: false, resets_at: null, read_at: '2026-01-01T00:00:00Z' }] }),
  )
  const shown = () => page.container.querySelector('[aria-label="Plan use of Claude personal"]')?.textContent ?? ''
  try {
    assert.match(shown(), /40% used/)
    failing = true
    await page.click('Check Claude personal')
    assert.match(shown(), /40% used.*no answer from the host/)
    // The next visit tries again without the usual wait.
    failing = false
    await act(async () => { window.dispatchEvent(new Event('focus')); await new Promise((resolve) => setTimeout(resolve, 20)) })
    assert.doesNotMatch(shown(), /no answer/)
  } finally { await page.unmount() }
})

test("empty plan data without a message remains visibly unknown", async () => {
  const page = await open(() => Response.json([claude]), (call) => Response.json({ account_id: call.params.account_id, windows: [] }))
  try {
    const shown = page.container.querySelector("[aria-label=\"Plan use of Claude personal\"]")
    assert.ok(shown)
    assert.match(shown.textContent ?? "", /Plan use: not known/)
    assert.doesNotMatch(shown.textContent ?? "", /0%/)
  } finally { await page.unmount() }
})

test("a pool account missing from the current account read is not claimed removed", async () => {
  pools = [{ id: "p-missing", provider: "claude", label: "partly known", accounts: [claude.id, "unknown-id"], active: "unknown-id", switch_at_limit: false }]
  const page = await open(() => Response.json([claude]))
  try {
    assert.match(page.container.textContent ?? "", /account not in this list/)
    assert.doesNotMatch(page.container.textContent ?? "", /account that was removed/)
    assert.equal(page.calls.some((call) => /agent_host\.pools\.(?:update|remove|create)/.test(call.action)), false)
  } finally { await page.unmount() }
})

test("an unread pool list with no accounts shows the error until the list is known", async () => {
  const page = await open(() => Response.json([]), undefined, true)
  const focus = () => act(async () => { window.dispatchEvent(new Event("focus")); await new Promise((resolve) => setTimeout(resolve, 40)) })
  try {
    assert.match(page.container.querySelector("[role=alert]")?.textContent ?? "", /no pools now/)
    assert.equal(page.button("New pool"), undefined)
    pools = [{ id: "empty-p", provider: "claude", label: "empty pool", accounts: [], active: null, switch_at_limit: false }]
    await focus()
    assert.ok(page.button("Edit Claude pool empty pool"))
    assert.equal(page.container.querySelector("[role=alert]"), null)
    pools = []
    await focus()
    assert.equal(page.button("Edit Claude pool empty pool"), undefined)
    assert.doesNotMatch(page.container.textContent ?? "", /A pool groups accounts/)
  } finally { await page.unmount() }
})

test('the gateway checks a shared Codex login on a joined machine and keeps approval on that machine', async () => {
  const laptop = { name: 'laptop', id: 'm1', connected: true, accounts_only: true, codex_sign_in: true, loans: [], joined_at: later, seen_at: later }
  machines = [laptop, { ...laptop, id: 'm2', name: 'away', connected: false }, { ...laptop, id: 'm3', name: 'restricted', accounts_only: false, codex_sign_in: false }]
  let ready = false
  let approved = false
  const page = await open((call) => {
    if (call.action === 'agent_host.accounts.list') return Response.json([{ ...codex, shared: true }, { ...claude, shared: true }])
    if (call.action === 'agent_host.accounts.check') return Response.json({ account_id: codex.id, ready })
    if (call.action === 'agent_host.accounts.sign_in') return Response.json({ expires_at: later, sign_in_id: 's-2', provider: 'codex', url: 'https://codex.example/device', user_code: 'ABCD-12345', needs_code: false })
    if (call.action === 'agent_host.accounts.sign_in_finish') return Response.json(approved ? { status: 'done', account: codex } : { status: 'waiting' })
    return Response.json({})
  })
  const signIn = 'Check and sign in to Codex work on laptop'
  const remote = () => page.calls.filter((call) => call.url.endsWith('/v1/agent-host/peers/laptop'))
  try {
    assert.equal(page.button('Check and sign in to Codex work on away')?.disabled, true)
    assert.equal(page.button('Check and sign in to Codex work on restricted'), undefined)
    assert.equal(page.button('Check and sign in to Claude personal on laptop'), undefined)
    await page.click(signIn)
    assert.match(page.container.textContent ?? '', /Sign in to Codex work on laptop/)
    await page.click('Cancel')
    assert.deepEqual(remote().map((call) => call.action), ['agent_host.accounts.check', 'agent_host.accounts.sign_in', 'agent_host.accounts.sign_in_finish', 'agent_host.accounts.sign_in_cancel'])
    approved = true
    await page.click(signIn)
    assert.match(page.container.textContent ?? '', /Signed in to Codex work on laptop/)
    ready = true
    await page.click(signIn)
    assert.match(page.container.textContent ?? '', /laptop is already signed in/)
    assert.equal(remote().length, 8)
    for (const call of remote()) {
      const step = /sign_in_(finish|cancel)$/.test(call.action)
      assert.deepEqual(call.params, { relay: true, account_id: codex.id, ...(step && { sign_in_id: 's-2' }) })
    }
  } finally { await page.unmount() }
})

test('a used account name is excluded and rejected before sign-in for that provider', async () => {
  const page = await open(() => Response.json([claude, codex]))
  try {
    const options = [...page.container.querySelectorAll<HTMLOptionElement>('#agent-account-label-choices option')].map(item => item.value)
    assert.ok(options.includes('work'))
    assert.ok(!options.includes('personal'))
    await page.type('agent-account-label', 'personal')
    await page.submit()
    assert.match(page.container.textContent ?? '', /already has an account with that name/)
    assert.ok(!page.calls.some(call => call.action === 'agent_host.accounts.sign_in'))
  } finally { await page.unmount() }
})
