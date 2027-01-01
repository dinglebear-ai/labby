import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

installTestDom()

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)) })

async function open(answer: (url: string, init?: RequestInit) => Response) {
  const sent: { url: string; init?: RequestInit }[] = []
  globalThis.fetch = async (input, init) => {
    sent.push({ url: String(input), init })
    return answer(String(input), init)
  }
  const [{ ApprovePage }, { renderClient }] = await Promise.all([
    import('./approve-page.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
  ])
  const view = await renderClient(<ApprovePage id="abc" />)
  await settle()
  const text = () => view.container.textContent ?? ''
  const press = async (label: string) => {
    const button = [...view.container.querySelectorAll('button')].find((candidate) => candidate.textContent === label)
    assert.ok(button, `no ${label} button`)
    await act(async () => button.click())
    await settle()
  }
  return { view, sent, text, press }
}

for (const [label, approve, state, said] of [
  ['Approve', true, 'approved', /Approved.*try again/],
  ['Decline', false, 'declined', /Declined.*Nothing was done/],
] as const) {
  test(`${label} sends the answer once and says what comes next`, async () => {
    const question = 'Delete "ta.png" (4 bytes)?'
    const { view, sent, text, press } = await open((_, init) => Response.json({ question, state: init?.method === 'POST' ? state : 'waiting', expires_in_seconds: 900 }))
    assert.ok(text().includes(question))
    assert.equal(sent.length, 1, 'opening the page answers nothing')
    await press(label)
    assert.equal(sent.length, 2)
    assert.equal(sent[1].url, '/v1/stash/approvals/abc')
    assert.deepEqual(JSON.parse(String(sent[1].init?.body)), { approve })
    assert.match(text(), said)
    assert.equal(view.container.querySelectorAll('.orbit-card button').length, 0)
    await view.unmount()
  })
}

test('a request that ended or is not theirs offers no answer', async () => {
  const { view, text } = await open(() => Response.json({ kind: 'not_found' }, { status: 404 }))
  assert.match(text(), /nothing to approve here/)
  assert.equal(view.container.querySelectorAll('button').length, 0)
  await view.unmount()
})

test('an answer that did not arrive can be sent again', async () => {
  const { view, text, press } = await open((_, init) => init?.method === 'POST'
    ? Response.json({ message: 'Labby is restarting' }, { status: 503 })
    : Response.json({ question: 'Delete it?', state: 'waiting', expires_in_seconds: 900 }))
  await press('Approve')
  assert.match(text(), /not saved.*Labby is restarting/)
  await press('Approve')
  await view.unmount()
})
