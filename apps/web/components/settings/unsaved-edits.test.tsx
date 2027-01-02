import test, { type TestContext } from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'

const dom = installTestDom()
// next/link schedules its prefetch on `self`.
Object.defineProperty(globalThis, 'self', { configurable: true, value: dom })

import type { SettingsFieldSpec, SettingsState } from '@/lib/api/setup-client'
import type { CodeModeConfig } from '@/lib/types/gateway'

let SettingsScalarSection: typeof import('./SettingsScalarSection').SettingsScalarSection
let CodeModePage: typeof import('@/components/orbit/pages/gateway/code-mode-page').CodeModePage
let CodeModeSearchSettings: typeof import('@/components/gateway/code-mode-search-settings').CodeModeSearchSettings
let renderClient: typeof import('@/lib/testing/dom-test-utils').renderClient
let SWRConfig: typeof import('swr').SWRConfig
let setSession: typeof import('@/lib/auth/session-store').__setBrowserSessionStateForTests
let snippetsApi: typeof import('@/lib/api/snippets-client').snippetsApi
let setupApi: typeof import('@/lib/api/setup-client').setupApi
let useSWRConfig: typeof import('swr').useSWRConfig

test.before(async () => {
  ;({ SettingsScalarSection } = await import('./SettingsScalarSection'))
  ;({ CodeModePage } = await import('@/components/orbit/pages/gateway/code-mode-page'))
  ;({ CodeModeSearchSettings } = await import('@/components/gateway/code-mode-search-settings'))
  ;({ renderClient } = await import('@/lib/testing/dom-test-utils'))
  ;({ SWRConfig, useSWRConfig } = await import('swr'))
  ;({ __setBrowserSessionStateForTests: setSession } = await import('@/lib/auth/session-store'))
  ;({ snippetsApi } = await import('@/lib/api/snippets-client'))
  ;({ setupApi } = await import('@/lib/api/setup-client'))
  const { gatewayApi } = await import('@/lib/api/gateway-client')
  gatewayApi.getCodeModeConfig = async () => {
    if (unavailable) throw new Error('not reachable')
    return served
  }
})

const config: CodeModeConfig = {
  enabled: true, timeout_ms: 5000, max_tool_calls: 8, max_response_bytes: 24 * 1024, max_response_tokens: 6000,
  search: { sources: ['personal_labby'], kinds: ['tool', 'skill', 'command', 'prompt', 'subagent', 'snippet'] },
}
let served = config
let unavailable = false

// Each test is another person, so none starts with the text of the one before.
let people = 0
function signIn(sub = `person-${people += 1}`) {
  setSession({ status: 'authenticated', user: { sub }, expiresAt: Date.now() + 60_000, csrfToken: 'csrf' })
  return sub
}

const field = (key: string, rest: Partial<SettingsFieldSpec> = {}): SettingsFieldSpec => ({
  key, label: key, description: '', section: 'surfaces', backend: 'config_toml', control: 'text', risk: 'restart',
  write_policy: 'editable', apply_mode: 'restart', secret: false, required: false, env_override: null, min: null, max: null,
  options: [], example: null, ...rest,
})
const HOSTS = field('mcp.allowed_hosts', { control: 'string_list' })
const NAME = field('web.name')

const stateWith = (values: Record<string, unknown>, overriddenBy: Record<string, string> = {}): SettingsState => ({
  schema_version: 1, config_path: '/tmp/config.toml', env_path: '/tmp/.env', section: 'surfaces', values,
  sources: Object.fromEntries(Object.keys(values).map((key) => [key, { source: 'config_toml' as const, overridden_by_env: overriddenBy[key] ?? null }])),
})

const settle = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 10)) })

