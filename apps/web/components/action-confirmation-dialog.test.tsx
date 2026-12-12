import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()

async function mount(confirmPhrase?: string) {
  const [{ ActionConfirmationDialog }, { renderClient }] = await Promise.all([
    import('./action-confirmation-dialog.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  let confirmed = 0
  document.body.replaceChildren()
  const view = await renderClient(
    <ActionConfirmationDialog
      open
      title="Remove plex?"
      description="Its tools leave every loadout and route."
      confirmLabel="Remove server"
      confirmPhrase={confirmPhrase}
      onOpenChange={() => undefined}
      onConfirm={() => { confirmed += 1 }}
    />,
  )
  const confirm = () => [...document.querySelectorAll<HTMLButtonElement>('button')].find((button) => button.textContent === 'Remove server')!
  return { view, confirm, confirmed: () => confirmed }
}

test('a confirm phrase keeps the action disabled until it is typed exactly', async () => {
  const { view, confirm, confirmed } = await mount('plex')
  const input = document.querySelector<HTMLInputElement>('input[aria-label="Type plex to confirm"]')
  assert.ok(input)
  assert.equal(confirm().disabled, true)
  const setValue = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!
  await act(async () => { setValue.call(input, 'ple'); input.dispatchEvent(new window.Event('input', { bubbles: true })) })
  assert.equal(confirm().disabled, true)
  await act(async () => { setValue.call(input, 'plex'); input.dispatchEvent(new window.Event('input', { bubbles: true })) })
  assert.equal(confirm().disabled, false)
  await act(async () => { confirm().dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
  assert.equal(confirmed(), 1)
  await view.unmount()
})

test('without a confirm phrase the action is enabled at once', async () => {
  const { view, confirm } = await mount()
  assert.equal(document.querySelector('input'), null)
  assert.equal(confirm().disabled, false)
  await view.unmount()
})
