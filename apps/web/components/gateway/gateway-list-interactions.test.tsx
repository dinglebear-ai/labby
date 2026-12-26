import test from 'node:test'
import assert from 'node:assert/strict'
import { installTestDom } from '../../lib/testing/dom-install.ts'

const summary = {
  id: 'restricted', name: 'restricted', source: 'custom_gateway', configured: true, enabled: true,
  connected: true, discovered_tool_count: 1, exposed_tool_count: 0,
  config_summary: { transport: 'http', target: 'https://restricted.example/mcp', command: null, args: [] },
}
const detail = {
  config: { name: 'restricted', url: 'https://restricted.example/mcp', args: [],
    bearer_token_env: 'RESTRICTED_TOKEN', proxy_resources: true, proxy_prompts: true,
    proxy_apps: true, expose_tools: ['public.*'] },
  runtime: { name: 'restricted', connected: true, tool_count: 1, resource_count: 0, prompt_count: 0 },
}

async function mountList(handler: (action: string, params: Record<string, unknown>) => unknown) {
  const window = installTestDom()
  Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
  for (const key of ['NodeFilter', 'HTMLInputElement', 'InputEvent'] as const) {
    Object.defineProperty(globalThis, key, { configurable: true, value: window[key] })
  }
  const React = await import('react')
  const { act } = React
  const { SWRConfig } = await import('swr')
  const { SidebarProvider } = await import('../ui/sidebar')
  const { renderClient } = await import('../../lib/testing/dom-test-utils.tsx')
  const { GatewayListContent } = await import('./gateway-list-content')
  const { __setBrowserSessionStateForTests } = await import('../../lib/auth/session-store')
  __setBrowserSessionStateForTests({ status: 'unauthenticated' })
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (_input, init) => {
    const { action, params } = JSON.parse(String(init?.body ?? '{}'))
    const result = await handler(action, params ?? {})
    return result instanceof Response ? result : new Response(JSON.stringify(result), { status: 200, headers: { 'Content-Type': 'application/json' } })
  }) as typeof fetch
  const view = await renderClient(React.createElement(SWRConfig,
    { value: { provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false } },
    React.createElement(SidebarProvider, null, React.createElement(GatewayListContent)))).catch(error => {
      globalThis.fetch = originalFetch
      if (error instanceof AggregateError) console.error(error.errors)
      throw error
    })
  const wait = async (assertion: () => void) => {
    let last: unknown
    for (let attempt = 0; attempt < 100; attempt++) {
      try { assertion(); return } catch (error) { last = error }
      await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)) })
    }
    throw last
  }
  const click = async (label: string) => {
    const item = [...document.querySelectorAll<HTMLElement>('button,[role="menuitem"]')]
      .find(button => button.getAttribute('aria-label') === label || button.textContent?.trim() === label)
    assert.ok(item, `missing ${label}`)
    await act(async () => {
      if (item.hasAttribute('aria-haspopup')) item.dispatchEvent(new window.PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }) as unknown as Event)
      else item.click()
    })
  }
  return { ...view, window, wait, click, cleanup: async () => { await view.unmount(); globalThis.fetch = originalFetch } }
}

function defaultResponse(action: string) {
  if (action === 'gateway.list') return [summary]
  if (action === 'gateway.server.get') return summary
  if (action === 'gateway.get') return detail
  if (action === 'gateway.refresh_status') return {}
  if (action === 'gateway.code_mode.get') return { enabled: false }
  return []
}

test('list edit hydrates authoritative configuration before a display-only save', async () => {
  const writes: Array<Record<string, unknown>> = []
  let detailReads = 0
  const view = await mountList((action, params) => {
    if (action === 'gateway.get') detailReads++
    if (action === 'gateway.update') { writes.push(params); return detail }
    return defaultResponse(action)
  })
  try {
    await view.wait(() => assert.match(view.container.textContent ?? '', /restricted/))
    await view.click('More actions')
    await view.click('Edit server')
    await view.wait(() => assert.ok(document.querySelector('#display_name')))
    const { act } = await import('react')
    const labelInput = document.querySelector('#display_name')!
    await act(async () => {
      Object.getOwnPropertyDescriptor(view.window.HTMLInputElement.prototype, 'value')?.set?.call(labelInput, 'Friendly restricted')
      labelInput.dispatchEvent(new view.window.InputEvent('input', { bubbles: true, data: 'Friendly restricted' }) as unknown as Event)
    })
    await view.click('Save changes')
    await view.wait(() => assert.equal(writes.length, 1))
    assert.ok(detailReads > 0, 'the summary must be hydrated before editing')
    const patch = writes[0].patch as Record<string, unknown>
    assert.equal(patch.display_name, 'Friendly restricted')
    assert.equal(patch.bearer_token_env, 'RESTRICTED_TOKEN')
    assert.equal(patch.proxy_resources, true)
    assert.equal(patch.proxy_prompts, true)
    assert.equal(patch.proxy_apps, true)
    assert.equal('expose_tools' in patch, false, 'an untouched tool policy must be preserved')
  } finally { await view.cleanup() }
})

