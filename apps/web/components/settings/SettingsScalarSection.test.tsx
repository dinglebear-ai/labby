import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { act } from 'react'
import { Window } from 'happy-dom'
import { renderToStaticMarkup } from 'react-dom/server'

import { SettingsScalarSection } from './SettingsScalarSection'
import { setupApi, SetupApiError, type SettingsFieldSpec, type SettingsState, type SettingsUpdateEntry } from '@/lib/api/setup-client'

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

const outputFormat: SettingsFieldSpec = { ...fields[0], key: 'output.format', label: 'CLI output format', backend: 'config_toml' }
const mixedState: SettingsState = {
  ...state,
  values: { LABBY_LOG: 'labby=info', 'output.format': 'table' },
  sources: {
    LABBY_LOG: { source: 'env', overridden_by_env: null },
    'output.format': { source: 'default', overridden_by_env: null },
  },
}

/** Edit one .env and one config.toml field, tick the confirmation and hand both saves to `updates`. */
async function mixedForm(updates: {
  config: (entries: SettingsUpdateEntry[]) => Promise<SettingsState>
  env: (entries: SettingsUpdateEntry[]) => Promise<SettingsState>
}) {
  installDom()
  const original = { env: setupApi.settingsEnvUpdate, config: setupApi.settingsConfigUpdate }
  const calls: Array<{ file: string; entries: SettingsUpdateEntry[] }> = []
  setupApi.settingsEnvUpdate = async (_section, entries) => {
    calls.push({ file: '.env', entries })
    return updates.env(entries)
  }
  setupApi.settingsConfigUpdate = async (_section, entries) => {
    calls.push({ file: 'config.toml', entries })
    return { state: await updates.config(entries), backup_path: null }
  }
  let reload: (next: SettingsState) => void = () => undefined
  function Page() {
    const [settings, setSettings] = React.useState(mixedState)
    reload = setSettings
    return <SettingsScalarSection title="Core" description="" section="core" state={settings} fields={[fields[0], outputFormat]} onSaved={setSettings} />
  }
  const view = await renderClient(<Page />)
  const [log, output] = [...view.container.querySelectorAll('input')]
  await setInputValue(log, 'labby=debug')
  await setInputValue(output, 'json')
  await click(view.container.querySelector('[data-slot="checkbox"]'))
  const button = (name: string) => [...view.container.querySelectorAll('button')].find((item) => item.textContent?.trim() === name) ?? null
  return {
    view, log, output, calls, button,
    press: (name: string) => click(button(name)),
    reload: (next: SettingsState) => act(async () => reload(next)),
    alerts: () => [...view.container.querySelectorAll('[role="alert"]')].map((item) => item.textContent),
    close: async () => {
      await view.unmount()
      setupApi.settingsEnvUpdate = original.env
      setupApi.settingsConfigUpdate = original.config
    },
  }
}

const withValues = (values: Record<string, unknown>): SettingsState => ({
  ...mixedState,
  values: { ...mixedState.values, ...values },
  sources: { ...mixedState.sources, 'output.format': { source: 'config_toml', overridden_by_env: null } },
})

test('SettingsScalarSection saves config.toml and .env changes with one press, config.toml first', async () => {
  const form = await mixedForm({
    config: async () => withValues({ 'output.format': 'json' }),
    env: async () => withValues({ 'output.format': 'json', LABBY_LOG: 'labby=debug' }),
  })
  try {
    await form.press('Save changes')
    // A variable written to .env locks the config.toml setting it overrides, so
    // the reverse order would have the server refuse the second save.
    await waitFor(() => assert.deepEqual(form.calls, [
      { file: 'config.toml', entries: [{ key: 'output.format', value: 'json', previous: 'table' }] },
      { file: '.env', entries: [{ key: 'LABBY_LOG', value: 'labby=debug', previous: 'labby=info' }] },
    ]))
    await waitFor(() => assert.ok((form.button('Reset') as HTMLButtonElement).disabled))
    assert.deepEqual(form.alerts(), [])
    assert.deepEqual([form.log.value, form.output.value], ['labby=debug', 'json'])
  } finally {
    await form.close()
  }
})

