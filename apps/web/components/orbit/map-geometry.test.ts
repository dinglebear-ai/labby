import test from 'node:test'
import assert from 'node:assert/strict'

import { curvePath, donutArcs, latencyRings, orbRadius, orbitRadius, serverAngles } from './map-geometry.ts'

test('orbit radius is 150 at 30ms and 360 at 2000ms', () => {
  assert.equal(orbitRadius(30, true), 150)
  assert.equal(orbitRadius(2000, true), 360)
  const mid = orbitRadius(300, true)
  assert.ok(mid > 150 && mid < 360)
})

test('orbit radius clamps outside 30-2000ms and handles unknown latency', () => {
  assert.equal(orbitRadius(5, true), 150)
  assert.equal(orbitRadius(90_000, true), 360)
  assert.equal(orbitRadius(undefined, true), orbitRadius(300, true))
  assert.equal(orbitRadius(Number.NaN, true), orbitRadius(300, true))
})

test('a disconnected server sits at 372', () => {
  assert.equal(orbitRadius(40, false), 372)
})

test('orb radius is 8 at zero traffic and 20 for the busiest', () => {
  assert.equal(orbRadius(0, 0), 8)
  assert.equal(orbRadius(0, 50), 8)
  assert.equal(orbRadius(50, 50), 20)
  assert.equal(orbRadius(12.5, 50), 14)
})

test('donut arcs sum to 2π with traffic and are empty without', () => {
  const arcs = donutArcs([{ id: 'a', calls: 3 }, { id: 'b', calls: 1 }, { id: 'c', calls: 0 }])
  assert.equal(arcs.length, 2)
  assert.ok(Math.abs(arcs[arcs.length - 1].end - Math.PI * 2) < 1e-9)
  assert.ok(Math.abs(arcs[0].end - Math.PI * 1.5) < 1e-9)
  assert.deepEqual(donutArcs([{ id: 'a', calls: 0 }]), [])
  assert.deepEqual(donutArcs([]), [])
})

test('rings sit at the five latency marks', () => {
  assert.deepEqual(latencyRings().map((ring) => ring.label), ['30 ms', '100 ms', '300 ms', '1 s', '2 s'])
})

test('server angles span -80..80 and are stable for any input order', () => {
  const a = serverAngles(['plex', 'github', 'linear'])
  const b = serverAngles(['linear', 'plex', 'github'])
  assert.deepEqual([...a.entries()], [...b.entries()])
  assert.equal(a.get('github'), -80)
  assert.equal(a.get('plex'), 80)
  assert.equal(serverAngles(['only']).get('only'), 0)
})

test('curve paths never contain NaN', () => {
  assert.doesNotMatch(curvePath({ x: Number.NaN, y: 0 }, { x: 1, y: 2 }), /NaN/)
})

test('orbit scale keeps the offline ring inside the free space and never drops below half', async () => {
  const { orbitScale } = await import('./map-geometry.ts')
  assert.equal(orbitScale(1400, 700, 90), 1)
  assert.ok(Math.abs(orbitScale(900, 420, 90) - (420 - 110) / 372) < 1e-9)
  assert.equal(orbitScale(300, 150, 90), 0.5)
})
