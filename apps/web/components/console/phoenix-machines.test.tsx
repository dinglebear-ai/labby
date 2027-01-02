import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { addChangeset, changesetFile, scriptedAgentHost, type ScriptedAgentHost } from '../../lib/testing/agent-host-script.ts'
import { PhoenixAgentHost, __setPhoenixHostForTests } from '../../lib/api/phoenix-agent-host.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

const done = (text: string) => ({ id: text, startedAt: '2026-12-19T10:00:00.000Z', duration: 1, state: 'complete', message: { text, origin: { kind: 'user' } }, responseParts: [] })
const account = { schema: { type: 'object', properties: { account: { type: 'string', title: 'Account', enum: ['a'], enumLabels: ['work'] } } }, values: {} }

/** Phoenix on this machine, with `machines` linked to it. Every one has a chat “Same id” with the same id. A page opened `at` an address is left as it comes up. */
async function openPhoenix(t: TestContext, { machines = ['attic'], prepare = () => {}, retries = [5], at, known = true }: { at?: string; known?: boolean; machines?: string[]; prepare?: (name: string, host: ScriptedAgentHost) => void; retries?: number[] } = {}) {
  const stored = new Map([['labby.phoenix.agentHostFolder', '/here']])
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: (key: string) => stored.get(key) ?? null, setItem: (key: string, value: string) => stored.set(key, value), removeItem: (key: string) => stored.delete(key) } })
  const hosts: Record<string, ScriptedAgentHost> = {}
  const phoenixes: Record<string, PhoenixAgentHost> = {}
  for (const name of ['', ...machines]) {
    const host = hosts[name] = scriptedAgentHost()
    host.sessions[0].title = 'Same id'
    host.answers.resolveSessionConfig = () => account
    host.chat['ahp-chat:/s1'] = { turns: [done(`said on ${name || 'this machine'}`)] }
    prepare(name, host)
    phoenixes[name] = new PhoenixAgentHost(host.open, async () => ['claude'], retries, name)
  }
  __setPhoenixHostForTests((name) => phoenixes[name])
  const server = { calls: [] as Array<{ url: string; action: string; params: Record<string, unknown> }>, answers: {} as Record<string, (params: Record<string, unknown>, url: string) => Response | Promise<Response>> }
  const { fetch: had } = globalThis
  globalThis.fetch = (async (url: unknown, init: RequestInit) => {
    const { action, params } = JSON.parse(String(init.body))
    server.calls.push({ url: String(url), action, params })
    if (server.answers[action]) return server.answers[action](params, String(url))
    if (action === 'agent_host.devices.list') return Response.json({ devices: machines.map((name) => ({ name, ssh: name, state: 'ready' })) })
    return Response.json([])
  }) as typeof fetch
  __setBrowserSessionStateForTests(known ? { status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' } : { status: 'loading' })
  ;(window as unknown as { happyDOM: { setURL(url: string): void } }).happyDOM.setURL(`https://labby.test${at ?? '/'}`)
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability/>)
  t.after(async () => {
    await view.unmount()
    for (const phoenix of Object.values(phoenixes)) await phoenix.shutdown()
    globalThis.fetch = had
    __setPhoenixHostForTests(undefined)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  })
  const settle = (ms = 30) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  const when = async (ready: () => boolean) => {
    for (let step = 0; step < 250 && !ready(); step += 1) await settle(20)
    assert.ok(ready(), String(ready))
  }
  const find = (label: string) => [...document.querySelectorAll<HTMLButtonElement>('button')].find((button) => (button.getAttribute('aria-label') ?? button.textContent?.trim()) === label)
  const press = async (label: string) => {
    const button = find(label)
    assert.ok(button, `no button ${label}`)
    await act(async () => button.click())
    await settle()
  }
  const composer = () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')
  if (!at) await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await settle()
  return {
    title: () => document.querySelector('.phoenix-title')?.textContent,
    address: () => `${window.location.pathname}${window.location.search}`,
    signIn: async (sub: string) => {
      __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub }, expiresAt: Date.now() + 60_000, csrfToken: sub })
      await view.rerender(<PhoenixAvailability/>)
      await settle()
    },
    hosts, phoenixes, server, settle, when, press, find, composer, stored,
    text: () => document.querySelector('[data-phoenix-panel]')?.textContent ?? '',
    where: () => document.querySelector('[data-phoenix-machine]')?.textContent,
    machines: () => [...document.querySelectorAll('[aria-label="Machine"] [role=radio]')].map((choice) => [choice.textContent, choice.getAttribute('aria-checked')]),
    messages: () => [...document.querySelectorAll('.phoenix-msg-user')].map((message) => message.textContent),
    go: async (name: string) => { await press('Switch Phoenix thread'); await press(name) },
    toggle: async () => { await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) }); await settle() },
    alert: () => document.querySelector('.phoenix-composer [role=alert]')?.textContent ?? '',
    chips: () => [...document.querySelectorAll('.phoenix-mention')].map((chip) => chip.textContent),
    write: async (text: string) => {
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(composer(), text)
        composer()!.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
      })
    },
  }
}

