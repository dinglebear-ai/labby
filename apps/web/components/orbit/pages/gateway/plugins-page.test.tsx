import assert from 'node:assert/strict'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'
import type { SkillSource } from '@/lib/api/skill-sources-client.ts'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
Object.defineProperty(globalThis, 'ResizeObserver', { configurable: true, value: class { observe() {} unobserve() {} disconnect() {} } })
for (const name of ['NodeFilter', 'HTMLInputElement'] as const) Object.defineProperty(globalThis, name, { configurable: true, value: window[name] })

const team = (): SkillSource => ({
  name: 'team', url: 'https://git.example/team.git', interval_secs: 300, syncing: false, commit: 'abc',
  skills: [{ name: 'tidy', plugin: 'review-kit', uri: 'skill://labby/tidy/SKILL.md', status: 'served' }],
  agents: [{ name: 'security-reviewer', plugin: 'review-kit', path: 'agents/s.md', description: 'Reviews', status: 'off', codex_native: false, codex_lost: ['tools'] }],
  servers: [{
    plugin: 'review-kit', name: 'scan', asks: [{ name: 'SCAN_URL', goes_to: 'text' }, { name: 'SCAN_TOKEN', goes_to: 'bearer_token' }],
    spec: { name: 'scan', url: '${SCAN_URL}/mcp', headers: { 'X-Team': 'red' } },
  }],
  remote_plugins: [{ name: 'Far', url: 'https://github.com/acme/far.git', ref: 'v1', root: 'plugins/far' }],
})

/** Set a field the way a person does, so React sees it. */
function typeInto(field: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), 'value')?.set?.call(field, value)
  field.dispatchEvent(new window.Event('input', { bubbles: true }))
}

test('a switch exposes one subagent, and a marketplace plugin is added with its skills off', async () => {
  const [{ renderClient }, { ShellRoute }, { PluginsPage }, { __setBrowserSessionStateForTests }] = await Promise.all([
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
    import('./plugins-page.tsx'),
    import('@/lib/auth/session-store.ts'),
  ])
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'admin' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: true })
  const calls: { action: string; params: Record<string, unknown> }[] = []
  let sources = [team()]
  const previous = globalThis.fetch
  globalThis.fetch = async (_input, init) => {
    const { action, params } = JSON.parse(String(init?.body ?? '{"action":"GET"}')) as { action: string; params: Record<string, unknown> }
    if (action === 'gateway.add') { calls.push({ action, params }); return new Response('{}', { status: 200, headers: { 'content-type': 'application/json' } }) }
    if (action.startsWith('skill_sources.') && action !== 'skill_sources.list') calls.push({ action, params })
    if (action === 'skill_sources.expose') sources = [{ ...sources[0], agents: sources[0].agents?.map((agent) => ({ ...agent, status: 'exposed' as const })) }]
    if (action === 'skill_sources.add') sources = [{ ...sources[0], remote_plugins: [{ ...team().remote_plugins![0], added_as: 'far' }] }, { ...team(), name: 'far', skills: [], agents: [], servers: [], remote_plugins: [] }]
    return new Response(JSON.stringify({ sources }), { status: 200, headers: { 'content-type': 'application/json' } })
  }
  const view = await renderClient(<ShellRoute pathname="/plugins"><PluginsPage /></ShellRoute>)
  const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 40)) })
  const click = async (selector: string) => {
    const found = document.querySelector(selector)
    assert.ok(found, selector)
    await act(async () => { found.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
    await settle()
  }
  try {
    await settle()
    assert.match(view.container.textContent ?? '', /review-kit.*1 of 1.*0 of 1/)
    await click('[aria-label="review-kit from team"]')
    assert.match(document.body.textContent ?? '', /Codex does not hold it to its tools/)
    await click('[role="switch"][aria-label="security-reviewer"]')
    assert.deepEqual(calls, [{ action: 'skill_sources.expose', params: { name: 'team', agents: ['review-kit:*'] } }])
    assert.equal(document.querySelector('[role="switch"][aria-label="security-reviewer"]')?.getAttribute('aria-checked'), 'true')

    assert.match(document.body.textContent ?? '', /Connects to \$\{SCAN_URL\}\/mcp/)
    await click('[role="switch"][aria-label="scan"]')
    assert.equal(calls.length, 1, 'nothing is added before its questions are answered')
    const fields = [...document.querySelectorAll<HTMLInputElement>('[aria-label="Servers"] input')]
    assert.deepEqual(fields.map((field) => field.type), ['text', 'password'])
    for (const [at, value] of ['https://scan.example', 'token'].entries()) await act(async () => typeInto(fields[at], value))
    await act(async () => { document.querySelector('[aria-label="Servers"] form')?.dispatchEvent(new window.Event('submit', { bubbles: true, cancelable: true })) })
    await settle()
    assert.deepEqual(calls.splice(1), [{
      action: 'gateway.add',
      params: { spec: { name: 'scan', url: 'https://scan.example/mcp', headers: { 'X-Team': 'red' } }, bearer_token_value: 'token', confirm: true },
    }])

    const more = [...view.container.querySelectorAll('button')].find((button) => button.textContent?.startsWith('More in'))
    await act(async () => { more?.dispatchEvent(new window.MouseEvent('click', { bubbles: true })) })
    assert.match(view.container.textContent ?? '', /acme\/far/)
    await click('[aria-label="Add Far"]')
    assert.deepEqual(calls.slice(1), [
      { action: 'skill_sources.add', params: { name: 'far', url: 'https://github.com/acme/far.git', ref: 'v1', root: 'plugins/far', expose_skills: [] } },
      { action: 'skill_sources.sync', params: { name: 'far' } },
    ])
  } finally {
    await view.unmount()
    globalThis.fetch = previous
  }
})

