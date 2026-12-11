import test from 'node:test'
import assert from 'node:assert/strict'

import { buildFleetModel, type FleetServer } from '../../lib/fleet/fleet-model.ts'
import { layoutFleetMap } from './fleet-map-layout.ts'

const servers: FleetServer[] = [
  { id: 'gh', name: 'github', connected: true, healthy: true, calls: 3, failed: 0, avgMs: 90 },
  { id: 'ln', name: 'linear', connected: false, healthy: false, calls: 0, failed: 0 },
]
const edges = [
  { inboundActor: 'sub:a', clientName: 'Claude Code', networkOrigin: '100.64.0.7', upstream: 'github', calls: 3, failed: 0, avgMs: 90 },
  { inboundActor: 'sub:b', clientName: 'Codex', networkOrigin: 'local', upstream: 'github', calls: 0, failed: 0, avgMs: 0 },
]
const all = { devices: true, agents: true, servers: true }

function numbers(value: unknown): number[] {
  if (typeof value === 'number') return [value]
  if (Array.isArray(value)) return value.flatMap(numbers)
  if (value && typeof value === 'object' && !(value instanceof Set)) return Object.values(value).flatMap(numbers)
  return []
}

const distance = (a: { x: number; y: number }, b: { x: number; y: number }) => Math.hypot(a.x - b.x, a.y - b.y)
const angle = (a: { x: number; y: number }, b: { x: number; y: number }) => Math.atan2(a.y - b.y, a.x - b.x) * 180 / Math.PI
const turn = (from: number, to: number) => ((to - from + 540) % 360) - 180

test('devices orbit the core to its left and each agent orbits its own device', () => {
  const layout = layoutFleetMap(buildFleetModel({ clients: [], edges, servers }), { width: 1440, height: 900, layers: all })
  const ring = distance(layout.devices[0], layout.core)
  assert.ok(layout.devices.every((device) => Math.abs(distance(device, layout.core) - ring) < 1e-6 && device.x < layout.core.x))
  for (const agent of layout.agents) {
    const device = layout.devices.find((candidate) => candidate.id === agent.deviceId)!
    assert.ok(Math.abs(distance(agent, device) - layout.moonRadius) < 1e-6, 'an agent sits on its device moon orbit')
  }
  assert.equal(layout.edges.filter((edge) => edge.kind === 'device').length, 2)
})

test('a drift turns devices about the core and agents faster about their device', () => {
  const model = buildFleetModel({ clients: [], edges, servers })
  const still = layoutFleetMap(model, { width: 1440, height: 900, layers: all })
  const turned = layoutFleetMap(model, { width: 1440, height: 900, layers: all, drift: 10 })
  assert.ok(Math.abs(turn(angle(still.devices[0], still.core), angle(turned.devices[0], turned.core)) - 10) < 1e-6)
  const agent = (layout: typeof still) => layout.agents[0]
  const deviceOf = (layout: typeof still) => layout.devices.find((device) => device.id === agent(layout).deviceId)!
  const spin = turn(angle(agent(still), deviceOf(still)), angle(agent(turned), deviceOf(turned)))
  assert.ok(spin > 10, `agents turn faster than their device (${spin})`)
})

test('hidden layers produce no nodes or edges for that layer', () => {
  const model = buildFleetModel({ clients: [], edges, servers })
  const noAgents = layoutFleetMap(model, { width: 1000, height: 800, layers: { ...all, agents: false } })
  assert.equal(noAgents.agents.length, 0)
  assert.equal(noAgents.edges.some((edge) => edge.kind === 'agent'), false)
  const noServers = layoutFleetMap(model, { width: 1000, height: 800, layers: { ...all, servers: false } })
  assert.equal(noServers.servers.length, 0)
  assert.equal(noServers.edges.some((edge) => edge.kind === 'server'), false)
})

test('no NaN with zero calls or zero size', () => {
  const model = buildFleetModel({ clients: [], edges: edges.map((edge) => ({ ...edge, calls: 0 })), servers })
  const layout = layoutFleetMap(model, { width: 0, height: 0, layers: all })
  assert.ok(numbers(layout).every(Number.isFinite))
  assert.deepEqual(layout.donut, [])
})

test('positions are stable across input order', () => {
  const one = layoutFleetMap(buildFleetModel({ clients: [], edges, servers }), { width: 1200, height: 800, layers: all })
  const two = layoutFleetMap(buildFleetModel({ clients: [], edges: [...edges].reverse(), servers: [...servers].reverse() }), { width: 1200, height: 800, layers: all })
  assert.deepEqual(one.servers.map((s) => [s.id, s.x, s.y]), two.servers.map((s) => [s.id, s.x, s.y]))
  assert.deepEqual(one.agents.map((a) => [a.id, a.y]), two.agents.map((a) => [a.id, a.y]))
})
