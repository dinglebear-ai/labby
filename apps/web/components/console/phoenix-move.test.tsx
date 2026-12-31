import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import type { AgentSessionMove } from '../../lib/api/agent-moves-client.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })

const CHAT = 'ahp-session:/1'
const moving = (more: Partial<AgentSessionMove>): AgentSessionMove => ({ id: 'a', session: CHAT, title: 'Fix the build', to: 'tootie', state: 'moving', step: 'copying', copied_bytes: 0, total_bytes: 0, ...more })
const failure = (status: number, kind: string, message: string) => () => new Response(JSON.stringify({ kind, message }), { status })

/** Phoenix with one chat open, on a server whose moves the test decides. */
async function openPanel({ threads = [CHAT], machines = ['tootie'], moves = [] as AgentSessionMove[], running = false } = {}) {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const server = { threads, moves, asked: [] as object[], answer: (() => new Promise<Response>(() => undefined)) as () => Response | Promise<Response> }
  const realFetch = globalThis.fetch
  globalThis.fetch = (async (_url: unknown, init: RequestInit) => {
    const { action, params } = JSON.parse(String(init.body)) as { action: string; params: object }
    if (action === 'agent_host.sessions.moves') {
      const { forget } = params as { forget?: string }
      if (forget) server.moves = server.moves.filter((move) => move.session !== forget)
      return Response.json(server.moves)
    }
    if (action === 'agent_host.devices.list') return Response.json({ devices: machines.map((name) => ({ name, ssh: name, state: 'ready' })) })
    if (action === 'gateway.status') return Response.json([{ name: 'attic', server_name: 'labby' }, { name: 'github', server_name: 'github' }].filter(() => machines.length > 1))
    if (action === 'agent_host.sessions.move') { server.asked.push(params); return server.answer() }
    return Response.json([])
  }) as typeof fetch
  const { phoenixTestHost } = await import('../../lib/testing/phoenix-test-host.ts')
  const { __setPhoenixHostForTests } = await import('../../lib/api/phoenix-agent-host.ts')
  __setPhoenixHostForTests({
    ...phoenixTestHost,
    status: async () => ({ enabled: true, available: true, service: 'agent-host', capabilities: { turn_lifecycle: ['interrupt'], unsupported: [] } }) as never,
    moves: async () => server.moves,
    models: async () => ({ models: [] }),
    list: async () => ({ sessions: server.threads.map((session_id) => ({ session_id, title: 'Fix the build', preview: '', message_count: 1, turn_status: 'ready' })) }) as never,
    read: async () => ({ session_id: CHAT, status: 'ready', messages: [{ role: 'user', text: 'hello there' }], running }) as never,
  })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const rendered = await renderClient(<PhoenixAvailability/>)
  const settle = (ms = 5) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  const click = async (label: string) => {
    const button = [...document.querySelectorAll<HTMLButtonElement>('button')].find((entry) => (entry.getAttribute('aria-label') ?? entry.textContent) === label)
    assert.ok(button, `no button ${label}`)
    await act(async () => button.click())
    await settle()
  }
  await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await settle()
  return {
    server, settle, click,
    openChat: async () => { await click('Switch Phoenix thread'); await click('Fix the build') },
    menu: () => document.querySelector('[aria-label="Move chat"]')?.textContent ?? '',
    alert: () => document.querySelector('[aria-label="Move chat"] [role=alert]')?.textContent,
    panel: () => document.querySelector('[data-phoenix-panel]')?.textContent ?? '',
    submit: () => document.querySelector<HTMLButtonElement>('[aria-label="Move chat"] button[type=submit]'),
    type: async (label: string, text: string) => {
      const input = document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(input, text)
        input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
      })
    },
    close: async () => {
      await rendered.unmount()
      globalThis.fetch = realFetch
      __setPhoenixHostForTests(undefined)
      __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    },
  }
}

const MOVE = 'Move chat to another machine'
const spare = { provider: 'claude', account: { id: 'w', label: 'work' }, choices: [{ id: 's', label: 'spare' }] }

