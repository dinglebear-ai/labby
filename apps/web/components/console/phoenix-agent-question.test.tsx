import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom } from '../../lib/testing/dom-install.ts'
import { agentLink, type PhoenixAnswers, type PhoenixPendingInput, type PhoenixQuestion } from '../../lib/api/phoenix-agent-host-projection.ts'
installTestDom()
Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })

async function show(url?: string, form: Partial<PhoenixPendingInput> = {}) {
  const { createRoot } = await import('react-dom/client')
  const { PhoenixAgentQuestion } = await import('./phoenix-agent-question.tsx')
  const container = document.createElement('div')
  document.body.append(container)
  const root = createRoot(container)
  const answers: string[] = []
  const sent: Array<PhoenixAnswers | undefined> = []
  const request = { requestId: 'q1', message: 'Sign in to go on', ...(url ? { link: agentLink(url) } : {}), ...form }
  await act(async () => root.render(<PhoenixAgentQuestion request={request} onAnswer={(response, given) => { answers.push(response); sent.push(given) }}/>))
  const press = (label: string) => act(async () => [...container.querySelectorAll('button')].find((button) => button.textContent === label)!.click())
  const pick = (label: string) => act(async () => [...container.querySelectorAll('label')].find((row) => row.querySelector('strong')?.textContent === label)!.querySelector('button')!.click())
  const type = (field: HTMLInputElement | HTMLTextAreaElement, value: string) => act(async () => {
    const owner = field instanceof window.HTMLTextAreaElement ? window.HTMLTextAreaElement : window.HTMLInputElement
    Object.getOwnPropertyDescriptor(owner.prototype, 'value')!.set!.call(field, value)
    field.dispatchEvent(new Event('input', { bubbles: true }))
    field.dispatchEvent(new Event('change', { bubbles: true }))
  })
  const field = (label: string) => container.querySelector<HTMLInputElement>(`[aria-label="${label}"]`)
    ?? container.querySelector<HTMLInputElement>(`[id="${[...container.querySelectorAll('label')].find((each) => each.textContent?.endsWith(label))?.htmlFor}"]`)!
  const submit = () => act(async () => { container.querySelector('form')!.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })) })
  const checked = () => [...container.querySelectorAll('[aria-checked=true]')].map((each) => each.closest('label')!.querySelector('strong')!.textContent)
  const close = () => act(async () => { root.unmount(); container.remove() })
  return { container, answers, sent, press, pick, type, field, submit, checked, close }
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

const colors = [{ id: 'r', label: 'Red', description: 'Warm' }, { id: 'g', label: 'Green', recommended: true }, { id: 'b', label: 'Blue' }]
const single: PhoenixQuestion = { id: 'color', title: 'Color', message: 'Which color?', kind: 'single-select', options: colors, allowFreeformInput: true }

test('typing an answer takes the choice away, and a choice after that keeps it as a note', async () => {
  const card = await show(undefined, { message: '', questions: [single] })
  assert.equal(card.container.querySelector('form')?.getAttribute('aria-label'), 'Agent question')
  assert.match(card.container.textContent ?? '', /Which color\?RedWarmGreen \(recommended\)Blue/)
  assert.deepEqual(card.checked(), [], 'nothing is chosen for the operator')
  await card.pick('Red')
  await card.submit()
  await card.type(card.field('Your own answer'), ' Purple ')
  assert.deepEqual(card.checked(), [])
  await card.submit()
  await card.pick('Blue')
  await card.submit()
  assert.deepEqual(card.answers, ['accept', 'accept', 'accept'])
  assert.deepEqual(card.sent, [
    { color: { state: 'submitted', value: { kind: 'selected', value: 'r' } } },
    { color: { state: 'skipped', freeformValues: ['Purple'] } },
    { color: { state: 'submitted', value: { kind: 'selected', value: 'b', freeformValues: ['Purple'] } } },
  ])
  await card.close()
})

test('a question without a typed answer offers none', async () => {
  const card = await show(undefined, { questions: [{ ...single, allowFreeformInput: false }] })
  assert.equal(card.container.querySelector('[aria-label="Your own answer"]'), null)
  await card.close()
})

test('several questions are answered together, each in its own way', async () => {
  const card = await show(undefined, { message: 'Some details', questions: [
    { ...single, id: 'many', message: 'Which ones?', kind: 'multi-select', min: 1, max: 2 },
    { id: 'name', message: 'Name', kind: 'text' },
    { id: 'note', message: 'Note', kind: 'text' },
    { id: 'mail', message: 'Mail', kind: 'text', format: 'email', defaultValue: 'me@example.com' },
    { id: 'port', message: 'Port', kind: 'integer', min: 1, defaultValue: 0 },
    { id: 'keep', message: 'Keep it?', kind: 'boolean' },
    { id: 'force', message: 'Force it?', kind: 'boolean', defaultValue: false },
  ] })
  assert.match(card.container.textContent ?? '', /Some details.*Choose 1 to 2\./)
  await card.pick('Blue')
  await card.pick('Red')
  await card.pick('Green (recommended)')
  await card.pick('Green (recommended)')
  await card.type(card.field('Add your own answer'), 'Teal, light')
  await card.type(card.field('Name'), 'two\nlines')
  assert.equal(card.field('Mail').type, 'email')
  assert.equal(card.field('Port').value, '0')
  await card.type(card.field('Port'), '8080')
  await card.submit()
  assert.deepEqual(card.sent, [{
    many: { state: 'submitted', value: { kind: 'selected-many', value: ['r', 'b'], freeformValues: ['Teal, light'] } },
    name: { state: 'submitted', value: { kind: 'text', value: 'two\nlines' } },
    note: { state: 'skipped' },
    mail: { state: 'submitted', value: { kind: 'text', value: 'me@example.com' } },
    port: { state: 'submitted', value: { kind: 'number', value: 8080 } },
    keep: { state: 'skipped' },
    force: { state: 'submitted', value: { kind: 'boolean', value: false } },
  }])
  await card.close()
})