test('without a linked machine there is no machine to choose', async (t) => {
  const panel = await openPhoenix(t, { machines: [] })
  await panel.press('Switch Phoenix thread')
  assert.deepEqual(panel.machines(), [])
  assert.equal(panel.where(), undefined)
})

test('another machine shows its own chats, and nothing of one is left in the other', async (t) => {
  const panel = await openPhoenix(t, { prepare: (name, host) => { if (name) addChangeset(host, [changesetFile('there.rs')]) } })
  await panel.go('Same id')
  assert.deepEqual(panel.messages(), ['said on this machine'])
  await panel.write('for here')
  await panel.press('Switch Phoenix thread')
  assert.deepEqual(panel.machines(), [['This machine', 'true'], ['attic', 'false']])
  await panel.press('attic')
  await panel.when(() => panel.composer() !== null)
  assert.equal(panel.where(), 'On attic')
  assert.deepEqual([panel.messages(), panel.composer()!.value], [[], ''])
  await panel.go('Same id')
  assert.deepEqual(panel.messages(), ['said on attic'])
  await panel.when(() => /1 file changed/.test(document.querySelector('.phoenix-changes-entry')?.textContent ?? ''))
  await panel.write('for there')
  await panel.press('Send message')
  await panel.when(() => panel.hosts.attic.dispatched.length === 1)
  assert.equal(panel.hosts[''].dispatched.length, 0)
  await panel.write('more for there')

  await panel.go('This machine')
  await panel.when(() => panel.messages().join() === 'said on this machine')
  assert.equal(panel.composer()!.value, 'for here', 'the draft waited')
  assert.equal(panel.where(), undefined)
  await panel.when(() => panel.hosts.attic.watched('ahp-').length === 0)
  await panel.go('attic')
  await panel.when(() => panel.composer()?.value === 'more for there')
})

test('the working folder is one for each machine', async (t) => {
  const panel = await openPhoenix(t)
  await panel.go('attic')
  await panel.press('Phoenix settings')
  const folder = document.querySelector<HTMLInputElement>('input[aria-label="Working folder on attic"]')!
  assert.equal(folder.value, '')
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(folder, '/srv/app')
    folder.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: '/srv/app' }) as unknown as Event)
  })
  assert.deepEqual([...panel.stored], [['labby.phoenix.agentHostFolder', '/here'], ['labby.phoenix.agentHostFolder:attic', '/srv/app']])
})

test('another person starts on this machine, with nothing of the one before', async (t) => {
  const panel = await openPhoenix(t)
  await panel.go('attic')
  await panel.go('Same id')
  await panel.write('my secret')
  await panel.signIn('somebody else')
  await panel.when(() => panel.composer() !== null)
  assert.deepEqual([panel.where(), panel.messages(), panel.composer()!.value], [undefined, [], ''])
  await panel.go('attic')
  await panel.when(() => panel.composer() !== null)
  assert.deepEqual([panel.messages(), panel.composer()!.value], [[], ''])
})

