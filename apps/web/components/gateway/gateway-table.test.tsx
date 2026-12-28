import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'

import { GatewayTable } from './gateway-table'
import type { Gateway } from '@/lib/types/gateway'

const gateway: Gateway = {
  id: 'gw_1',
  name: 'Gateway beta Control Plane',
  transport: 'http',
  source: 'custom',
  configured: true,
  enabled: true,
  config: {
    url: 'https://gateway_beta.example.com/mcp',
  },
  status: {
    healthy: true,
    connected: true,
    last_error: 'Reload required to apply policy changes.',
    discovered_tool_count: 18,
    exposed_tool_count: 14,
    discovered_resource_count: 6,
    exposed_resource_count: 4,
    discovered_prompt_count: 3,
    exposed_prompt_count: 2,
  },
  discovery: {
    tools: [],
    resources: [],
    prompts: [],
  },
  warnings: [
    {
      code: 'policy_drift',
      message: 'Tool exposure differs from the last successful sync.',
      timestamp: '2026-04-17T13:00:00Z',
    },
  ],
  created_at: '2026-04-16T12:00:00Z',
  updated_at: '2026-04-17T12:00:00Z',
}

test('gateway table uses aurora lifted surfaces and muted operational pills', () => {
  const render = (presentation: 'table' | 'cards') => renderToStaticMarkup(
    React.createElement(GatewayTable, {
      gateways: [gateway],
      presentation,
      density: 'comfortable',
      onEdit: () => {},
      onTest: () => {},
      onReload: () => {},
      onCleanup: () => {},
      onClearCleanupHistory: () => {},
      onToggleEnabled: () => {},
      onDelete: () => {},
    }),
  )
  const markup = render('table')
  const cards = render('cards')

  assert.match(cards, /bg-aurora-panel-strong/)
  assert.match(markup, /text-aurora-text-primary/)
  assert.match(cards, /data-mobile-metric="tools"/)
  assert.match(cards, /data-mobile-metric="resources"/)
  assert.match(cards, /data-mobile-metric="prompts"/)
  assert.match(cards, /data-mobile-metric="runtime"/)
  assert.match(markup, />14</)
  assert.match(markup, /prompts/)
  assert.match(markup, /Needs attention/)
  assert.match(markup, />Connected<\/span>/)
  assert.match(markup, /Tool exposure differs from the last successful sync/)
  assert.doesNotMatch(markup, /Reload required to apply policy changes/)
})

test('server table, list and card modes each have a distinct visible presentation', () => {
  const render = (presentation: 'table' | 'list' | 'cards') => renderToStaticMarkup(
    <GatewayTable gateways={[gateway]} density="comfortable" presentation={presentation} onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />,
  )
  const table = render('table')
  const list = render('list')
  const cards = render('cards')
  assert.match(table, /aria-label="Server inventory"/)
  assert.doesNotMatch(table, /aria-label="Server inventory cards"/)
  for (const markup of [list, cards]) {
    assert.match(markup, /aria-label="Server inventory cards"/)
    assert.doesNotMatch(markup, /aria-label="Server inventory"/)
  }
  assert.match(list, /14\/18 tools/)
  assert.doesNotMatch(list, /data-mobile-metric="tools"/)
  assert.match(cards, /data-mobile-metric="tools"/)
})

test('gateway table sorts servers by name and shows full stdio command line', () => {
  const stdioGateway: Gateway = {
    ...gateway,
    id: 'gw_2',
    name: 'Neo4j Memory',
    transport: 'stdio',
    config: {
      command: 'uvx',
      args: ['neo4j-memory-mcp'],
    },
    status: {
      ...gateway.status,
      discovered_tool_count: 3,
      exposed_tool_count: 3,
      discovered_resource_count: 0,
      exposed_resource_count: 0,
      discovered_prompt_count: 0,
      exposed_prompt_count: 0,
      age_seconds: 125,
    },
    warnings: [],
  }

  const zedGateway: Gateway = {
    ...gateway,
    id: 'gw_3',
    name: 'Zed Search',
    config: {
      url: 'https://zed.example.com/mcp',
    },
    warnings: [],
  }

  const markup = renderToStaticMarkup(
    React.createElement(GatewayTable, {
      gateways: [zedGateway, stdioGateway],
      density: 'comfortable',
      onEdit: () => {},
      onTest: () => {},
      onReload: () => {},
      onCleanup: () => {},
      onClearCleanupHistory: () => {},
      onToggleEnabled: () => {},
      onDelete: () => {},
    }),
  )

  assert.ok(markup.indexOf('Neo4j Memory') < markup.indexOf('Zed Search'))
  assert.match(markup, /uvx neo4j-memory-mcp/)
  assert.match(markup, /Sort by server/)
  assert.match(markup, /Sort by connection[\s\S]*Sort by exposed[\s\S]*Sort by endpoint[\s\S]*Sort by runtime/)
  assert.match(markup, /Sort by runtime/)
  assert.match(markup, /role="columnheader" aria-colindex="5" aria-sort="none"[^>]*data-gateway-column="uptime"/)
  assert.doesNotMatch(markup, /data-gateway-column="clients"/)
  assert.match(markup, /data-gateway-column="exposed"/)
  assert.match(markup, /data-gateway-column="endpoint"/)
  assert.match(markup, /data-gateway-column="uptime"/)
  assert.match(markup, />Connected<\/span>/)
  assert.match(markup, />2m<\/span>/)
  assert.match(markup, /max-w-full justify-self-center px-2\.5 text-center/)
  assert.match(markup, /Reorder exposed column/)
  assert.match(markup, /Reorder endpoint column/)
  assert.match(markup, /Reorder runtime age column/)
})

