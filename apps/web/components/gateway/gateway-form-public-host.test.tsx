import test from 'node:test'
import assert from 'node:assert/strict'
import React, { act } from 'react'

import { installTestDom } from '../../lib/testing/dom-install.ts'
import type { CreateGatewayInput, Gateway, ProtectedMcpRoute, UpdateGatewayInput } from '../../lib/types/gateway'

// This file covers the build every release ships: no build-time public host.
delete process.env.NEXT_PUBLIC_PROTECTED_MCP_HOST

const testWindow = installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: testWindow })
for (const key of ['NodeFilter', 'HTMLInputElement', 'InputEvent'] as const) {
  Object.defineProperty(globalThis, key, { configurable: true, value: testWindow[key] })
}

const settle = (ms = 20) => act(async () => { await new Promise((resolve) => setTimeout(resolve, ms)) })
const field = (id: string) => document.querySelector<HTMLInputElement>(`#${id}`)!

async function type(id: string, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(testWindow.HTMLInputElement.prototype, 'value')?.set?.call(field(id), value)
    field(id).dispatchEvent(new window.InputEvent('input', { bubbles: true, data: value }))
  })
}

async function save() {
  const button = [...document.querySelectorAll('button')].find((node) => /^(Add server|Save changes)$/.test(node.textContent?.trim() ?? ''))
  await act(async () => { button!.click() })
  await settle()
}

const server = {
  id: 'tools', name: 'tools', transport: 'http', source: 'custom_gateway', configured: true, enabled: true,
  config: { url: 'https://tools.example/mcp', proxy_resources: true, proxy_prompts: true },
  status: { healthy: true, connected: true, discovered_tool_count: 0, exposed_tool_count: 0, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0 },
  discovery: { tools: [], resources: [], prompts: [] }, warnings: [],
} as unknown as Gateway

const route: ProtectedMcpRoute = {
  name: 'tools', enabled: true, public_host: 'mcp.example.test', public_path: '/tools', upstream: 'tools',
  backend_url: '', scopes: ['tools:read'], health_path: '/health',
}

async function mount({ publicUrls, routes = [], gateway = null }: { publicUrls: unknown; routes?: ProtectedMcpRoute[]; gateway?: Gateway | null }) {
  document.body.replaceChildren()
  const [{ SWRConfig }, { renderClient }, { GatewayFormDialog }] = await Promise.all([
    import('swr'), import('../../lib/testing/dom-test-utils.tsx'), import('./gateway-form-dialog'),
  ])
  const saves: Array<CreateGatewayInput | UpdateGatewayInput> = []
  const originalFetch = globalThis.fetch
  globalThis.fetch = (async (input, init) => {
    if (String(input) !== '/v1/gateway') return Response.json({ upstream: 'x', url: 'x', oauth_discovered: false })
    const { action } = JSON.parse(String(init?.body ?? '{}'))
    if (action === 'gateway.protected_route.list_state') return Response.json(routes)
    if (action === 'gateway.public_urls.get') {
      return publicUrls ? Response.json(await publicUrls) : Response.json({ kind: 'forbidden', message: 'administrator required' }, { status: 403 })
    }
    return Response.json([])
  }) as typeof fetch
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <GatewayFormDialog open onOpenChange={() => {}} gateway={gateway} onSave={async (input) => { saves.push(input) }} />
    </SWRConfig>,
  )
  await settle()
  return { saves, cleanup: async () => { await view.unmount(); globalThis.fetch = originalFetch } }
}