test('a linked Labby without a sign-in says so, and starts it', async (t) => {
  const panel = await openPhoenix(t, { prepare: (name, host) => { if (name) host.away = true } })
  panel.server.answers['agent_host.accounts.list'] = (_params, url) => { assert.equal(url, '/v1/agent-host/peers/attic'); return new Response(JSON.stringify({ kind: 'unknown_instance', message: 'you have no device named `attic`' }), { status: 400 }) }
  panel.server.answers['agent_host.peers.sign_in'] = () => Response.json({ authorization_url: 'https://attic.example/authorize' })
  const tab = { closed: false, opener: {}, location: { href: '' }, close: () => {} }
  Object.defineProperty(window, 'open', { configurable: true, value: () => tab })
  await panel.go('attic')
  await panel.when(() => /attic is not available/.test(panel.text()))
  assert.match(panel.text(), /need your own sign-in/)
  assert.equal(panel.composer(), null)
  await panel.press('Sign in to attic')
  assert.deepEqual(panel.server.calls.at(-1), { url: '/v1/agent-host', action: 'agent_host.peers.sign_in', params: { upstream: 'attic' } })
  assert.deepEqual([tab.location.href, tab.opener], ['https://attic.example/authorize', null])
  assert.match(panel.text(), /Finish the sign-in in the new tab/)
  panel.hosts.attic.away = false
  await panel.press('Try again')
  await panel.when(() => panel.composer() !== null)
  assert.equal(panel.where(), 'On attic')
})

test('a device that is away says why, and this machine is one press away', async (t) => {
  const panel = await openPhoenix(t, { prepare: (name, host) => { if (name) host.away = true } })
  panel.server.answers['agent_host.accounts.list'] = () => new Response(JSON.stringify({ kind: 'device_unreachable', message: 'No route to host' }), { status: 502 })
  await panel.go('attic')
  await panel.when(() => /could not reach attic: No route to host/.test(panel.text()))
  assert.equal(panel.find('Sign in to attic'), undefined)
  await panel.press('Show this machine')
  await panel.when(() => panel.composer() !== null)
  assert.equal(panel.where(), undefined)
})

test('a chat that moved is opened on its new machine, and can come back from there', async (t) => {
  const panel = await openPhoenix(t)
  panel.server.answers['agent_host.sessions.move'] = () => Response.json({})
  await panel.go('Same id')
  await panel.press('Move chat to another machine')
  await panel.press('Move to attic')
  await panel.when(() => /“Same id” now runs on attic\./.test(panel.text()))
  await panel.press('Open it on attic')
  await panel.when(() => panel.messages().join() === 'said on attic')
  assert.equal(document.querySelector('.phoenix-title')?.textContent, 'Same id')
  assert.match(panel.find('Agent settings, Claude')?.textContent ?? '', /Claude/, 'the chat brings its agent')
  assert.doesNotMatch(panel.text(), /New chat on send/)

  await panel.press('Move chat to another machine')
  assert.equal(document.querySelector('[aria-label="Move chat"] [role=radio]'), null, 'only this machine has the link')
  await panel.press('Move to this machine')
  assert.deepEqual(panel.server.calls.filter(({ action }) => action === 'agent_host.sessions.move').map(({ params }) => params), [{ session: 'ahp-session:/s1', to: 'attic' }, { session: 'ahp-session:/s1', from: 'attic' }])
  await panel.when(() => /now runs on this machine\./.test(panel.text()))
  await panel.press('Open it on this machine')
  await panel.when(() => panel.messages().join() === 'said on this machine')
})

