import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()

import type { SettingsFieldSpec, SettingsState } from '@/lib/api/setup-client'

const field: SettingsFieldSpec = {
  key: 'mcp.allowed_hosts', label: 'Allowed hosts', description: 'Enter one host per line.', section: 'surfaces',
  backend: 'config_toml', control: 'string_list', risk: 'restart', write_policy: 'editable', apply_mode: 'restart',
  secret: false, required: false, env_override: null, min: null, max: null, options: [], example: null,
}

const stateWith = (hosts: string[] | null): SettingsState => ({
  schema_version: 1, config_path: '/tmp/config.toml', env_path: '/tmp/.env', section: 'surfaces',
  values: { 'mcp.allowed_hosts': hosts },
  sources: { 'mcp.allowed_hosts': { source: 'config_toml', overridden_by_env: null } },
})

async function mount(hosts: string[] | null) {
  const [{ SettingsScalarSection }, { renderClient }] = await Promise.all([
    import('./SettingsScalarSection.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  document.body.replaceChildren()
  const tree = (state: SettingsState) => <SettingsScalarSection title="Surfaces" description="" section="surfaces" state={state} fields={[field]} onSaved={() => undefined} />
  const view = await renderClient(tree(stateWith(hosts)))
  const area = () => view.container.querySelector<HTMLTextAreaElement>('textarea')!
  const setNative = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(area()), 'value')!.set!
  /** Type at the end one key at a time, each on top of what the field shows by then. */
  const type = async (text: string) => {
    for (const key of text) {
      await act(async () => {
        setNative.call(area(), area().value + key)
        area().dispatchEvent(new window.Event('input', { bubbles: true }))
      })
    }
  }
  const press = (label: string) => act(async () => {
    [...view.container.querySelectorAll('button')].find((button) => button.textContent?.trim() === label)!.dispatchEvent(new window.MouseEvent('click', { bubbles: true }))
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  return { view, area, type, press, show: (next: string[]) => view.rerender(tree(stateWith(next))) }
}

test('a second host typed after Enter stays on its own line and saves as a second entry', async () => {
  const page = await mount(['labby.example.com'])
  await page.type('\nnas.lan')
  assert.equal(page.area().value, 'labby.example.com\nnas.lan')

  const previousFetch = globalThis.fetch
  let saved: unknown
  globalThis.fetch = async (_input, init) => {
    saved = JSON.parse(String(init?.body))
    return new Response(JSON.stringify({ state: stateWith(['labby.example.com', 'nas.lan']) }), { status: 200, headers: { 'content-type': 'application/json' } })
  }
  try {
    await act(async () => { page.view.container.querySelector('[role="checkbox"]')!.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
    await page.press('Save changes')
    assert.match(JSON.stringify(saved), /"value":\["labby\.example\.com","nas\.lan"\]/)
  } finally {
    globalThis.fetch = previousFetch
    await page.view.unmount()
  }
})

test('commas, blank lines and spaces separate entries while typing', async () => {
  const page = await mount(null)
  await page.type('a.example.com, b.example.com\n\nc.example.com')
  assert.equal(page.area().value, 'a.example.com, b.example.com\n\nc.example.com')
  await page.view.unmount()
})

test('Reset and a reload replace the typed text with the saved list', async () => {
  const page = await mount(['labby.example.com'])
  await page.type('\n')
  await page.press('Reset')
  assert.equal(page.area().value, 'labby.example.com')
  await page.type('\nnas.lan')
  await page.show(['other.example.com'])
  assert.equal(page.area().value, 'other.example.com')
  await page.view.unmount()
})