/** Open a page the way navigation does: a fresh mount. Leaving it is an unmount. */
async function open(t: TestContext, element: React.ReactElement) {
  document.body.replaceChildren()
  let revalidate = async () => {}
  function Reloader() {
    const { mutate } = useSWRConfig()
    revalidate = async () => { await mutate(() => true) }
    return null
  }
  const view = await renderClient(<SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}><Reloader />{element}</SWRConfig>)
  await settle()
  let left = false
  const leave = async () => { if (!left) { left = true; await view.unmount() } }
  t.after(leave)
  const box = (name: string) => view.container.querySelector<HTMLInputElement | HTMLTextAreaElement>(`[name="${name}"], [aria-label="${name}"]`)!
  const button = (name: string) => [...view.container.querySelectorAll('button')].find((item) => item.textContent?.trim() === name || item.getAttribute('aria-label') === name)!
  return {
    leave, box, button,
    /** Ask the server again, as SWR does when the window gets the focus back. */
    reload: async () => { await act(async () => { await revalidate() }); await settle() },
    text: () => view.container.textContent ?? '',
    alerts: () => [...view.container.querySelectorAll('[role="alert"]')].map((item) => item.textContent),
    type: (name: string, text: string) => act(async () => {
      const target = box(name)
      Object.getOwnPropertyDescriptor(Object.getPrototypeOf(target), 'value')!.set!.call(target, text)
      target.dispatchEvent(new window.Event('input', { bubbles: true }))
    }),
    press: (name: string) => act(async () => { button(name).click(); await Promise.resolve() }),
    pressConfirm: () => act(async () => { view.container.querySelector<HTMLElement>('[role="checkbox"]')!.click() }),
  }
}

/** Whether closing or reloading the tab now makes the browser ask first. */
function closingAsks() {
  const event = new window.Event('beforeunload', { cancelable: true })
  window.dispatchEvent(event)
  return event.defaultPrevented
}

const settings = (state: SettingsState, fields = [HOSTS, NAME], section = 'surfaces') =>
  <SettingsScalarSection title="Surfaces" description="" section={section} state={state} fields={fields} onSaved={() => undefined} />
const STORED = { 'mcp.allowed_hosts': ['labby.example.com'], 'web.name': 'Labby' }

test('settings edits are still there after another page was opened', async (t) => {
  signIn()
  const page = await open(t, settings(stateWith(STORED)))
  assert.equal(closingAsks(), false)
  await page.type('mcp.allowed_hosts', 'labby.example.com\nnas.lan')
  await page.pressConfirm()
  assert.equal(closingAsks(), true)
  await page.leave()
  assert.equal(closingAsks(), false, 'a page that is gone does not hold up the tab')

  const other = await open(t, settings(stateWith(STORED), [NAME], 'core'))
  assert.equal(other.box('web.name').value, 'Labby', 'another section is not affected')
  assert.equal(other.button('Reset').disabled, true)
  await other.leave()

  const back = await open(t, settings(stateWith(STORED)))
  assert.equal(back.box('mcp.allowed_hosts').value, 'labby.example.com\nnas.lan')
  assert.equal(back.box('web.name').value, 'Labby')
  assert.match(back.text(), /Unsaved changes/)
  assert.deepEqual(back.alerts(), [])
  assert.equal(back.button('Save changes').disabled, true, 'the write is confirmed again')
  assert.equal(closingAsks(), true)

  await back.press('Reset')
  assert.equal(back.box('mcp.allowed_hosts').value, 'labby.example.com')
  assert.doesNotMatch(back.text(), /Unsaved changes/)
  await back.leave()
  const again = await open(t, settings(stateWith(STORED)))
  assert.equal(again.box('mcp.allowed_hosts').value, 'labby.example.com', 'Reset lets the edits go')
})

test('settings text that cannot be saved yet is kept as typed', async (t) => {
  signIn()
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('mcp.allowed_hosts', 'https://not-a-host/')
  await page.leave()
  const back = await open(t, settings(stateWith(STORED)))
  assert.equal(back.box('mcp.allowed_hosts').value, 'https://not-a-host/')
})

test('settings edits say so when the setting changed meanwhile, and are dropped once saved or locked', async (t) => {
  signIn()
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('mcp.allowed_hosts', 'nas.lan')
  await page.type('web.name', 'Home')
  await page.leave()

  const changed = await open(t, settings(stateWith({ 'mcp.allowed_hosts': ['a.lan', 'b.lan'], 'web.name': 'Home' })))
  assert.equal(changed.box('mcp.allowed_hosts').value, 'nas.lan')
  assert.deepEqual(changed.alerts(), ['Changed to a.lan, b.lan since you edited it. Saving replaces that value.'])
  await changed.press('Reset')
  assert.deepEqual(changed.alerts(), [])
  assert.deepEqual([changed.box('mcp.allowed_hosts').value, changed.box('web.name').value], ['a.lan\nb.lan', 'Home'])
  await changed.type('web.name', 'Other')
  await changed.leave()

  const saved = await open(t, settings(stateWith({ ...STORED, 'web.name': 'Other' })))
  assert.equal(saved.button('Reset').disabled, true, 'a value the server already holds is not unsaved')
  await saved.type('web.name', 'Again')
  await saved.leave()

  const locked = await open(t, settings(stateWith(STORED, { 'web.name': 'LABBY_WEB_NAME' })))
  assert.equal(locked.box('web.name').value, 'Labby')
  assert.equal(locked.button('Reset').disabled, true)
})

