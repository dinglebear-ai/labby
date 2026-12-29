import test from 'node:test'
import assert from 'node:assert/strict'
import { renderToStaticMarkup } from 'react-dom/server'

import { SettingsScalarField } from './SettingsScalarField'
import type { SettingsFieldSpec, SettingsState } from '@/lib/api/setup-client'

const field: SettingsFieldSpec = {
  key: 'LABBY_LOG',
  label: 'Log filter',
  description: 'Tracing filter directive.',
  section: 'core',
  backend: 'env',
  control: 'text',
  risk: 'restart',
  write_policy: 'editable',
  apply_mode: 'restart',
  secret: false,
  required: false,
  env_override: null,
  min: null,
  max: null,
  options: [],
  example: 'labby=info',
}

const state: SettingsState = {
  schema_version: 1,
  config_path: '/tmp/config.toml',
  env_path: '/tmp/.env',
  section: 'core',
  values: { LABBY_LOG: 'labby=info' },
  sources: { LABBY_LOG: { source: 'env', overridden_by_env: null } },
}

test('SettingsScalarField renders scalar metadata and value', () => {
  const html = renderToStaticMarkup(
    <SettingsScalarField field={field} value="labby=info" state={state} onChange={() => undefined} />,
  )
  assert.match(html, /Log filter/)
  assert.match(html, /LABBY_LOG/)
  assert.match(html, /labby=info/)
})

test('SettingsScalarField disables env values the process environment overrides', () => {
  const overriddenState: SettingsState = {
    ...state,
    values: { LABBY_LOG: 'labby=debug' },
    sources: { LABBY_LOG: { source: 'env', overridden_by_env: 'LABBY_LOG' } },
  }
  const html = renderToStaticMarkup(
    <SettingsScalarField field={field} value="labby=debug" state={overriddenState} onChange={() => undefined} />,
  )
  assert.match(html, /disabled/)
  assert.match(html, /set in the server&#x27;s process environment/)
  assert.doesNotMatch(html, /config\.toml value/)
})

test('SettingsScalarField disables config values shadowed by env overrides', () => {
  const configField: SettingsFieldSpec = {
    ...field,
    key: 'mcp.port',
    backend: 'config_toml',
    control: 'number',
    env_override: 'LABBY_MCP_HTTP_PORT',
    min: 1,
    max: 65535,
  }
  const configState: SettingsState = {
    ...state,
    values: { 'mcp.port': 9000 },
    sources: { 'mcp.port': { source: 'env', overridden_by_env: 'LABBY_MCP_HTTP_PORT' } },
  }
  const html = renderToStaticMarkup(
    <SettingsScalarField field={configField} value={9000} state={configState} onChange={() => undefined} />,
  )
  assert.match(html, /disabled/)
  assert.match(html, /Edit the env var or remove the override first/)
})

test('SettingsScalarField labels a control only where there is one', () => {
  const render = (control: SettingsFieldSpec['control'], value: unknown) => renderToStaticMarkup(
    <SettingsScalarField field={{ ...field, control }} value={value} state={state} onChange={() => undefined} />,
  )
  assert.match(render('text', 'info'), /<label for="settings-LABBY_LOG"/)
  assert.match(render('string_list', ['a', 'b']), /<label for="settings-LABBY_LOG"/)
  for (const value of ['info', null, { nested: true }]) {
    const html = render('read_only', value)
    assert.match(html, /Log filter/)
    assert.doesNotMatch(html, /<label/)
  }
})

test('SettingsScalarField names the file an editable field is saved to', () => {
  const pill = (spec: Partial<SettingsFieldSpec>) => renderToStaticMarkup(
    <SettingsScalarField field={{ ...field, ...spec }} value="labby=info" state={state} onChange={() => undefined} />,
  ).match(/Saves to [^<]*(?:<!-- -->)?[^<]*/)?.[0].replace('<!-- -->', '')
  assert.equal(pill({ backend: 'env' }), 'Saves to .env')
  assert.equal(pill({ backend: 'config_toml' }), 'Saves to config.toml')
  assert.equal(pill({ backend: 'config_toml', write_policy: 'read_only', control: 'read_only' }), undefined)
})

test('numeric presets keep the configured step and unit', () => {
  const html = renderToStaticMarkup(
    <SettingsScalarField field={{ ...field, key: 'upstream_request_timeout_ms', control: 'number',
      step: 5000, unit: 'ms', presets: [{ value: 300000, label: '5 minutes' }] }}
      value={300000} state={state} onChange={() => undefined} />,
  )
  assert.match(html, /step="5000"/)
  assert.match(html, /5 minutes/)
  assert.match(html, /aria-pressed="true"/)
})

test('a list offers each missing default separately without inserting a JSON array as one entry', () => {
  const scopes = ['openid', 'email', 'profile']
  const html = renderToStaticMarkup(
    <SettingsScalarField field={{ ...field, key: 'auth.google_scopes', control: 'string_list', default: scopes, example: JSON.stringify(scopes) }}
      value={['openid']} state={state} onChange={() => undefined} />,
  )
  assert.match(html, /Add email/)
  assert.match(html, /Add profile/)
  assert.doesNotMatch(html, /Add openid|Use example/)
})
