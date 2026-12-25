import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests, getBrowserSessionContextIdentity } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import type { PhoenixSession } from '../../lib/api/phoenix-client.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })

const mode = { id: 'mode', title: 'Mode', choices: [{ value: 'ask', label: 'Ask' }, { value: 'plan', label: 'Plan' }] }

/** Phoenix on an agent host with two agents, whose turns end when the test says so. */
async function openPanel() {
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const { phoenixAgentHost } = await import('../../lib/api/phoenix-agent-host.ts')
  const calls: string[] = []
  const agents = new Map<string, string>()
  const turns: Array<() => void> = []
  const view = (id: string, running: boolean): PhoenixSession => ({ session_id: id, status: 'ready', provider: agents.get(id), messages: [{ role: 'user', text: `asked ${id}` }], running }) as PhoenixSession
  const running = new Set<string>()
  Object.assign(phoenixAgentHost(String(getBrowserSessionContextIdentity() ?? '')), {
    status: async () => ({ enabled: true, available: true, service: 'agent-host', capabilities: { turn_lifecycle: ['interrupt', 'steer'], unsupported: [] } }),
    hasAccountAgent: async () => true,
    models: async () => ({ models: ['claude', 'codex'].map((id) => ({ id, model: id, displayName: id === 'claude' ? 'Claude' : 'Codex', description: '', isDefault: id === 'claude', defaultReasoningEffort: '', supportedReasoningEfforts: [] })) }),
    list: async () => ({ sessions: [] }),
    steer: async (id: string, text: string) => { calls.push(`steer ${id} ${text}`); return { session_id: id, status: 'steered' } },
    offered: async () => [mode],
    onChange: () => () => undefined,
    agentOf: (id: string) => agents.get(id),
    settings: () => undefined,
    release: async (id: string) => { calls.push(`release ${id}`) },
    read: async (id: string) => { calls.push(`read ${id}`); return view(id, running.has(id)) },
    start: async (agent: string, _effort: unknown, _signal: unknown, picks: unknown) => {
      const id = `ahp-session:/${agents.size + 1}`
      agents.set(id, agent)
      calls.push(`start ${agent} ${JSON.stringify(picks)}`)
      return view(id, false)
    },
    send: async (id: string, text: string) => {
      calls.push(`send ${id} ${text}`)
      running.add(id)
      await new Promise<void>((resolve) => turns.push(resolve))
      running.delete(id)
      return view(id, false)
    },
  })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const rendered = await renderClient(<PhoenixAvailability/>)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)) })
  const toggle = async () => { await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) }); await settle() }
  const button = () => document.querySelector<HTMLButtonElement>('.phoenix-agent-button')!
  await toggle()
  return {
    calls,
    toggle,
    shown: () => button().getAttribute('aria-label'),
    sent: () => calls.filter((call) => call.startsWith('start') || call.startsWith('send')),
    pick: async (label: string) => {
      if (!document.querySelector('.phoenix-agent-menu')) { await act(async () => button().click()); await settle() }
      const choice = [...document.querySelectorAll<HTMLButtonElement>('.phoenix-agent-menu [role=radio]')].find((entry) => entry.textContent?.endsWith(label))
      assert.ok(choice, `no choice ${label}`)
      await act(async () => choice.click())
      await settle()
    },
    draft: () => document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!.value,
    menu: () => document.querySelector('.phoenix-agent-menu')?.textContent ?? '',
    send: async (text: string) => {
      const input = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message Phoenix"]')!
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')!.set!.call(input, text)
        input.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: text }) as unknown as Event)
      })
      await act(async () => input.form!.requestSubmit())
      await settle()
    },
    endTurn: async () => { await act(async () => turns.shift()!()); await settle() },
    close: async () => { await rendered.unmount(); __setBrowserSessionStateForTests({ status: 'unauthenticated' }) },
  }
}

test('an agent picked while a turn runs gets the next message', async () => {
  const panel = await openPanel()
  try {
    await panel.pick('Plan')
    await panel.send('one')
    await panel.send('hurry')
    await panel.pick('Codex')
    await panel.send('two')
    assert.equal(panel.draft(), 'two', 'a message for Codex waits until Claude is done')
    assert.deepEqual(panel.calls.filter((call) => call.startsWith('steer')), ['steer ahp-session:/1 hurry'])
    await panel.endTurn()
    assert.equal(panel.shown(), 'Agent settings, Codex')
    await panel.send('two')
    // This chat is running now, so the menu is about it.
    assert.match(panel.menu(), /Changes apply to this chat/)
    await panel.endTurn()
    await panel.send('three')
    assert.deepEqual(panel.sent(), [
      'start claude {"mode":"plan"}', 'send ahp-session:/1 one',
      'start codex {}', 'send ahp-session:/2 two',
      'send ahp-session:/2 three',
    ])
    await panel.endTurn()
  } finally { await panel.close() }
})

test('closing and opening the panel keeps the agent, and reads the open chat again', async () => {
  const panel = await openPanel()
  try {
    await panel.pick('Codex')
    await panel.toggle()
    await panel.toggle()
    assert.equal(panel.shown(), 'Agent settings, Codex')
    await panel.send('one')
    await panel.endTurn()
    panel.calls.length = 0
    await panel.toggle()
    await panel.toggle()
    assert.equal(panel.shown(), 'Agent settings, Codex')
    assert.deepEqual(panel.calls, ['release ahp-session:/1', 'read ahp-session:/1'])
    await panel.send('two')
    assert.deepEqual(panel.sent(), ['send ahp-session:/1 two'])
    await panel.endTurn()
  } finally { await panel.close() }
})
