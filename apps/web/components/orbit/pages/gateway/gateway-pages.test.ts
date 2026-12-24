import test from 'node:test'
import assert from 'node:assert/strict'

import type { ConnectedClient, DiscoveredMcpServer, ProtectedMcpRoute } from '../../../../lib/types/gateway.ts'
import { setupTargetFor } from './clients-page.tsx'
import { importStatus } from './imports-page.tsx'
import { routeTarget } from './routes-page.tsx'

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
