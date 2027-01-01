import test from 'node:test'
import assert from 'node:assert/strict'

import { clientNodes, foldClientsByName, joinServers, parseSlowTools, unlistedServerCalls } from './use-gateway-map-data.ts'
import type { Gateway } from '@/lib/types/gateway.ts'

const gateway = (id: string, name: string, connected: boolean, enabled = true) =>
  ({ id, name, enabled, status: { connected, healthy: connected } }) as unknown as Gateway

test('servers join to usage by name and disabled servers count as offline', () => {
  const servers = joinServers(
    [gateway('1', 'github', true), gateway('2', 'plex', true, false)],
    [{ name: 'github', calls: 4, failed: 1, avgMs: 80 }],
  )
  assert.deepEqual(servers[0], { id: '1', name: 'github', connected: true, healthy: true, state: 'Connected', calls: 4, failed: 1, avgMs: 80 })
  assert.equal(servers[1].connected, false)
  assert.equal('avgMs' in servers[1], false)
})

test('client rows fold into one node per identity, newest first, counting sessions', () => {
  const nodes = clientNodes([
    { subject: 's', authorized_client_id: null, client_name: 'Claude Code', client_version: '2', transport: 'http', connected_at: '2026-01-01T00:00:00Z', last_seen_at: '2026-01-01T01:00:00Z', network_origin: '100.64.0.7' },
    { subject: 's', authorized_client_id: null, client_name: 'Claude Code', client_version: '2', transport: 'http', connected_at: '2026-01-01T00:00:00Z', last_seen_at: '2026-01-01T03:00:00Z', network_origin: '100.64.0.8' },
    { subject: 't', authorized_client_id: null, client_name: null, client_version: null, transport: 'stdio', connected_at: '2026-01-01T02:00:00Z' },
  ])
  assert.deepEqual(nodes.map((node) => [node.name, node.lastSeenAt, node.sessions]), [['Claude Code', '2026-01-01T03:00:00Z', 2], ['Unknown app', '2026-01-01T02:00:00Z', 1]])
})

test('slowest rows split into upstream and tool, dropping qualifiers', () => {
  assert.deepEqual(parseSlowTools([{ name: 'github::search_code · tool.call · OAuth', avg_ms: 900 }, { name: 'bad', avg_ms: 1 }]), [
    { upstream: 'github', tool: 'search_code', avgMs: 900 },
  ])
})

test('clients with the same name fold into one node with their sessions summed', () => {
  const folded = foldClientsByName([
    { key: 'a', name: 'claude-code', lastSeenAt: '2026-01-01T01:00:00Z', sessions: 1 },
    { key: 'b', name: 'claude-code', lastSeenAt: '2026-01-01T03:00:00Z', sessions: 2 },
    { key: 'c', name: 'codex', lastSeenAt: '2026-01-01T02:00:00Z', sessions: 1 },
  ])
  assert.deepEqual(folded.map((node) => [node.name, node.sessions, node.lastSeenAt]), [['claude-code', 3, '2026-01-01T03:00:00Z'], ['codex', 1, '2026-01-01T02:00:00Z']])
})

test('only measured calls to names absent from the current server list are unlisted', () => {
  const rows = [{ name: 'configured', calls: 41, failed: 0 }, { name: 'earlier', calls: 79, failed: 1 }, { name: 'other', calls: 0, failed: 0 }]
  assert.equal(unlistedServerCalls([gateway('1', 'configured', true)], rows), 79)
  assert.equal(unlistedServerCalls([], rows), 120)
  assert.equal(unlistedServerCalls([gateway('1', 'configured', true), gateway('2', 'earlier', false, false)], rows), 0)
  assert.equal(unlistedServerCalls([], []), 0)
})