test('settings edits never reach browser storage, and a typed secret is not kept at all', async (t) => {
  signIn()
  const token = field('web.token', { secret: true })
  const stored = { ...STORED, 'web.token': { configured: true } }
  const page = await open(t, settings(stateWith(stored), [NAME, token]))
  await page.type('web.token', 'typed-secret')
  assert.equal(closingAsks(), true)
  await page.type('web.name', 'Home')
  await page.leave()
  await settle()
  assert.deepEqual([dom.localStorage.length, dom.sessionStorage.length], [0, 0])
  const back = await open(t, settings(stateWith(stored), [NAME, token]))
  assert.deepEqual([back.box('web.name').value, back.box('web.token').value], ['Home', ''])
})

test('unsaved text belongs to the person who typed it', async (t) => {
  const first = signIn()
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('web.name', 'Mine')
  await page.leave()
  setSession({ status: 'unauthenticated' })
  const nobody = await open(t, settings(stateWith(STORED)))
  assert.equal(nobody.box('web.name').value, 'Labby')
  await nobody.leave()
  signIn(first)
  const same = await open(t, settings(stateWith(STORED)))
  assert.equal(same.box('web.name').value, 'Mine')
  await same.leave()
  signIn()
  const second = await open(t, settings(stateWith(STORED)))
  assert.equal(second.box('web.name').value, 'Labby')
  await second.leave()
  signIn(first)
  const later = await open(t, settings(stateWith(STORED)))
  assert.equal(later.box('web.name').value, 'Labby', 'gone once someone else signed in')
})

const SCRIPT = 'Code Mode script'
const STARTER = 'async () => {\n  return { ok: true }\n}'

test('the Code Mode script is still there after another page was opened', async (t) => {
  signIn()
  const long = `async () => {\n${'  // é 漢字 🙂\n'.repeat(20_000)}}`
  const page = await open(t, <CodeModePage />)
  assert.equal(page.box(SCRIPT).value, STARTER)
  assert.equal(closingAsks(), false)
  await page.type(SCRIPT, long)
  await page.type('Snippet name', 'nightly')
  assert.equal(closingAsks(), true)
  await page.leave()
  const back = await open(t, <CodeModePage />)
  assert.ok(back.box(SCRIPT).value === long)
  assert.equal(back.box('Snippet name').value, 'nightly')

  await back.type(SCRIPT, '')
  await back.leave()
  const emptied = await open(t, <CodeModePage />)
  assert.equal(emptied.box(SCRIPT).value, '', 'an emptied editor stays empty')
  await emptied.type(SCRIPT, STARTER)
  await emptied.type('Snippet name', 'scratch')
  assert.equal(closingAsks(), false, 'the starter script is nothing to lose')
})

test('a script saved as a snippet is no longer unsaved, also when the page was left during the save', async (t) => {
  signIn()
  let finish = () => {}
  t.mock.method(snippetsApi, 'validate', async () => ({ valid: true }))
  t.mock.method(snippetsApi, 'create', (input: { name: string }) => new Promise((resolve) => { finish = () => resolve({ name: input.name }) }))
  const page = await open(t, <CodeModePage />)
  await page.type(SCRIPT, 'async () => 1')
  await page.press('Save as snippet')
  await settle()
  await act(async () => finish())
  assert.equal(page.box(SCRIPT).value, 'async () => 1')
  assert.equal(closingAsks(), false)

  await page.type(SCRIPT, 'async () => 2')
  assert.equal(closingAsks(), true)
  await page.press('Save as snippet')
  await settle()
  await page.leave()
  finish()
  await settle()
  const back = await open(t, <CodeModePage />)
  assert.equal(back.box(SCRIPT).value, STARTER)

  await back.type(SCRIPT, 'async () => 3')
  await back.press('Save as snippet')
  await settle()
  await back.type(SCRIPT, 'async () => 4')
  await back.leave()
  finish()
  await settle()
  const later = await open(t, <CodeModePage />)
  assert.equal(later.box(SCRIPT).value, 'async () => 4', 'an edit made during the save is kept')
})

