import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'
import type { AutomationDefinition } from '@microsoft/agent-host-protocol'
import { installTestDom } from '@/lib/testing/dom-install'

installTestDom()
for (const name of ['HTMLInputElement', 'FormData', 'self'] as const) {
  Object.defineProperty(globalThis, name, { configurable: true, value: window[name] })
}
globalThis.ResizeObserver ??= class { observe() {} unobserve() {} disconnect() {} } as unknown as typeof ResizeObserver

test('create a paused schedule and filtered webhook, then retain settings outside the form on edit', async t => {
  t.mock.method(globalThis, 'fetch', async () => Response.json([]))
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const { AutomationEditor } = await import('./agent-automations-card')
  const saved: AutomationDefinition[] = []
  const render = (original?: AutomationDefinition) => renderClient(
    <AutomationEditor advertised={['claude', 'happier', 'happier-codex']} accounts={[
      { id: 'other', provider: 'codex', label: 'Other', is_default: true, created_at: '2026-01-01' },
      { id: 'home', provider: 'claude', label: 'Home', is_default: true, created_at: '2026-01-01' },
    ]} original={original} busy={false} cancel={() => {}} save={value => saved.push(value)} />
  )
  const view = await render()
  async function click(label: string) {
    const button = [...document.querySelectorAll('button')].find(item => item.textContent?.trim() === label)
    assert.ok(button, 'Missing button ' + label)
    await act(async () => button.click())
  }
  const choices = [...document.querySelectorAll('form select option')].map(item => item.textContent)
  assert.ok(choices.includes('happier') && choices.includes('happier-codex'))
  assert.ok(choices.includes('Host default (claude)'))
  assert.ok(choices.includes('Home') && !choices.includes('Other') && !choices.includes('codex'))
  await click('Add schedule')
  await click('Add webhook')
  const field = (name: string) => document.querySelector<HTMLInputElement>('[name^="' + name + '"]')!
  field('title').value = 'Review'
  field('message').value = 'Review the diff'
  field('folder').value = '/work/project'
  const submit = () => act(async () => {
    document.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }))
  })
  await submit()
  assert.equal(saved.length, 0)
  assert.match(document.body.textContent ?? '', /at least one allowed event field/)
  field('options-').value = JSON.stringify({ only: { '/from': ['alice'] } })
  await submit()
  const [definition] = saved
  assert.equal(definition.enabled, false)
  assert.equal(definition.session.provider, undefined)
  assert.equal(definition.message.origin.kind, 'automation')
  assert.deepEqual(definition.session.workingDirectories, ['file:///work/project'])
  assert.equal(definition.triggers[0].kind, 'schedule')
  assert.equal(definition.triggers[1].kind, 'event')
  assert.deepEqual(definition.triggers[1].config, { signature: 'standard', only: { '/from': ['alice'] } })
  await view.unmount()
  definition.session.config = { mode: 'ask' }
  definition.session.workingDirectories?.push('file:///work/docs')
  const edit = await render(definition)
  field('title').value = 'Changed name'
  await submit()
  assert.deepEqual(saved[1], { ...definition, title: 'Changed name' })
  await edit.unmount()
})