test('list import renders errors and skips from a successful API envelope', async () => {
  const view = await mountList((action) => {
    if (action === 'gateway.discover') return [{ name: 'broken', source_client: 'test', source_path: '/fixture.json', transport: 'stdio', command_preview: 'fixture', env_key_count: 0, already_configured: false }]
    if (action === 'gateway.import') return { imported: [], skipped: [{ name: 'removed', reason: 'tombstoned' }], errors: [{ name: 'broken', message: 'Missing command in /fixture.json' }] }
    return defaultResponse(action)
  })
  try {
    await view.click('Scan configs')
    await view.wait(() => assert.ok(document.querySelector('[aria-label="Import all MCP configs"]')))
    await view.click('Import all MCP configs')
    await view.wait(() => {
      assert.match(document.body.textContent ?? '', /Missing command in \/fixture.json/)
      assert.match(document.body.textContent ?? '', /removed.*previously removed.*restore/)
      assert.match(document.body.textContent ?? '', /0 imported.*1 skipped.*1 failed/)
    })
  } finally { await view.cleanup() }
})

test('failed authoritative edit fetch keeps the lossy summary out of the form', async () => {
  const view = await mountList((action) => action === 'gateway.get'
    ? new Response(JSON.stringify({ message: 'Configuration temporarily unavailable' }), { status: 503 })
    : defaultResponse(action))
  try {
    await view.wait(() => assert.match(view.container.textContent ?? '', /restricted/))
    await view.click('More actions')
    await view.click('Edit server')
    await view.wait(() => assert.match(document.querySelector('[role="alert"]')?.textContent ?? '', /Configuration temporarily unavailable/))
    assert.equal(document.querySelector('#name'), null)
  } finally { await view.cleanup() }
})

test('creating a server supersedes an outstanding edit hydration', async () => {
  let resolveDetail: (value: typeof detail) => void
  const pending = new Promise<typeof detail>(resolve => { resolveDetail = resolve })
  const view = await mountList(action => action === 'gateway.get' ? pending : defaultResponse(action))
  try {
    await view.wait(() => assert.match(view.container.textContent ?? '', /restricted/))
    await view.click('More actions')
    await view.click('Edit server')
    await view.wait(() => assert.match(document.body.textContent ?? '', /Loading configuration for restricted/))
    assert.equal(document.querySelector('#name'), null)
    await view.click('Add server')
    await view.wait(() => assert.ok(document.querySelector('#name')))
    const { act } = await import('react')
    await act(async () => { resolveDetail(detail) })
    assert.equal((document.querySelector('#name') as HTMLInputElement).value, '')
  } finally { await view.cleanup() }
})

test('list edit preserves stdio arguments from the authoritative detail', async () => {
  const stdioSummary = { ...summary, config_summary: { transport: 'stdio', target: 'npx', command: 'npx', args: ['-y', 'fixture', '/path with spaces'] } }
  const stdioDetail = { ...detail, config: { name: 'restricted', command: 'npx', args: ['-y', 'fixture', '/path with spaces'], proxy_resources: true, proxy_prompts: true, proxy_apps: true } }
  let patch: Record<string, unknown> | undefined
  const view = await mountList((action, params) => {
    if (action === 'gateway.list') return [stdioSummary]
    if (action === 'gateway.server.get') return stdioSummary
    if (action === 'gateway.get') return stdioDetail
    if (action === 'gateway.update') { patch = params.patch as Record<string, unknown>; return stdioDetail }
    return defaultResponse(action)
  })
  try {
    await view.wait(() => assert.match(view.container.textContent ?? '', /restricted/))
    await view.click('More actions')
    await view.click('Edit server')
    await view.wait(() => assert.ok(document.querySelector('#command')))
    await view.click('Save changes')
    await view.wait(() => assert.ok(patch))
    assert.equal(Object.hasOwn(patch!, 'command'), false, 'unchanged command must preserve stored executable')
    assert.equal(Object.hasOwn(patch!, 'args'), false, 'unchanged argv must preserve stored arguments')
    assert.deepEqual({ ...stdioDetail.config, ...patch }.args, ['-y', 'fixture', '/path with spaces'])
  } finally { await view.cleanup() }
})