/** Lets a word that starts with “@” complete to one file. */
const offerFile = (_name: string, host: ScriptedAgentHost) => {
  host.hello = { completionTriggerCharacters: ['/', '@'] }
  host.answers.completions = (params) => {
    const { text, offset } = params as unknown as { text: string; offset: number }
    return { items: [{ insertText: '@a.rs', rangeStart: text.lastIndexOf('@', offset - 1), rangeEnd: offset, attachment: { type: 'resource', uri: 'file:///there/a.rs', label: 'a.rs', displayKind: 'document' } }] }
  }
}

test('a chat that is opened where it moved to comes without what was put to another chat there', async (t) => {
  for (const sameChat of [true, false]) {
    await t.test(sameChat ? 'its own text stays' : 'nothing of another draft stays', async (t) => {
      const panel = await openPhoenix(t, { prepare: offerFile })
      panel.server.answers['agent_host.sessions.move'] = () => Response.json({})
      await panel.go('attic')
      await panel.go('Same id')
      await panel.write('see @a')
      await panel.settle()
      await act(async () => document.querySelector<HTMLElement>('[role=option]')!.click())
      assert.deepEqual([panel.composer()!.value, panel.chips()], ['see @a.rs ', ['a.rs']])
      if (!sameChat) {
        // The draft is one for a new chat now.
        await panel.press('Edit message')
        await panel.press('Switch Phoenix thread')
        await panel.press('+New')
        await panel.write('for a new chat')
      }
      await panel.go('This machine')
      await panel.go('Same id')
      await panel.press('Move chat to another machine')
      await panel.press('Move to attic')
      await panel.when(() => /now runs on attic\./.test(panel.text()))
      await panel.press('Open it on attic')
      await panel.when(() => panel.messages().join() === 'said on attic')
      assert.deepEqual([panel.composer()!.value, panel.chips()], [sameChat ? 'see @a.rs ' : '', []])
      assert.doesNotMatch(panel.text(), /New chat on send/)
    })
  }
})

test('a message that is to start a new chat still does after a look at another machine', async (t) => {
  const panel = await openPhoenix(t)
  await panel.go('Same id')
  await panel.press('Edit message')
  assert.match(panel.text(), /New chat on send/)
  await panel.go('attic')
  await panel.go('This machine')
  await panel.when(() => panel.composer()?.value === 'said on this machine')
  assert.match(panel.text(), /New chat on send/)
  await panel.press('Send message')
  await panel.when(() => panel.hosts[''].requests.some(({ method }) => method === 'createSession'))
  assert.equal(panel.hosts[''].dispatched.some(({ channel }) => channel === 'ahp-chat:/s1'), false)
})

test('Phoenix that is opened again on a machine that went away says why, and offers the sign-in', async (t) => {
  const panel = await openPhoenix(t)
  panel.server.answers['agent_host.accounts.list'] = () => new Response(JSON.stringify({ kind: 'unknown_instance', message: 'you have no device named `attic`' }), { status: 400 })
  await panel.go('attic')
  await panel.when(() => panel.composer() !== null)
  await panel.toggle()
  panel.hosts.attic.away = true
  panel.hosts.attic.drop()
  await panel.toggle()
  await panel.when(() => /attic is not available/.test(panel.text()))
  assert.ok(panel.find('Sign in to attic'))
  const again = panel.find('Try again')!
  await act(async () => { again.focus(); again.click() })
  assert.equal(document.activeElement?.hasAttribute('data-phoenix-panel'), true, 'the button is gone, and the keyboard goes on from the panel')
})

test('an open chat says that its machine is away, and what is asked of it says so in plain words', async (t) => {
  const panel = await openPhoenix(t, { retries: [2_000] })
  await panel.go('attic')
  await panel.go('Same id')
  const dot = () => document.querySelector('.phoenix-status-dot')?.getAttribute('aria-label')
  assert.equal(dot(), 'Phoenix available')
  panel.hosts.attic.away = true
  panel.hosts.attic.drop()
  await panel.when(() => /The connection to attic is down/.test(panel.text()))
  assert.equal(dot(), 'Phoenix can’t be reached')
  await panel.when(() => /lost its connection/.test(panel.alert()))
  await panel.write('hello')
  await panel.press('Send message')
  await panel.when(() => /^Phoenix could not connect to attic\./.test(panel.alert()))
  assert.equal(panel.composer()!.value, 'hello')
  panel.hosts.attic.away = false
  await panel.press('Send message')
  await panel.when(() => panel.hosts.attic.dispatched.length === 1)
  await panel.when(() => !/connection to attic is down/.test(panel.text()) && dot() === 'Phoenix available')
})

