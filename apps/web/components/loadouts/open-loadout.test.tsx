import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'
import { installTestDom, renderClient } from '../../lib/testing/dom-test-utils.tsx'

test('one question lists reuse and additions, and cancel has no effects', async (t) => {
  const window = installTestDom()
  for (const key of ['NodeFilter', 'HTMLInputElement', 'FormData'] as const) {
    Object.defineProperty(globalThis, key, { value: window[key], configurable: true })
  }
  const { OpenLoadout } = await import('./open-loadout.tsx')
  const file = {
    name: 'Desk',
    app: {
      servers: [
        ...['existing', 'tracker', 'media'].map(id => ({ id, connect: 'bearer' })),
        { id: 'calendar', connect: 'oauth' },
        { id: 'tasks', connect: 'plugin', source: 'work', plugin: 'planning' },
      ],
      skills: [], agents: [], pages: [], icon: 'box', theme: 'ocean',
    },
  }
  const popup = { location: { href: '' }, close() {}, closed: false }
  t.mock.method(window, 'open', () => popup)
  const requests: string[] = []
  t.mock.method(globalThis, 'fetch', async (url: string, init: RequestInit) => {
    if (url.endsWith('/loadouts/preview')) {
      requests.push('preview')
      return Response.json({ file, local: ['existing'], linked: { tracker: 'office' }, missing: ['media', 'calendar', 'tasks'] })
    }
    if (url.endsWith('/oauth/probe')) {
      requests.push('probe')
      return Response.json({ upstream: 'calendar', oauth_discovered: true })
    }
    if (url.endsWith('/oauth/start')) {
      requests.push('login')
      return Response.json({ authorization_url: 'https://example.invalid/login' })
    }
    const { action, params } = JSON.parse(String(init.body))
    requests.push(action)
    if (action === 'skill_sources.list') {
      return Response.json({ sources: [{ name: 'work', servers: [{
        name: 'tasks', plugin: 'planning', asks: [], spec: { name: 'tasks', command: 'fixture' },
      }] }] })
    }
    if (action === 'gateway.oauth.wait') {
      assert.equal(popup.location.href, 'https://example.invalid/login')
      return Response.json({ authenticated: true })
    }
    assert.equal(params.confirm, true)
    if (params.spec.name === 'media') assert.ok(params.bearer_token_value)
    else if (params.spec.name === 'calendar') assert.ok(params.spec.oauth)
    else assert.equal(params.spec.command, 'fixture')
    requests.push(params.spec.name)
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
    assert.deepEqual(requests, ['preview', 'skill_sources.list'])
    assert.match(document.body.textContent!, /tracker.*office/)
    assert.match(document.body.textContent!, /existing/)
    assert.match(document.body.textContent!, /calendar and sign in/)
    assert.match(document.body.textContent!, /Runs fixture/)
    assert.equal(document.querySelectorAll('[role=dialog]').length, 1)
    assert.equal(document.querySelectorAll('input[type=password]').length, 1)
    await act(async () => {[...document.querySelectorAll('button')].find(button => button.textContent === 'Cancel')!.click()})
    assert.deepEqual(requests, ['preview', 'skill_sources.list'])
    assert.deepEqual(saved, [])
    await choose()
    for (const field of document.querySelectorAll<HTMLInputElement>('input[type=url]')) {
      field.value = 'https://example.invalid/mcp'
    }
    document.querySelector<HTMLInputElement>('input[type=password]')!.value = crypto.randomUUID()
    await act(async () => {document.querySelector<HTMLButtonElement>('button[type=submit]')!.click()})
    assert.deepEqual(requests, [
      'preview', 'skill_sources.list', 'preview', 'skill_sources.list',
      'gateway.add', 'media', 'probe', 'login', 'gateway.oauth.wait',
      'gateway.add', 'calendar', 'gateway.add', 'tasks',
    ])
    assert.equal(saved.length, 1)
    assert.doesNotMatch(JSON.stringify(saved), /example.invalid|bearer_token|office|fixture/)
  } finally {
    await view.unmount()
    window.close()
  }
})
