import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act, useState, type ComponentProps } from 'react'
import { installTestDom } from '@/lib/testing/dom-install'
import type { WorkflowPlan } from './workflow-model'

// Radix and React look for a document when their modules are first evaluated.
const window = installTestDom()
for (const name of ['self', 'NodeFilter', 'HTMLInputElement', 'HTMLTextAreaElement', 'ResizeObserver'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: name === 'self' ? window : window[name] })

async function waitFor(assertion: () => void) {
  const deadline = Date.now() + 2500
  for (;;) {
    try { return assertion() } catch (error) { if (Date.now() > deadline) throw error }
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })
  }
}

test('a deleted step leaves nothing behind for the next step with its name, and a name put back is not an error', async () => {
  const { WorkflowStepEditor } = await import('./workflow-step-editor')
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (url: RequestInfo | URL) => {
    const tool = { path: 'host.status', id: 'host::status', namespace: 'host', name: 'status', description: 'Status', signature: '()', tags: [] }
    return Response.json(String(url).includes('search')
      ? { results: [{ ...tool, kind: 'tool', score: 1 }], total: 1, truncated: false }
      : { ...tool, helper: 'host.status', input_schema: { type: 'object', properties: { host: { type: 'string' } } } })
  }) as typeof fetch
  let plan: WorkflowPlan = { version: 1, steps: ['step-1', 'other'].map((id) => ({ id, tool: 'host::status', mapping: {}, dependsOn: [] })) }
  let problem = ''
  const onValidationError = (value: string) => { problem = value }
  const noop = () => {}
  function Harness() {
    const [current, setCurrent] = useState(plan)
    return <WorkflowStepEditor plan={current} onChange={(next) => { plan = next; setCurrent(next) }} inputs={{}} onInputsChange={noop} schemas={{}} onSchema={noop} onValidationError={onValidationError} onInputSchema={noop}/>
  }
  const view = await renderClient(<Harness/>)
  const field = <T extends HTMLInputElement | HTMLTextAreaElement>(id: string) => document.getElementById(id) as T
  const type = (id: string, value: string) => act(async () => {
    const element = field(id)
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value')!.set!.call(element, value)
    element.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
  })
  const enter = (id: string) => act(async () => { field(id).dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Enter' }) as unknown as Event) })
  const button = (label: string) => [...document.querySelectorAll('button')].find((entry) => entry.textContent!.startsWith(label))
  try {
    await waitFor(() => assert.ok(field('tool-0-host')))
    await type('step-name-0', 'other')
    await enter('step-name-0')
    assert.match(problem, /Duplicate/)
    await type('step-name-0', 'step-1')
    await enter('step-name-0')
    assert.equal(problem, '')

    await type('step-name-0', 'other')
    await enter('step-name-0')
    await type('dependencies-step-1', 'other')
    await type('tool-0-host', 'old')
    await act(async () => button('Delete step')!.click())
    assert.equal(problem, '')
    assert.deepEqual(plan.steps.map((step) => step.id), ['other'])

    await type('workflow-tool-search', 'status')
    await waitFor(() => assert.ok(button('Add host::status'), 'the search shows the status tool'))
    await act(async () => button('Add host::status')!.click())
    assert.deepEqual(plan.steps[1], { id: 'step-1', tool: 'host::status', mapping: {}, dependsOn: [] })
    assert.equal(field('step-name-1').value, 'step-1')
    assert.equal(field('dependencies-step-1').value, '')
    await waitFor(() => assert.ok(field('tool-1-host')))
    assert.equal(field('tool-1-host').value, '')
    assert.equal(problem, '')
  } finally { await view.unmount(); globalThis.fetch = originalFetch }
})

for (const [name, leave] of [['deleted', 'Delete step'], ['renamed', undefined]] as const) {
  test(`a new step does not get the parameters of a ${name} step's tool when its own cannot be read`, async () => {
    const { WorkflowStepEditor } = await import('./workflow-step-editor')
    const { renderClient } = await import('@/lib/testing/dom-test-utils')
    const originalFetch = globalThis.fetch
    globalThis.fetch = (async (url: RequestInfo | URL, init?: RequestInit) => {
      const request = `${url} ${init?.body ?? ''}`
      const tool = (id: string) => ({ path: `host.${id}`, id: `host::${id}`, namespace: 'host', name: id, description: id, signature: '()', tags: [] })
      if (request.includes('search')) return Response.json({ results: [{ ...tool('restart'), kind: 'tool', score: 1 }], total: 1, truncated: false })
      if (request.includes('restart')) return Response.json({ kind: 'upstream_error', message: 'down' }, { status: 502 })
      return Response.json({ ...tool('status'), helper: 'host.status', input_schema: { type: 'object', properties: { zone: { type: 'string', default: 'attic' } } } })
    }) as typeof fetch
    let schemas: Record<string, unknown> = {}
    const noop = () => {}
    function Harness() {
      const [plan, setPlan] = useState<WorkflowPlan>({ version: 1, steps: [{ id: 'step-1', tool: 'host::status', mapping: {}, dependsOn: [] }] })
      const [known, setKnown] = useState<ComponentProps<typeof WorkflowStepEditor>['schemas']>({})
      schemas = known
      return <WorkflowStepEditor plan={plan} onChange={setPlan} inputs={{}} onInputsChange={noop} schemas={known} onSchema={(id, schema) => setKnown((current) => { const next = { ...current }; if (schema) next[id] = schema; else delete next[id]; return next })} onValidationError={noop} onInputSchema={noop}/>
    }
    const view = await renderClient(<Harness/>)
    const button = (label: string) => [...document.querySelectorAll('button')].find((entry) => entry.textContent!.startsWith(label))
    const type = (id: string, value: string) => act(async () => {
      const element = document.getElementById(id) as HTMLInputElement
      Object.getOwnPropertyDescriptor(Object.getPrototypeOf(element), 'value')!.set!.call(element, value)
      element.dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }) as unknown as Event)
    })
    try {
      await waitFor(() => assert.deepEqual(Object.keys(schemas), ['step-1']))
      if (leave) await act(async () => button(leave)!.click())
      else {
        await type('step-name-0', 'read')
        await act(async () => { document.getElementById('step-name-0')!.dispatchEvent(new window.KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Enter' }) as unknown as Event) })
      }
      await type('workflow-tool-search', 'restart')
      await waitFor(() => assert.ok(button('Add host::restart'), 'the search shows the restart tool'))
      await act(async () => button('Add host::restart')!.click())
      await waitFor(() => assert.match(document.body.textContent!, /down/))
      assert.deepEqual(Object.keys(schemas), leave ? [] : ['read'])
      const added = [...document.querySelectorAll('section')].at(-1)!.textContent!
      assert.match(added, /Parameters for host::restart/)
      assert.doesNotMatch(added, /attic/)
    } finally { await view.unmount(); globalThis.fetch = originalFetch }
  })
}