test('a chat that is still starting keeps Phoenix on its machine', async (t) => {
  const panel = await openPhoenix(t, { prepare: (_name, host) => { host.answers.createSession = () => new Promise(() => undefined) } })
  await panel.write('hello')
  await panel.press('Send message')
  await panel.go('attic')
  assert.equal(panel.where(), undefined)
  assert.match(panel.text(), /Your message is still on its way/)
})

test('guidance that a linked machine has yet to answer keeps Phoenix there', async (t) => {
  const panel = await openPhoenix(t, { prepare: (name, host) => {
    offerFile(name, host)
    host.chat['ahp-chat:/s1'] = { activeTurn: { ...done('said on attic'), responseParts: [] } }
  } })
  await panel.go('attic')
  await panel.go('Same id')
  await panel.write('see @a')
  await panel.settle()
  await act(async () => document.querySelector<HTMLElement>('[role=option]')!.click())
  await panel.press('Steer Phoenix')
  await panel.go('This machine')
  assert.equal(panel.where(), 'On attic')
  assert.match(panel.text(), /Your message is still on its way/)
  panel.hosts.attic.take('no such file')
  await panel.when(() => /refused this message: no such file/.test(panel.alert()))
  assert.equal(panel.composer()!.value, 'see @a.rs')
  await panel.press('This machine')
  await panel.when(() => panel.where() === undefined)
})

test('a message that waits for a dropped connection keeps Phoenix on its machine', async (t) => {
  const panel = await openPhoenix(t)
  await panel.go('attic')
  await panel.go('Same id')
  panel.hosts.attic.away = 'silent'
  panel.hosts.attic.drop()
  await panel.settle()
  await panel.write('do not lose this')
  await panel.press('Send message')
  await panel.go('This machine')
  assert.equal(panel.where(), 'On attic')
  assert.match(panel.text(), /Your message is still on its way/)
})

test('a link to a chat opens it, on this machine or on a linked one', async (t) => {
  const here = await openPhoenix(t, { at: '/agents/?chat=ahp-session%3A%2Fs1&tab=all' })
  await here.when(() => here.messages().join() === 'said on this machine')
  assert.equal(here.where(), undefined)
  await here.when(() => here.title() === 'Same id')
  assert.equal(here.address(), '/agents/?tab=all', 'a reload does not open it again')
  await here.write('goes on')
  await here.press('Send message')
  await here.when(() => here.hosts[''].dispatched.length === 1)
  await here.toggle()
  assert.equal(here.text(), '')
})

test('a link to a chat of a linked machine opens it there', async (t) => {
  const there = await openPhoenix(t, { at: '/?chat=ahp-session%3A%2Fs1&machine=attic' })
  await there.when(() => there.messages().join() === 'said on attic')
  assert.equal(there.where(), 'On attic')
  assert.deepEqual(there.hosts.attic.dispatched, [])
  assert.equal(there.address(), '/')
})

test('a link to a chat waits until it is known who opens it', async (t) => {
  const panel = await openPhoenix(t, { at: '/?chat=ahp-session%3A%2Fs1', known: false })
  assert.equal(panel.text(), '')
  await panel.signIn('operator')
  await panel.when(() => panel.messages().join() === 'said on this machine')
})

test('a link that names no chat opens nothing', async (t) => {
  for (const at of ['/?chat=', '/?chat=javascript%3Aalert(1)', '/?machine=attic']) {
    const panel = await openPhoenix(t, { at })
    assert.equal(panel.text(), '', at)
  }
})