test('Code Mode search choices are still there after another page was opened', async (t) => {
  signIn()
  t.after(() => { served = config })
  const checked = (page: Awaited<ReturnType<typeof open>>) => page.button('Search Skills').getAttribute('aria-checked')
  const page = await open(t, <CodeModeSearchSettings />)
  await page.press('Search Skills')
  assert.equal(closingAsks(), true)
  await page.leave()
  const back = await open(t, <CodeModeSearchSettings />)
  assert.equal(checked(back), 'false')
  assert.match(back.text(), /Unsaved changes/)
  await back.leave()

  served = { ...config, search: { ...config.search, kinds: ['tool'] } }
  const changed = await open(t, <CodeModeSearchSettings />)
  assert.match(changed.text(), /changed somewhere else while you were editing/)
  await changed.leave()

  served = { ...config, search: { ...config.search, kinds: config.search.kinds.filter((kind) => kind !== 'skill') } }
  const saved = await open(t, <CodeModeSearchSettings />)
  assert.equal(checked(saved), 'false')
  assert.match(saved.text(), /Saved settings apply/)
  assert.doesNotMatch(saved.text(), /changed somewhere else while you were editing/)
})

test('settings saved after the page was left are no longer unsaved, whatever the server made of them', async (t) => {
  signIn()
  let finish = () => {}
  t.mock.method(setupApi, 'settingsConfigUpdate', () => new Promise((resolve) => { finish = () => resolve({ state: stateWith(STORED) }) }))
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('web.name', '')
  await page.pressConfirm()
  await page.press('Save changes')
  await page.leave()
  finish()
  await settle()
  // The server answers an emptied setting with its default.
  const back = await open(t, settings(stateWith({ ...STORED, 'web.name': 'Default name' })))
  assert.equal(back.box('web.name').value, 'Default name')
  assert.deepEqual(back.alerts(), [])
  assert.equal(back.button('Reset').disabled, true)
  await back.leave()

  // An edit made on a page opened again during the save is not the one that was saved.
  const second = await open(t, settings(stateWith(STORED)))
  await second.type('web.name', 'First')
  await second.pressConfirm()
  await second.press('Save changes')
  await second.leave()
  const third = await open(t, settings(stateWith(STORED)))
  await third.type('web.name', 'Second')
  await third.leave()
  finish()
  await settle()
  const last = await open(t, settings(stateWith({ ...STORED, 'web.name': 'First' })))
  assert.equal(last.box('web.name').value, 'Second')
})

test('a settings save that failed after the page was left keeps the edit', async (t) => {
  signIn()
  let fail = () => {}
  t.mock.method(setupApi, 'settingsConfigUpdate', () => new Promise((_, reject) => { fail = () => reject(new Error('refused')) }))
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('web.name', 'Home')
  await page.pressConfirm()
  await page.press('Save changes')
  await page.leave()
  fail()
  await settle()
  const back = await open(t, settings(stateWith(STORED)))
  assert.equal(back.box('web.name').value, 'Home')
})

test('a setting that changed meanwhile is named on every return until the edit is saved or reset', async (t) => {
  signIn()
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('web.name', 'Home')
  await page.leave()
  const changed = stateWith({ ...STORED, 'web.name': 'Office' })
  const warning = ['Changed to Office since you edited it. Saving replaces that value.']
  for (let visit = 0; visit < 3; visit += 1) {
    const back = await open(t, settings(changed))
    assert.equal(back.box('web.name').value, 'Home')
    assert.deepEqual(back.alerts(), warning)
    if (visit === 2) {
      await back.press('Reset')
      await back.type('web.name', 'Again')
    }
    await back.leave()
  }
  const after = await open(t, settings(changed))
  assert.deepEqual([after.box('web.name').value, after.alerts()], ['Again', []], 'typed over the new value')
})