test('gateway table presents a readable label while preserving the configured identifier', () => {
  const configured = {
    ...gateway,
    id: 'agent-os_windows-mcp',
    name: 'agent-os_windows-mcp',
    status: { ...gateway.status, last_error: undefined },
    warnings: [],
  }
  const markup = renderToStaticMarkup(
    <GatewayTable gateways={[configured]} density="comfortable" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />,
  )

  assert.match(markup, />Agent OS Windows MCP<\/a>/)
  assert.match(markup, /href="\/gateway\?id=agent-os_windows-mcp"/)
  assert.match(markup, /title="agent-os_windows-mcp · Healthy · Connected and healthy\."/)
})


test('catalog warming stays connected and renders as discovering rather than needs attention', () => {
  const warming = {
    ...gateway,
    id: 'warming',
    name: 'warming',
    status: {
      ...gateway.status,
      healthy: false,
      connected: true,
      catalog_warming: true,
      last_error: undefined,
    },
    warnings: [],
  }
  const markup = renderToStaticMarkup(
    <GatewayTable gateways={[warming]} density="comfortable" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />,
  )

  assert.match(markup, />Discovering<\/span>/)
  assert.match(markup, />Connected<\/span>/)
  assert.doesNotMatch(markup, />Needs attention<\/span>/)
  assert.doesNotMatch(markup, /Dismiss current notifications/)
})

test('connected health failure without a dismissible incident still appears in the attention banner', () => {
  const unhealthy = {
    ...gateway,
    id: 'unhealthy',
    name: 'unhealthy',
    status: {
      ...gateway.status,
      healthy: false,
      connected: true,
      last_error: undefined,
      likely_stale_count: 0,
    },
    warnings: [],
  }

  const markup = renderToStaticMarkup(
    <GatewayTable gateways={[unhealthy]} density="comfortable" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />,
  )

  assert.match(markup, />1 server<\/span>/)
  assert.match(markup, />Needs attention<\/span>/)
  assert.doesNotMatch(markup, /Dismiss current notifications/)
})

test('dismissible gateway incidents keep the notification dismissal control', () => {
  const markup = renderToStaticMarkup(
    <GatewayTable gateways={[gateway]} density="comfortable" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />,
  )

  assert.match(markup, /Dismiss current notifications/)
})

test('disabled servers have a separate group and never claim a connected or disconnected status', () => {
  const markup = renderToStaticMarkup(<GatewayTable gateways={[{ ...gateway, enabled: false, name: 'disabled-upstream' }]} density="comfortable" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />)
  assert.match(markup, /title="Disabled\. Server is disabled\."/)
  assert.doesNotMatch(markup, />Healthy<\/span>/)
  assert.doesNotMatch(markup, />Connected<\/span>/)
  assert.doesNotMatch(markup, />Disconnected<\/span>/)
  assert.match(markup, /Sort by connection/)
  assert.doesNotMatch(markup, /Reorder clients column/)
})


test('inventory supplies complete table, header, row and cell relationships', () => {
  const markup = renderToStaticMarkup(<GatewayTable gateways={[gateway]} density="comfortable" presentation="table" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />)
  assert.match(markup, /role="table" aria-label="Server inventory" aria-colcount="5"/)
  assert.equal((markup.match(/role="columnheader"/g) ?? []).length, 5)
  const row = markup.slice(markup.indexOf('data-gwrow="1"'), markup.indexOf('</section>', markup.indexOf('data-gwrow="1"')))
  for (let column = 1; column <= 5; column++) assert.ok(row.includes(`role="cell" aria-colindex="${column}"`))
  assert.match(markup, /role="columnheader" aria-colindex="1" aria-sort="ascending"/)
})