test('list edit preserves stored credentials behind masked authoritative argv', async () => {
  const stdioSummary = { ...summary, config_summary: { transport: 'stdio', target: 'npx', command: 'npx', args: ['[REDACTED]', 'TOKEN=[redacted]', '--token', '[redacted]'] } }
  const stdioDetail = { ...detail, config: { name: 'restricted', command: 'npx', args: ['[REDACTED]', 'TOKEN=[redacted]', '--token', '[redacted]'], proxy_resources: true, proxy_prompts: true, proxy_apps: true } }
  let patch: Record<string, unknown> | undefined
  const stored = { command: 'npx', args: ['synthetic-positional-value', 'TOKEN=synthetic-env-value', '--token', 'synthetic-flag-value'] }
  const view = await mountList((action, params) => {
    if (action === 'gateway.list') return [stdioSummary]
    if (action === 'gateway.server.get') return stdioSummary
    if (action === 'gateway.get') return stdioDetail
    if (action === 'gateway.update') { patch = params.patch as Record<string, unknown>; Object.assign(stored, patch); return stdioDetail }
    return defaultResponse(action)
  })
  try {
    await view.wait(() => assert.match(view.container.textContent ?? '', /restricted/))
    await view.click('More actions')
    await view.click('Edit server')
    await view.wait(() => assert.ok(document.querySelector('#command')))
    await view.click('Save changes')
    await view.wait(() => assert.ok(patch))
    assert.equal(Object.hasOwn(patch!, 'command'), false, 'unchanged command must preserve stored executable')
    assert.equal(Object.hasOwn(patch!, 'args'), false, 'unchanged argv must preserve stored arguments')
    assert.deepEqual(stored.args, ['synthetic-positional-value', 'TOKEN=synthetic-env-value', '--token', 'synthetic-flag-value'])
    assert.equal(stored.command, 'npx')
  } finally { await view.cleanup() }
})

for (const result of [
  { imported: [{ config: { name: 'added', enabled: false } }], skipped: [], errors: [{ name: 'broken', message: 'Cannot read config' }] },
  { imported: [], skipped: [{ name: 'existing', reason: 'already_configured' }], errors: [] },
]) {
  test(`import results persist across scan failure (${result.imported.length} imported, ${result.skipped.length} skipped)`, async () => {
    let scans = 0
    const view = await mountList(action => {
      if (action === 'gateway.discover') {
        scans++
        return scans === 1
          ? [{ name: 'fixture', source_client: 'test', source_path: '/fixture.json', transport: 'stdio', command_preview: 'fixture', env_key_count: 0, already_configured: false }]
          : new Response(JSON.stringify({ message: 'Scan offline' }), { status: 503 })
      }
      if (action === 'gateway.import') return result
      return defaultResponse(action)
    })
    try {
      await view.click('Scan configs')
      await view.wait(() => assert.ok(document.querySelector('[aria-label="Import all MCP configs"]')))
      await view.click('Import all MCP configs')
      await view.wait(() => assert.match(document.querySelector('[aria-label="MCP config import results"]')?.textContent ?? '',
        new RegExp(`${result.imported.length} imported, ${result.skipped.length} skipped, ${result.errors.length} failed`)))
      if (result.errors.length) assert.match(document.body.textContent ?? '', /Cannot read config/)
      if (result.skipped.length) assert.match(document.body.textContent ?? '', /existing: skipped.*already configured/)
    } finally { await view.cleanup() }
  })
}

test('the server list opens on every server, so a disabled one stays in view under All', async () => {
  const servers = [summary, { ...summary, id: 'paused', name: 'paused', enabled: false, connected: false }]
  const reloads: unknown[] = []
  const view = await mountList((action, params) => {
    if (/reload|restart/.test(action)) reloads.push(params.name ?? params.id)
    return action === 'gateway.list' ? servers : defaultResponse(action)
  })
  try {
    await view.wait(() => assert.match(view.container.textContent ?? '', /restricted/))
    const chip = (label: string) => [...view.container.querySelectorAll<HTMLElement>('button[aria-pressed]')].find(button => button.textContent?.startsWith(label))
    const rows = () => view.container.querySelectorAll('[aria-label="More actions"]').length
    assert.equal(chip('All')?.getAttribute('aria-pressed'), 'true')
    assert.match(chip('All')?.textContent ?? '', /2/)
    assert.equal(rows(), 2, 'the rows match the count on the selected chip')
    assert.match(view.container.textContent ?? '', /paused/)

    await view.click(chip('Connected')!.textContent!.trim())
    await view.wait(() => assert.equal(rows(), 1))
    await view.click(chip('All')!.textContent!.trim())
    await view.wait(() => assert.equal(rows(), 2))
    // Pressing the selected chip again changes nothing.
    await view.click(chip('All')!.textContent!.trim())
    await view.wait(() => assert.equal(rows(), 2))
    await view.click('Reload visible servers')
    await view.wait(() => assert.deepEqual(reloads, ['restricted'], 'a disabled server is not reloaded'))
  } finally { await view.cleanup() }
})

