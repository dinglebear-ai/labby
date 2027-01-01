import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { AhpClient, InMemoryTransport } from '@microsoft/agent-host-protocol/client'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { installPhoenixTestHost, phoenixTestHost } from '../../lib/testing/phoenix-test-host.ts'
import { PhoenixAgentHost, type AgentHostClient } from '../../lib/api/phoenix-agent-host.ts'
installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
Object.defineProperty(globalThis, 'NodeFilter', { configurable: true, value: window.NodeFilter })
Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })

installPhoenixTestHost()

// The dock button and ⌘J both toggle Phoenix through this window event.
const openPhoenix = () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) }

test('Phoenix surfaces model discovery failures after available status', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const { action } = JSON.parse(String(init?.body)) as { action: string }
    if (action === 'phoenix.status') return new Response(JSON.stringify({ available: true }), { status: 200 })
    if (action === 'phoenix.models.list') return new Response(JSON.stringify({ message: 'Model catalog unavailable' }), { status: 503 })
    return new Response(JSON.stringify({ sessions: [] }), { status: 200 })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    assert.match(document.querySelector('[aria-label="Phoenix session"]')?.textContent ?? '', /Model catalog unavailable/)
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('Phoenix ignores model discovery that fails after unmount', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  let failModels: ((reason: Error) => void) | undefined
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const { action } = JSON.parse(String(init?.body)) as { action: string }
    if (action === 'phoenix.status') return new Response(JSON.stringify({ available: true }), { status: 200 })
    if (action === 'phoenix.models.list') return new Promise<Response>((_resolve, reject) => { failModels = reject })
    return new Response(JSON.stringify({ sessions: [] }), { status: 200 })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    assert.ok(failModels, 'model discovery started')
    await view.unmount()
    const fail = failModels
    await act(async () => { fail(new Error('connection closed')); await new Promise(resolve => setTimeout(resolve, 0)) })
  } finally {
    if (view.container.isConnected) await view.unmount()
    globalThis.fetch = originalFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('Phoenix opens an explicit unavailable session panel without simulated send actions', async () => {
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    assert.ok(document.querySelector('[aria-label="Phoenix session"]') === null, 'Phoenix starts closed')
    await act(async () => openPhoenix())
    const panel = document.querySelector('[aria-label="Phoenix session"]'); assert.ok(panel)
    assert.match(panel.textContent ?? '', /Running this is not available/)
    assert.match(panel.textContent ?? '', /runs on the computer that runs this Labby’s agents/)
    assert.ok(panel.querySelector('textarea') === null)
    assert.ok(panel.querySelector('button[aria-label="Send"]') === null)
    assert.ok(panel.querySelector('button[aria-label="Send message"]') === null)
    assert.ok(panel.querySelector('[aria-label="Suggested prompts"]') === null)
    assert.equal(panel.querySelector('a')?.getAttribute('href'), '/agents')
    assert.match(panel.querySelector('a')?.textContent ?? '', /View agents/)
    const close = panel.querySelector('button[aria-label="Close Phoenix panel"]'); assert.ok(close)
    await act(async () => { close.dispatchEvent(new window.MouseEvent('click', { bubbles: true }) as unknown as Event) })
    assert.ok(document.querySelector('[aria-label="Phoenix session"]') === null)
  } finally { await view.unmount() }
})

test('Phoenix says why it is unavailable: no agent account, or an agent host it cannot reach', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  const originalStatus = phoenixTestHost.status
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const shown = async () => {
    const view = await renderClient(<PhoenixAvailability />)
    try {
      await act(async () => openPhoenix())
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
      assert.ok(document.querySelector('textarea[aria-label="Message Phoenix"]') === null)
      return document.querySelector('[aria-label="Phoenix session"]')?.textContent ?? ''
    } finally { await view.unmount() }
  }
  try {
    phoenixTestHost.status = async () => ({ available: false, reason: 'You have no Claude or Codex account here.' })
    assert.match(await shown(), /Running this is not available.*You have no Claude or Codex account here\./)
    phoenixTestHost.status = async () => { throw new Error('socket refused') }
    globalThis.fetch = (async () => new Response(JSON.stringify({ message: 'not found' }), { status: 404 })) as typeof fetch
    assert.match(await shown(), /This Labby does not run the agent service/)
  } finally {
    phoenixTestHost.status = originalStatus
    globalThis.fetch = originalFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('Phoenix without an agent account links to the page that adds one, for as long as that is the reason', async () => {
  const { capabilityForPath } = await import('./nav-model')
  const capabilities = ['/settings/accounts/', '/agents'].map(capabilityForPath).filter((value): value is NonNullable<typeof value> => value != null)
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf',
    authority: { schemaVersion: 1, compatibilityGeneration: 1, principalId: 'fixture', organizationId: 'fixture', activeOwner: { kind: 'personal', id: 'fixture' }, teams: [], projects: [], capabilities, generation: 1 } })
  const originalFetch = globalThis.fetch
  const original = { ...phoenixTestHost }
  let agents: object[] = [{ provider: 'claude', displayName: 'Claude', description: '', models: [] }]
  let accounts = async (): Promise<string[]> => []
  const hosts: PhoenixAgentHost[] = []
  // Phoenix's own client, on a host that only says which agents it has.
  const connect = () => {
    const host = new PhoenixAgentHost(async () => {
      const [near, far] = InMemoryTransport.pair()
      void (async () => {
        for (let frame = await far.recv(); frame; frame = await far.recv()) {
          const { id, method } = JSON.parse(frame.kind === 'text' ? frame.text : '{}')
          if (id === undefined) continue
          const result = method === 'initialize' ? { protocolVersion: '1.1.0', serverSeq: 0, snapshots: [{ resource: 'ahp-root://', fromSeq: 0, state: { agents } }] } : { items: [] }
          void far.send(JSON.stringify({ jsonrpc: '2.0', id, result }))
        }
      })()
      const client = new AhpClient(near)
      client.connect()
      return client as unknown as AgentHostClient
    }, () => accounts())
    hosts.push(host)
    Object.assign(phoenixTestHost, { status: () => host.status(), models: () => host.models(), list: () => host.list() })
  }
  connect()
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  const panel = () => document.querySelector('[aria-label="Phoenix session"]')
  const toggle = async () => {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  }
  const links = () => [...panel()?.querySelectorAll('.phoenix-unavailable a') ?? []].map((link) => [link.textContent, link.getAttribute('href')])
  try {
    await toggle()
    assert.match(panel()?.textContent ?? '', /You have no Claude or Codex account.*Add one in Settings, Agent accounts, then reopen Phoenix\./)
    assert.doesNotMatch(panel()?.textContent ?? '', /agent_host\./, 'the panel names no API action')
    assert.deepEqual(links(), [['Open Agent accounts', '/settings/accounts']])

    // Following it leaves the page to the settings.
    const link = panel()?.querySelector('.phoenix-unavailable a'); assert.ok(link)
    link.addEventListener('click', (event) => event.preventDefault())
    await act(async () => { link.dispatchEvent(new window.MouseEvent('click', { bubbles: true, cancelable: true }) as unknown as Event) })
    assert.ok(panel() === null)

    // The host went away meanwhile: the reason is another one, and so is the link.
    const { status } = phoenixTestHost
    phoenixTestHost.status = async () => { throw new Error('socket refused') }
    globalThis.fetch = (async () => new Response(JSON.stringify({ message: 'not found' }), { status: 404 })) as typeof fetch
    await toggle()
    assert.match(panel()?.textContent ?? '', /This Labby does not run the agent service/)
    assert.deepEqual(links(), [['View agents', '/agents']])
    phoenixTestHost.status = status
    await toggle()

    // With an account added, the next opening has a composer.
    accounts = async () => ['claude']
    await toggle()
    assert.ok(panel()?.querySelector('textarea[aria-label="Message Phoenix"]'))
    await toggle()

    accounts = async () => { throw new Error('database is locked') }
    await toggle()
    assert.match(panel()?.textContent ?? '', /could not read your agent accounts: database is locked/)
    assert.deepEqual(links(), [['View agents', '/agents']])
    await toggle()

    // An account does not help a host that has no agent to run with it.
    agents = []
    accounts = async () => []
    connect()
    await toggle()
    assert.match(panel()?.textContent ?? '', /has no agents to run/)
    assert.deepEqual(links(), [['View agents', '/agents']])
  } finally {
    await view.unmount()
    for (const host of hosts) await host.shutdown()
    Object.assign(phoenixTestHost, original)
    globalThis.fetch = originalFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

/** The panel on a host that is available; `finish` lets what was asked arrive. */
async function openedPhoenix(t: test.TestContext, host: Partial<typeof phoenixTestHost> = {}) {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf',
    authority: { schemaVersion: 1, compatibilityGeneration: 1, principalId: 'fixture', organizationId: 'fixture', activeOwner: { kind: 'personal', id: 'fixture' }, teams: [], projects: [], capabilities: ['platform.manage'], generation: 1 } })
  const original = { ...phoenixTestHost }
  Object.assign(phoenixTestHost, { status: async () => ({ available: true }), models: async () => ({ models: [] }), list: async () => ({ sessions: [] }), ...host })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  t.after(async () => {
    await view.unmount()
    Object.assign(phoenixTestHost, original)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  })
  const finish = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
  const toggle = async () => { await act(async () => openPhoenix()); await finish() }
  const panel = () => document.querySelector<HTMLElement>('[aria-label="Phoenix session"]')
  const press = async (label: string) => { await act(async () => panel()!.querySelector<HTMLElement>(`[aria-label="${label}"]`)!.click()) }
  return { finish, toggle, panel, press }
}

test('a reopened panel gives no old reason while Phoenix asks again', async (t) => {
  let answer!: (status: { available: boolean }) => void
  const { finish, toggle, panel } = await openedPhoenix(t, { status: async () => ({ available: false, reason: 'You have no account here.', needsAccount: true }) })
  await toggle()
  assert.match(panel()?.textContent ?? '', /You have no account here/)
  await toggle()
  phoenixTestHost.status = () => new Promise((resolve) => { answer = resolve })
  await toggle()
  assert.match(panel()?.textContent ?? '', /Connecting to Phoenix/)
  assert.doesNotMatch(panel()?.textContent ?? '', /You have no account here|unavailable/)
  await act(async () => answer({ available: true })); await finish()
  assert.ok(panel()?.querySelector('textarea'))
  // A panel that worked keeps its composer meanwhile.
  await toggle()
  await toggle()
  assert.ok(panel()?.querySelector('textarea'))
})

test('the thread list is called empty only once the host has listed the threads', async (t) => {
  let answer!: (list: { sessions: [] }) => void
  const threads = () => document.querySelector('[aria-label="Phoenix threads"]')?.textContent ?? ''
  const { finish, toggle, press } = await openedPhoenix(t, { list: () => new Promise((resolve) => { answer = resolve }) })
  await toggle()
  await press('Switch Phoenix thread')
  assert.match(threads(), /Loading threads/)
  assert.doesNotMatch(threads(), /No previous Phoenix threads/)
  await act(async () => answer({ sessions: [] })); await finish()
  assert.match(threads(), /No previous Phoenix threads/)
  assert.doesNotMatch(threads(), /Loading/)

  // Opening the panel takes the keyboard, which dismisses a menu left open before.
  const reopen = async () => { await toggle(); await toggle(); await press('Switch Phoenix thread') }

  // What was listed before stays, next to the reason that it can be old.
  phoenixTestHost.list = async () => ({ sessions: [{ session_id: 's1', title: 'Deploy notes', preview: '', message_count: 0, turn_status: 'ready' }] })
  await reopen()
  assert.match(threads(), /Deploy notes/)
  phoenixTestHost.list = async () => { throw new Error('store is locked') }
  await reopen()
  assert.match(threads(), /could not read your threads: store is locked/)
  assert.match(threads(), /Deploy notes/)
  assert.doesNotMatch(threads(), /No previous Phoenix threads/)
  phoenixTestHost.list = () => new Promise((resolve) => { answer = resolve })
  await reopen()
  assert.doesNotMatch(threads(), /could not read/)
  await act(async () => answer({ sessions: [] })); await finish()
  assert.match(threads(), /No previous Phoenix threads/)
  assert.doesNotMatch(threads(), /could not read|Deploy notes/)

  phoenixTestHost.list = async () => { throw new Error('store is locked') }
  await reopen()
  assert.match(threads(), /could not read/)
  phoenixTestHost.status = async () => ({ available: false, reason: 'No account.' })
  await reopen()
  assert.doesNotMatch(threads(), /could not read/)
  assert.match(threads(), /Threads show once Phoenix is available/)
  assert.doesNotMatch(threads(), /No previous Phoenix threads/)
})

test('closing Phoenix gives the keyboard back to where it was opened from', async (t) => {
  const opener = document.body.appendChild(document.createElement('button'))
  const other = document.body.appendChild(document.createElement('button'))
  t.after(() => { opener.remove(); other.remove() })
  const { toggle, panel, press } = await openedPhoenix(t)
  opener.textContent = 'opener'
  const focused = () => `the keyboard is on ${document.activeElement?.tagName} ${document.activeElement?.textContent}`
  opener.focus()
  await toggle()
  assert.ok(document.activeElement === panel(), 'the panel takes the keyboard')
  panel()!.querySelector('textarea')!.focus()
  await act(async () => { panel()!.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }) as unknown as Event) })
  assert.ok(!panel())
  assert.ok(document.activeElement === opener, focused())
  await toggle()
  await press('Close Phoenix panel')
  assert.ok(document.activeElement === opener, focused())
  // Who went on to another control stays there.
  await toggle()
  other.focus()
  await toggle()
  assert.ok(document.activeElement === other, focused())
  // A control that is gone takes no focus.
  await toggle()
  other.remove()
  await toggle()
  assert.ok(document.activeElement === document.body, focused())
})