test('reordering a column updates header and cell positions together', async () => {
  const { act } = await import('react')
  const { installTestDom, renderClient } = await import('../../lib/testing/dom-test-utils')
  installTestDom()
  const originalSelf = Object.getOwnPropertyDescriptor(globalThis, 'self')
  Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
  window.localStorage.clear()
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1512 })
  const view = await renderClient(<GatewayTable gateways={[gateway]} density="comfortable" presentation="table" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />)
  try {
    const table = view.container.querySelector('[role="table"]')!
    const columns = () => [...table.querySelectorAll('[role="columnheader"][data-gateway-column]')].map(header => header.getAttribute('data-gateway-column'))
    assert.deepEqual(columns(), ['exposed', 'endpoint', 'uptime'])
    const handle = table.querySelector<HTMLButtonElement>('[aria-label="Reorder exposed column"]')!
    await act(async () => { handle.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true })) })
    assert.deepEqual(columns(), ['endpoint', 'exposed', 'uptime'])
    const cells = [...table.querySelectorAll('[data-gwrow] > [role="cell"]')]
    assert.deepEqual(cells.map(cell => cell.getAttribute('aria-colindex')), ['1', '2', '3', '4', '5'])
    assert.ok(cells[2].querySelector('[data-gateway-cell="endpoint"]'))
    assert.ok(cells[3].querySelector('[data-gateway-cell="exposed"]'))
    for (const row of table.children) assert.equal(row.getAttribute('role'), 'row')
  } finally {
    await view.unmount()
    if (originalSelf) Object.defineProperty(globalThis, 'self', originalSelf)
    else Reflect.deleteProperty(globalThis, 'self')
  }
})

test('scoped observations distinguish unavailable, stale and known empty catalogs across presentations', () => {
  const unknown = { state: 'unknown' as const, discovered: null, exposed: null }
  const row: Gateway = { ...gateway, status: { ...gateway.status, capability_observation: {
    scope: 'credential', tools: {state:'known',discovered:91,exposed:91},
    resources: unknown, prompts: {state:'stale',discovered:2,exposed:1}, skills: {state:'known',discovered:0,exposed:0},
  } } }
  const empty = { state: 'known' as const, discovered: 0, exposed: 0 }
  const emptyRow: Gateway = { ...gateway, id: 'empty', status: { ...gateway.status, capability_observation: {
    scope: 'credential', tools: empty, resources: empty, prompts: empty, skills: empty,
  } } }
  for (const presentation of ['table','cards','list'] as const) {
    const markup = renderToStaticMarkup(React.createElement(GatewayTable, {
      gateways:[row, emptyRow], presentation, density:'comfortable', onEdit:()=>{},onTest:()=>{},onReload:()=>{},
      onCleanup:()=>{},onClearCleanupHistory:()=>{},onToggleEnabled:()=>{},onDelete:()=>{},
    }))
    assert.match(markup,/Credential catalog/)
    assert.match(markup,/91\/91/)
    assert.match(markup,/Not discovered/)
    assert.match(markup,/1\/2 · stale/)
    assert.match(markup,/0\/0/)
  }
})

test('credential servers without an observed failure stay visible outside attention', () => {
  const observation = { state: 'unknown' as const, discovered: null, exposed: null }
  const row: Gateway = {
    ...gateway,
    status: { ...gateway.status, connected: false, healthy: false, last_error: undefined,
      capability_observation: { scope: 'credential', tools: observation, resources: observation, prompts: observation, skills: observation } },
    warnings: [],
  }
  const markup = renderToStaticMarkup(<GatewayTable density="comfortable" gateways={[row]} onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />)
  assert.match(markup, /Not checked/)
  assert.match(markup, /Gateway beta Control Plane/)
  assert.doesNotMatch(markup, />Disconnected<\/span>/)
  assert.doesNotMatch(markup, />Needs attention<\/span>/)
})

test('table header has a page scroll ancestor wide and a bounded scrolling table narrow', () => {
  const markup = renderToStaticMarkup(<GatewayTable gateways={[gateway]} density="comfortable" presentation="table" onEdit={() => {}} onTest={() => {}} onReload={() => {}} onCleanup={() => {}} onClearCleanupHistory={() => {}} onToggleEnabled={() => {}} onDelete={() => {}} />)
  const card = markup.match(/<section aria-label="Server inventory"[^>]*class="([^"]*)"/)?.[1] ?? ''
  const wrapper = markup.match(/<div data-gwtablewrap="1"[^>]*class="([^"]*)"/)?.[1] ?? ''
  const header = markup.match(/<div role="row" data-gwhead="1"[^>]*class="([^"]*)"/)?.[1] ?? ''
  assert.match(card, /overflow-clip/)
  assert.doesNotMatch(card, /overflow-hidden/)
  assert.match(wrapper, /max-h-/)
  assert.match(wrapper, /overflow-auto/)
  assert.match(wrapper, /min-\[1101px\]:max-h-none/)
  assert.match(wrapper, /min-\[1101px\]:overflow-visible/)
  assert.match(header, /sticky top-0/)
})
