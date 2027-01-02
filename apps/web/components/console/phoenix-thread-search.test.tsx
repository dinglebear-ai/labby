import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import type { PhoenixHost } from '../../lib/api/phoenix-agent-host.ts'
import type { PhoenixSessionSummary } from '../../lib/api/phoenix-client.ts'
installTestDom()

test('title search is local, topic search is explicit, results use existing thread identities', async () => {
  const { createRoot } = await import('react-dom/client')
  const { PhoenixThreadSearch } = await import('./phoenix-thread-search.tsx')
  const div = document.createElement('div')
  document.body.append(div)
  const root = createRoot(div)
  const calls: unknown[][] = []
  const endpoint = 'https://embed.example.invalid/embed'
  const host = {
    historySearchInfo: async () => ({ available: true, limit: 16, endpoint }),
    historySearch: async (...args: unknown[]) => {
      calls.push(args)
      return { searched: 1, eligible: 18, nextOffset: 16, items: [{ session: 'ahp-session:/2', score: 0.98 }] }
    },
  } as unknown as PhoenixHost
  const threads = [
    { session_id: 'ahp-session:/1', title: 'Test the app' },
    { session_id: 'ahp-session:/2', title: 'Chat 2' },
  ] as PhoenixSessionSummary[]
  await act(async () => root.render(<PhoenixThreadSearch host={host} workspace="/fixture/repo" threads={threads} empty="No chats" renderThread={thread => <p key={thread.session_id}>{thread.title}</p>}/>))
  const button = (text: string) => [...div.querySelectorAll('button')].find(b => b.textContent === text)!
  const type = (value: string) => act(async () => {
    const input = div.querySelector<HTMLInputElement>('input:not([type=checkbox])')!
    Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')!.set!.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await type('Test')
  assert.match(div.textContent!, /Test the app/)
  assert.doesNotMatch(div.textContent!, /Chat 2/)
  assert.equal(calls.length, 0)
  await act(async () => button('Find conversations by topic').click())
  await type('GPUI loadout')
  assert.match(div.textContent!, /embed\.example\.invalid/)
  assert.equal(button('Search topics').disabled, true)
  await act(async () => div.querySelector<HTMLInputElement>('input[type=checkbox]')!.click())
  await act(async () => button('Search topics').click())
  assert.deepEqual(calls, [['/fixture/repo', 'GPUI loadout', endpoint, 0]])
  assert.match(div.textContent!, /Chat 2/)
  assert.match(div.textContent!, /Ranked 1 of 18/)
  assert.equal(button('Search older chats').disabled, true)
  await act(async () => root.unmount())
  div.remove()
})
