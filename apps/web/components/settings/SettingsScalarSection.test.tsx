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

test('SettingsScalarSection blocks mixed env and config saves', async () => {
  installDom()
  const configField: SettingsFieldSpec = {
    ...fields[0],
    key: 'output.format',
    label: 'Output format',
    backend: 'config_toml',
    env_override: null,
  }
  const mixedState: SettingsState = {
    ...state,
    values: { LABBY_LOG: 'labby=info', 'output.format': 'table' },
    sources: {
      LABBY_LOG: { source: 'env', overridden_by_env: null },
      'output.format': { source: 'config_toml', overridden_by_env: null },
    },
  }
  const originalEnvUpdate = setupApi.settingsEnvUpdate
  const originalConfigUpdate = setupApi.settingsConfigUpdate
  let calls = 0
  setupApi.settingsEnvUpdate = async () => {
    calls += 1
    return mixedState
  }
  setupApi.settingsConfigUpdate = async () => {
    calls += 1
    return { state: mixedState, backup_path: null }
  }

  try {
    const view = await renderClient(
      <SettingsScalarSection title="Core" description="" section="core" state={mixedState} fields={[fields[0], configField]} onSaved={() => undefined} />,
    )
    const inputs = [...view.container.querySelectorAll('input')]
    assert.equal(inputs.length, 2)
    await setInputValue(inputs[0], 'labby=debug')
    await setInputValue(inputs[1], 'json')
    await click(view.container.querySelector('[data-slot="checkbox"]'))
    await click([...view.container.querySelectorAll('button')].find((button) => button.textContent?.includes('Save changes')) ?? null)

    await waitFor(() => assert.match(view.container.textContent ?? '', /Save \.env and config\.toml settings separately/))
    assert.equal(calls, 0)
    await view.unmount()
  } finally {
    setupApi.settingsEnvUpdate = originalEnvUpdate
    setupApi.settingsConfigUpdate = originalConfigUpdate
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

test('SettingsScalarSection announces the reason a field was refused', async () => {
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
  } finally {
    await view.unmount()
  }
})