test('the settings link leaves a docked panel open, and closes one that covers the page', async (t) => {
  const original = window.matchMedia
  t.after(() => { window.matchMedia = original })
  const { toggle, panel, press } = await openedPhoenix(t)
  const follow = async (narrow: boolean) => {
    window.matchMedia = ((query: string) => ({ matches: !narrow && query === '(min-width: 901px)', addEventListener() {}, removeEventListener() {} })) as unknown as typeof window.matchMedia
    await press('Phoenix settings')
    const link = panel()!.querySelector<HTMLAnchorElement>('a[href^="/settings"]')!
    link.addEventListener('click', (event) => event.preventDefault())
    await act(async () => link.click())
  }
  await toggle()
  await follow(false)
  assert.ok(panel())
  assert.ok(!panel()!.querySelector('[aria-label="Phoenix settings menu"]'))
  await follow(true)
  assert.ok(!panel())
})

test('Phoenix docks as the left column and tells the shell while it is open', async () => {
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  const [{ PhoenixAvailability }, { ConsoleShellProvider, useConsoleShell }, { renderClient }] = await Promise.all([
    import('./console-global-tools.tsx'),
    import('./console-shell-context.tsx'),
    import('../../lib/testing/dom-test-utils.tsx'),
  ])
  function DockState() {
    const { phoenixDocked } = useConsoleShell()
    return <output data-phoenix-reserved-space={phoenixDocked ? 'left' : 'none'} />
  }
  const view = await renderClient(<ConsoleShellProvider><PhoenixAvailability/><DockState/></ConsoleShellProvider>)
  try {
    assert.equal(view.container.querySelector('output')?.getAttribute('data-phoenix-reserved-space'), 'none')
    await act(async () => openPhoenix())
    const panel = document.querySelector<HTMLElement>('[aria-label="Phoenix session"]'); assert.ok(panel)
    assert.equal(panel.tagName, 'ASIDE')
    assert.ok(panel.classList.contains('phoenix-panel'), 'the panel uses the left-docked column styles')
    assert.ok(panel.classList.contains('orbit-glass'))
    assert.ok(panel.querySelector('button[aria-label="Resize Phoenix panel"]') === null)
    assert.ok(panel.querySelector('button[aria-label="Dock Phoenix right"]') === null)
    assert.equal(view.container.querySelector('output')?.getAttribute('data-phoenix-reserved-space'), 'left')

    await act(async () => panel.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true }) as unknown as Event))
    assert.ok(document.querySelector('[aria-label="Phoenix session"]') === null, 'Escape closes Phoenix')
    assert.equal(view.container.querySelector('output')?.getAttribute('data-phoenix-reserved-space'), 'none')

    await act(async () => openPhoenix())
    assert.ok(document.querySelector('[aria-label="Phoenix session"]'))
    await act(async () => openPhoenix())
    assert.ok(document.querySelector('[aria-label="Phoenix session"]') === null, 'the toggle event closes an open panel')
  } finally { await view.unmount() }
})