test('SettingsScalarSection reports what was saved when the .env half is refused, and retries only that half', async () => {
  let refuse = true
  const form = await mixedForm({
    // The file changed on disk since the page loaded: the response carries the newer value.
    config: async () => withValues({ 'output.format': 'json', LABBY_LOG: 'labby=trace' }),
    env: async () => {
      if (refuse) throw new SetupApiError('setting `LABBY_LOG` changed since it was loaded', 422, 'invalid_param', 'LABBY_LOG')
      return withValues({ 'output.format': 'json', LABBY_LOG: 'labby=debug' })
    },
  })
  try {
    await form.press('Save changes')
    await waitFor(() => assert.deepEqual(form.alerts(), [
      'setting `LABBY_LOG` changed since it was loaded',
      'Saved to config.toml: CLI output format. Not saved to .env: Log filter.',
    ]))
    assert.deepEqual([form.log.value, form.output.value], ['labby=debug', 'json'])
    assert.equal(form.log.getAttribute('aria-invalid'), 'true')

    refuse = false
    form.calls.length = 0
    await form.press('Save changes')
    // The value the page loaded is still what the server compares against.
    await waitFor(() => assert.deepEqual(form.calls, [
      { file: '.env', entries: [{ key: 'LABBY_LOG', value: 'labby=debug', previous: 'labby=info' }] },
    ]))
    await waitFor(() => assert.deepEqual(form.alerts(), []))
    assert.ok((form.button('Reset') as HTMLButtonElement).disabled)
  } finally {
    await form.close()
  }
})

test('SettingsScalarSection keeps saved values on Reset after a partial save, and a reload clears the rest', async () => {
  const form = await mixedForm({
    config: async () => withValues({ 'output.format': 'json' }),
    env: async () => { throw new SetupApiError('disk full', 500, 'config_write_error') },
  })
  try {
    await form.press('Save changes')
    await waitFor(() => assert.equal(form.alerts().length, 1))
    await form.press('Reset')
    assert.deepEqual([form.log.value, form.output.value, form.alerts().length], ['labby=info', 'json', 0])

    await setInputValue(form.log, 'labby=debug')
    await form.reload(withValues({ LABBY_LOG: 'labby=warn' }))
    assert.equal(form.log.value, 'labby=warn')
    assert.ok((form.button('Reset') as HTMLButtonElement).disabled)
  } finally {
    await form.close()
  }
})

test('SettingsScalarSection keeps an edit made while a partial save is running', async () => {
  let refuse: (error: Error) => void = () => undefined
  const form = await mixedForm({
    config: async () => withValues({ 'output.format': 'json' }),
    env: () => new Promise((_resolve, reject) => { refuse = reject }),
  })
  try {
    await form.press('Save changes')
    await waitFor(() => assert.equal(form.calls.length, 2))
    await form.press('Save changes')
    await setInputValue(form.log, 'labby=trace')
    await act(async () => refuse(new SetupApiError('invalid', 422, 'invalid_param')))
    await waitFor(() => assert.deepEqual(form.alerts(), ['Saved to config.toml: CLI output format. Not saved to .env: Log filter. invalid']))
    assert.deepEqual([form.log.value, form.output.value], ['labby=trace', 'json'])
    assert.equal(form.calls.length, 2, 'a second press during a save sends nothing')
    assert.ok((form.button('Save changes') as HTMLButtonElement).disabled, 'the new text needs its own confirmation')
  } finally {
    await form.close()
  }
})

test('SettingsScalarSection does not write .env after config.toml is refused', async () => {
  const form = await mixedForm({
    config: async () => { throw new SetupApiError('must be one of human, json', 422, 'invalid_param', 'output.format') },
    env: async () => { throw new Error('env update should not be called') },
  })
  try {
    await form.press('Save changes')
    await waitFor(() => assert.deepEqual(form.alerts(), [
      'must be one of human, json',
      'Not saved to config.toml: CLI output format. Not saved to .env: Log filter.',
    ]))
    assert.deepEqual(form.calls.map((call) => call.file), ['config.toml'])
    assert.deepEqual([form.log.value, form.output.value], ['labby=debug', 'json'])
    await form.press('Reset')
    assert.deepEqual([form.log.value, form.output.value, form.alerts().length], ['labby=info', 'table', 0])
  } finally {
    await form.close()
  }
})

test('SettingsScalarSection does not claim an unanswered save failed', async () => {
  const lost = new SetupApiError('connection reset', 502, 'backend_unreachable')
  const envLost = await mixedForm({ config: async () => withValues({ 'output.format': 'json' }), env: async () => { throw lost } })
  try {
    await envLost.press('Save changes')
    await waitFor(() => assert.deepEqual(envLost.alerts(), [
      'Saved to config.toml: CLI output format. Not confirmed for .env: Log filter. Reload the page to see whether it was saved. connection reset',
    ]))
  } finally {
    await envLost.close()
  }
  const configLost = await mixedForm({ config: async () => { throw lost }, env: async () => mixedState })
  try {
    await configLost.press('Save changes')
    await waitFor(() => assert.deepEqual(configLost.alerts(), [
      'Not confirmed for config.toml: CLI output format. Reload the page to see whether it was saved. Not saved to .env: Log filter. connection reset',
    ]))
    assert.deepEqual(configLost.calls.map((call) => call.file), ['config.toml'])
  } finally {
    await configLost.close()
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
    assert.equal(view.container.querySelector('[role="alert"]'), null)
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
