import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { agentLink } from '../../lib/api/phoenix-agent-host-projection.ts'
installTestDom()

async function show(url?: string) {
  const { createRoot } = await import('react-dom/client')
  const { PhoenixAgentQuestion } = await import('./phoenix-agent-question.tsx')
  const container = document.createElement('div')
  document.body.append(container)
  const root = createRoot(container)
  const answers: string[] = []
  const request = { requestId: 'q1', message: 'Sign in to go on', ...(url ? { link: agentLink(url) } : {}) }
  await act(async () => root.render(<PhoenixAgentQuestion request={request} onAnswer={(response) => answers.push(response)}/>))
  const press = (label: string) => act(async () => [...container.querySelectorAll('button')].find((button) => button.textContent === label)!.click())
  const close = () => act(async () => { root.unmount(); container.remove() })
  return { container, answers, press, close }
}

test('a link from the agent shows its site, opens in a new tab and is answered', async () => {
  const card = await show('https://example.com/sign-in?next=/a')
  assert.equal(card.container.querySelector('section')?.getAttribute('aria-label'), 'Link from the agent')
  assert.match(card.container.textContent ?? '', /https:\/\/example\.com\/sign-in\?next=\/a/)
  assert.equal(card.container.querySelector('strong')?.textContent, 'example.com')
  assert.match(card.container.textContent ?? '', /waits until you say that you opened it/)
  const link = card.container.querySelector('a')!
  assert.equal(link.href, 'https://example.com/sign-in?next=/a')
  assert.equal(link.target, '_blank')
  assert.equal(link.rel, 'noopener noreferrer')
  assert.equal(link.getAttribute('aria-label'), 'Open example.com in a new tab')
  await card.press('I opened it')
  await card.press('Decline')
  assert.deepEqual(card.answers, ['accept', 'decline'])
  await card.close()
})

test('a link that hides where it goes can only be declined', async () => {
  for (const url of ['https://example.com@evil.test/', 'javascript:alert(1)', 'not a link']) {
    const card = await show(url)
    assert.equal(card.container.querySelector('a'), null, url)
    assert.deepEqual([...card.container.querySelectorAll('button')].map((button) => button.textContent), ['Decline'], url)
    assert.ok(card.container.textContent?.includes(url), url)
    await card.close()
  }
})

test('a question Phoenix cannot answer can be declined', async () => {
  const card = await show()
  assert.equal(card.container.querySelector('section')?.getAttribute('aria-label'), 'Agent question')
  await card.press('Decline')
  assert.deepEqual(card.answers, ['decline'])
  await card.close()
})
