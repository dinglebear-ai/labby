import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { SWRConfig } from 'swr'
import { installTestDom } from '../../lib/testing/dom-install.ts'

// Radix looks for a document when its modules are first evaluated.
const window = installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'ResizeObserver'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name] })

const labelled = (label: string) => document.querySelector<HTMLElement>(`[aria-label="${label}"]`)
const button = (text: string) => [...document.querySelectorAll('button')].find((item) => item.textContent?.trim() === text)

async function waitFor(check: () => void) {
  for (let left = 100; ; left--) {
    try { return check() } catch (error) { if (left === 0) throw error }
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
  }
}

async function setup(answer: (action: string, params: { patch: { expose_tools: string[] | null } }) => Response | Promise<Response>) {
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { ExposurePolicyEditor } = await import('./exposure-policy-editor.tsx')
  const original = globalThis.fetch
  globalThis.fetch = (async (_url, init) => {
    const { action, params } = JSON.parse(String(init?.body))
    return answer(action, params)
  }) as typeof fetch
  const view = await renderClient(<SWRConfig value={{ provider: () => new Map(), shouldRetryOnError: false }}><ExposurePolicyEditor gateway={{ id: 'one', name: 'one' } as never}/></SWRConfig>)
  return { ...view, close: async () => { await view.unmount(); globalThis.fetch = original } }
}

async function add(pattern: string) {
  const field = labelled('Allowlist pattern')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(field, pattern)
    field.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: pattern }) as unknown as Event)
  })
  await act(async () => button('Add')!.click())
}

test('a policy that could not be read is not shown as exposing everything', async () => {
  const view = await setup(() => Response.json({ kind: 'not_found', message: 'no such server' }, { status: 404 }))
  try {
    await waitFor(() => assert.match(document.querySelector('[role="alert"]')?.textContent ?? '', /could not be loaded.*no such server/))
    assert.equal(document.querySelector('[role="switch"]') === null, true)
  } finally { await view.close() }
})

for (const edit of ['added', 'removed']) {
  test(`a pattern ${edit} during a save remains an unsaved edit`, async () => {
    let saved: string[] | null = ['read_*']
    let finish: (() => void) | undefined
    const view = await setup(async (action, params) => {
      if (action === 'gateway.discovered_tools') return Response.json([])
      if (action === 'gateway.update') {
        await new Promise<void>((resolve) => { finish = resolve })
        saved = params.patch.expose_tools
      }
      return Response.json({ config: { expose_tools: saved } })
    })
    try {
      await waitFor(() => assert.ok(labelled('Remove read_*')))
      await add('second')
      await act(async () => button('Save Changes')!.click())
      if (edit === 'added') await add('third')
      else await act(async () => labelled('Remove second')!.click())
      await waitFor(() => assert.ok(finish))
      await act(async () => { finish!(); finish = undefined })
      await waitFor(() => assert.equal(button('Save Changes')?.disabled, false))
      assert.deepEqual(saved, ['read_*', 'second'])
      if (edit === 'added') assert.ok(labelled('Remove third'))
      else assert.equal(labelled('Remove second'), null)
      await act(async () => button('Save Changes')!.click())
      await waitFor(() => assert.ok(finish))
      await act(async () => { finish!(); finish = undefined })
      await waitFor(() => assert.equal(button('Save Changes') === undefined, true))
      assert.deepEqual(saved, edit === 'added' ? ['read_*', 'second', 'third'] : ['read_*'])
    } finally { await view.close() }
  })
}

test('a saved switch to exposing everything leaves nothing to save', async () => {
  let saved: string[] | null = ['read_*']
  const view = await setup((action, params) => {
    if (action === 'gateway.discovered_tools') return Response.json([])
    if (action === 'gateway.update') saved = params.patch.expose_tools
    return Response.json({ config: { expose_tools: saved } })
  })
  try {
    await waitFor(() => assert.ok(labelled('Remove read_*')))
    await act(async () => document.querySelector<HTMLElement>('[role="switch"]')!.click())
    await act(async () => button('Save Changes')!.click())
    await waitFor(() => assert.equal(button('Save Changes') === undefined, true))
    assert.equal(saved, null)
  } finally { await view.close() }
})