test('Phoenix sends a real turn through the agent host and renders the reply', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  const actions: string[] = []
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body)) as { action: string }
    actions.push(body.action)
    if (body.action === 'phoenix.status') return new Response(JSON.stringify({ available: true }), { status: 200 })
    if (body.action === 'phoenix.models.list') return new Response(JSON.stringify({ models: [{ id: 'gpt', model: 'gpt', displayName: 'GPT', description: 'Fast model', isDefault: true }] }), { status: 200 })
    if (body.action === 'phoenix.session.list') return new Response(JSON.stringify({ sessions: [] }), { status: 200 })
    if (body.action === 'phoenix.session.start') return new Response(JSON.stringify({ session_id: 'phoenix-1', status: 'ready', messages: [] }), { status: 200 })
    return new Response(JSON.stringify({ session_id: 'phoenix-1', status: 'ready', messages: [{ role: 'user', text: 'Is Labby connected?' }, { role: 'assistant', text: 'The gateway is connected.' }], events: [{ method: 'thread/tokenUsage/updated', params: { tokenUsage: { total: { totalTokens: 4096 }, modelContextWindow: 200_000 } } }] }), { status: 200 })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
    const panel = document.querySelector('[aria-label="Phoenix session"]'); assert.ok(panel)
    assert.equal(panel.querySelector('[title="Click to rename"]')?.textContent, 'Phoenix')
    assert.ok(panel.querySelector('[aria-label^="Context usage"]') === null, 'no meter before the session reports usage')
    assert.match(panel.textContent ?? '', /Connected to this Labby's agent service/)
    assert.match(panel.querySelector('.phoenix-composer-bar')?.textContent ?? '', /Agent service/)
    assert.equal(panel.querySelector('textarea')?.getAttribute('placeholder'), 'Ask a follow-up, / for commands', 'nothing completes “@” before there is a chat')
    assert.equal(panel.querySelectorAll('button').length >= 5, true)
    assert.ok(panel.querySelector('button[aria-label="Switch Phoenix thread"]'))
    assert.ok(panel.querySelector('button[aria-label="Phoenix settings"]'))
    assert.ok(panel.querySelector('select') === null)
    assert.ok(panel.querySelector('button[aria-label="Agent settings, GPT"]'), 'the picker names the agent')
    const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')
    assert.ok(input)
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set
      setter?.call(input, 'Is Labby connected?')
      input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'Is Labby connected?' }) as unknown as Event)
    })
    await act(async () => input.form!.requestSubmit())
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
    assert.deepEqual(actions.filter((action) => action !== 'phoenix.session.list'), ['phoenix.status', 'phoenix.models.list', 'phoenix.session.start', 'phoenix.turn.send'])
    assert.match(panel.textContent ?? '', /The gateway is connected/)
    assert.equal(panel.querySelectorAll('[data-phoenix-message]').length, 2)
    assert.ok(panel.querySelector('[aria-label="Context usage 2% (4,096 / 200,000 tokens)"]'))
    assert.ok(panel.querySelector('button[aria-label="Edit message"]'))
    assert.ok(panel.querySelector('button[aria-label="Copy preceding prompt to new conversation"]'))
    assert.ok(panel.querySelector('button[aria-label="Copy answer"]'))
    assert.equal(document.querySelector('[aria-label="Close Phoenix panel"]')?.classList.contains('size-11'), true)
  } finally {
    globalThis.fetch = originalFetch
    await view.unmount()
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('Phoenix exposes a Stop control that interrupts an in-flight turn', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  const actions: string[] = []
  let resolveSend: ((response: Response) => void) | undefined
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body)) as { action: string }
    actions.push(body.action)
    if (body.action === 'phoenix.status') return new Response(JSON.stringify({ available: true, capabilities: { turn_lifecycle: ['start', 'completed', 'interrupt'] } }), { status: 200 })
    if (body.action === 'phoenix.models.list') return new Response(JSON.stringify({ models: [] }), { status: 200 })
    if (body.action === 'phoenix.session.list') return new Response(JSON.stringify({ sessions: [] }), { status: 200 })
    if (body.action === 'phoenix.session.start') return new Response(JSON.stringify({ session_id: 'phoenix-stop', status: 'ready', messages: [] }), { status: 200 })
    if (body.action === 'phoenix.turn.interrupt') return new Response(JSON.stringify({ session_id: 'phoenix-stop', status: 'ready', messages: [{ role: 'user', text: 'Keep working' }], events: [{ method: 'turn/interrupted', params: {} }] }), { status: 200 })
    return new Promise<Response>((resolve) => { resolveSend = resolve })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
    const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]'); assert.ok(input)
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set?.call(input, 'Keep working')
      input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'Keep working' }) as unknown as Event)
    })
    await act(async () => { input.form!.requestSubmit(); await new Promise((resolve) => setTimeout(resolve, 0)) })
    const stop = document.querySelector<HTMLButtonElement>('button[aria-label="Stop Phoenix"]'); assert.ok(stop)
    await act(async () => { stop.click(); await new Promise((resolve) => setTimeout(resolve, 0)) })
    assert.deepEqual(actions.filter((action) => action !== 'phoenix.session.list'), ['phoenix.status', 'phoenix.models.list', 'phoenix.session.start', 'phoenix.turn.send', 'phoenix.turn.interrupt'])
    resolveSend?.(new Response(JSON.stringify({ session_id: 'phoenix-stop', status: 'ready', messages: [{ role: 'user', text: 'Keep working' }, { role: 'assistant', text: 'Stopped.' }] }), { status: 200 }))
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
  } finally {
    globalThis.fetch = originalFetch
    await view.unmount()
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('a question keeps what was typed until its answer is sent, in its own chat, and also after a dropped connection', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
  const original = { ...phoenixTestHost }
  let inputs = [{ requestId: 'q1', message: '', questions: [{ id: 'c', message: 'Which color?', kind: 'single-select' as const, options: [{ id: 'r', label: 'Red' }], allowFreeformInput: true }] }]
  let reads = 0, drop = () => {}, fail = true, approvals: unknown[] = []
  const scrolled: unknown[] = []
  const sent: unknown[][] = []
  const session = (running: boolean, id = 's1') => ({ session_id: id, status: 'ready', messages: [{ role: 'user', text: 'go' }], events: [], approvals, inputs, running }) as Awaited<ReturnType<typeof phoenixTestHost.read>>
  Object.assign(phoenixTestHost, {
    status: async () => ({ available: true }),
    models: async () => ({ models: [{ model: 'claude', displayName: 'Claude' }] }),
    list: async () => ({ sessions: [{ session_id: 's2', title: 'Other chat', preview: '', message_count: 1, turn_status: 'ready' }] }),
    start: async () => session(false),
    send: () => new Promise((_resolve, reject) => { drop = () => reject(new Error('The agent service connection closed')) }),
    read: async (id: string) => { reads += 1; return session(true, id) },
    answerInput: async (...answer: unknown[]) => { sent.push(answer); if (fail) throw new Error('The connection dropped') },
  })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  const settle = (ms = 0) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  const form = () => document.querySelector('form[aria-label="Agent question"]')
  const typed = () => form()?.querySelector<HTMLInputElement>('[aria-label="Your own answer"]')
  const type = () => act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(typed(), 'Purple')
    typed()!.dispatchEvent(new Event('input', { bubbles: true }))
    typed()!.dispatchEvent(new Event('change', { bubbles: true }))
  })
  const press = (label: string) => act(async () => document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`)!.click())
  Object.defineProperty(window.HTMLElement.prototype, 'scrollIntoView', { configurable: true, value: function (this: unknown) { scrolled.push(this) } })
  const submit = () => act(async () => { form()!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
  try {
    await act(async () => openPhoenix())
    await settle()
    await act(async () => { document.querySelector<HTMLButtonElement>('.phoenix-suggest button')!.click() })
    await settle(500)
    await type()
    await act(async () => { typed()!.dispatchEvent(new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }) as unknown as Event) })
    const before = reads
    await settle(900)
    assert.ok(reads > before, 'the turn was read again')
    assert.equal(typed()?.value, 'Purple')
    assert.equal(scrolled.length, 1, 'the panel stays put while it is answered')
    await press('Close Phoenix panel')
    await act(async () => openPhoenix())
    await settle()
    assert.equal(scrolled.length, 2, 'the question is in view again')
    await type()
    await act(async () => drop())
    await settle(500)
    const dropped = reads
    await settle(500)
    assert.equal(reads, dropped, 'a dropped connection stops following the turn')
    await submit()
    assert.match(form()!.querySelector('[role=alert]')?.textContent ?? '', /The connection dropped/)
    assert.equal(typed()?.value, 'Purple')
    fail = false
    await submit()
    assert.ok(document.querySelector('[role=alert]') === null)
    assert.deepEqual(sent, Array(2).fill(['s1', 'q1', 'accept', { c: { state: 'skipped', freeformValues: ['Purple'] } }, undefined]))
    const jump = () => [...document.querySelectorAll<HTMLButtonElement>('[data-phoenix-panel] button')].find((button) => /^New (question|approval)/.test(button.textContent ?? ''))
    assert.ok(jump() === undefined, 'nothing else waits')
    const [first] = inputs
    inputs = [first, { ...first, requestId: 'q2', message: 'And the second' }]
    const still = scrolled.length
    await settle(500)
    assert.equal(scrolled.length, still, 'a second question does not move the page')
    await act(async () => jump()!.click())
    assert.equal(scrolled.length, still + 1)
    assert.match((scrolled.at(-1) as Element).textContent ?? '', /And the second/)
    assert.ok(jump() === undefined, 'it was seen')
    assert.match(document.activeElement?.textContent ?? '', /And the second/)
    approvals = [{ turnId: 't', toolCallId: 'c1', title: 'Run a command', options: [] }]
    await settle(500)
    assert.equal(jump()?.textContent, 'New approval request')
    await act(async () => jump()!.click())
    assert.equal((scrolled.at(-1) as Element).getAttribute('aria-label'), 'Approval request')
    approvals = []
    inputs = [first]
    await press('Switch Phoenix thread')
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find((button) => button.textContent?.includes('Other chat'))!.click())
    assert.equal(typed()?.value, '', 'the same id in another chat is another question')
    await act(async () => drop())
    await submit()
    inputs = []
    await settle(500)
    assert.ok(form() === null)
  } finally {
    await view.unmount()
    Object.assign(phoenixTestHost, original)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('Phoenix ignores a completed old turn after starting a new thread', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  let finishSend: ((response: Response) => void) | undefined
  const response = (body: unknown) => new Response(JSON.stringify(body), { status: 200 })
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body)) as { action: string }
    if (body.action === 'phoenix.status') return response({ enabled: true, available: true })
    if (body.action === 'phoenix.models.list') return response({ models: [] })
    if (body.action === 'phoenix.session.list') return response({ sessions: [] })
    if (body.action === 'phoenix.session.start') return response({ session_id: 'old', status: 'ready', messages: [] })
    if (body.action === 'phoenix.turn.send') return new Promise<Response>((resolve) => { finishSend = resolve })
    return response({ session_id: 'old', status: 'ready', messages: [] })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
    const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]'); assert.ok(input)
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set?.call(input, 'old question')
      input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'old question' }) as unknown as Event)
    })
    await act(async () => { input.form!.requestSubmit(); await new Promise((resolve) => setTimeout(resolve, 0)) })
    assert.ok(finishSend, 'turn POST is pending')
    await act(async () => document.querySelector<HTMLButtonElement>('button[aria-label="Switch Phoenix thread"]')!.click())
    const menu = document.querySelector('[aria-label="Phoenix threads"]'); assert.ok(menu)
    const newButton = Array.from(menu.querySelectorAll('button')).find((button) => button.textContent?.includes('New')); assert.ok(newButton)
    await act(async () => newButton.click())
    assert.equal(document.querySelectorAll('[data-phoenix-message]').length, 0)
    await act(async () => {
      finishSend?.(response({ session_id: 'old', status: 'ready', messages: [{ role: 'assistant', text: 'OLD THREAD RESPONSE' }] }))
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    assert.equal(document.querySelectorAll('[data-phoenix-message]').length, 0)
  } finally {
    globalThis.fetch = originalFetch
    await view.unmount()
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

for (const transition of ['close', 'identity', 'unmount'] as const) {
  test(`Phoenix preserves request ownership across ${transition} transitions`, async (t) => {
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
    const originalFetch = globalThis.fetch
    const actions: string[] = []
    let finishRequest: ((response: Response) => void) | undefined
    const reply = { session_id: 'old', status: 'ready', messages: [{ role: 'assistant', text: 'OLD THREAD RESPONSE' }] }
    const response = (body: unknown) => new Response(JSON.stringify(body), { status: 200 })
    globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
      const { action } = JSON.parse(String(init?.body)) as { action: string }
      actions.push(action)
      if (action === 'phoenix.status') return response({ enabled: true, available: true })
      if (action === 'phoenix.models.list') return response({ models: [] })
      if (action === 'phoenix.session.list') return response({ sessions: [] })
      if (action === (transition === 'unmount' ? 'phoenix.session.start' : 'phoenix.turn.send')) {
        return new Promise<Response>((resolve) => { finishRequest = resolve })
      }
      // A reopened panel reads its chat again, which by then has the reply.
      if (action === 'phoenix.session.read') return response(reply)
      return response({ session_id: 'old', status: 'ready', messages: [] })
    }) as typeof fetch
    const { PhoenixAvailability } = await import('./console-global-tools.tsx')
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const view = await renderClient(<PhoenixAvailability />)
    const intervals = t.mock.method(window, 'setInterval')
    const cleared = t.mock.method(window, 'clearInterval')
    let unmounted = false
    try {
      await act(async () => openPhoenix())
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
      const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]'); assert.ok(input)
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set?.call(input, 'old question')
        input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'old question' }) as unknown as Event)
      })
      await act(async () => { input.form!.requestSubmit(); await new Promise((resolve) => setTimeout(resolve, 0)) })
      assert.ok(finishRequest, 'request must be pending before the transition')
      if (transition === 'close') {
        await act(async () => document.querySelector<HTMLButtonElement>('button[aria-label="Close Phoenix panel"]')!.click())
        assert.ok(document.querySelector('[aria-label="Phoenix session"]') === null)
        const polls = intervals.mock.calls.filter(call => call.arguments[1] === 400)
        assert.ok(polls.length > 0)
        assert.ok(polls.every(poll => cleared.mock.calls.some(call => call.arguments[0] === poll.result)))
      } else if (transition === 'identity') {
        __setBrowserSessionStateForTests({ status: 'unauthenticated' })
        await view.rerender(<PhoenixAvailability />)
        __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'new-user' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf-new' })
        await view.rerender(<PhoenixAvailability />)
      } else {
        await view.unmount()
        unmounted = true
      }
      await act(async () => {
        finishRequest?.(response(reply))
        await new Promise((resolve) => setTimeout(resolve, 0))
      })
      if (transition === 'unmount') {
        assert.equal(actions.includes('phoenix.turn.send'), false, 'unmounted session-start completion must not dispatch a turn')
      } else {
        if (transition === 'close') {
          await act(async () => openPhoenix())
        }
        const currentInput = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]'); assert.ok(currentInput)
        assert.equal(currentInput.disabled, false, 'completion must release the pending send')
        assert.equal(currentInput.value, '', 'old drafts must not be restored after identity reset')
        const panel = document.querySelector('[aria-label="Phoenix session"]'); assert.ok(panel)
        if (transition === 'identity') {
          assert.equal(panel.querySelectorAll('[data-phoenix-message]').length, 0)
          assert.ok(panel.querySelector('[role="alert"]') === null)
        } else {
          assert.match(panel.textContent ?? '', /OLD THREAD RESPONSE/)
        }
      }
    } finally {
      if (!unmounted) await view.unmount()
      globalThis.fetch = originalFetch
      __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    }
  })
}

for (const fails of [false, true]) {
  test(`Phoenix ignores stale steering ${fails ? 'failures' : 'successes'} after a new conversation`, async () => {
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
    const originalFetch = globalThis.fetch
    const response = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })
    let finishSend!: (response: Response) => void
    let finishSteer!: (response: Response) => void
    globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
      const { action } = JSON.parse(String(init?.body)) as { action: string }
      if (action === 'phoenix.status') return response({ available: true, capabilities: { turn_lifecycle: ['steer'], unsupported: [] } })
      if (action === 'phoenix.models.list') return response({ models: [] })
      if (action === 'phoenix.session.list') return response({ sessions: [] })
      if (action === 'phoenix.turn.send') return new Promise<Response>(resolve => { finishSend = resolve })
      if (action === 'phoenix.turn.steer') return new Promise<Response>(resolve => { finishSteer = resolve })
      return response({ session_id: 'old', status: 'ready', messages: [{ role: 'assistant', text: 'OLD STEERING' }] })
    }) as typeof fetch
    const { PhoenixAvailability } = await import('./console-global-tools.tsx')
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const view = await renderClient(<PhoenixAvailability />)
    const enter = async (value: string) => act(async () => {
      const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
      Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(input, value)
      input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
    })
    try {
      await act(async () => openPhoenix())
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
      await enter('original question')
      await act(async () => { document.querySelector<HTMLTextAreaElement>('textarea')!.form!.requestSubmit(); await new Promise(resolve => setTimeout(resolve, 0)) })
      assert.ok(finishSend)
      await enter('old guidance')
      await act(async () => { document.querySelector<HTMLTextAreaElement>('textarea')!.form!.requestSubmit(); await new Promise(resolve => setTimeout(resolve, 0)) })
      assert.ok(finishSteer)
      await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
      const newButton = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find(button => button.textContent?.includes('New'))!
      await act(async () => newButton.click())
      await act(async () => {
        finishSteer(response(fails ? { message: 'OLD ERROR' } : { status: 'steered' }, fails ? 500 : 200))
        finishSend(response({ session_id: 'old', messages: [{ role: 'assistant', text: 'OLD TURN' }] }))
        await new Promise(resolve => setTimeout(resolve, 0))
      })
      assert.equal(document.querySelectorAll('[data-phoenix-message]').length, 0)
      assert.equal(document.querySelector<HTMLTextAreaElement>('textarea')!.value, '')
      assert.doesNotMatch(document.body.textContent ?? '', /OLD STEERING|OLD ERROR|Guidance added/)
    } finally {
      globalThis.fetch = originalFetch
      await view.unmount()
      __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    }
  })
}

test('copying a prompt to a fresh conversation is explicit and waits for review before sending', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  const actions: string[] = []
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const { action } = JSON.parse(String(init?.body)) as { action: string }
    actions.push(action)
    const body = action === 'phoenix.status' ? { available: true }
      : action === 'phoenix.models.list' ? { models: [] }
      : action === 'phoenix.session.list' ? { sessions: [{ session_id: 'existing', title: 'Existing' }] }
      : { session_id: 'existing', messages: [{ role: 'user', text: 'Earlier context' }, { role: 'assistant', text: 'Earlier answer' }, { role: 'user', text: 'Follow-up' }, { role: 'assistant', text: 'Latest answer' }] }
    return new Response(JSON.stringify(body), { status: 200 })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
    const existing = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find(button => button.textContent?.includes('Existing'))!
    assert.ok(existing)
    await act(async () => { existing.click(); await new Promise(resolve => setTimeout(resolve, 0)) })
    const copy = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Copy prompt to new conversation"]')].at(-1)!
    assert.ok(copy)
    await act(async () => copy.click())
    assert.equal(document.querySelector<HTMLTextAreaElement>('textarea')!.value, 'Follow-up')
    assert.equal(document.querySelectorAll('[data-phoenix-message]').length, 0)
    assert.match(document.body.textContent ?? '', /Earlier messages and attachments are not included/)
    assert.equal(actions.includes('phoenix.turn.send'), false)
  } finally {
    globalThis.fetch = originalFetch
    await view.unmount()
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

for (const fails of [false, true]) {
  test(`Phoenix fences stale interruption ${fails ? 'failures' : 'successes'} and preserves a newer interruption`, async () => {
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
    const originalFetch = globalThis.fetch
    const response = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })
    const turns: Array<(response: Response) => void> = []
    const interrupts: Array<(response: Response) => void> = []
    let started = 0
    globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
      const { action } = JSON.parse(String(init?.body)) as { action: string }
      if (action === 'phoenix.status') return response({ available: true, capabilities: { turn_lifecycle: ['interrupt'], unsupported: [] } })
      if (action === 'phoenix.models.list') return response({ models: [] })
      if (action === 'phoenix.session.list') return response({ sessions: [] })
      if (action === 'phoenix.session.start') return response({ session_id: `session-${++started}`, messages: [] })
      if (action === 'phoenix.turn.send') return new Promise<Response>(resolve => { turns.push(resolve) })
      if (action === 'phoenix.turn.interrupt') return new Promise<Response>(resolve => { interrupts.push(resolve) })
      return response({ messages: [] })
    }) as typeof fetch
    const { PhoenixAvailability } = await import('./console-global-tools.tsx')
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const view = await renderClient(<PhoenixAvailability />)
    const send = async (value: string) => {
      await act(async () => {
        const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(input, value)
        input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
      })
      await act(async () => {
        document.querySelector<HTMLTextAreaElement>('textarea')!.form!.requestSubmit()
        await new Promise(resolve => setTimeout(resolve, 0))
      })
    }
    try {
      await act(async () => openPhoenix())
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
      await send('old question')
      await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Stop Phoenix"]')!.click())
      assert.equal(interrupts.length, 1)
      await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
      const newButton = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find(button => button.textContent?.includes('New'))!
      await act(async () => newButton.click())
      await send('new question')
      const stop = document.querySelector<HTMLButtonElement>('[aria-label="Stop Phoenix"]')!
      assert.ok(stop)
      assert.equal(stop.disabled, false)
      await act(async () => stop.click())
      assert.equal(interrupts.length, 2)
      await act(async () => {
        interrupts[0](response(fails ? { message: 'OLD INTERRUPT ERROR' } : { status: 'interrupting' }, fails ? 500 : 200))
        await new Promise(resolve => setTimeout(resolve, 0))
      })
      assert.doesNotMatch(document.body.textContent ?? '', /OLD INTERRUPT ERROR|Stopping the active turn/)
      assert.equal(document.querySelector<HTMLButtonElement>('[aria-label="Stopping Phoenix"]')?.disabled, true)
      await act(async () => {
        interrupts[1](response({ status: 'interrupting' }))
        turns.forEach(resolve => resolve(response({ messages: [] })))
        await new Promise(resolve => setTimeout(resolve, 0))
      })
      assert.match(document.body.textContent ?? '', /Stopping the active turn/)
    } finally {
      globalThis.fetch = originalFetch
      await view.unmount()
      __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    }
  })
}

for (const control of ['steer', 'interrupt'] as const) {
  for (const fails of [false, true]) {
    test(`Phoenix releases obsolete ${control} on a same-session send and fences late ${fails ? 'failures' : 'successes'}`, async () => {
      __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
      const originalFetch = globalThis.fetch
      const response = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })
      const turns: Array<(response: Response) => void> = []
      const controls: Array<(response: Response) => void> = []
      let started = 0
      globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
        const { action } = JSON.parse(String(init?.body)) as { action: string }
        if (action === 'phoenix.status') return response({ available: true, capabilities: { turn_lifecycle: [control], unsupported: [] } })
        if (action === 'phoenix.models.list') return response({ models: [] })
        if (action === 'phoenix.session.list') return response({ sessions: [] })
        if (action === 'phoenix.session.start') return response({ session_id: `session-${++started}`, messages: [] })
        if (action === 'phoenix.turn.send') return new Promise<Response>(resolve => { turns.push(resolve) })
        if (action === `phoenix.turn.${control}`) return new Promise<Response>(resolve => { controls.push(resolve) })
        return response({ messages: [] })
      }) as typeof fetch
      const { PhoenixAvailability } = await import('./console-global-tools.tsx')
      const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
      const view = await renderClient(<PhoenixAvailability />)
      const send = async (value: string) => {
        await act(async () => {
          const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
          Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(input, value)
          input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
        })
        await act(async () => {
          document.querySelector<HTMLTextAreaElement>('textarea')!.form!.requestSubmit()
          await new Promise(resolve => setTimeout(resolve, 0))
        })
      }
      const controlTurn = async () => {
        if (control === 'steer') await send('guidance')
        else {
          const stop = document.querySelector<HTMLButtonElement>('[aria-label="Stop Phoenix"]')
          assert.ok(stop, 'the current turn exposes an available interruption')
          await act(async () => stop.click())
        }
      }
      try {
        await act(async () => openPhoenix())
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
        await send('old question')
        await controlTurn()
        assert.equal(controls.length, 1)
        await act(async () => {
          turns[0](response({ session_id: 'session-1', messages: [] }))
          await new Promise(resolve => setTimeout(resolve, 0))
        })
        await send('next question')
        assert.equal(started, 1, 'the next send keeps the same session')
        await controlTurn()
        assert.equal(controls.length, 2, 'a new turn releases the obsolete pending control')
        await act(async () => {
          controls[0](response(fails ? { message: 'OLD CONTROL ERROR' } : { status: control === 'steer' ? 'steered' : 'interrupting' }, fails ? 500 : 200))
          await new Promise(resolve => setTimeout(resolve, 0))
        })
        assert.doesNotMatch(document.body.textContent ?? '', /OLD CONTROL ERROR|Stopping the active turn|Guidance added/)
        if (control === 'interrupt') assert.equal(document.querySelector<HTMLButtonElement>('[aria-label="Stopping Phoenix"]')?.disabled, true)
        else {
          await send('guidance while pending')
          assert.equal(controls.length, 2, 'the older completion cannot release the newer steer')
        }
        await act(async () => {
          controls[1](response({ status: control === 'steer' ? 'steered' : 'interrupting' }))
          turns[1](response({ messages: [] }))
          await new Promise(resolve => setTimeout(resolve, 0))
        })
        assert.match(document.body.textContent ?? '', control === 'interrupt' ? /Stopping the active turn/ : /Guidance added/)
      } finally {
        globalThis.fetch = originalFetch
        await view.unmount()
        __setBrowserSessionStateForTests({ status: 'unauthenticated' })
      }
    })
  }
}

for (const transition of ['logout', 'account status failure', 'workspace list failure'] as const) {
  test(`Phoenix clears private conversation metadata after ${transition}`, async () => {
    const authenticated = (sub: string, projectId: string) => ({ status: 'authenticated' as const, user: { sub }, projectId, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
    __setBrowserSessionStateForTests(authenticated('operator-A', 'project-A'))
    const originalFetch = globalThis.fetch
    let replaced = false
    const response = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })
    globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
      const { action } = JSON.parse(String(init?.body)) as { action: string }
      if (action === 'phoenix.status') return replaced && transition === 'account status failure' ? response({ message: 'Status unavailable for B' }, 503) : response({ available: true })
      if (action === 'phoenix.models.list') return response({ models: [] })
      if (action === 'agent_host.devices.list') return response({ devices: [] })
      if (action === 'gateway.status') return response([])
      if (action === 'phoenix.session.list') return replaced ? response({ message: 'History unavailable for B' }, 503) : response({ sessions: [{ session_id: 'private-A', title: 'Private conversation A' }] })
      return response({ session_id: 'private-A', messages: [] })
    }) as typeof fetch
    const { PhoenixAvailability } = await import('./console-global-tools.tsx')
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const view = await renderClient(<PhoenixAvailability />)
    try {
      await act(async () => openPhoenix())
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
      await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
      const privateThread = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find(button => button.textContent === 'Private conversation A')!
      assert.ok(privateThread, 'authority A history loaded')
      await act(async () => privateThread.click())
      assert.equal(document.querySelector('[title="Click to rename"]')?.textContent, 'Private conversation A')
      await act(async () => document.querySelector<HTMLElement>('[title="Click to rename"]')!.click())
      assert.equal(document.querySelector<HTMLInputElement>('[aria-label="Conversation title"]')!.value, 'Private conversation A')
      replaced = true
      __setBrowserSessionStateForTests(transition === 'logout' ? { status: 'unauthenticated' } : authenticated(transition === 'account status failure' ? 'operator-B' : 'operator-A', 'project-B'))
      await view.rerender(<PhoenixAvailability />)
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
      assert.ok(document.querySelector('[aria-label="Conversation title"]') === null, 'old title editor is revoked')
      assert.equal(document.querySelector('[title="Click to rename"]')?.textContent, 'Phoenix')
      if (document.querySelector('[aria-label="Phoenix threads"]') === null) await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
      assert.doesNotMatch(document.body.textContent ?? '', /Private conversation A/)
      // Neither the old threads nor a claim that there are none, since no list was read.
      const says = transition === 'workspace list failure' ? 'Phoenix could not read your threads: History unavailable for B' : 'Threads show once Phoenix is available'
      assert.equal(document.querySelector('[aria-label="Phoenix threads"]')?.textContent, `Threads+New${says}`)
    } finally {
      await view.unmount()
      globalThis.fetch = originalFetch
      __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    }
  })
}

test('Phoenix rejects a deferred history publication from the prior browser identity', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator-A' }, projectId: 'project-A', expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  const originalList = phoenixTestHost.list
  let finishOld!: (result: Awaited<ReturnType<typeof phoenixTestHost.list>>) => void
  let calls = 0
  const summary = (title: string) => ({ session_id: title, title, preview: title, message_count: 1, turn_status: 'ready' as const })
  phoenixTestHost.list = () => ++calls === 1 ? new Promise(resolve => { finishOld = resolve }) : Promise.resolve({ sessions: [summary('Conversation B')] })
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const { action } = JSON.parse(String(init?.body)) as { action: string }
    return new Response(JSON.stringify(action === 'phoenix.status' ? { available: true } : { models: [] }))
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    assert.ok(finishOld)
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator-B' }, projectId: 'project-B', expiresAt: Date.now() + 60_000, csrfToken: 'other-csrf' })
    await view.rerender(<PhoenixAvailability />)
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
    assert.match(document.querySelector('[aria-label="Phoenix threads"]')?.textContent ?? '', /Conversation B/)
    // The transport may already have completed when cancellation arrives.
    await act(async () => finishOld({ sessions: [summary('Private conversation A')] }))
    assert.match(document.querySelector('[aria-label="Phoenix threads"]')?.textContent ?? '', /Conversation B/)
    assert.doesNotMatch(document.body.textContent ?? '', /Private conversation A/)
  } finally {
    await view.unmount()
    phoenixTestHost.list = originalList
    globalThis.fetch = originalFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

test('Phoenix retains current history across transport-only session refresh', async () => {
  const authenticated = (csrfToken: string) => ({ status: 'authenticated' as const, user: { sub: 'operator-A' }, projectId: 'project-A', expiresAt: Date.now() + 60_000, csrfToken })
  __setBrowserSessionStateForTests(authenticated('csrf'))
  const originalFetch = globalThis.fetch
  let lists = 0
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const { action } = JSON.parse(String(init?.body)) as { action: string }
    if (action === 'phoenix.session.list') lists += 1
    return new Response(JSON.stringify(action === 'phoenix.status' ? { available: true } : action === 'phoenix.models.list' ? { models: [] } : { sessions: [{ session_id: 'A', title: 'Current conversation A' }] }))
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
    assert.match(document.querySelector('[aria-label="Phoenix threads"]')?.textContent ?? '', /Current conversation A/)
    __setBrowserSessionStateForTests(authenticated('rotated-csrf'))
    await view.rerender(<PhoenixAvailability />)
    assert.match(document.querySelector('[aria-label="Phoenix threads"]')?.textContent ?? '', /Current conversation A/)
    assert.equal(lists, 1, 'transport refresh preserves the current cache and request owner')
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

for (const transition of ['thread', 'identity', 'read failure'] as const) {
  test(`Phoenix discards a deferred attachment after ${transition} changes`, async () => {
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
    const originalFetch = globalThis.fetch
    const originalReader = globalThis.FileReader
    let finishRead!: () => void
    class DeferredReader extends window.FileReader {
      override readAsDataURL() {
        finishRead = () => {
          if (transition === 'read failure') {
            this.onerror?.(new window.ProgressEvent('error') as unknown as ProgressEvent<FileReader>)
            return
          }
          Object.defineProperty(this, 'result', { configurable: true, value: 'data:text/plain;base64,cHJpdmF0ZQ==' })
          this.onload?.(new window.ProgressEvent('load') as unknown as ProgressEvent<FileReader>)
        }
      }
    }
    globalThis.FileReader = DeferredReader
    globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
      const { action } = JSON.parse(String(init?.body)) as { action: string }
      return new Response(JSON.stringify(action === 'phoenix.status' ? { available: true } : action === 'phoenix.models.list' ? { models: [] } : { sessions: [] }))
    }) as typeof fetch
    const { PhoenixAvailability } = await import('./console-global-tools.tsx')
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const view = await renderClient(<PhoenixAvailability />)
    try {
      await act(async () => openPhoenix())
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
      const picker = document.querySelector<HTMLInputElement>('[aria-label="Attach image or file"]')!
      Object.defineProperty(picker, 'files', { configurable: true, value: [new window.File(['private'], 'private.txt', { type: 'text/plain' })] })
      await act(async () => picker.dispatchEvent(new window.Event('change', { bubbles: true })))
      assert.ok(finishRead)
      if (transition === 'thread') {
        await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
        const newButton = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find(button => button.textContent?.includes('New'))!
        await act(async () => newButton.click())
      } else if (transition === 'identity') {
        __setBrowserSessionStateForTests({ status: 'unauthenticated' })
        await view.rerender(<PhoenixAvailability />)
        __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'other-operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'other-csrf' })
        await view.rerender(<PhoenixAvailability />)
      }
      await act(async () => { finishRead(); await new Promise(resolve => setTimeout(resolve, 0)) })
      assert.ok(document.querySelector('[aria-label="Phoenix attachments"]') === null)
      if (transition === 'read failure') assert.match(document.body.textContent ?? '', /could not read the selected attachments/)
    } finally {
      await view.unmount()
      globalThis.fetch = originalFetch
      globalThis.FileReader = originalReader
      __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    }
  })
}

for (const completion of ['after batched A-B-A rerender', 'before batched A-B-A rerender'] as const) {
  for (const fails of [false, true]) {
    test(`Phoenix discards an obsolete attachment ${fails ? 'failure' : 'success'} ${completion}`, async () => {
      const authenticated = (sub: string) => ({ status: 'authenticated' as const, user: { sub }, projectId: `project-${sub}`, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
      __setBrowserSessionStateForTests(authenticated('A'))
      const originalFetch = globalThis.fetch
      const originalReader = globalThis.FileReader
      const pending: Array<(fails: boolean) => void> = []
      class DeferredReader extends window.FileReader {
        override readAsDataURL() {
          pending.push((fails) => {
            if (fails) {
              this.onerror?.(new window.ProgressEvent('error') as unknown as ProgressEvent<FileReader>)
              return
            }
            Object.defineProperty(this, 'result', { configurable: true, value: 'data:text/plain;base64,cHJpdmF0ZQ==' })
            this.onload?.(new window.ProgressEvent('load') as unknown as ProgressEvent<FileReader>)
          })
        }
      }
      globalThis.FileReader = DeferredReader
      globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
        const { action } = JSON.parse(String(init?.body)) as { action: string }
        return new Response(JSON.stringify(action === 'phoenix.status' ? { available: true } : action === 'phoenix.models.list' ? { models: [] } : { sessions: [] }))
      }) as typeof fetch
      const { PhoenixAvailability } = await import('./console-global-tools.tsx')
      const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
      const view = await renderClient(<PhoenixAvailability />)
      const selectFile = async (name: string) => {
        const picker = document.querySelector<HTMLInputElement>('[aria-label="Attach image or file"]')!
        assert.ok(picker)
        Object.defineProperty(picker, 'files', { configurable: true, value: [new window.File(['private'], name, { type: 'text/plain' })] })
        await act(async () => picker.dispatchEvent(new window.Event('change', { bubbles: true })))
      }
      try {
        await act(async () => openPhoenix())
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
        await selectFile('obsolete.txt')
        assert.equal(pending.length, 1)
        await act(async () => {
          __setBrowserSessionStateForTests(authenticated('B'))
          __setBrowserSessionStateForTests(authenticated('A'))
          if (completion === 'before batched A-B-A rerender') {
            pending[0](fails)
            // Drain the reader continuation before any render/effect can revoke its generation.
            await new Promise(resolve => setTimeout(resolve, 0))
          }
          await view.rerender(<PhoenixAvailability />)
        })
        if (completion === 'after batched A-B-A rerender') {
          await act(async () => { pending[0](fails); await new Promise(resolve => setTimeout(resolve, 0)) })
        }
        assert.ok(document.querySelector('[aria-label="Phoenix attachments"]') === null)
        assert.doesNotMatch(document.body.textContent ?? '', /could not read the selected attachments/)

        await selectFile('current.txt')
        assert.equal(pending.length, 2)
        await act(async () => { pending[1](false); await new Promise(resolve => setTimeout(resolve, 0)) })
        assert.match(document.querySelector('[aria-label="Phoenix attachments"]')?.textContent ?? '', /current\.txt/)
        assert.doesNotMatch(document.body.textContent ?? '', /obsolete\.txt|could not read the selected attachments/)
      } finally {
        await view.unmount()
        globalThis.fetch = originalFetch
        globalThis.FileReader = originalReader
        __setBrowserSessionStateForTests({ status: 'unauthenticated' })
      }
    })
  }
}

test('Phoenix ignores a rename failure after opening another conversation', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  let failRename!: (response: Response) => void
  const response = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status })
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const { action } = JSON.parse(String(init?.body)) as { action: string }
    if (action === 'phoenix.status') return response({ available: true })
    if (action === 'phoenix.models.list') return response({ models: [] })
    if (action === 'phoenix.session.list') return response({ sessions: [{ session_id: 'A', title: 'Conversation A' }, { session_id: 'B', title: 'Conversation B' }] })
    if (action === 'phoenix.session.rename') return new Promise<Response>(resolve => { failRename = resolve })
    return response({ messages: [] })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  const openThread = async (title: string) => {
    await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
    const button = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find(item => item.textContent === title)!
    assert.ok(button)
    await act(async () => { button.click(); await new Promise(resolve => setTimeout(resolve, 0)) })
  }
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
    await openThread('Conversation A')
    await act(async () => document.querySelector<HTMLElement>('[title="Click to rename"]')!.click())
    const titleInput = document.querySelector<HTMLInputElement>('[aria-label="Conversation title"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(titleInput, 'Renamed A')
      titleInput.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: 'Renamed A' }) as unknown as Event)
    })
    await act(async () => titleInput.blur())
    assert.ok(failRename)
    await openThread('Conversation B')
    await act(async () => { failRename(response({ message: 'OLD RENAME ERROR' }, 500)); await new Promise(resolve => setTimeout(resolve, 0)) })
    assert.equal(document.querySelector('[title="Click to rename"]')?.textContent, 'Conversation B')
    assert.doesNotMatch(document.body.textContent ?? '', /OLD RENAME ERROR/)
  } finally {
    await view.unmount()
    globalThis.fetch = originalFetch
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

for (const fails of [false, true]) {
  test(`Phoenix handles current thread-close ${fails ? 'failure visibly without deleting the thread' : 'success'}`, async () => {
    __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
    const originalFetch = globalThis.fetch
    globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
      const { action } = JSON.parse(String(init?.body)) as { action: string }
      const body = action === 'phoenix.status' ? { available: true }
        : action === 'phoenix.models.list' ? { models: [] }
        : action === 'phoenix.session.close' ? fails ? { message: 'Thread could not be closed' } : { session_id: 'A', status: 'closed' }
        : { sessions: [{ session_id: 'A', title: 'Conversation A' }] }
      return new Response(JSON.stringify(body), { status: fails && action === 'phoenix.session.close' ? 503 : 200 })
    }) as typeof fetch
    const { PhoenixAvailability } = await import('./console-global-tools.tsx')
    const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
    const view = await renderClient(<PhoenixAvailability />)
    try {
      await act(async () => openPhoenix())
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
      await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
      await act(async () => {
        document.querySelector<HTMLButtonElement>('[aria-label="Close Conversation A"]')!.click()
        await new Promise(resolve => setTimeout(resolve, 0))
      })
      assert.equal(document.querySelector('[aria-label="Close Conversation A"]') !== null, fails)
      if (fails) assert.match(document.body.textContent ?? '', /Thread could not be closed/)
    } finally {
      await view.unmount()
      globalThis.fetch = originalFetch
      __setBrowserSessionStateForTests({ status: 'unauthenticated' })
    }
  })
}

for (const transition of ['thread', 'identity', 'batched identity'] as const) {
  for (const fails of [false, true]) {
    test(`Phoenix ignores late thread-close ${fails ? 'failures' : 'successes'} after a ${transition} change`, async () => {
      const authenticated = (sub: string) => ({ status: 'authenticated' as const, user: { sub }, projectId: `project-${sub}`, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
      __setBrowserSessionStateForTests(authenticated('A'))
      const originalFetch = globalThis.fetch
      const originalClose = phoenixTestHost.close
      let finishClose!: () => void
      phoenixTestHost.close = () => new Promise((resolve, reject) => {
        finishClose = () => fails ? reject(new Error('OLD CLOSE ERROR')) : resolve({ session_id: 'A', status: 'closed' })
      })
      globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
        const { action, params } = JSON.parse(String(init?.body)) as { action: string; params?: { session_id?: string } }
        const body = action === 'phoenix.status' ? { available: true }
          : action === 'phoenix.models.list' ? { models: [] }
          : action === 'phoenix.session.list' ? { sessions: [{ session_id: 'A', title: 'Conversation A' }, { session_id: 'B', title: 'Conversation B' }] }
          : { session_id: params?.session_id, messages: [{ role: 'assistant', text: `Conversation ${params?.session_id} reply` }] }
        return new Response(JSON.stringify(body))
      }) as typeof fetch
      const { PhoenixAvailability } = await import('./console-global-tools.tsx')
      const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
      const view = await renderClient(<PhoenixAvailability />)
      const openThread = async (title: string) => {
        if (document.querySelector('[aria-label="Phoenix threads"]') === null) await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
        const button = [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] button')].find(item => item.textContent === title)!
        assert.ok(button)
        await act(async () => { button.click(); await new Promise(resolve => setTimeout(resolve, 0)) })
      }
      try {
        await act(async () => openPhoenix())
        await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
        await openThread('Conversation A')
        await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
        await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Close Conversation A"]')!.click())
        assert.ok(finishClose)
        if (transition === 'batched identity') {
          await act(async () => {
            __setBrowserSessionStateForTests(authenticated('B'))
            __setBrowserSessionStateForTests(authenticated('A'))
            finishClose()
            await view.rerender(<PhoenixAvailability />)
            await new Promise(resolve => setTimeout(resolve, 0))
          })
          assert.match(document.body.textContent ?? '', /Conversation A reply/)
        } else {
          if (transition === 'identity') {
            __setBrowserSessionStateForTests(authenticated('B'))
            await view.rerender(<PhoenixAvailability />)
            await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)) })
          }
          await openThread('Conversation B')
          assert.match(document.body.textContent ?? '', /Conversation B reply/)
          await act(async () => { finishClose(); await new Promise(resolve => setTimeout(resolve, 0)) })
          assert.match(document.body.textContent ?? '', /Conversation B reply/)
        }
        assert.doesNotMatch(document.body.textContent ?? '', /OLD CLOSE ERROR/)
      } finally {
        await view.unmount()
        phoenixTestHost.close = originalClose
        globalThis.fetch = originalFetch
        __setBrowserSessionStateForTests({ status: 'unauthenticated' })
      }
    })
  }
}

test('a suggestion chip sends a turn, and the reply shows its tool calls and context use', async () => {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const originalFetch = globalThis.fetch
  const requests: Array<{ action: string; params?: { input?: string } }> = []
  globalThis.fetch = (async (_url: string | URL | Request, init?: RequestInit) => {
    const body = JSON.parse(String(init?.body)) as { action: string; params?: { input?: string } }
    requests.push(body)
    if (body.action === 'phoenix.status') return new Response(JSON.stringify({ available: true }), { status: 200 })
    if (body.action === 'phoenix.models.list') return new Response(JSON.stringify({ models: [] }), { status: 200 })
    if (body.action === 'phoenix.session.list') return new Response(JSON.stringify({ sessions: [] }), { status: 200 })
    if (body.action === 'phoenix.session.start') return new Response(JSON.stringify({ session_id: 'phoenix-chip', status: 'ready', messages: [] }), { status: 200 })
    return new Response(JSON.stringify({ session_id: 'phoenix-chip', status: 'ready', messages: [{ role: 'user', text: 'What changed in the last hour?' }, { role: 'assistant', text: 'Nothing changed.' }], events: [
      { method: 'item/started', received_at_ms: 1_000, params: { item: { id: 'c1', type: 'mcpToolCall', server: 'labby', tool: 'gateway', arguments: { action: 'server.get', params: { name: 'youtube' } }, status: 'inProgress' } } },
      { method: 'item/completed', received_at_ms: 1_040, params: { item: { id: 'c1', type: 'mcpToolCall', server: 'labby', tool: 'gateway', arguments: { action: 'server.get', params: { name: 'youtube' } }, status: 'completed' } } },
      { method: 'thread/tokenUsage/updated', params: { tokenUsage: { total: { totalTokens: 68_000 }, modelContextWindow: 200_000 } } },
    ] }), { status: 200 })
  }) as typeof fetch
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  try {
    await act(async () => openPhoenix())
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
    const panel = document.querySelector('[aria-label="Phoenix session"]'); assert.ok(panel)
    const chips = [...panel.querySelectorAll<HTMLButtonElement>('[aria-label="Suggested prompts"] button')]
    assert.deepEqual(chips.map((chip) => chip.textContent), ['Say how everything is doing', 'What changed in the last hour?', 'Which servers are offline?'])
    await act(async () => { chips[1].click(); await new Promise((resolve) => setTimeout(resolve, 20)) })
    assert.deepEqual(requests.filter((request) => request.action.startsWith('phoenix.session.start') || request.action === 'phoenix.turn.send').map((request) => request.action), ['phoenix.session.start', 'phoenix.turn.send'])
    assert.equal(requests.find((request) => request.action === 'phoenix.turn.send')?.params?.input, 'What changed in the last hour?')
    assert.match(panel.querySelector('[data-phoenix-message="user"]')?.textContent ?? '', /What changed in the last hour\?/)
    assert.match(panel.querySelector('[data-phoenix-message="assistant"]')?.textContent ?? '', /Nothing changed\./)
    assert.match(panel.querySelector('[aria-label="Phoenix tool calls"]')?.textContent ?? '', /1 CALL.*gateway\.server\.get youtube.*40 ms/)
    const meter = panel.querySelector('[aria-label="Context usage 34% (68,000 / 200,000 tokens)"]'); assert.ok(meter, 'the meter appears once the session reports usage')
    assert.match(meter.textContent ?? '', /34%/)
  } finally {
    globalThis.fetch = originalFetch
    await view.unmount()
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
})

/** Phoenix with one answered chat open from its threads. */
async function openChatCalled(title: string) {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const original = { ...phoenixTestHost }
  const renamed: string[] = []
  Object.assign(phoenixTestHost, {
    status: async () => ({ available: true }),
    models: async () => ({ models: [] }),
    list: async () => ({ sessions: [{ session_id: 's1', title, preview: '', message_count: 2, turn_status: 'ready' }] }),
    read: async () => ({ session_id: 's1', status: 'ready', messages: [{ role: 'user', text: 'go' }, { role: 'assistant', text: 'done' }], events: [], running: false }),
    rename: async (session_id: string, name: string) => { renamed.push(name); return { session_id, title: name, preview: '', message_count: 0, turn_status: 'ready' } },
  })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability />)
  const press = (label: string) => act(async () => {
    [...document.querySelectorAll<HTMLElement>('[data-phoenix-panel] :is(button, h2)')].find((each) => each.textContent === label || each.getAttribute('aria-label') === label)!.click()
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  await act(async () => { openPhoenix(); await new Promise((resolve) => setTimeout(resolve, 0)) })
  await press('Switch Phoenix thread')
  await press(title)
  const close = async () => {
    await view.unmount()
    Object.assign(phoenixTestHost, original)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  }
  return { renamed, press, heading: () => document.querySelector('.phoenix-title')?.textContent, close }
}

test('a chat title is saved only when it was changed', async () => {
  const chat = await openChatCalled('Weekly report')
  const field = () => document.querySelector<HTMLInputElement>('[aria-label="Conversation title"]')!
  const type = (value: string) => act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(field(), value)
    field().dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
  })
  try {
    await chat.press('Weekly report')
    await act(async () => field().blur())
    assert.deepEqual(chat.renamed, [])
    await chat.press('Weekly report')
    await type('Monthly report')
    await act(async () => field().blur())
    assert.deepEqual(chat.renamed, ['Monthly report'])
    assert.equal(chat.heading(), 'Monthly report')
  } finally {
    await chat.close()
  }
})

test('a message counts as copied only when the browser copied it', async () => {
  const chat = await openChatCalled('Weekly report')
  const copy = () => act(async () => {
    [...document.querySelectorAll<HTMLButtonElement>('[data-phoenix-panel] button')].find((each) => each.getAttribute('aria-label') === 'Copy answer')!.click()
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  const ticked = () => (document.querySelector('[data-phoenix-panel]')?.textContent ?? '').includes('✓')
  const clipboard = (value: unknown) => Object.defineProperty(navigator, 'clipboard', { configurable: true, value })
  const copied: string[] = []
  try {
    for (const missing of [undefined, { writeText: async () => { throw new Error('blocked') } }]) {
      clipboard(missing)
      await copy()
      assert.equal(ticked(), false, 'nothing claims a copy')
      assert.match(document.querySelector('[role=alert]')?.textContent ?? '', /did not let Phoenix copy/)
    }
    clipboard({ writeText: async (text: string) => { copied.push(text) } })
    await copy()
    assert.equal(copied.length, 1)
    assert.equal(ticked(), true)
    assert.equal(document.querySelector('[role=alert]')?.textContent, undefined)
  } finally {
    Reflect.deleteProperty(navigator, 'clipboard')
    await chat.close()
  }
})

test('outside interaction dismisses only Phoenix thread and settings menus', async (t) => {
  const originalFetch = globalThis.fetch
  globalThis.fetch = async () => { throw new Error('unexpected network request') }
  t.after(() => { globalThis.fetch = originalFetch })
  const outside = document.body.appendChild(document.createElement('button'))
  t.after(() => outside.remove())
  const { toggle, panel, press } = await openedPhoenix(t)
  await toggle()
  const pointer = async (element: Element) => act(async () => {
    element.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true }) as unknown as Event)
  })
  for (const [trigger, region] of [['Switch Phoenix thread', 'Phoenix threads'], ['Phoenix settings', 'Phoenix settings menu']]) {
    await press(trigger)
    const menu = panel()!.querySelector('[aria-label="' + region + '"]')!
    assert.ok(menu)
    await pointer(menu)
    assert.ok(panel()!.querySelector('[aria-label="' + region + '"]'))
    await pointer(panel()!.querySelector('header')!)
    assert.ok(!panel()!.querySelector('[aria-label="' + region + '"]'), 'outside closes ' + region)
    await press(trigger)
    await pointer(panel()!.querySelector('[aria-label="' + trigger + '"]')!)
    assert.ok(panel()!.querySelector('[aria-label="' + region + '"]'))
    await pointer(outside)
    assert.ok(!panel()!.querySelector('[aria-label="' + region + '"]'), 'outside closes ' + region)
    assert.ok(panel(), 'only the menu is dismissed')
    await press(trigger)
    await act(async () => panel()!.querySelector<HTMLElement>('[aria-label="' + trigger + '"]')!.focus())
    await act(async () => outside.focus())
    assert.ok(!panel()!.querySelector('[aria-label="' + region + '"]'), 'outside closes ' + region)
    assert.ok(document.activeElement === outside, 'no focus stealing')
  }
})
