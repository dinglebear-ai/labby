import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom, renderClient } from '../../lib/testing/dom-test-utils.tsx'

test('one question lists reuse and additions, and cancel has no effects', async (t) => {
  const window = installTestDom()
  for (const key of ['NodeFilter', 'HTMLInputElement', 'FormData'] as const) {
    Object.defineProperty(globalThis, key, {value: window[key], configurable:true})
  }
  const { OpenLoadout } = await import('./open-loadout.tsx')
  const file = { name: 'Desk', app: { servers: ['existing','tracker','media'].map(id => ({id,connect:'bearer'})), skills:[], agents:[], pages:[], icon:'box',theme:'ocean' } }
  const requests: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string, init: RequestInit) => {
    if (url.endsWith('/loadouts/preview')) {
      requests.push('preview')
      return Response.json({file,local:['existing'],linked:{tracker:'office'},missing:['media']})
    }
    const {action, params} = JSON.parse(String(init.body))
    requests.push(action)
    assert.equal(params.confirm, true)
    assert.equal(params.spec.name, 'media')
    assert.ok(params.bearer_token_value)
    return Response.json({})
  })
  const saved: unknown[] = []
  const view = await renderClient(<OpenLoadout loadouts={[]} onSave={async draft => {saved.push(draft)}} />)
  const input = document.querySelector<HTMLInputElement>('input[type=file]')!
  const choose = async () => {
    Object.defineProperty(input, 'files', {value:[{text:async () => JSON.stringify(file)}],configurable:true})
    await act(async () => {input.dispatchEvent(new Event('change',{bubbles:true}))})
  }
  try {
    await choose()
    assert.deepEqual(requests, ['preview'])
    assert.match(document.body.textContent!, /tracker.*office/)
    assert.match(document.body.textContent!, /existing/)
    assert.equal(document.querySelectorAll('input[type=password]').length, 1)
    await act(async () => {[...document.querySelectorAll('button')].find(button => button.textContent === 'Cancel')!.click()})
    assert.deepEqual(requests, ['preview'])
    assert.deepEqual(saved, [])
    await choose()
    document.querySelector<HTMLInputElement>('input[type=url]')!.value = 'https://example.invalid/mcp'
    document.querySelector<HTMLInputElement>('input[type=password]')!.value = crypto.randomUUID()
    await act(async () => {document.querySelector<HTMLButtonElement>('button[type=submit]')!.click()})
    assert.deepEqual(requests, ['preview','preview','gateway.add'])
    assert.equal(saved.length, 1)
    assert.doesNotMatch(JSON.stringify(saved), /example.invalid|bearer_token|office/)
  } finally {
    await view.unmount()
    window.close()
  }
})