test('a chat moves to the machine that is picked, with its progress shown', async () => {
  const panel = await openPanel({ machines: ['tootie', 'steamy'] })
  try {
    assert.equal(document.querySelector(`[aria-label="${MOVE}"]`), null, 'nothing to move yet')
    await panel.openChat()
    await panel.click(MOVE)
    assert.match(panel.menu(), /tootie.*steamy.*attic/)
    assert.doesNotMatch(panel.menu(), /github/)
    assert.equal(panel.submit()!.disabled, true, 'no machine is picked for the person')
    let done: (response: Response) => void = () => {}
    panel.server.answer = () => new Promise((resolve) => { done = resolve })
    panel.server.moves = [moving({ to: 'steamy', copied_bytes: 1_048_576, total_bytes: 4_194_304 })]
    await panel.click('steamy')
    await panel.type('Folder there', ' /home/me/project ')
    await panel.click('Move to steamy')
    assert.deepEqual(panel.server.asked, [{ session: CHAT, to: 'steamy', working_directory: '/home/me/project' }])
    assert.match(panel.menu(), /Copying 1\.0 MB of 4\.0 MB/)
    panel.server.moves = [moving({ to: 'steamy', state: 'done' })]
    await act(async () => done(Response.json({ session: CHAT })))
    await panel.settle()
    assert.match(panel.panel(), /“Fix the build” now runs on steamy/)
    assert.doesNotMatch(panel.panel(), /hello there/, 'the chat that left is still open')
    assert.equal(panel.menu(), '')
  } finally { await panel.close() }
})

test('a refused move says why, and can be tried again', async () => {
  const panel = await openPanel()
  try {
    await panel.openChat()
    await panel.click(MOVE)
    panel.server.answer = failure(409, 'conflict', 'the Labby `tootie`: the folder /home/me/x does not exist on the other machine')
    await panel.click('Move to tootie')
    assert.match(panel.alert() ?? '', /folder \/home\/me\/x does not exist/)
    assert.match(panel.panel(), /hello there/)
    assert.equal(panel.submit()!.disabled, false)
  } finally { await panel.close() }
})

test('a chat whose account is not there waits until one is picked', async () => {
  const panel = await openPanel({ machines: ['tootie', 'steamy'] })
  try {
    await panel.openChat()
    await panel.click(MOVE)
    await panel.click('tootie')
    const body = {
      kind: 'agent_host_move_account', message: 'nothing moved: the session runs on the Claude account `work`, which the Labby `tootie` does not have. Choose the account it goes on with there: `home`, `spare`',
      provider: 'claude', account: { id: 'w', label: 'work' }, choices: [{ id: 'h', label: 'home', about: 'At its limit until Dec 30, 14:00 UTC' }, { id: 's', label: 'spare' }],
    }
    panel.server.answer = () => new Response(JSON.stringify(body), { status: 409 })
    await panel.click('Move to tootie')
    assert.match(panel.alert() ?? '', /nothing moved.*`work`/)
    assert.match(panel.menu(), /home \(At its limit until Dec 30, 14:00 UTC\)/)
    assert.equal(panel.submit()!.disabled, true, 'nobody picks for the person')
    await panel.click('spare')
    assert.equal(panel.submit()!.disabled, false)
    // The accounts of one machine say nothing of another.
    await panel.click('steamy')
    assert.doesNotMatch(panel.menu(), /spare/)
    await panel.click('tootie')
    await panel.click('spare')
    await panel.click('Move to tootie')
    assert.deepEqual(panel.server.asked, [{ session: CHAT, to: 'tootie' }, { session: CHAT, to: 'tootie', accounts: { claude: 's' } }])
  } finally { await panel.close() }
})