const chipOf = (container: Element, label: string) => [...container.querySelectorAll<HTMLElement>('.orbit-filter-chip')].find(button => button.textContent?.startsWith(label))!
const rowNames = (container: Element) => [...container.querySelectorAll('[data-orbit-row]')].map(row => row.getAttribute('data-orbit-row'))

test('a server that is disabled from its row menu stays in the list as Disabled', async () => {
  let enabled = true
  const row = () => ({ ...summary, enabled, connected: enabled })
  const view = await mountList((action) => {
    if (action === 'gateway.mcp.disable') { enabled = false; return { gateway: detail } }
    if (action === 'gateway.list') return [row(), { ...summary, id: 'other', name: 'other' }]
    if (action === 'gateway.server.get') return row()
    return defaultResponse(action)
  })
  try {
    await view.wait(() => assert.deepEqual(rowNames(view.container), ['restricted', 'other']))
    await view.click('More actions')
    await view.click('Disable server')
    await view.wait(() => assert.match(document.body.textContent ?? '', /Disable server\?/))
    await view.click('Disable server')
    await view.wait(() => assert.equal(enabled, false))
    await view.wait(() => assert.match(view.container.querySelector('[data-orbit-row="restricted"]')?.textContent ?? 'row is gone', /Disabled/))
    assert.match(chipOf(view.container, 'All').textContent ?? '', /2/)
    assert.equal(rowNames(view.container).length, 2)
  } finally { await view.cleanup() }
})

test('every status chip opens exactly the servers it counts', async () => {
  const warning = { code: 'tools_unavailable', message: 'Tool discovery failed' }
  const view = await mountList((action) => action === 'gateway.list'
    ? [
        summary,
        { ...summary, id: 'warned', name: 'warned', warnings: [warning] },
        { ...summary, id: 'down', name: 'down', connected: false },
        { ...summary, id: 'gone', name: 'gone', connected: false, warnings: [warning] },
        { ...summary, id: 'paused', name: 'paused', enabled: false, connected: false },
      ]
    : defaultResponse(action))
  try {
    await view.wait(() => assert.equal(rowNames(view.container).length, 5))
    for (const [label, expected] of [
      ['Connected', ['restricted']],
      ['Degraded', ['warned']],
      ['Offline', ['down', 'gone']],
      ['All', ['restricted', 'warned', 'down', 'gone', 'paused']],
    ] as const) {
      await view.click(chipOf(view.container, label).textContent!.trim())
      await view.wait(() => assert.deepEqual(rowNames(view.container), expected, label))
      assert.equal(chipOf(view.container, label).textContent, `${label}${expected.length}`)
      assert.equal(chipOf(view.container, label).getAttribute('aria-pressed'), 'true')
    }
  } finally { await view.cleanup() }
})

test('a disabled server without a catalog does not make the capability totals incomplete', async () => {
  const unknown = { state: 'unknown', discovered: null, exposed: null }
  const known = { state: 'known', discovered: 1, exposed: 1 }
  const observe = (value: unknown) => ({ scope: 'global', tools: value, resources: value, prompts: value, skills: value })
  const paused = { ...summary, id: 'paused', name: 'paused', enabled: false, connected: false, capability_observation: observe(unknown) }
  for (const [enabled, shown] of [[false, false], [true, true]] as const) {
    const view = await mountList((action) => action === 'gateway.list'
      ? [{ ...summary, capability_observation: observe(known) }, { ...paused, enabled }]
      : defaultResponse(action))
    try {
      await view.wait(() => assert.equal(rowNames(view.container).length, 2))
      assert.equal(/totals are incomplete/.test(view.container.textContent ?? ''), shown)
    } finally { await view.cleanup() }
  }
})

