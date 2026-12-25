import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '@/lib/testing/dom-install'
import type { ProbeResponse } from '@/lib/types/upstream-oauth'

// Radix looks for a document when its modules are first evaluated.
const window = installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'ResizeObserver'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name] })

async function openDialog(probe: (url: string) => Promise<ProbeResponse>, start: () => Promise<{ authorization_url: string }>) {
  const { upstreamOauthApi } = await import('@/lib/api/upstream-oauth-client')
  const { ConnectUpstreamDialog } = await import('./connect-upstream-dialog')
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const original = { ...upstreamOauthApi, open: window.open }
  const tab = { opener: null, closed: false, location: { href: '' }, close() { tab.closed = true } }
  Object.assign(upstreamOauthApi, { probe, start, status: async () => ({ authenticated: false }) })
  window.open = (() => tab) as unknown as typeof window.open
  let setOpen: (open: boolean) => void = () => {}
  function Harness() {
    const [open, change] = React.useState(true)
    setOpen = change
    return <ConnectUpstreamDialog open={open} onOpenChange={change} onConnected={() => {}}/>
  }
  const view = await renderClient(<Harness/>)
  return {
    tab,
    show: (open: boolean) => act(async () => setOpen(open)),
    button: (label: string) => [...document.querySelectorAll('button')].find((button) => button.textContent === label),
    click: (label: string) => act(async () => { [...document.querySelectorAll('button')].find((button) => button.textContent === label)!.click() }),
    type: (value: string) => act(async () => {
      const field = document.querySelector<HTMLInputElement>('#upstream-url')!
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(field, value)
      field.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
    }),
    close: async () => {
      await view.unmount()
      Object.assign(upstreamOauthApi, { probe: original.probe, start: original.start, status: original.status })
      window.open = original.open
    },
  }
}

const discovered = async (url: string) => ({ upstream: url, url, oauth_discovered: true })

test('Authorize goes away when the address it was found at is changed', async () => {
  const dialog = await openDialog(discovered, async () => { throw new Error('not reached') })
  try {
    await dialog.type('https://first.example/mcp')
    await dialog.click('Probe')
    assert.ok(dialog.button('Authorize'))
    await dialog.type('https://second.example/mcp')
    assert.ok(!dialog.button('Authorize'))
    await dialog.click('Probe')
    assert.ok(dialog.button('Authorize'))
  } finally { await dialog.close() }
})

for (const [name, settle] of [
  ['cannot be started', (tab: { closed: boolean }, _done: (value: { authorization_url: string }) => void, fail: (reason: Error) => void) => { fail(new Error('no client registration')); return tab }],
  ['has lost its tab', (tab: { closed: boolean }, done: (value: { authorization_url: string }) => void) => { tab.closed = true; done({ authorization_url: 'https://sign-in.example' }) }],
] as const) {
  for (const reopened of [false, true]) {
    test(`an authorization that ${name} is ${reopened ? 'not shown after the dialog was closed' : 'shown while the dialog is open'}`, async () => {
      let done: (value: { authorization_url: string }) => void = () => {}
      let fail: (reason: Error) => void = () => {}
      const dialog = await openDialog(discovered, () => new Promise((resolve, reject) => { done = resolve; fail = reject }))
      try {
        await dialog.type('https://first.example/mcp')
        await dialog.click('Probe')
        await dialog.click('Authorize')
        if (reopened) { await dialog.show(false); await dialog.show(true) }
        await act(async () => { settle(dialog.tab, done, fail) })
        assert.equal(/no client registration|tab was closed/.test(document.body.textContent!), !reopened)
        assert.equal(dialog.tab.closed, true)
      } finally { await dialog.close() }
    })
  }
}