test('the accounts to pick from are still there when the menu is opened again', async () => {
  const panel = await openPanel({ machines: ['tootie', 'steamy'] })
  try {
    await panel.openChat()
    await panel.click(MOVE)
    await panel.click('tootie')
    panel.server.answer = () => new Response(JSON.stringify({ kind: 'agent_host_move_account', message: 'nothing moved: no such account', ...spare }), { status: 409 })
    await panel.click('Move to tootie')
    assert.match(panel.menu(), /spare/)
    await panel.click(MOVE)
    await panel.click(MOVE)
    assert.match(panel.alert() ?? '', /nothing moved/, 'no machine is picked yet')
    await panel.click('steamy')
    assert.equal(panel.alert(), undefined)
    await panel.click('tootie')
    await panel.click('spare')
    await panel.click('Move to tootie')
    assert.deepEqual(panel.server.asked.at(-1), { session: CHAT, to: 'tootie', accounts: { claude: 's' } })
  } finally { await panel.close() }
})

test('a move whose account went before its end is finished with the one that is picked', async () => {
  const error = { kind: 'agent_host_move_unfinished', message: 'its account is gone', ...spare }
  const panel = await openPanel({ threads: [], moves: [moving({ state: 'unfinished', step: 'finishing', error })] })
  try {
    await panel.click('Move chat, a move is not finished')
    panel.server.answer = () => new Response(JSON.stringify(error), { status: 502 })
    // The account can be back.
    await panel.click('Finish the move')
    assert.match(panel.alert() ?? '', /its account is gone/)
    await panel.click('spare')
    panel.server.answer = () => { panel.server.moves = []; return Response.json({ session: CHAT }) }
    await panel.click('Finish the move')
    assert.deepEqual(panel.server.asked, [{ session: CHAT, to: 'tootie' }, { session: CHAT, to: 'tootie', accounts: { claude: 's' } }])
    assert.match(panel.panel(), /now runs on tootie/)
  } finally { await panel.close() }
})

test('a move outlives the call that asked for it', async () => {
  const panel = await openPanel()
  try {
    await panel.openChat()
    await panel.click(MOVE)
    panel.server.answer = () => { panel.server.moves = [moving({ total_bytes: 9 })]; return new Response('gone', { status: 504 }) }
    await panel.click('Move to tootie')
    await panel.settle(1_100)
    assert.equal(panel.alert(), undefined)
    panel.server.moves = [moving({ state: 'done' })]
    await panel.settle(1_100)
    assert.match(panel.panel(), /now runs on tootie/)
    assert.equal(panel.server.asked.length, 1)
  } finally { await panel.close() }
})

test('a move that broke off can be finished with no chat open', async () => {
  const panel = await openPanel({ threads: [], moves: [moving({ state: 'unfinished', step: 'finishing', error: { kind: 'agent_host_move_unfinished', message: 'the connection was lost' } })] })
  try {
    await panel.click('Move chat, a move is not finished')
    assert.match(panel.menu(), /Fix the build to tootie is not finished/)
    assert.match(panel.alert() ?? '', /connection was lost/)
    panel.server.answer = () => { panel.server.moves = []; return Response.json({ session: CHAT }) }
    await panel.click('Finish the move')
    assert.deepEqual(panel.server.asked, [{ session: CHAT, to: 'tootie' }])
    assert.match(panel.panel(), /now runs on tootie/)
  } finally { await panel.close() }
})

test('an earlier move is not taken for one that never reached the server', async () => {
  const panel = await openPanel({ moves: [moving({ state: 'done' })] })
  try {
    await panel.openChat()
    await panel.click(MOVE)
    panel.server.answer = () => { throw new TypeError('offline') }
    await panel.click('Move to tootie')
    await panel.settle(1_100)
    assert.match(panel.alert() ?? '', /offline/)
    assert.match(panel.panel(), /hello there/)
    assert.doesNotMatch(panel.panel(), /now runs on/)
  } finally { await panel.close() }
})

test('a chat that another tab moves leaves here too, and what is typed stays', async () => {
  const panel = await openPanel({ moves: [moving({})] })
  try {
    await panel.openChat()
    await panel.click(MOVE)
    assert.equal(panel.submit(), null, 'it is on its way already')
    const draft = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(draft, 'and then')
      draft.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'and then' }) as unknown as Event)
    })
    panel.server.moves = [moving({ state: 'done' })]
    await panel.settle(1_100)
    assert.match(panel.panel(), /now runs on tootie/)
    assert.doesNotMatch(panel.panel(), /hello there/)
    assert.equal(document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!.value, 'and then')
  } finally { await panel.close() }
})

