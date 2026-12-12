import test from 'node:test'
import assert from 'node:assert/strict'

import { buildFleetModel, fleetHighlight, type FleetServer } from './fleet-model.ts'
import type { ConnectedClient } from '../types/gateway.ts'
import type { ClientEdge } from '../types/metrics.ts'

const servers: FleetServer[] = [
  { id: 'gh', name: 'github', connected: true, healthy: true, calls: 10, failed: 0 },
  { id: 'ln', name: 'linear', connected: true, healthy: true, calls: 4, failed: 0 },
]

const client = (origin: string | null, name = 'Claude Code', user_agent?: string): ConnectedClient => ({
  subject: 'sub:a', authorized_client_id: null, client_name: name, client_version: '2.1', transport: 'http',
  connected_at: '2026-12-01T00:00:00Z', last_seen_at: '2026-12-01T01:00:00Z', network_origin: origin, user_agent,
})

const edge = (origin: string, upstream: string, calls: number, clientName = 'Claude Code'): ClientEdge => ({
  inboundActor: 'sub:a', clientName, clientVersion: '2.1', networkOrigin: origin, upstream, calls, failed: 0, avgMs: 10,
})

test('agents group into devices by network origin, and local is the gateway host', () => {
  const model = buildFleetModel({ clients: [client('100.64.0.7', 'Claude Code', 'claude-code/2.1'), client('local', 'Phoenix')], edges: [], servers })
  assert.deepEqual(model.devices.map((device) => device.label).sort(), ['100.64.0.7', 'Gateway host'])
  assert.deepEqual(model.devices.find((device) => device.id === '100.64.0.7')?.userAgents, ['claude-code/2.1'])
})

test('a usage row without a registry row still becomes an agent', () => {
  const model = buildFleetModel({ clients: [], edges: [edge('100.64.0.9', 'github', 5)], servers })
  assert.equal(model.agents.length, 1)
  assert.equal(model.agents[0].calls, 5)
  assert.equal(model.devices[0].id, '100.64.0.9')
})

test('the same client on two origins is two agents on two devices', () => {
  const model = buildFleetModel({ clients: [client('100.64.0.7'), client('100.64.0.8')], edges: [edge('100.64.0.7', 'github', 3), edge('100.64.0.8', 'linear', 2)], servers })
  assert.equal(model.agents.length, 2)
  assert.equal(model.devices.length, 2)
  assert.deepEqual(model.links.map((link) => link.upstream).sort(), ['github', 'linear'])
})

test('links to upstreams the gateway no longer has are dropped but still count as calls', () => {
  const model = buildFleetModel({ clients: [], edges: [edge('100.64.0.7', 'retired', 4)], servers })
  assert.equal(model.links.length, 0)
  assert.equal(model.agents[0].calls, 4)
})

test('selection traces in both directions', () => {
  const model = buildFleetModel({
    clients: [],
    edges: [edge('100.64.0.7', 'github', 3), edge('100.64.0.8', 'linear', 2, 'Codex')],
    servers,
  })
  const fromServer = fleetHighlight(model, { kind: 'server', id: 'gh' })!
  assert.deepEqual([...fromServer.devices], ['100.64.0.7'])
  assert.equal(fromServer.agents.size, 1)
  const fromDevice = fleetHighlight(model, { kind: 'device', id: '100.64.0.8' })!
  assert.deepEqual([...fromDevice.servers], ['ln'])
  assert.equal(fleetHighlight(model, null), null)
})
