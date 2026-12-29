import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { act } from 'react'
import { Window } from 'happy-dom'
import { renderToStaticMarkup } from 'react-dom/server'

import { SettingsScalarSection } from './SettingsScalarSection'
import { setupApi, type SettingsFieldSpec, type SettingsState, type SettingsUpdateEntry } from '@/lib/api/setup-client'

const fields: SettingsFieldSpec[] = [
  { key: 'LABBY_LOG', label: 'Log filter', description: '', section: 'core', backend: 'env', control: 'text', risk: 'restart', write_policy: 'editable', apply_mode: 'restart', secret: false, required: false, env_override: null, min: null, max: null, options: [], example: null },
]

function installDom() {
  const window = new Window()
  Object.defineProperty(globalThis, 'window', { configurable: true, value: window })
  Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
  Object.defineProperty(globalThis, 'document', { configurable: true, value: window.document })
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: window.navigator })
  Object.defineProperty(globalThis, 'HTMLElement', { configurable: true, value: window.HTMLElement })
  Object.defineProperty(globalThis, 'HTMLButtonElement', { configurable: true, value: window.HTMLButtonElement })
  Object.defineProperty(globalThis, 'HTMLInputElement', { configurable: true, value: window.HTMLInputElement })
  Object.defineProperty(globalThis, 'Node', { configurable: true, value: window.Node })
  Object.defineProperty(globalThis, 'Event', { configurable: true, value: window.Event })
  Object.defineProperty(globalThis, 'MouseEvent', { configurable: true, value: window.MouseEvent })
  Object.defineProperty(globalThis, 'PointerEvent', { configurable: true, value: window.PointerEvent })
  Object.defineProperty(globalThis, 'KeyboardEvent', { configurable: true, value: window.KeyboardEvent })
  Object.defineProperty(globalThis, 'CustomEvent', { configurable: true, value: window.CustomEvent })
  Object.defineProperty(globalThis, 'DOMException', { configurable: true, value: window.DOMException })
  Object.defineProperty(globalThis, 'MutationObserver', {
    configurable: true,
    value: window.MutationObserver,
  })
  Object.defineProperty(globalThis, 'requestAnimationFrame', {
    configurable: true,
    value: (callback: FrameRequestCallback) => window.setTimeout(() => callback(Date.now()), 0),
  })
  Object.defineProperty(globalThis, 'cancelAnimationFrame', {
    configurable: true,
    value: (handle: number) => window.clearTimeout(handle as unknown as Parameters<typeof window.clearTimeout>[0]),
  })
  Object.defineProperty(globalThis, 'getComputedStyle', {
    configurable: true,
    value: window.getComputedStyle.bind(window),
  })
  Object.defineProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT', { configurable: true, value: true })
}

async function renderClient(element: React.ReactElement) {
  const { createRoot } = await import('react-dom/client')
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)

  await act(async () => {
    root.render(element)
  })

  return {
    container,
    rerender: async (next: React.ReactElement) => {
      await act(async () => root.render(next))
    },
    unmount: async () => {
      await act(async () => root.unmount())
      container.remove()
    },
  }
}

async function waitFor(assertion: () => void) {
  const deadline = Date.now() + 2_000
  let lastError: unknown
  while (Date.now() < deadline) {
    try {
      assertion()
      return
    } catch (error) {
      lastError = error
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 20))
      })
    }
  }
  throw lastError
}

async function click(element: Element | null) {
  assert.ok(element)
  await act(async () => {
    element.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    await Promise.resolve()
  })
}

async function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set
  assert.ok(setter)
  await act(async () => {
    setter.call(input, value)
    input.dispatchEvent(new Event('input', { bubbles: true }))
    await Promise.resolve()
  })
}

const state: SettingsState = {
  schema_version: 1,
  config_path: '/tmp/config.toml',
  env_path: '/tmp/.env',
  section: 'core',
  values: { LABBY_LOG: 'labby=info' },
  sources: { LABBY_LOG: { source: 'env', overridden_by_env: null } },
}

