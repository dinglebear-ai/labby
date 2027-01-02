import test from 'node:test'
import assert from 'node:assert/strict'

import type { Gateway } from '@/lib/types/gateway'
import {
  aggregateToolsFromGateways,
  filterGateways,
  filterTools,
  matchesGatewayStatusFacet,
  sortToolRows,
  type ToolInventoryRow,
} from './gateway-list-state'

function buildGateway(overrides: Partial<Gateway> = {}): Gateway {
  return {
    id: 'gw_default',
    name: 'Gateway Default',
    transport: 'stdio',
    source: 'custom_gateway',
    configured: true,
    enabled: true,
    config: {
      command: 'lab service mcp',
      url: undefined,
    },
    status: {
      healthy: true,
      connected: true,
      discovered_tool_count: 1,
      exposed_tool_count: 1,
      discovered_resource_count: 0,
      exposed_resource_count: 0,
      discovered_prompt_count: 0,
      exposed_prompt_count: 0,
      last_error: undefined,
    },
    discovery: {
      tools: [],
      resources: [],
      prompts: [],
    },
    warnings: [],
    created_at: '2026-04-16T12:00:00Z',
    updated_at: '2026-04-17T12:00:00Z',
    ...overrides,
  }
}

const configuredHealthyGateway = buildGateway({
  id: 'gw_lab',
  name: 'Lab Gateway',
  transport: 'stdio',
  source: 'custom_gateway',
  discovery: {
    tools: [
      { name: 'gateway', description: 'Manage gateways', exposed: true, matched_by: null },
      { name: 'unifi', description: 'UniFi Network Application local API', exposed: true, matched_by: null },
    ],
    resources: [],
    prompts: [],
  },
})

const disconnectedGateway = buildGateway({
  id: 'gw_http',
  name: 'HTTP Gateway',
  transport: 'http',
  source: 'custom',
  config: {
    url: 'https://gateway_beta.example.com/mcp',
  },
  status: {
    healthy: false,
    connected: false,
    discovered_tool_count: 1,
    exposed_tool_count: 0,
    discovered_resource_count: 0,
    exposed_resource_count: 0,
    discovered_prompt_count: 0,
    exposed_prompt_count: 0,
    last_error: 'Disconnected',
  },
  discovery: {
    tools: [{ name: 'search', description: 'Search library', exposed: false, matched_by: null }],
    resources: [],
    prompts: [],
  },
})

const disabledGateway = buildGateway({
  id: 'gw_disabled',
  name: 'Disabled Gateway',
  enabled: false,
  discovery: { tools: [], resources: [], prompts: [] },
})

const fixtures = [configuredHealthyGateway, disconnectedGateway]

test('configured primary lens returns configured gateways before secondary filters', () => {
  const result = filterGateways(fixtures, {
    primaryLens: 'configured',
    search: '',
    status: [],
    transport: [],
  })

  assert.deepEqual(result.map((gateway) => gateway.id), ['gw_lab', 'gw_http'])
})

test('tools aggregation produces one row per tool per gateway', () => {
  const rows = aggregateToolsFromGateways(fixtures)

  assert.equal(rows.length, 3)
  assert.deepEqual(rows.map((row) => [row.gatewayId, row.toolName]), [
    ['gw_lab', 'gateway'],
    ['gw_lab', 'unifi'],
    ['gw_http', 'search'],
  ])
})

test('tools filters combine search with gateway and exposure filters', () => {
  const toolFixtures: ToolInventoryRow[] = aggregateToolsFromGateways(fixtures)
  const rows = filterTools(toolFixtures, {
    search: 'uni',
    gatewayIds: ['gw_lab'],
    exposure: 'exposed',
    transport: [],
  })

  assert.deepEqual(rows.map((row) => row.toolName), ['unifi'])
})

test('gateway status facets map configured connected disconnected enabled and disabled correctly', () => {
  assert.equal(matchesGatewayStatusFacet(configuredHealthyGateway, ['configured']), true)
  assert.equal(matchesGatewayStatusFacet(configuredHealthyGateway, ['healthy']), true)
  assert.equal(matchesGatewayStatusFacet(disconnectedGateway, ['disconnected']), true)
  assert.equal(matchesGatewayStatusFacet(disabledGateway, ['disabled']), true)
  assert.equal(matchesGatewayStatusFacet(disabledGateway, ['enabled']), false)
  assert.equal(matchesGatewayStatusFacet(disabledGateway, ['disconnected']), false)
})

