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

type Call = { action: string; params: Record<string, unknown> }

const rule = (id: string, match: string, more: object = {}) => ({ id, tool: 'Bash', match, on: true, agent: 'claude', made_at: 1_798_000_000_000, ...more })
const refused = (kind: string, message: string, status = 422) => Response.json({ kind, message }, { status })

async function open(list: object, reply: (call: Call) => Response | undefined = () => undefined) {
  const calls: Call[] = []
  globalThis.fetch = async (_url, init) => {
    const call = JSON.parse(String(init?.body)) as Call
    calls.push(call)
    return reply(call) ?? Response.json(call.action.endsWith('.list') ? { rules: [], folders: [], agents: ['claude'], ...list } : {})
  }
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { ApprovalsSettingsPage } = await import('./approvals-settings-page')
  const view = await renderClient(<ApprovalsSettingsPage />)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 20)) })
  await settle()
  return {
    ...view,
    text: () => view.container.textContent ?? '',
    alert: () => view.container.querySelector('[role=alert]')?.textContent ?? '',
    sent: (action: string) => calls.filter((call) => call.action === `agent_host.approvals.${action}`).map((call) => call.params),
    button: (name: string) => [...document.querySelectorAll('button')].find((item) => (item.getAttribute('aria-label') ?? item.textContent)?.trim() === name),
    click: async (found: HTMLElement | null | undefined) => {
      assert.ok(found, 'nothing to click')
      await act(async () => found.click())
      await settle()
    },
    add: async (form: string, text: string) => {
      const found = document.querySelector<HTMLFormElement>(`form[aria-label="${form}"]`)!
      const input = found.querySelector('input')!
      await act(async () => {
        Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(input, text)
        input.dispatchEvent(new Event('input', { bubbles: true }))
        input.dispatchEvent(new Event('change', { bubbles: true }))
      })
      await act(async () => { found.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
      await settle()
      return input
    },
  }
}

test('without rules the page says how to get one, and that Codex always asks', async () => {
  const page = await open({})
  assert.match(page.text(), /No rules yet/)
  assert.match(page.text(), /No trusted folders/)
  assert.match(page.text(), /Codex questions aren’t covered: Codex always asks/)
  await page.unmount()
})

test('a rule and a folder are switched and removed by what names them', async () => {
  const page = await open({
    rules: [rule('r1', 'git status', { made_in: 'made-up app' }), rule('r2', '', { tool: 'mcp__docs__search' }), rule('r3', 'just lint', { exact: true })],
    folders: [{ path: '/work/app', on: false, made_at: 1_798_000_000_000 }],
  })
  assert.match(page.text(), /Command with its usual options · added in made-up app, /)
  assert.match(page.text(), /Exactly this command · added /)
  assert.match(page.text(), /search from docs/)
  await page.click(document.getElementById('approval-r1'))
  await page.click(document.getElementById('approval-/work/app'))
  assert.deepEqual(page.sent('set'), [{ id: 'r1', on: false }, { folder: '/work/app', on: true }])
  await page.click(page.button('Remove git status'))
  await page.click(page.button('Stop trusting /work/app'))
  assert.deepEqual(page.sent('remove'), [{ id: 'r1' }, { folder: '/work/app' }])
  await page.unmount()
})

test('a command and a folder are added, and a refusal keeps what was typed', async () => {
  const page = await open({}, (call) => call.params.match === 'sudo ls' ? refused('invalid_param', '"sudo ls" can\'t have a rule: it can run more than it says') : undefined)
  const typed = await page.add('Add command', 'sudo ls')
  assert.match(page.alert(), /can run more than it says/)
  assert.equal(typed.value, 'sudo ls')
  const done = await page.add('Add command', ' git status ')
  assert.equal(done.value, '')
  assert.equal(page.alert(), '')
  await page.add('Add folder', '/work/app')
  assert.deepEqual(page.sent('add').slice(1), [{ tool: 'Bash', match: 'git status', made_in: 'Labby web' }, { folder: '/work/app' }])
  await page.unmount()
})

test('rules of the main Labby are shown apart, with nothing to change', async () => {
  const page = await open({ rules: [rule('r1', 'git log', { followed: true })], from: 'main' })
  assert.match(page.text(), /From main/)
  assert.match(page.text(), /Change them there/)
  assert.equal(document.getElementById('approval-r1'), null)
  assert.equal(page.button('Remove git log'), undefined)
  await page.unmount()
})

test('rules that cannot be read are no empty list', async () => {
  const page = await open({}, () => refused('service_unavailable', 'the approval rules are damaged', 503))
  assert.match(page.alert(), /damaged/)
  assert.doesNotMatch(page.text(), /No rules yet/)
  await page.unmount()
})