test('SettingsScalarSection renders reset and save controls', () => {
  const html = renderToStaticMarkup(
    <SettingsScalarSection title="Core" description="" section="core" state={state} fields={fields} onSaved={() => undefined} />,
  )
  assert.match(html, /Core/)
  assert.match(html, /Reset/)
  assert.match(html, /Save changes/)
})

test('SettingsScalarSection preserves an unsaved draft when field objects are recreated', async () => {
  installDom()
  const view = await renderClient(
    <SettingsScalarSection title="Core" description="" section="core" state={state} fields={[...fields]} onSaved={() => undefined} />,
  )
  try {
    const input = view.container.querySelector('input')
    assert.ok(input)
    await setInputValue(input, 'labby=debug')
    assert.equal(input.value, 'labby=debug')

    await view.rerender(
      <SettingsScalarSection title="Core" description="" section="core" state={state} fields={[...fields]} onSaved={() => undefined} />,
    )
    assert.equal(input.value, 'labby=debug')
  } finally {
    await view.unmount()
  }
})

test('SettingsScalarSection sends previous values on confirmed env save', async () => {
  installDom()
  const originalEnvUpdate = setupApi.settingsEnvUpdate
  const originalConfigUpdate = setupApi.settingsConfigUpdate
  let receivedEntries: SettingsUpdateEntry[] = []
  let receivedConfirm = false
  setupApi.settingsEnvUpdate = async (_section, entries, confirm) => {
    receivedEntries = entries
    receivedConfirm = confirm
    return { ...state, values: { LABBY_LOG: 'labby=debug' } }
  }
  setupApi.settingsConfigUpdate = async () => {
    throw new Error('config update should not be called')
  }

  try {
    const view = await renderClient(
      <SettingsScalarSection title="Core" description="" section="core" state={state} fields={fields} onSaved={() => undefined} />,
    )
    const input = view.container.querySelector('input')
    assert.ok(input)
    await setInputValue(input, 'labby=debug')
    await click(view.container.querySelector('[data-slot="checkbox"]'))
    await click([...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Save changes')) ?? null)

    await waitFor(() => assert.deepEqual(receivedEntries, [
      { key: 'LABBY_LOG', value: 'labby=debug', previous: 'labby=info' },
    ]))
    assert.equal(receivedConfirm, true)
    await view.unmount()
  } finally {
    setupApi.settingsEnvUpdate = originalEnvUpdate
    setupApi.settingsConfigUpdate = originalConfigUpdate
  }
})

/** A form with one .env text field, one config.toml text field and one config.toml switch that was never set. */
async function twoFileForm() {
  installDom()
  const specs: SettingsFieldSpec[] = [
    fields[0],
    { ...fields[0], key: 'output.format', label: 'CLI output format', backend: 'config_toml' },
    { ...fields[0], key: 'output.color', label: 'Colour', backend: 'config_toml', control: 'bool' },
  ]
  const loaded: SettingsState = {
    ...state,
    values: { LABBY_LOG: 'labby=info', 'output.format': null, 'output.color': null },
    sources: Object.fromEntries(specs.map((field) => [field.key, { source: 'default', overridden_by_env: null }])),
  }
  const original = { env: setupApi.settingsEnvUpdate, config: setupApi.settingsConfigUpdate }
  const calls: Array<{ file: string; entries: SettingsUpdateEntry[] }> = []
  setupApi.settingsEnvUpdate = async (_section, entries) => {
    calls.push({ file: '.env', entries })
    return { ...loaded, values: { ...loaded.values } }
  }
  setupApi.settingsConfigUpdate = async (_section, entries) => {
    calls.push({ file: 'config.toml', entries })
    return { state: { ...loaded, values: { ...loaded.values } }, backup_path: null }
  }
  const view = await renderClient(
    <SettingsScalarSection title="Core" description="" section="core" state={loaded} fields={specs} onSaved={() => undefined} />,
  )
  const [log, output] = [...view.container.querySelectorAll('input')].filter((input) => input.type === 'text')
  const press = (name: string) => click([...view.container.querySelectorAll('button')].find((button) => button.textContent?.trim() === name) ?? null)
  return {
    log, output, calls, press,
    toggle: () => click(view.container.querySelector('[role="switch"]')),
    save: async () => {
      await click(view.container.querySelector('[data-slot="checkbox"]'))
      await press('Save changes')
    },
    alerts: () => [...view.container.querySelectorAll('[role="alert"]')].map((item) => item.textContent),
    close: async () => {
      await view.unmount()
      setupApi.settingsEnvUpdate = original.env
      setupApi.settingsConfigUpdate = original.config
    },
  }
}

test('SettingsScalarSection refuses edits for both files and names the edits in each', async () => {
  const form = await twoFileForm()
  try {
    await setInputValue(form.log, 'labby=debug')
    await setInputValue(form.output, 'json')
    await form.toggle()
    await form.save()
    assert.deepEqual(form.alerts(), [
      'Nothing was saved. .env and config.toml are saved one at a time: put the edits for one file back, then save. .env: Log filter. config.toml: CLI output format, Colour.',
    ])
    assert.deepEqual(form.calls, [])
    assert.deepEqual([form.log.value, form.output.value], ['labby=debug', 'json'])

    await form.press('Reset')
    assert.deepEqual(form.alerts(), [], 'Reset removes the refusal')
    assert.deepEqual([form.log.value, form.output.value], ['labby=info', ''])
  } finally {
    await form.close()
  }
})

test('SettingsScalarSection saves one file once the edits for the other are put back', async () => {
  const env = await twoFileForm()
  try {
    await setInputValue(env.log, 'labby=debug')
    await setInputValue(env.output, 'json')
    await env.toggle()
    await env.save()
    assert.equal(env.alerts().length, 1)
    await setInputValue(env.output, '')
    await env.toggle()
    await env.save()
    assert.deepEqual(env.alerts(), [])
    assert.deepEqual(env.calls, [
      { file: '.env', entries: [{ key: 'LABBY_LOG', value: 'labby=debug', previous: 'labby=info' }] },
    ])
  } finally {
    await env.close()
  }

  const config = await twoFileForm()
  try {
    await setInputValue(config.log, 'labby=debug')
    await setInputValue(config.output, 'json')
    await setInputValue(config.log, 'labby=info')
    await config.save()
    assert.deepEqual(config.alerts(), [])
    assert.deepEqual(config.calls, [
      { file: 'config.toml', entries: [{ key: 'output.format', value: 'json', previous: null }] },
    ])
  } finally {
    await config.close()
  }
})

test('SettingsScalarSection sends unset for cleared optional config field', async () => {
  installDom()
  const configField: SettingsFieldSpec = {
    ...fields[0],
    key: 'web.assets_dir',
    label: 'Web assets directory',
    backend: 'config_toml',
    env_override: null,
  }
  const configState: SettingsState = {
    ...state,
    values: { 'web.assets_dir': '/srv/lab' },
    sources: {
      'web.assets_dir': { source: 'config_toml', overridden_by_env: null },
    },
  }
  const originalEnvUpdate = setupApi.settingsEnvUpdate
  const originalConfigUpdate = setupApi.settingsConfigUpdate
  let receivedEntries: SettingsUpdateEntry[] = []
  setupApi.settingsEnvUpdate = async () => {
    throw new Error('env update should not be called')
  }
  setupApi.settingsConfigUpdate = async (_section, entries) => {
    receivedEntries = entries
    return { state: configState, backup_path: null }
  }

  try {
    const view = await renderClient(
      <SettingsScalarSection title="Core" description="" section="core" state={configState} fields={[configField]} onSaved={() => undefined} />,
    )
    const input = view.container.querySelector('input')
    assert.ok(input)
    await setInputValue(input, '')
    await click(view.container.querySelector('[data-slot="checkbox"]'))
    await click([...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Save changes')) ?? null)

    await waitFor(() => assert.deepEqual(receivedEntries, [
      { key: 'web.assets_dir', value: null, previous: '/srv/lab', unset: true },
    ]))
    await view.unmount()
  } finally {
    setupApi.settingsEnvUpdate = originalEnvUpdate
    setupApi.settingsConfigUpdate = originalConfigUpdate
  }
})

test('SettingsScalarSection blocks invalid numeric input before save', async () => {
  installDom()
  const numberField: SettingsFieldSpec = {
    ...fields[0],
    key: 'mcp.port',
    label: 'MCP HTTP port',
    backend: 'config_toml',
    control: 'number',
    min: 1,
    max: 65_535,
    env_override: null,
  }
  const numberState: SettingsState = {
    ...state,
    values: { 'mcp.port': 8765 },
    sources: {
      'mcp.port': { source: 'config_toml', overridden_by_env: null },
    },
  }
  const originalConfigUpdate = setupApi.settingsConfigUpdate
  let calls = 0
  setupApi.settingsConfigUpdate = async () => {
    calls += 1
    return { state: numberState, backup_path: null }
  }

  try {
    const view = await renderClient(
      <SettingsScalarSection title="Surfaces" description="" section="surfaces" state={numberState} fields={[numberField]} onSaved={() => undefined} />,
    )
    const input = view.container.querySelector('input')
    assert.ok(input)
    await setInputValue(input, '90000')
    await click(view.container.querySelector('[data-slot="checkbox"]'))
    await click([...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Save changes')) ?? null)

    await waitFor(() => assert.match(view.container.textContent ?? '', /Must be at most 65535/))
    assert.equal(calls, 0)
    await view.unmount()
  } finally {
    setupApi.settingsConfigUpdate = originalConfigUpdate
  }
})

test('SettingsScalarSection refuses a number the browser cannot read and Reset clears it', async () => {
  installDom()
  const numberField: SettingsFieldSpec = {
    ...fields[0], key: 'local_logs.retention_days', label: 'Log retention', backend: 'config_toml', control: 'number', min: 1, max: 3650,
  }
  for (const stored of [30, null]) {
    const numberState: SettingsState = {
      ...state,
      values: { 'local_logs.retention_days': stored },
      sources: { 'local_logs.retention_days': { source: 'config_toml', overridden_by_env: null } },
    }
    const originalConfigUpdate = setupApi.settingsConfigUpdate
    let calls = 0
    setupApi.settingsConfigUpdate = async () => {
      calls += 1
      return { state: numberState, backup_path: null }
    }
    const view = await renderClient(
      <SettingsScalarSection title="Logs" description="" section="logs" state={numberState} fields={[numberField]} onSaved={() => undefined} />,
    )
    try {
      const input = view.container.querySelector('input')
      assert.ok(input)
      // "7e" on screen: the browser reports an empty value and bad input, and
      // drops the text only when the value is set again.
      let shown = '7e'
      const native = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')
      assert.ok(native?.get && native.set)
      await setInputValue(input, '7')
      const tracked = Object.getOwnPropertyDescriptor(input, 'value')
      assert.ok(tracked)
      Object.defineProperty(input, 'validity', { configurable: true, get: () => ({ badInput: shown !== '' }) })
      native.set.call(input, '')
      Object.defineProperty(input, 'value', { ...tracked, set(next: string) { shown = ''; tracked.set?.call(this, next) } })
      await act(async () => { input.dispatchEvent(new Event('input', { bubbles: true })) })
      assert.equal(shown, '7e', 'the typed text stays')

      await click(view.container.querySelector('[data-slot="checkbox"]'))
      await click([...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Save changes')) ?? null)
      await waitFor(() => assert.match(view.container.textContent ?? '', /Must be an integer\./))
      assert.equal(calls, 0, 'the stored setting is not removed')
      assert.equal(shown, '7e')

      await click([...view.container.querySelectorAll('button')].find((button) => button.textContent === 'Reset') ?? null)
      assert.equal(shown, '')
      assert.equal(input.value, stored === null ? '' : '30')
    } finally {
      await view.unmount()
      setupApi.settingsConfigUpdate = originalConfigUpdate
    }
  }
})

test('SettingsScalarSection announces the reason a field was refused until Reset', async () => {
  installDom()
  const hostField: SettingsFieldSpec = { ...fields[0], key: 'mcp.host', label: 'Host', backend: 'config_toml' }
  const hostState: SettingsState = {
    ...state,
    values: { 'mcp.host': '127.0.0.1' },
    sources: { 'mcp.host': { source: 'config_toml', overridden_by_env: null } },
  }
  const view = await renderClient(
    <SettingsScalarSection title="Surfaces" description="" section="surfaces" state={hostState} fields={[hostField]} onSaved={() => undefined} />,
  )
  try {
    const input = view.container.querySelector('input')
    assert.ok(input)
    await setInputValue(input, 'localhost:80')
    assert.ok(view.container.querySelector('[role="alert"]') === null)
    await click(view.container.querySelector('[data-slot="checkbox"]'))
    await click([...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Save changes')) ?? null)
    const alert = view.container.querySelector('[role="alert"]')
    assert.match(alert?.textContent ?? '', /Enter an IP address or DNS host name/)
    assert.equal(input.getAttribute('aria-invalid'), 'true')
    assert.ok(alert && input.getAttribute('aria-describedby')?.split(' ').includes(alert.id))

    await click([...view.container.querySelectorAll('button')].find((button) => button.textContent === 'Reset') ?? null)
    assert.equal(input.value, '127.0.0.1')
    assert.equal(view.container.querySelectorAll('[role="alert"]').length, 0, 'Reset removes the refusal')
    assert.equal(input.getAttribute('aria-invalid'), 'false')
  } finally {
    await view.unmount()
  }
})

test('SettingsScalarSection keeps text typed while a save is running', async () => {
  installDom()
  const other: SettingsFieldSpec = { ...fields[0], key: 'LABBY_LOG_FORMAT', label: 'Log format' }
  const loaded: SettingsState = { ...state, values: { LABBY_LOG: 'labby=info', LABBY_LOG_FORMAT: 'text' } }
  const originalEnvUpdate = setupApi.settingsEnvUpdate
  const calls: SettingsUpdateEntry[][] = []
  let answer: () => void = () => undefined
  setupApi.settingsEnvUpdate = (_section, entries) => {
    calls.push(entries)
    const saved = Object.fromEntries(entries.map((entry) => [entry.key, entry.value]))
    return new Promise((resolve) => { answer = () => resolve({ ...loaded, values: { ...loaded.values, ...saved } }) })
  }
  function Page() {
    const [settings, setSettings] = React.useState(loaded)
    return <SettingsScalarSection title="Core" description="" section="core" state={settings} fields={[fields[0], other]} onSaved={setSettings} />
  }
  const view = await renderClient(<Page />)
  const [log, format] = [...view.container.querySelectorAll('input')]
  const button = (name: string) => [...view.container.querySelectorAll('button')].find((item) => item.textContent?.trim() === name) as HTMLButtonElement
  const save = async () => {
    await click(view.container.querySelector('[data-slot="checkbox"]'))
    await click(button('Save changes'))
  }
  try {
    await setInputValue(log, 'labby=debug')
    await save()
    await setInputValue(log, 'labby=trace')
    await setInputValue(format, 'json')
    await act(async () => answer())
    assert.deepEqual([log.value, format.value], ['labby=trace', 'json'])
    assert.equal(button('Reset').disabled, false)
    assert.equal(button('Save changes').disabled, true, 'the new text needs its own confirmation')

    await save()
    await act(async () => answer())
    assert.deepEqual(calls[1], [
      { key: 'LABBY_LOG', value: 'labby=trace', previous: 'labby=debug' },
      { key: 'LABBY_LOG_FORMAT', value: 'json', previous: 'text' },
    ])
    assert.equal(button('Reset').disabled, true)
  } finally {
    await view.unmount()
    setupApi.settingsEnvUpdate = originalEnvUpdate
  }
})

test('SettingsScalarSection drops text typed into a field that the running save locks', async () => {
  installDom()
  const fallback: SettingsFieldSpec = { ...fields[0], key: 'log.filter', label: 'Log filter default', backend: 'config_toml', env_override: 'LABBY_LOG' }
  const loaded: SettingsState = { ...state, values: { LABBY_LOG: 'labby=info', 'log.filter': null }, sources: {} }
  const originalEnvUpdate = setupApi.settingsEnvUpdate
  let answer: () => void = () => undefined
  setupApi.settingsEnvUpdate = () => new Promise((resolve) => {
    answer = () => resolve({
      ...loaded,
      values: { LABBY_LOG: 'labby=debug', 'log.filter': 'labby=debug' },
      sources: { 'log.filter': { source: 'env', overridden_by_env: 'LABBY_LOG' } },
    })
  })
  function Page() {
    const [settings, setSettings] = React.useState(loaded)
    return <SettingsScalarSection title="Core" description="" section="core" state={settings} fields={[fields[0], fallback]} onSaved={setSettings} />
  }
  const view = await renderClient(<Page />)
  try {
    const [log, filter] = [...view.container.querySelectorAll('input')]
    await setInputValue(log, 'labby=debug')
    await click(view.container.querySelector('[data-slot="checkbox"]'))
    await click([...view.container.querySelectorAll('button')].find((item) => item.textContent?.trim() === 'Save changes') ?? null)
    await setInputValue(filter, 'labby=trace')
    await act(async () => answer())
    assert.deepEqual([filter.value, filter.disabled], ['labby=debug', true])
    assert.equal(view.container.querySelectorAll('[data-slot="checkbox"]').length, 0, 'nothing is left to save')
  } finally {
    await view.unmount()
    setupApi.settingsEnvUpdate = originalEnvUpdate
  }
})

test('a live check must approve the current edit before saving', async t => {
  installDom()
  const checked: unknown[] = []
  t.mock.method(setupApi, 'check', async (key: string, value: unknown) => {
    checked.push([key, value])
    return value === 'info' ? { ok: true, says: 'Ready to save.' } : { ok: false, says: 'Choose a log level.' }
  })
  const view = await renderClient(
    <SettingsScalarSection title="Core" description="" section="core" state={state}
      fields={[{ ...fields[0], checks: true }]} onSaved={() => undefined} />,
  )
  t.after(view.unmount)
  const save = [...view.container.querySelectorAll('button')].find(button => button.textContent === 'Save changes')!
  const input = view.container.querySelector('input')!
  await setInputValue(input, 'loud')
  await click(view.container.querySelector('[role="checkbox"]'))
  assert.equal(save.disabled, true)
  await waitFor(() => assert.match(view.container.textContent ?? '', /Choose a log level/))
  assert.equal(save.disabled, true)
  await setInputValue(input, 'info')
  await click(view.container.querySelector('[role="checkbox"]'))
  assert.equal(save.disabled, true)
  await waitFor(() => assert.match(view.container.textContent ?? '', /Ready to save/))
  assert.equal(save.disabled, false)
  assert.deepEqual(checked, [['LABBY_LOG', 'loud'], ['LABBY_LOG', 'info']])
})