test('an emptied setting that has no value is not an unsaved edit on return', async (t) => {
  signIn()
  const none = stateWith({ 'mcp.allowed_hosts': null, 'web.name': null } as unknown as Record<string, unknown>)
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('web.name', '')
  await page.type('mcp.allowed_hosts', '')
  await page.leave()
  const back = await open(t, settings(none))
  assert.deepEqual(back.alerts(), [])
  assert.equal(back.button('Reset').disabled, true)
})

test('after a script was saved, going back to the starter script leaves nothing to lose', async (t) => {
  signIn()
  t.mock.method(snippetsApi, 'validate', async () => ({ valid: true }))
  t.mock.method(snippetsApi, 'create', async (input: { name: string }) => ({ name: input.name }))
  const page = await open(t, <CodeModePage />)
  await page.type(SCRIPT, 'async () => 1')
  await page.press('Save as snippet')
  await settle()
  await page.type(SCRIPT, STARTER)
  assert.equal(closingAsks(), false)
  await page.type(SCRIPT, 'async () => 1')
  assert.equal(closingAsks(), false, 'nor does the saved one')
})

test('kept search choices can be reset when the settings cannot be loaded', async (t) => {
  signIn()
  const page = await open(t, <CodeModeSearchSettings />)
  await page.press('Search Skills')
  await page.leave()
  t.after(() => { unavailable = false })
  unavailable = true
  const back = await open(t, <CodeModeSearchSettings />)
  assert.match(back.text(), /unavailable/)
  assert.equal(back.button('Search Skills').getAttribute('aria-checked'), 'false')
  await back.press('Reset')
  assert.equal(back.button('Search Skills').getAttribute('aria-checked'), 'true')
  assert.equal(closingAsks(), false)
})

test('the notice that search settings changed goes when the server holds the edited-over choice again', async (t) => {
  signIn()
  t.after(() => { served = config })
  const page = await open(t, <CodeModeSearchSettings />)
  await page.press('Search Skills')
  served = { ...config, search: { ...config.search, kinds: ['tool'] } }
  await page.reload()
  assert.match(page.text(), /changed somewhere else while you were editing/)
  served = config
  await page.reload()
  assert.doesNotMatch(page.text(), /changed somewhere else while you were editing/)
  assert.match(page.text(), /Unsaved changes/)
})

test('an edit made after a kept one was saved is typed over the saved value', async (t) => {
  signIn()
  const saved = stateWith({ ...STORED, 'web.name': 'Home' })
  t.mock.method(setupApi, 'settingsConfigUpdate', async () => ({ state: saved }))
  function SettingsPage() {
    const [state, setState] = React.useState(stateWith({ ...STORED, 'web.name': 'Office' }))
    return <SettingsScalarSection title="Surfaces" description="" section="surfaces" state={state} fields={[HOSTS, NAME]} onSaved={setState} />
  }
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('web.name', 'Home')
  await page.leave()
  const back = await open(t, <SettingsPage />)
  assert.equal(back.alerts().length, 1)
  await back.pressConfirm()
  await back.press('Save changes')
  await settle()
  assert.deepEqual([back.box('web.name').value, back.alerts(), back.button('Reset').disabled], ['Home', [], true])
  await back.type('web.name', 'Garden')
  await back.leave()
  const later = await open(t, settings(saved))
  assert.deepEqual([later.box('web.name').value, later.alerts()], ['Garden', []])
})

test('of the edits kept when a page is left during a save, only the ones typed after it began stay', async (t) => {
  signIn()
  let finish = () => {}
  t.mock.method(setupApi, 'settingsConfigUpdate', () => new Promise((resolve) => { finish = () => resolve({ state: stateWith(STORED) }) }))
  const page = await open(t, settings(stateWith(STORED)))
  await page.type('mcp.allowed_hosts', 'NAS.lan')
  await page.pressConfirm()
  await page.press('Save changes')
  await page.type('web.name', 'Home')
  await page.leave()
  finish()
  await settle()
  // The server stores the host in its own spelling.
  const back = await open(t, settings(stateWith({ ...STORED, 'mcp.allowed_hosts': ['nas.lan'] })))
  assert.deepEqual([back.box('mcp.allowed_hosts').value, back.box('web.name').value], ['nas.lan', 'Home'])
  assert.deepEqual(back.alerts(), [])
})
