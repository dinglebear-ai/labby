import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act, useState } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import type { PhoenixAgentHost } from '../../lib/api/phoenix-agent-host.ts'
import type { PhoenixSetting, PhoenixSettings } from '../../lib/api/phoenix-agent-settings.ts'
installTestDom()
for (const name of ['NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: window[name as never] })

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)) })
const mode: PhoenixSetting = { id: 'mode', title: 'Mode', choices: [{ value: 'default', label: 'Default' }, { value: 'plan', label: 'Plan' }] }
const model: PhoenixSetting = { id: 'model', title: 'Model', choices: [{ value: 'big', label: 'Big model' }, { value: 'small', label: 'Small model' }] }
const agents = ['claude', 'codex'].map((id) => ({ id, model: id, displayName: id === 'claude' ? 'Claude' : 'Codex', description: '', defaultReasoningEffort: '', supportedReasoningEfforts: [], isDefault: id === 'claude' }))

/** Just the part of the agent host the pickers read, with what they asked it for. */
function fakeHost(offers: Record<string, PhoenixSetting[] | Error>) {
  const listeners = new Set<() => void>()
  let live: PhoenixSettings | undefined
  const configured: unknown[] = []
  const host = {
    onChange(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener) } },
    async offered(provider: string) { const offer = offers[provider]; if (offer instanceof Error) throw offer; return offer },
    settings: () => live,
    async configure(...change: unknown[]) { configured.push(change) },
  }
  return { host: host as unknown as PhoenixAgentHost, configured, publish(next: PhoenixSettings) { live = next; for (const listener of listeners) listener() } }
}

async function show(host: PhoenixAgentHost, start: { agent?: string; sessionId?: string; leavesChat?: boolean } = {}) {
  const { PhoenixAgentPicker, useAgentChoices } = await import('./phoenix-agent-settings.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const control: { choices?: ReturnType<typeof useAgentChoices>; setAgent?: (agent: string) => void } = {}
  function Harness() {
    const [agent, setAgent] = useState(start.agent ?? 'claude')
    const choices = useAgentChoices(host, agent, start.sessionId)
    control.choices = choices
    control.setAgent = setAgent
    return <PhoenixAgentPicker agents={agents} agent={agent} choices={choices} leavesChat={start.leavesChat} open onOpenChange={() => undefined} onAgent={setAgent}/>
  }
  const view = await renderClient(<Harness/>)
  await settle()
  return { view, control, menu: () => document.querySelector('[aria-label="Agent settings"]')?.textContent ?? '', button: () => view.container.querySelector('button')?.getAttribute('aria-label') }
}

test('before a chat the menu lists what the agent offers and keeps picks per agent', async () => {
  const { host } = fakeHost({ claude: [model, mode], codex: [mode] })
  const { view, control, menu, button } = await show(host)
  try {
    assert.match(menu(), /Claude.*Codex.*Model.*Agent’s default.*Big model.*Small model.*Mode.*Agent’s default/)
    await act(async () => control.choices!.choose('model', 'small'))
    assert.equal(button(), 'Agent settings, Claude, Small model')
    assert.deepEqual(control.choices!.picks, { model: 'small' })

    await act(async () => control.setAgent!('codex'))
    await settle()
    assert.equal(button(), 'Agent settings, Codex')
    assert.deepEqual(control.choices!.picks, {})

    await act(async () => control.setAgent!('claude'))
    await settle()
    assert.deepEqual(control.choices!.picks, { model: 'small' })
    await act(async () => control.choices!.choose('model', undefined))
    assert.deepEqual(control.choices!.picks, {}, 'going back to the agent’s default asks for nothing')
  } finally { await view.unmount() }
})

test('every choice is one click, and a picked one can go back to the agent’s default', async () => {
  const effort: PhoenixSetting = { id: 'effort', title: 'Effort', choices: ['low', 'medium', 'high'].map((value) => ({ value, label: value })) }
  const { host } = fakeHost({ claude: [{ ...model, choices: [{ value: 'big', label: 'Big model', description: 'For hard work' }, model.choices[1]] }, effort], codex: [mode] })
  const { view, control, menu, button } = await show(host)
  const item = (text: string) => [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Agent settings"] button')].find((entry) => entry.textContent?.startsWith(text))!
  const click = async (text: string) => { await act(async () => item(text).click()); await settle() }
  try {
    assert.match(menu(), /For hard work/)
    await click('Big model')
    await click('medium')
    assert.equal(button(), 'Agent settings, Claude, Big model, medium effort')
    assert.deepEqual(control.choices!.picks, { model: 'big', effort: 'medium' })
    assert.deepEqual([...document.querySelectorAll('.phoenix-effort button')].map((entry) => entry.hasAttribute('data-lit')), [true, true, false])
    await click('medium')
    assert.deepEqual(control.choices!.picks, { model: 'big', effort: 'medium' }, 'clicking the picked choice keeps it')
    assert.ok([...document.querySelectorAll('.phoenix-agent-menu [role=radio]')].every((entry) => entry.closest('[role=radiogroup]')))
    await click('Reset')
    assert.equal(document.activeElement?.getAttribute('role'), 'radio', 'focus stays in the setting')
    assert.deepEqual(control.choices!.picks, { effort: 'medium' })
    await click('Codex')
    assert.equal(button(), 'Agent settings, Codex')
  } finally { await view.unmount() }
})

test('a long list of models can be searched', async () => {
  const many: PhoenixSetting = { ...model, choices: Array.from({ length: 30 }, (_, index) => ({ value: `m-${index}`, label: `Model number ${index}` })) }
  const { view } = await show(fakeHost({ claude: [many] }).host)
  const rows = () => [...document.querySelectorAll('.phoenix-choice-row')].map((entry) => entry.textContent)
  try {
    assert.equal(rows().length, 30)
    const search = document.querySelector<HTMLInputElement>('[aria-label="Search model choices"]')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(search, 'number 2')
      search.dispatchEvent(new Event('input', { bubbles: true }))
    })
    assert.equal(rows()[0], 'Model number 2')
    assert.equal(rows().length, 11)
  } finally { await view.unmount() }
})

