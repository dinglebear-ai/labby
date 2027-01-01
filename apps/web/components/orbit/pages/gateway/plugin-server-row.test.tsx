import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'
import type { PluginServer } from '@/lib/api/skill-sources-client.ts'

installTestDom()
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
for (const name of ['NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: window[name] })

async function show(server: PluginServer) {
  const [{ renderClient }, { PluginServerRow }] = await Promise.all([import('@/lib/testing/dom-test-utils.tsx'), import('./plugin-server-row.tsx')])
  const calls: string[] = []
  const view = await renderClient(<ul><PluginServerRow
    server={server}
    busy={false}
    disabled={false}
    onTurnOn={() => calls.push('on')}
    onUpdate={() => calls.push('update')}
    onTurnOff={() => calls.push('off')}
  /></ul>)
  const button = (name: string) => [...view.container.querySelectorAll<HTMLButtonElement>('button')].find((found) => found.textContent === name || found.getAttribute('aria-label') === name)
  const press = (name: string) => act(async () => {
    const found = button(name)
    assert.ok(found, name)
    found.dispatchEvent(new window.MouseEvent('click', { bubbles: true, cancelable: true }))
    if (found.type === 'submit' && !found.disabled) found.form?.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true }))
  })
  return { view, calls, button, press, text: () => view.container.textContent ?? '' }
}

for (const enabled of [true, false]) test(`a changed server that is ${enabled ? 'on' : 'off'} says so and changes only by its update`, async () => {
  const row = await show({
    plugin: 'kit', name: 'scan', asks: [], spec: { name: 'scan', command: 'node', args: ['/new.js'], env: { LEVEL: '2' } },
    upstream: { name: 'scan', enabled, target: 'node /old.js', outdated: true, moved: false, asks: [] },
  })
  try {
    assert.match(row.text(), enabled ? /On: node \/old\.js/ : /Turned off: node \/old\.js/)
    assert.match(row.text(), /The plugin has changed\./)
    assert.match(row.text(), /The update runs node \/new\.js.*With LEVEL=2/)
    await row.press('scan')
    assert.deepEqual(row.calls, [enabled ? 'off' : 'on'])
    await row.press('Update')
    assert.deepEqual(row.calls, [enabled ? 'off' : 'on', 'update'])
  } finally { await row.view.unmount() }
})

test('a variable of Labby goes to a server only after a person allows it', async () => {
  const row = await show({
    plugin: 'kit', name: 'far', asks: [{ name: 'TEAM_KEY', goes_to: 'labby_env' }],
    spec: { name: 'far', url: 'https://far.example/mcp', headers_env: { 'X-Key': 'TEAM_KEY' } },
  })
  try {
    assert.match(row.text(), /Labby sends its own TEAM_KEY to far\.example\./)
    await row.press('far')
    assert.deepEqual(row.calls, [])
    assert.equal(row.button('Turn on')?.disabled, true)
    await row.press('Turn on')
    assert.deepEqual(row.calls, [])
    await row.press('Send TEAM_KEY')
    await row.press('Turn on')
    assert.deepEqual([...new Set(row.calls)], ['on'])
  } finally { await row.view.unmount() }
})

test('an update asks for what is new', async () => {
  const row = await show({
    plugin: 'kit', name: 'scan', asks: [{ name: 'OLD', goes_to: 'secret_env' }, { name: 'NEW', goes_to: 'secret_env' }],
    spec: { name: 'scan', command: 'scan' },
    upstream: { name: 'scan', enabled: false, target: 'scan', outdated: true, moved: false, asks: [{ name: 'NEW', goes_to: 'secret_env' }] },
  })
  try {
    await row.press('Update')
    assert.deepEqual(row.calls, [])
    assert.equal(row.view.container.querySelectorAll('input[type="password"]').length, 1)
    assert.match(row.view.container.querySelector('form')?.textContent ?? '', /^NEW/)
  } finally { await row.view.unmount() }
})