test('a protected route uses the public MCP address the server is configured with', async () => {
  const { saves, cleanup } = await mount({ publicUrls: { app: 'https://labby.example.test', mcp_gateway: 'https://mcp.example.test:8443/mcp', effective_mcp_gateway: 'https://mcp.example.test:8443/mcp' } })
  try {
    assert.match(document.body.textContent ?? '', /https:\/\/mcp\.example\.test:8443\//)
    await type('url', 'https://tools.example/mcp')
    await type('protected-public-path', 'mytools')
    await save()
    assert.equal(saves.length, 1)
    const change = saves[0].protected_route
    assert.equal(change?.operation, 'upsert')
    assert.ok(change?.operation === 'upsert')
    assert.equal(change.route.public_host, 'mcp.example.test:8443')
    assert.equal(change.route.public_path, '/mytools')
  } finally { await cleanup() }
})

for (const [name, publicUrls] of [
  ['no public address', { app: null, mcp_gateway: null, effective_mcp_gateway: null }],
  ['a plain HTTP address', { app: 'http://127.0.0.1:8765', mcp_gateway: null, effective_mcp_gateway: 'http://127.0.0.1:8765' }],
  ['an address the caller may not read', null],
] as const) {
  test(`with ${name} the field says what to set and where routes live`, async () => {
    const { saves, cleanup } = await mount({ publicUrls })
    try {
      await type('url', 'https://tools.example/mcp')
      await type('protected-public-path', 'mytools')
      await save()
      assert.equal(saves.length, 0)
      const text = document.body.textContent ?? ''
      assert.match(text, /LABBY_MCP_GATEWAY_URL/)
      assert.match(text, /Protected addresses/)
      assert.doesNotMatch(text, /NEXT_PUBLIC/)
      await type('protected-public-path', '')
      await save()
      assert.equal(saves.length, 1, 'the rest of the form does not depend on it')
    } finally { await cleanup() }
  })
}

const publicUrls = { app: null, mcp_gateway: 'https://mcp.example.test', effective_mcp_gateway: 'https://mcp.example.test' }

test('changing the path of an existing route keeps its scopes, health path and target', async () => {
  const { saves, cleanup } = await mount({ publicUrls, routes: [route], gateway: server })
  try {
    assert.equal(field('protected-public-path').value, 'tools')
    await type('protected-public-path', 'renamed')
    await save()
    const change = saves[0].protected_route
    assert.ok(change?.operation === 'upsert')
    assert.equal(change.name, 'tools')
    assert.deepEqual(change.route, { ...route, public_path: '/renamed' })
  } finally { await cleanup() }
})

test('a loadout or backend route that only shares the server name is not this server\'s route', async () => {
  const others: ProtectedMcpRoute[] = [
    { ...route, upstream: null, target: { kind: 'gateway_subset', loadout: 'daily' } } as ProtectedMcpRoute,
    { ...route, upstream: null, backend_url: 'http://node.example:3100/mcp', public_path: '/raw' },
  ]
  for (const other of others) {
    const { saves, cleanup } = await mount({ publicUrls, routes: [other], gateway: server })
    try {
      assert.equal(field('protected-public-path').value, '')
      await save()
      assert.equal(saves[0].protected_route, undefined)
    } finally { await cleanup() }
  }
})

test('a path never takes over a different route that already has the server name', async () => {
  const others: ProtectedMcpRoute[] = [
    { ...route, upstream: null, backend_url: 'http://node.example:3100/mcp', public_path: '/raw' },
    { ...route, enabled: false },
    { ...route, public_host: 'old.example.test' },
  ]
  for (const other of others) {
    const { saves, cleanup } = await mount({ publicUrls, routes: [other], gateway: server })
    try {
      await type('protected-public-path', 'fresh')
      await save()
      assert.equal(saves.length, 0)
      assert.match(document.querySelector('[role="alert"]')?.textContent ?? '', /protected address named tools already exists.*Protected addresses page/)
    } finally { await cleanup() }
  }
})

test('a path that another server publishes on is refused by name', async () => {
  const { saves, cleanup } = await mount({ publicUrls, routes: [{ ...route, name: 'search', upstream: 'search', public_path: '/search' }], gateway: server })
  try {
    await type('protected-public-path', 'search')
    await save()
    assert.equal(saves.length, 0)
    assert.match(document.querySelector('[role="alert"]')?.textContent ?? '', /\/search is already assigned to search/)
  } finally { await cleanup() }
})

test('while the public address is being read the field says so and does not blame the setup', async () => {
  let answer: (value: unknown) => void = () => {}
  const { saves, cleanup } = await mount({ publicUrls: new Promise((resolve) => { answer = resolve }), gateway: server })
  try {
    await type('protected-public-path', 'mytools')
    await save()
    assert.equal(saves.length, 0)
    assert.match(document.body.textContent ?? '', /Still reading the public address/)
    assert.doesNotMatch(document.body.textContent ?? '', /LABBY_MCP_GATEWAY_URL/)
    await act(async () => { answer(publicUrls) })
    await settle()
    await save()
    assert.equal(saves.length, 1)
    assert.ok(saves[0].protected_route?.operation === 'upsert')
    assert.equal(saves[0].protected_route.route.public_host, 'mcp.example.test')
  } finally { await cleanup() }
})
