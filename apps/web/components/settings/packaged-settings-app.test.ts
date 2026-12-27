import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

import { Window } from 'happy-dom'

const packaged = readFileSync(new URL('../../../../crates/labby/src/mcp/assets/settings_app.html', import.meta.url), 'utf8')

const field = (key: string, control: string, extra: Record<string, unknown> = {}) => ({
  key, control, label: `Label ${key}`, description: 'About it.', section: 'features', backend: 'config_toml',
  write_policy: 'editable', apply_mode: 'immediate', required: false, min: null, max: null, options: [], example: null, ...extra,
})
const FIELDS = [
  field('gateway.auto_reconnect', 'bool'),
  field('mcp.allowed_hosts', 'string_list'),
  field('upstream_request_timeout_ms', 'number', { min: 100, max: 60000 }),
  field('web.assets_dir', 'text'),
  field('LABBY_LOG', 'text', { backend: 'env' }),
  field('mcp.host', 'text'),
]
const VALUES = {
  'gateway.auto_reconnect': true,
  'mcp.allowed_hosts': ['one.example.com', 'two.example.com'],
  upstream_request_timeout_ms: 5000,
  'web.assets_dir': '/srv/assets',
  LABBY_LOG: null,
  'mcp.host': '0.0.0.0',
}
const SOURCES = { 'mcp.host': { source: 'env', overridden_by_env: 'LABBY_MCP_HTTP_HOST' } }

type Update = { action: string; entries: Array<Record<string, unknown>> }

/** Opens the packaged page with a host whose answer to an update is `answer`, and gives what it sent. */
async function open(answer: (update: Update, values: Record<string, unknown>) => unknown = (_, values) => ({ ok: true, data: { values, sources: SOURCES } })) {
  const window = new Window()
  const body = packaged.split('<body>')[1]
  window.document.body.innerHTML = body.slice(0, body.indexOf('<script>'))
  const values: Record<string, unknown> = { ...VALUES }
  const updates: Update[] = []
  const host = {
    requestResize() {},
    async callAction(_service: string, action: string, params: { entries: Update['entries'] }) {
      if (action === 'schema') return { ok: true, data: { sections: [{ id: 'features', label: 'Features', description: '' }], fields: FIELDS } }
      if (action === 'state') return { ok: true, data: { values: { ...values }, sources: SOURCES } }
      const update = { action, entries: params.entries }
      updates.push(update)
      for (const entry of params.entries) values[entry.key as string] = entry.value
      const result = answer(update, { ...values })
      return { structuredContent: result }
    },
  }
  Object.assign(window, { LabbyAppHost: host })
  const script = body.slice(body.indexOf('<script>') + '<script>'.length, body.lastIndexOf('</script>'))
  new Function('window', 'document', 'requestAnimationFrame', 'ResizeObserver', script)(
    window, window.document, (callback: () => void) => setTimeout(callback, 0), class { observe() {} })
  const settle = () => new Promise((resolve) => setTimeout(resolve, 10))
  await settle()
  const control = (key: string) => window.document.querySelector(`[data-key="${key}"]`) as unknown as HTMLInputElement
  return {
    updates,
    control,
    status: () => window.document.getElementById('status')?.textContent ?? '',
    type(key: string, value: string | boolean) {
      if (typeof value === 'boolean') control(key).checked = value
      else control(key).value = value
      control(key).dispatchEvent(new window.Event('input', { bubbles: true }) as unknown as Event)
    },
    async save() {
      (window.document.getElementById('save') as unknown as HTMLButtonElement).click()
      await settle()
    },
  }
}

test('the packaged Settings app shows each setting in the control its kind needs', async () => {
  const app = await open()
  assert.equal(app.control('gateway.auto_reconnect').type, 'checkbox')
  assert.equal(app.control('gateway.auto_reconnect').checked, true)
  assert.equal(app.control('mcp.allowed_hosts').tagName, 'TEXTAREA')
  assert.equal(app.control('mcp.allowed_hosts').value, 'one.example.com\ntwo.example.com')
  assert.equal(app.control('upstream_request_timeout_ms').type, 'number')
  assert.equal(app.control('gateway.auto_reconnect').getAttribute('aria-label'), 'Label gateway.auto_reconnect')
  assert.equal(app.control('web.assets_dir').disabled, false)
  assert.equal(app.control('mcp.host').disabled, true, 'a setting that the environment decides cannot be edited')
})

test('the packaged Settings app sends typed values with the value each one replaces', async () => {
  const app = await open()
  app.type('gateway.auto_reconnect', false)
  app.type('mcp.allowed_hosts', 'one.example.com\n\n three.example.com ')
  app.type('upstream_request_timeout_ms', '7000')
  app.type('web.assets_dir', '')
  app.type('LABBY_LOG', 'debug')
  await app.save()
  assert.deepEqual(app.updates, [
    { action: 'config.update', entries: [
      { key: 'gateway.auto_reconnect', value: false, previous: true },
      { key: 'mcp.allowed_hosts', value: ['one.example.com', 'three.example.com'], previous: ['one.example.com', 'two.example.com'] },
      { key: 'upstream_request_timeout_ms', value: 7000, previous: 5000 },
      { key: 'web.assets_dir', value: null, previous: '/srv/assets', unset: true },
    ] },
    { action: 'env.update', entries: [{ key: 'LABBY_LOG', value: 'debug', previous: null }] },
  ])
  assert.equal(app.status(), 'Saved')
  assert.equal(app.control('gateway.auto_reconnect').checked, false)

  // The next edit replaces what was just saved, not what the page opened with.
  app.type('upstream_request_timeout_ms', '8000')
  await app.save()
  assert.deepEqual(app.updates.at(-1)?.entries, [{ key: 'upstream_request_timeout_ms', value: 8000, previous: 7000 }])
})

test('a refused save in the packaged Settings app is reported and keeps the edit', async () => {
  const app = await open((update, values) => update.action === 'env.update'
    ? { ok: false, error: { message: 'setting `LABBY_LOG` changed since it was loaded' } }
    : { ok: true, data: { state: { values, sources: SOURCES } } })
  app.type('web.assets_dir', '/srv/new')
  app.type('LABBY_LOG', 'debug')
  await app.save()
  assert.equal(app.status(), 'config.toml was saved. setting `LABBY_LOG` changed since it was loaded')
  assert.equal(app.control('LABBY_LOG').value, 'debug')
  await app.save()
  assert.deepEqual(app.updates.map((update) => update.action), ['config.update', 'env.update', 'env.update'], 'what was saved is not sent again')
})

test('the packaged Settings app sends no number outside its range', async () => {
  const app = await open()
  app.type('upstream_request_timeout_ms', '5')
  await app.save()
  assert.deepEqual(app.updates, [])
  assert.match(app.status(), /^Label upstream_request_timeout_ms: /)
  assert.equal(app.control('upstream_request_timeout_ms').value, '5')
})

test('a save in the packaged Settings app replaces only values its form showed', async () => {
  const app = await open((_, values) => ({ ok: true, data: { values: { ...values, LABBY_LOG: 'set elsewhere' }, sources: SOURCES } }))
  app.type('web.assets_dir', '/srv/new')
  app.type('LABBY_LOG', 'debug')
  await app.save()
  assert.deepEqual(app.updates.map((update) => update.entries[0].previous), ['/srv/assets', null])
})