test('an unfinished move of a chat that is here again does not stand in its way', async () => {
  const panel = await openPanel({ moves: [moving({ state: 'unfinished' })] })
  try {
    await panel.openChat()
    await panel.click(MOVE)
    assert.doesNotMatch(panel.menu(), /not finished/)
    assert.equal(panel.submit()!.disabled, false)
  } finally { await panel.close() }
})

test('a move that broke off after the chat left here can be finished at once', async () => {
  const panel = await openPanel()
  try {
    await panel.openChat()
    await panel.click(MOVE)
    panel.server.answer = () => {
      panel.server.threads = []
      panel.server.moves = [moving({ state: 'unfinished', step: 'finishing' })]
      return failure(502, 'agent_host_move_unfinished', 'the connection was lost')()
    }
    await panel.click('Move to tootie')
    await panel.settle()
    assert.match(panel.menu(), /Fix the build to tootie is not finished/)
    panel.server.answer = () => { panel.server.moves = []; return Response.json({ session: CHAT }) }
    await panel.click('Finish the move')
    assert.deepEqual(panel.server.asked.at(-1), { session: CHAT, to: 'tootie' })
  } finally { await panel.close() }
})

test('an unfinished move can be taken off the list', async () => {
  const panel = await openPanel({ threads: [], moves: [moving({ state: 'unfinished' })] })
  try {
    await panel.click('Move chat, a move is not finished')
    await panel.click('Take it off this list')
    assert.equal(panel.menu(), '')
    assert.deepEqual(panel.server.asked, [])
  } finally { await panel.close() }
})

test('a chat can go to a machine that joined and is there, unless it only borrows accounts', async () => {
  const { listMoveMachines } = await import('../../lib/api/agent-moves-client.ts')
  const realFetch = globalThis.fetch
  const joined = [{ name: 'den', connected: true, accounts_only: false }, { name: 'away', connected: false, accounts_only: false }, { name: 'borrower', connected: true, accounts_only: true }]
  globalThis.fetch = (async (_url: unknown, init: RequestInit) => {
    const { action } = JSON.parse(String(init.body))
    if (action === 'agent_host.relay.status') return Response.json({ name: 'main', machines: joined, joined: null })
    return Response.json(action === 'agent_host.devices.list' ? { devices: [] } : [])
  }) as typeof fetch
  try {
    assert.deepEqual(await listMoveMachines(), ['den'])
  } finally { globalThis.fetch = realFetch }
})

test('a machine list that could not be read is not an empty one', async () => {
  const { listMoveMachines } = await import('../../lib/api/agent-moves-client.ts')
  const realFetch = globalThis.fetch
  const answer = (links: object[]) => (async (_url: unknown, init: RequestInit) => JSON.parse(String(init.body)).action === 'gateway.status' ? Response.json(links) : new Response(JSON.stringify({ kind: 'x', message: 'no devices now' }), { status: 500 })) as typeof fetch
  try {
    globalThis.fetch = answer([])
    await assert.rejects(listMoveMachines(), /no devices now/)
    globalThis.fetch = answer([{ name: 'attic', server_name: 'labby' }])
    assert.deepEqual(await listMoveMachines(), ['attic'])
  } finally { globalThis.fetch = realFetch }
})

test('a chat whose agent works stays', async () => {
  const panel = await openPanel({ running: true })
  try {
    await panel.openChat()
    await panel.click(MOVE)
    assert.match(panel.menu(), /once the agent is done/)
    assert.equal(panel.submit()!.disabled, true)
  } finally { await panel.close() }
})

test('without another machine the menu says how to get one', async () => {
  const panel = await openPanel({ machines: [] })
  try {
    await panel.openChat()
    await panel.click(MOVE)
    assert.match(panel.menu(), /no other machine yet/)
    assert.equal(panel.submit(), null)
  } finally { await panel.close() }
})
