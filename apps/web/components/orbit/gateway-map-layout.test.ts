import test from 'node:test'
import assert from 'node:assert/strict'

import { MAX_MAP_CLIENTS, MAX_MAP_SERVERS, layoutGatewayMap, type MapServer } from './gateway-map-layout.ts'

const server = (name: string, overrides: Partial<MapServer> = {}): MapServer => ({
  id: name, name, connected: true, healthy: true, calls: 0, failed: 0, ...overrides,
})

function numbers(value: unknown): number[] {
  if (typeof value === 'number') return [value]
  if (Array.isArray(value)) return value.flatMap(numbers)
  if (value && typeof value === 'object') return Object.values(value).flatMap(numbers)
  return []
}

test('no NaN for empty input, zero traffic, or every server offline', () => {
  for (const input of [
    { servers: [], clients: [], width: 1360, height: 900 },
    { servers: [server('a'), server('b')], clients: [], width: 1360, height: 900 },
    { servers: [server('a', { connected: false }), server('b', { connected: false })], clients: [{ key: 'k', name: 'c' }], width: 0, height: 0 },
  ]) {
    const layout = layoutGatewayMap(input)
    assert.ok(numbers(layout).every(Number.isFinite), JSON.stringify(layout))
  }
})

test('disconnected servers orbit at 372 and the busiest server has the largest orb', () => {
  const layout = layoutGatewayMap({
    servers: [server('github', { calls: 40, avgMs: 120 }), server('plex', { connected: false }), server('linear', { calls: 10, avgMs: 30 })],
    clients: [],
    width: 1360,
    height: 1400,
  })
  const byName = Object.fromEntries(layout.servers.map((entry) => [entry.name, entry]))
  assert.equal(byName.plex.orbit, 372)
  assert.equal(byName.linear.orbit, 150)
  assert.equal(byName.github.r, 20)
  assert.ok(byName.linear.r < byName.github.r)
})

test('positions are stable when input order changes', () => {
  const servers = [server('a', { calls: 1 }), server('b', { calls: 2 }), server('c', { calls: 3 })]
  const one = layoutGatewayMap({ servers, clients: [], width: 1200, height: 800 })
  const two = layoutGatewayMap({ servers: [...servers].reverse(), clients: [], width: 1200, height: 800 })
  assert.deepEqual(one.servers, two.servers)
})

test('clients sit on an arc left of the core and report overflow past eight', () => {
  const clients = Array.from({ length: MAX_MAP_CLIENTS + 3 }, (_, index) => ({ key: `k${index}`, name: `client ${index}`, sessions: 1 }))
  const layout = layoutGatewayMap({ servers: [], clients, width: 1000, height: 800 })
  assert.equal(layout.clients.length, MAX_MAP_CLIENTS)
  assert.equal(layout.overflow, 3)
  assert.ok(layout.clients.every((client) => client.x < layout.core.x))
  const distances = layout.clients.map((client) => Math.hypot(client.x - layout.core.x, client.y - layout.core.y))
  assert.ok(distances.every((distance) => Math.abs(distance - distances[0]) < 1e-6))
})

test('a drift turns every node about the core without changing its distance', () => {
  const input = { servers: [server('a'), server('b', { connected: false })], clients: [{ key: 'k', name: 'c', sessions: 1 }], width: 1440, height: 900 }
  const still = layoutGatewayMap(input)
  const turned = layoutGatewayMap({ ...input, drift: 30 })
  const polarOf = (point: { x: number; y: number }, core: { x: number; y: number }) => ({ r: Math.hypot(point.x - core.x, point.y - core.y), a: Math.atan2(point.y - core.y, point.x - core.x) * 180 / Math.PI })
  for (const [before, after] of [...still.servers.map((s, i) => [s, turned.servers[i]] as const), [still.clients[0], turned.clients[0]] as const]) {
    const p = polarOf(before, still.core)
    const q = polarOf(after, turned.core)
    assert.ok(Math.abs(p.r - q.r) < 1e-6)
    assert.ok(Math.abs(((q.a - p.a + 540) % 360) - 180 - 30) < 1e-6)
  }
})

test('past twelve servers the map shows the troubled and the busiest, and counts the idle rest', () => {
  const many = [
    ...Array.from({ length: 40 }, (_, index) => server(`idle-${String(index).padStart(2, '0')}`)),
    ...Array.from({ length: 14 }, (_, index) => server(`busy-${index}`, { calls: 100 - index })),
    server('down', { connected: false }),
    server('sick', { healthy: false, calls: 1 }),
  ]
  const layout = layoutGatewayMap({ servers: many, clients: [], width: 1440, height: 900 })
  const names = layout.servers.map((entry) => entry.name)
  assert.equal(layout.servers.length, MAX_MAP_SERVERS)
  assert.ok(names.includes('down') && names.includes('sick'), 'offline and degraded servers always show')
  assert.ok(names.includes('busy-0') && !names.includes('busy-13'), 'then the busiest fill the rest')
  assert.ok(names.every((name) => !name.startsWith('idle-')))
  assert.equal(layout.hidden, many.length - MAX_MAP_SERVERS)
  assert.equal(layout.donut.length, 15, 'the donut still counts every server with traffic')
})

test('twelve or fewer servers all show', () => {
  const few = Array.from({ length: MAX_MAP_SERVERS }, (_, index) => server(`s${index}`))
  const layout = layoutGatewayMap({ servers: few, clients: [], width: 1440, height: 900 })
  assert.equal(layout.servers.length, MAX_MAP_SERVERS)
  assert.equal(layout.hidden, 0)
})