test('the scan panel lists every config it counts', async () => {
  const configs = Array.from({ length: 9 }, (_, index) => ({
    name: `config-${index}`, source_client: 'test', source_path: '/fixture.json', transport: 'stdio', command_preview: 'fixture',
    env_key_count: 0, already_configured: false, tombstoned: index === 8,
  }))
  const view = await mountList((action) => action === 'gateway.discover' ? configs : defaultResponse(action))
  try {
    await view.click('Scan configs')
    await view.wait(() => assert.match(view.container.textContent ?? '', /9 found/))
    for (const { name } of configs) assert.ok(view.container.querySelector(`[title="${name}"]`), `${name} is listed`)
    assert.ok([...view.container.querySelectorAll('button')].some(button => button.textContent?.trim() === 'Restore'), 'the removed config can be restored')
  } finally { await view.cleanup() }
})

test('slash goes to the visible search field and leaves dialogs and browser shortcuts alone', async () => {
  const view = await mountList(defaultResponse)
  const { act } = await import('react')
  const press = async (target: EventTarget, init: Record<string, unknown> = {}) => {
    const event = new view.window.KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true, ...init })
    await act(async () => { target.dispatchEvent(event as unknown as Event); await new Promise(resolve => setTimeout(resolve, 10)) })
    return event.defaultPrevented
  }
  try {
    await view.wait(() => assert.match(view.container.textContent ?? '', /restricted/))
    for (const modifier of ['ctrlKey', 'metaKey', 'altKey']) assert.equal(await press(document.body, { [modifier]: true }), false, modifier)
    assert.equal(await press(document.body, { shiftKey: true }), true, 'a layout where slash needs Shift')
    assert.equal(document.activeElement?.getAttribute('aria-label'), 'Filter servers')
    assert.equal(await press(document.activeElement!), false, 'typed into the field')

    await view.click('Add server')
    await view.wait(() => assert.ok(document.querySelector('[role="dialog"] button')))
    const button = document.querySelector<HTMLElement>('[role="dialog"] button')!
    await act(async () => { button.focus() })
    assert.equal(await press(button), false)
    assert.equal(document.querySelector('[role="dialog"]')?.contains(document.activeElement), true, 'focus stays in the dialog')
  } finally { await view.cleanup() }

  const tools = await mountList(defaultResponse)
  try {
    await tools.wait(() => assert.match(tools.container.textContent ?? '', /restricted/))
    await tools.click('Gateway actions, search and filters')
    await tools.click('Tools inventory')
    await tools.wait(() => assert.ok(tools.container.querySelector('[aria-label="Search tools"]')))
    const event = new tools.window.KeyboardEvent('keydown', { key: '/', bubbles: true, cancelable: true })
    await act(async () => { document.body.dispatchEvent(event as unknown as Event); await new Promise(resolve => setTimeout(resolve, 10)) })
    assert.equal(document.activeElement?.getAttribute('aria-label'), 'Search tools')
  } finally { await tools.cleanup() }
})

test('Reload all is unavailable while only disabled servers are in view', async () => {
  const view = await mountList((action) => action === 'gateway.list' ? [{ ...summary, enabled: false, connected: false }] : defaultResponse(action))
  try {
    await view.wait(() => assert.deepEqual(rowNames(view.container), ['restricted']))
    assert.equal(view.container.querySelector('[aria-label="Reload visible servers"]')?.hasAttribute('disabled'), true)
  } finally { await view.cleanup() }
})

test('hidden more filters still name the active server status without changing the selection', async () => {
  const view = await mountList(defaultResponse)
  try {
    await view.wait(() => assert.deepEqual(rowNames(view.container), ['restricted']))
    await view.click('Gateway actions, search and filters')
    await view.click('More filters')
    await view.click('Toggle filters')
    await view.click('Healthy status filter')
    await view.click('HTTP')
    await view.wait(() => assert.ok(view.container.querySelector('[aria-label="Healthy status filter"][aria-pressed="true"]')))
    await view.click('Toggle filters')
    await view.click('Gateway actions, search and filters')
    await view.click('Hide more filters')
    await view.wait(() => assert.equal(view.container.querySelector('[data-gateway-filters]'), null))
    assert.match(view.container.querySelector('[aria-label="Active server filters"]')?.textContent ?? '', /Healthy, HTTP/)
    assert.deepEqual(rowNames(view.container), ['restricted'])
    await view.click('Gateway actions, search and filters')
    await view.click('More filters')
    await view.click('Toggle filters')
    await view.wait(() => assert.ok(view.container.querySelector('[aria-label="Healthy status filter"][aria-pressed="true"]')))
    assert.ok(view.container.querySelector('[aria-label="HTTP"][aria-pressed="true"]'))
    await view.click('HTTP')
    await view.click('Healthy status filter')
    await view.click('Toggle filters')
    await view.click('Gateway actions, search and filters')
    await view.click('Hide more filters')
    assert.equal(view.container.querySelector('[aria-label="Active server filters"]'), null)
  } finally { await view.cleanup() }
})