test('an agent whose settings cannot be read says so', async () => {
  const { view, menu } = await show(fakeHost({ claude: new Error('the host is stopping') }).host)
  try {
    assert.match(menu(), /the host is stopping/)
  } finally { await view.unmount() }
})

test('during a chat the menu shows and changes what the chat runs with', async () => {
  const { host, configured, publish } = fakeHost({ claude: [model] })
  const { view, control, menu, button } = await show(host, { sessionId: 'ahp-session:/1' })
  try {
    await act(async () => publish({ settings: [{ ...model, value: 'big' }] }))
    assert.equal(button(), 'Agent settings, Claude, Big model')
    assert.doesNotMatch(menu(), /Agent’s default/)
    await act(async () => control.choices!.choose('model', 'small'))
    assert.deepEqual(configured, [['ahp-session:/1', 'model', 'small']])
    assert.deepEqual(control.choices!.picks, {}, 'a change to this chat is not a pick for the next')

    await act(async () => publish({ settings: [{ ...model, value: 'big' }], error: 'Model was not changed: not now' }))
    assert.match(menu(), /Model was not changed: not now/)
    assert.equal(button(), 'Agent settings, Claude, Big model')
  } finally { await view.unmount() }
})

test('an agent the open chat does not run is announced as a new chat', async () => {
  const first = await show(fakeHost({ claude: [mode] }).host, { leavesChat: true })
  try {
    assert.match(first.menu(), /Your next message starts a new chat with Claude\.$/)
  } finally { await first.view.unmount() }
  const unknown = await show(fakeHost({ claude: [] }).host, { leavesChat: true })
  try {
    assert.match(unknown.menu(), /new chat with Claude\. Models and other settings appear once/)
  } finally { await unknown.view.unmount() }
})
