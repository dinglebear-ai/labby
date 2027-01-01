import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { act } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { installTestDom } from '@/lib/testing/dom-install'
import { AdvancedReadOnlyBlock } from './AdvancedReadOnlyBlock'
import { SettingsScalarField } from './SettingsScalarField'
import { SettingsScalarSection } from './SettingsScalarSection'
import type { SettingsFieldSpec, SettingsSchemaResponse, SettingsState } from '@/lib/api/setup-client'

const field: SettingsFieldSpec = {
  key: 'upstream_request_timeout_ms', label: 'How long to wait', description: 'Labby waits this long.', section: 'advanced',
  backend: 'config_toml', control: 'number', risk: 'low', write_policy: 'editable', apply_mode: 'immediate', secret: false,
  required: false, env_override: null, min: 1, max: 300000, options: [], example: '30000',
  group: 'Servers', default: 30000, unit: 'ms', step: 5000, presets: [{ value: 30000, label: '30 seconds' }, { value: 60000, label: '1 minute' }],
  for_example: 'A slow report needs more.', effect: 'Agents wait longer.', related: 'gateway.auto_reconnect',
}
const logs: SettingsFieldSpec = { ...field, key: 'log.filter', label: 'How much the logs hold', control: 'text', description: 'It writes a log.', group: 'Logs', default: null, presets: [], unit: null, related: null, for_example: null, effect: null, options: [{ value: 'info', label: 'Normal' }] }
const other: SettingsFieldSpec = { ...field, key: 'gateway.auto_reconnect', label: 'Bring lost servers back', section: 'features', related: null }
const state: SettingsState = { schema_version: 1, config_path: '/c', env_path: '/e', section: 'advanced', values: { [field.key]: 60000, 'log.filter': 'info' }, sources: {} }
const schema: SettingsSchemaResponse = {
  schema_version: 1, sections: [], fields: [field, logs, other],
  groups: [{ name: 'Logs', description: 'A diary.' }, { name: 'Servers', description: 'They give tools.' }],
}

test('a settings page shows the groups in order, with the explanation and the related setting', () => {
  const html = renderToStaticMarkup(
    <SettingsScalarSection title="Advanced" description="" section="advanced" state={state} fields={[field, logs]} schema={schema} onSaved={() => undefined} />,
  )
  const places = ['A diary.', 'How much the logs hold', 'They give tools.', 'Labby waits this long.', 'A slow report needs more.', 'Agents wait longer.']
    .map((text) => html.indexOf(text))
  assert.ok(places.every((place) => place >= 0), String(places))
  assert.deepEqual(places, [...places].sort((a, b) => a - b))
  assert.match(html, /See also: <a[^>]*href="\/settings\/features\/?#settings-gateway-auto_reconnect-row"[^>]*>Bring lost servers back/)
  assert.match(html, /Default: (?:<!-- -->)?30 seconds/)
})

test('a setting of a Labby without groups still shows', () => {
  const old: SettingsFieldSpec = { ...field }
  for (const key of ['group', 'default', 'presets', 'related', 'effect', 'for_example'] as const) delete old[key]
  const html = renderToStaticMarkup(
    <SettingsScalarSection title="Advanced" description="" section="advanced" state={state} fields={[old]} schema={{ schema_version: 1, sections: [], fields: [old] }} onSaved={() => undefined} />,
  )
  assert.match(html, /How long to wait/)
  assert.doesNotMatch(html, /hs-setting-group|See also|Default:|For example/)
})

test('a suggested value is filled in with one press, and is not offered where nothing can change', async () => {
  installTestDom()
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const changes: unknown[] = []
  const view = await renderClient(<SettingsScalarField field={field} value={60000} state={state} onChange={(key, value) => changes.push([key, value])} />)
  const offered = [...view.container.querySelectorAll<HTMLButtonElement>('[role="group"] button')]
  assert.deepEqual(offered.map((it) => [it.textContent, it.getAttribute('aria-pressed')]), [['30 seconds', 'false'], ['1 minute', 'true']])
  await act(async () => offered[0].click())
  assert.deepEqual(changes, [[field.key, 30000]])
  await view.unmount()
  const held = { ...state, sources: { [field.key]: { source: 'env' as const, overridden_by_env: 'X' } } }
  assert.doesNotMatch(renderToStaticMarkup(<SettingsScalarField field={field} value={60000} state={held} onChange={() => undefined} />), /role="group"/)
})

test('read-only settings are grouped too', () => {
  const html = renderToStaticMarkup(<AdvancedReadOnlyBlock state={state} fields={[{ ...other, write_policy: 'read_only', related: field.key }]} schema={schema} />)
  assert.match(html, /Agents wait longer/)
  assert.match(html, /See also: <a[^>]*href="#settings-upstream_request_timeout_ms-row"[^>]*>How long to wait/)
  assert.ok(html.indexOf('They give tools.') < html.indexOf('Bring lost servers back'))
})

test('a number says what it counts, and a screen reader hears only the description with it', () => {
  const html = renderToStaticMarkup(<SettingsScalarField field={field} value={60000} state={state} onChange={() => undefined} />)
  assert.match(html, /Valid range: .*1.* to .*300000.* milliseconds/)
  const described = html.match(/<span id="settings-upstream_request_timeout_ms-description">.*?<\/span><\/span>/)?.[0] ?? ''
  assert.match(described, /Labby waits this long/)
  assert.doesNotMatch(described, /A slow report/)
})

test('a text setting offers its suggestions and takes any other text', async () => {
  installTestDom()
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const changes: unknown[] = []
  const view = await renderClient(<SettingsScalarField field={logs} value="labby=trace" state={state} onChange={(key, value) => changes.push([key, value])} />)
  await act(async () => view.container.querySelector<HTMLButtonElement>('[role="group"] button')?.click())
  assert.deepEqual(changes, [['log.filter', 'info']])
  assert.equal(view.container.querySelector('input')?.value, 'labby=trace')
  await view.unmount()
})

test('a link to a setting on another page reaches its row, and an unknown related setting has no link', async () => {
  installTestDom()
  const { renderClient } = await import('@/lib/testing/dom-test-utils')
  const seen: string[] = []
  window.HTMLElement.prototype.scrollIntoView = function scrolled(this: HTMLElement) { seen.push(this.id) }
  window.location.hash = '#settings-log-filter-row'
  const view = await renderClient(
    <SettingsScalarSection title="Advanced" description="" section="advanced" state={state} fields={[{ ...field, related: 'gone' }, logs]} schema={schema} onSaved={() => undefined} />,
  )
  assert.deepEqual(seen, ['settings-log-filter-row'])
  assert.doesNotMatch(view.container.innerHTML, /See also/)
  await view.unmount()
  window.location.hash = ''
})
