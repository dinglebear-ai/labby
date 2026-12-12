import test from 'node:test'
import assert from 'node:assert/strict'

import type { ConnectedClient, DiscoveredMcpServer, Gateway, ProtectedMcpRoute } from '../../../../lib/types/gateway.ts'
import { setupTargetFor } from './clients-page.tsx'
import { importStatus } from './imports-page.tsx'
import { routeTarget } from './routes-page.tsx'
import { policyLabel, surfaceLabel } from './virtual-servers-page.tsx'

const scanned = (overrides: Partial<DiscoveredMcpServer>): DiscoveredMcpServer => ({
  name: 'notion', source_client: 'claude', source_path: '~/.claude.json', transport: 'http',
  env_key_count: 0, already_configured: false, tombstoned: false, ...overrides,
})

test('import queue status follows the scan flags', () => {
  assert.equal(importStatus(scanned({})).label, 'Pending')
  assert.equal(importStatus(scanned({ tombstoned: true })).label, 'Removed')
  assert.equal(importStatus(scanned({ already_configured: true })).label, 'Imported')
})

test('connected clients map onto the supported setup targets by self-reported name', () => {
  const client = (client_name: string | null): ConnectedClient => ({ subject: null, authorized_client_id: null, client_name, client_version: null, transport: 'http', connected_at: '2026-12-04T00:00:00Z' })
  assert.equal(setupTargetFor(client('codex-mcp-client')), 'codex')
  assert.equal(setupTargetFor(client('claude-code')), 'claude-code')
  assert.equal(setupTargetFor(client('cursor')), undefined)
  assert.equal(setupTargetFor(client(null)), undefined)
})

test('protected route target names the Loadout, upstream or backend it serves', () => {
  const route = (overrides: Partial<ProtectedMcpRoute>): ProtectedMcpRoute => ({ name: 'r', enabled: true, public_host: 'h', public_path: '/mcp', scopes: [], ...overrides })
  assert.equal(routeTarget(route({ target: { kind: 'gateway_subset', loadout: 'ops' } as ProtectedMcpRoute['target'] })), 'Loadout ops')
  assert.equal(routeTarget(route({ upstream: 'github' })), 'Server github')
  assert.equal(routeTarget(route({ backend_url: 'http://backend/mcp' })), 'http://backend/mcp')
})

test('virtual server surface and policy labels come from real surface and exposure state', () => {
  const surface = (enabled: boolean) => ({ enabled, connected: enabled })
  const gateway = { surfaces: { mcp: surface(true), cli: surface(true), api: surface(false), webui: surface(false) }, status: { exposed_tool_count: 3, discovered_tool_count: 5 } } as unknown as Gateway
  assert.equal(surfaceLabel(gateway), 'MCP · CLI')
  assert.equal(policyLabel(gateway), 'Allowlist · 3 of 5')
  assert.equal(policyLabel({ ...gateway, status: { ...gateway.status, exposed_tool_count: 5 } }), 'All actions')
  assert.equal(policyLabel({ ...gateway, status: { ...gateway.status, exposed_tool_count: 0 } }), 'Hidden')
  assert.equal(surfaceLabel({ ...gateway, surfaces: undefined }), '—')
})
