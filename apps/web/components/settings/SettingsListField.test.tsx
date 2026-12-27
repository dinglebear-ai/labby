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

async function mount(hosts: string[] | null, spec = field) {
  const [{ SettingsScalarSection }, { renderClient }] = await Promise.all([
    import('./SettingsScalarSection.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  document.body.replaceChildren()
  const tree = (state: SettingsState) => <SettingsScalarSection title="Surfaces" description="" section="surfaces" state={state} fields={[spec]} onSaved={() => undefined} />
  const view = await renderClient(tree(stateWith(hosts)))
  const area = () => view.container.querySelector<HTMLTextAreaElement>('textarea')!
  const setNative = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(area()), 'value')!.set!
  const replace = (text: string) => act(async () => {
    setNative.call(area(), text)
    area().dispatchEvent(new window.Event('input', { bubbles: true }))
  })
  /** Type at the end one key at a time, each on top of what the field shows by then. */
  const type = async (text: string) => {
    for (const key of text) await replace(area().value + key)
  }
  const press = (label: string) => act(async () => {
    [...view.container.querySelectorAll('button')].find((button) => button.textContent?.trim() === label)!.dispatchEvent(new window.MouseEvent('click', { bubbles: true }))
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
  return { view, area, type, replace, press, show: (next: string[]) => view.rerender(tree(stateWith(next))) }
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

test('a refused save keeps the lines as typed, and correcting them saves', async () => {
  const page = await mount(['labby.example.com'])
  const save = async () => {
    await act(async () => { page.view.container.querySelector('[role="checkbox"]')!.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
    await page.press('Save changes')
  }
  const previousFetch = globalThis.fetch
  const sent: string[] = []
  globalThis.fetch = async (_input, init) => {
    sent.push(String(init?.body))
    return new Response(JSON.stringify({ kind: 'invalid_param', message: 'mcp.allowed_hosts refused', param: 'mcp.allowed_hosts' }), { status: 422, headers: { 'content-type': 'application/json' } })
  }
  try {
    await page.type('\n\nnas.lan/, \n')
    await save()
    assert.equal(sent.length, 0)
    assert.match(page.view.container.textContent ?? '', /Wildcards and URLs are not allowed/)
    assert.equal(page.area().value, 'labby.example.com\n\nnas.lan/, \n')

    await page.replace('labby.example.com\n\nnas.lan, \n')
    await save()
    assert.match(sent[0], /"value":\["labby\.example\.com","nas\.lan"\]/)
    assert.match(page.view.container.textContent ?? '', /mcp\.allowed_hosts refused/)
    assert.equal(page.area().value, 'labby.example.com\n\nnas.lan, \n')
  } finally {
    globalThis.fetch = previousFetch
    await page.view.unmount()
  }
})

test('a required list emptied while typing keeps the new lines typed after it', async () => {
  const page = await mount(['owner@example.com'], { ...field, key: 'mcp.allowed_hosts', required: true })
  await page.replace('')
  await page.type('\n')
  assert.equal(page.area().value, '\n')
  await page.type('second.example.com\n')
  assert.equal(page.area().value, '\nsecond.example.com\n')
  await page.view.unmount()
})