test('a question that is asked again keeps the answers', async () => {
  const questions: PhoenixQuestion[] = [
    single,
    { ...single, id: 'other' },
    { ...single, id: 'many', kind: 'multi-select' },
    { id: 'port', message: 'Port', kind: 'number', defaultValue: 1 },
    { id: 'gone', message: 'Gone', kind: 'text', defaultValue: 'x' },
    { id: 'keep', message: 'Keep it?', kind: 'boolean' },
  ]
  const answers: PhoenixAnswers = {
    color: { state: 'draft', value: { kind: 'selected', value: 'r' } },
    other: { state: 'skipped', freeformValues: ['Purple'] },
    many: { state: 'draft', value: { kind: 'selected-many', value: ['g', 'b'], freeformValues: ['Teal'] } },
    port: { state: 'draft', value: { kind: 'number', value: 0 } },
    gone: { state: 'skipped' },
    keep: { state: 'draft', value: { kind: 'boolean', value: false } },
  }
  const card = await show(undefined, { message: 'Please fix: port must be at least 1.', questions, answers })
  assert.match(card.container.textContent ?? '', /Please fix: port/)
  assert.deepEqual(card.checked(), ['Red', 'Green (recommended)', 'Blue', 'No'])
  await card.submit()
  assert.deepEqual(card.sent[0], Object.fromEntries(Object.entries(answers).map(([id, answer]) => [id, answer.state === 'draft' ? { ...answer, state: 'submitted' } : answer])))
  await card.close()
})

test('what is required is marked for the browser to check', async () => {
  const card = await show(undefined, { questions: [{ id: 'name', message: 'Name', kind: 'text', required: true }, { ...single, required: true }] })
  assert.equal(card.field('Name').required, true)
  const group = card.container.querySelector('[role=radiogroup]')!
  assert.equal(group.getAttribute('aria-required'), 'true')
  await card.type(card.field('Your own answer'), 'Purple')
  assert.equal(group.getAttribute('aria-required'), 'false')
  await card.close()
})

test('a question can be declined', async () => {
  const card = await show(undefined, { questions: [single] })
  await card.press('Decline')
  assert.deepEqual([card.answers, card.sent], [['decline'], [undefined]])
  await card.close()
})

test('a typed answer alone goes without a choice, unless a list of choices is required', async () => {
  const many: PhoenixQuestion = { ...single, kind: 'multi-select', min: 1 }
  const card = await show(undefined, { questions: [many, { ...many, id: 'must', required: true }] })
  for (const field of card.container.querySelectorAll<HTMLInputElement>('[aria-label="Add your own answer"]')) await card.type(field, 'Mine')
  await card.submit()
  assert.deepEqual(card.sent, [{
    color: { state: 'skipped', freeformValues: ['Mine'] },
    must: { state: 'submitted', value: { kind: 'selected-many', value: [], freeformValues: ['Mine'] } },
  }])
  await card.close()
})

test('a choice can be taken back unless one is required, and an empty choice is one', async () => {
  const options = [{ id: '', label: 'None' }, { id: 'a', label: 'A' }]
  const card = await show(undefined, { questions: [{ ...single, options }] })
  assert.deepEqual(card.checked(), [])
  await card.pick('None')
  assert.deepEqual(card.checked(), ['None'])
  await card.submit()
  await card.pick('None')
  await card.submit()
  assert.deepEqual(card.sent, [{ color: { state: 'submitted', value: { kind: 'selected', value: '' } } }, { color: { state: 'skipped' } }])
  await card.close()
  const required = await show(undefined, { questions: [{ ...single, required: true }] })
  await required.pick('Red')
  await required.pick('Red')
  assert.deepEqual(required.checked(), ['Red'])
  await required.close()
})

test('a number takes any step, and a default that is no date is left out', async () => {
  const card = await show(undefined, { questions: [
    { id: 'n', message: 'Count', kind: 'integer', min: 0.5 },
    { id: 'd', message: 'Day', kind: 'text', format: 'date', defaultValue: 'tomorrow' },
    { id: 'e', message: 'End', kind: 'text', format: 'date', defaultValue: '2026-12-31' },
  ] })
  assert.equal(card.field('Count').step, 'any')
  await card.submit()
  assert.deepEqual(card.sent, [{ n: { state: 'skipped' }, d: { state: 'skipped' }, e: { state: 'submitted', value: { kind: 'text', value: '2026-12-31' } } }])
  await card.close()
})