test('disconnected primary lens excludes disabled gateways', () => {
  const result = filterGateways([configuredHealthyGateway, disconnectedGateway, disabledGateway], {
    primaryLens: 'disconnected',
    search: '',
    status: [],
    transport: [],
  })

  assert.deepEqual(result.map((gateway) => gateway.id), ['gw_http'])
})

test('enabled primary lens hides disabled gateways when no status facet is set', () => {
  const result = filterGateways([configuredHealthyGateway, disconnectedGateway, disabledGateway], {
    primaryLens: 'enabled',
    search: '',
    status: [],
    transport: [],
  })

  assert.deepEqual(result.map((gateway) => gateway.id), ['gw_lab', 'gw_http'])
})

// bead lab-gz4gk
test('the Disabled status facet surfaces disabled gateways even while the Enabled lens tab is active', () => {
  const result = filterGateways([configuredHealthyGateway, disconnectedGateway, disabledGateway], {
    primaryLens: 'enabled',
    search: '',
    status: ['disabled'],
    transport: [],
  })

  assert.deepEqual(result.map((gateway) => gateway.id), ['gw_disabled'])
})

test('tool rows sort alphabetically by tool name', () => {
  const rows = sortToolRows(aggregateToolsFromGateways(fixtures))
  assert.deepEqual(rows.map((row) => row.toolName), ['gateway', 'search', 'unifi'])
})

test('attention lens includes enabled unhealthy, warning, and stale-runtime servers but excludes disabled and warming servers', () => {
  const healthy = buildGateway({ id: 'healthy' })
  const unhealthy = buildGateway({ id: 'unhealthy', status: { ...healthy.status, healthy: false } })
  const warning = buildGateway({ id: 'warning', warnings: [{ code: 'prompts_unavailable', message: 'Prompt discovery failed', timestamp: '2026-09-13T00:00:00Z' }] })
  const staleRuntime = buildGateway({ id: 'stale-runtime', status: { ...healthy.status, likely_stale_count: 1 } })
  const warming = buildGateway({ id: 'warming', status: { ...healthy.status, healthy: false, catalog_warming: true } })
  const disabled = buildGateway({ ...unhealthy, id: 'disabled', enabled: false })

  assert.deepEqual(
    filterGateways(
      [healthy, unhealthy, warning, staleRuntime, warming, disabled],
      { primaryLens: 'attention', search: '', status: [], transport: [] },
    ).map((gateway) => gateway.id),
    ['unhealthy', 'warning', 'stale-runtime'],
  )
  assert.equal(matchesGatewayStatusFacet(warning, ['healthy']), false)
  assert.equal(matchesGatewayStatusFacet(staleRuntime, ['healthy']), false)
})

test('the Connected filter and tab include a server whose tools are still being read', () => {
  const warming = buildGateway({ id: 'warming', status: { ...configuredHealthyGateway.status, catalog_warming: true } })
  const warning = buildGateway({ id: 'warning', warnings: [{ code: 'prompts_unavailable', message: 'Prompt discovery failed', timestamp: '2026-09-13T00:00:00Z' }] })
  assert.equal(matchesGatewayStatusFacet(warming, ['healthy']), true)
  assert.deepEqual(
    filterGateways([warming, warning, disconnectedGateway, disabledGateway], {
      primaryLens: 'healthy', search: '', status: [], transport: [],
    }).map((gateway) => gateway.id),
    ['warming'],
  )
})

test('servers and their tools are found by every name the console shows for the server', () => {
  const named = buildGateway({ ...configuredHealthyGateway, id: 'named', name: 'github-mcp', display_name: 'Source control' })
  for (const search of ['github-mcp', 'Github MCP', 'source CONTROL']) {
    const result = filterGateways([named, disconnectedGateway], { primaryLens: 'configured', search, status: [], transport: [] })
    assert.deepEqual(result.map((gateway) => gateway.id), ['named'], search)
    const tools = filterTools(aggregateToolsFromGateways([named, disconnectedGateway]), { search, gatewayIds: [], exposure: 'all', transport: [] })
    assert.deepEqual(tools.map((row) => row.toolName), ['gateway', 'unifi'], search)
  }
})

test('degraded lens holds connected servers that need attention, not offline ones', () => {
  const degraded = buildGateway({ id: 'degraded', status: { ...configuredHealthyGateway.status, healthy: false } })
  const result = filterGateways([configuredHealthyGateway, degraded, disconnectedGateway, disabledGateway], {
    primaryLens: 'degraded', search: '', status: [], transport: [],
  })
  assert.deepEqual(result.map((gateway) => gateway.id), ['degraded'])
})