test('a refresh flags additions until their plugin is viewed, independently of other plugins', async () => {
  const { renderClient } = await import('@/lib/testing/dom-test-utils.tsx')
  const { ShellRoute } = await import('@/components/console/orbit-shell.test-helpers.tsx')
  const { PluginsPage } = await import('./plugins-page.tsx')
  const { getBrowserSessionContextIdentity, __setBrowserSessionStateForTests } = await import('@/lib/auth/session-store.ts')
  __setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'reader' }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf', isAdmin: true })
  const previous = globalThis.fetch
  const source = { ...team(), name: 'changes' }
  globalThis.fetch = async () => Response.json({ sources: [source] })
  const view = await renderClient(<ShellRoute pathname="/plugins"><PluginsPage /></ShellRoute>)
  const click = async (label: string) => {
    const button = view.container.querySelector<HTMLElement>(`[aria-label="${label}"]`)
    assert.ok(button)
    await act(async () => button.click())
  }
  try {
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 40)) })
    const row = (name: string) => view.container.querySelector(`[aria-label="${name} from changes"]`)?.textContent ?? ''
    assert.match(row('review-kit'), /review-kit/)
    assert.doesNotMatch(row('review-kit'), /New/)
    source.skills.push({ ...source.skills[0], name: 'brief' }, { ...source.skills[0], plugin: 'other' })
    source.servers!.push({ ...source.servers![0], name: 'notes' })
    await click('Refresh')
    assert.match(row('review-kit'), /New/)
    assert.match(row('other'), /New/)
    await click('review-kit from changes')
    assert.match(document.body.textContent ?? '', /brief\s*New/)
    assert.match(document.body.textContent ?? '', /notes\s*New/)
    await click('Refresh')
    assert.doesNotMatch(row('review-kit'), /New/)
    assert.match(row('other'), /New/)
    const saved = window.localStorage.getItem(`labby-plugins:${getBrowserSessionContextIdentity()}:changes`)
    assert.ok(saved)
    assert.match(saved, /brief/)
    assert.doesNotMatch(saved, /SCAN_URL|SCAN_TOKEN|https:|other/)
  } finally {
    await view.unmount()
    globalThis.fetch = previous
  }
})

test('hooks alone make a plugin visible and require a separate decision for the reviewed revision', async () => {
  const { renderClient } = await import('@/lib/testing/dom-test-utils.tsx')
  const { ShellRoute } = await import('@/components/console/orbit-shell.test-helpers.tsx')
  const { PluginsPage } = await import('./plugins-page.tsx')
  const previous = globalThis.fetch
  const calls: unknown[] = []
  const hooks = {
    plugin: 'notices', revision: 'abc', enabled: false,
    definition: { hooks: { SessionStart: [{ matcher: 'startup', hooks: [{ type: 'command', command: 'printf hello' }] }] } },
  }
  globalThis.fetch = async (_input, init) => {
    const request = JSON.parse(String(init?.body ?? '{}'))
    if (request.action === 'skill_sources.expose') {
      calls.push(request.params)
      hooks.enabled = request.params.hooks.enabled
    }
    return Response.json({ sources: [{ ...team(), name: 'demo', hooks: [hooks] }] })
  }
  const view = await renderClient(<ShellRoute pathname="/plugins"><PluginsPage /></ShellRoute>)
  const click = async (label: string) => {
    const button = [...document.querySelectorAll<HTMLElement>('button, [role="row"]')].find((el) =>
      el.getAttribute('aria-label') === label || el.textContent === label)
    assert.ok(button, label)
    await act(async () => button.click())
  }
  try {
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 40)) })
    await click('notices from demo')
    const section = () => document.querySelector('section[aria-label="Claude hooks"]')?.textContent ?? ''
    assert.match(section(), /Off.*SessionStart[\s\S]*startup[\s\S]*printf hello/)
    await click('Enable hooks…')
    assert.match(document.querySelector('[role="alertdialog"]')?.textContent ?? '', /notices.*demo/)
    await click('Cancel')
    assert.deepEqual(calls, [])
    await click('Enable hooks…')
    await click('Enable hooks')
    assert.deepEqual(calls, [{ name: 'demo', hooks: { plugin: 'notices', revision: 'abc', enabled: true } }])
    assert.match(section(), /Turn off hooks/)
    await click('Turn off hooks')
    assert.deepEqual(calls[1], { name: 'demo', hooks: { plugin: 'notices', revision: 'abc', enabled: false } })
    assert.match(section(), /Enable hooks…/)
  } finally {
    await view.unmount()
    globalThis.fetch = previous
  }
})
