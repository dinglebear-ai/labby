import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '../../lib/auth/session-store.ts'
import { OPEN_PHOENIX_EVENT } from '../../lib/command-palette-events.ts'
import { scriptedAgentHost, type ScriptedAgentHost } from '../../lib/testing/agent-host-script.ts'
import { PhoenixAgentHost, __setPhoenixHostForTests } from '../../lib/api/phoenix-agent-host.ts'
installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name as never] })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

const CHAT = 'ahp-chat:/s1'

async function openPhoenix(t: TestContext, prepare: (host: ScriptedAgentHost) => void = () => {}) {
  Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => '/work', setItem: () => undefined, removeItem: () => undefined } })
  const host = scriptedAgentHost()
  prepare(host)
  const phoenix = new PhoenixAgentHost(host.open, async () => ['claude'], [])
  __setPhoenixHostForTests(phoenix)
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'operator' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  const { PhoenixAvailability } = await import('./console-global-tools.tsx')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const view = await renderClient(<PhoenixAvailability/>)
  t.after(async () => {
    await view.unmount()
    await phoenix.shutdown()
    __setPhoenixHostForTests(undefined)
    __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  })
  const settle = (ms = 150) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
  const threads = () => [...document.querySelectorAll<HTMLButtonElement>('[aria-label="Phoenix threads"] .group\\/thread button:first-child')]
  await act(async () => { window.dispatchEvent(new window.Event(OPEN_PHOENIX_EVENT)) })
  await settle(40)
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Switch Phoenix thread"]')!.click())
  return {
    host, settle, threads,
    open: async () => { await act(async () => threads()[0].click()); await settle(40) },
    working: () => [...document.querySelectorAll('[data-phoenix-panel] [role=status]')].map((status) => status.textContent).find((text) => text?.startsWith('Working')),
  }
}

test('the running chat says what its agent does now', async (t) => {
  const chat = await openPhoenix(t)
  await chat.open()
  chat.host.tell(CHAT, { type: 'chat/turnStarted', turnId: 't1', startedAt: '2026-12-19T10:00:00.000Z', message: { text: 'go', origin: { kind: 'user' } } })
  await chat.settle()
  assert.equal(chat.working(), 'Working')
  chat.host.tell(CHAT, { type: 'chat/activityChanged', activity: 'Running cargo test' })
  await chat.settle()
  assert.equal(chat.working(), 'Working · Running cargo test')
  chat.host.tell(CHAT, { type: 'chat/activityChanged' })
  await chat.settle()
  assert.equal(chat.working(), 'Working')
  chat.host.tell(CHAT, { type: 'chat/turnComplete', turnId: 't1', duration: 1 })
  await chat.settle()
  assert.equal(chat.working(), undefined)
})

test('the list says of each chat its project, what it does and what it changed, as that changes', async (t) => {
  const chat = await openPhoenix(t, (host) => {
    host.sessions = [
      { resource: 'ahp-session:/s1', title: 'Busy', provider: 'claude', status: 8, activity: 'Reading files', project: { uri: 'file:///work/app', displayName: 'app' }, changes: { files: 2, additions: 12, deletions: 4 } },
      { resource: 'ahp-session:/s2', title: 'Plain', provider: 'claude', status: 1, activity: 'left over', changes: { files: 0 } },
    ]
  })
  const said = () => chat.threads().map((thread) => thread.textContent)
  assert.deepEqual(said(), ['Busyapp · Reading files+1212 lines added, −44 removed', 'Plain'])
  chat.host.notify('root/sessionSummaryChanged', { channel: 'ahp-root://', session: 'ahp-session:/s1', changes: { status: 1, changes: { files: 1, additions: 1, deletions: 0 } } })
  await chat.settle()
  assert.deepEqual(said(), ['Busyapp+11 line added, −00 removed', 'Plain'])
})

test('a command whose program failed says what it ended with', async (t) => {
  const call = (id: string, text: string) => ({ kind: 'toolCall', toolCall: { toolCallId: id, toolName: 'execute', displayName: 'Terminal', status: 'completed', success: true, toolInput: `{"command":"${id}"}`, content: [{ type: 'text', text }] } })
  const chat = await openPhoenix(t, (host) => {
    host.chat[CHAT] = { turns: [{ id: 't0', startedAt: '2026-12-19T10:00:00.000Z', duration: 1, state: 'complete', message: { text: 'go', origin: { kind: 'user' } }, responseParts: [call('false', 'no\n[exit code 101]\n'), call('true', 'yes\n[exit code 0]'), call('echo', '[exit code 3] is what it said')] }] }
  })
  await chat.open()
  assert.deepEqual([...document.querySelectorAll('.phoenix-call')].map((row) => row.querySelector('.phoenix-meta')?.textContent), ['exit 101', '', ''])
})
