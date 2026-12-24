import test from 'node:test'
import assert from 'node:assert/strict'

import type { Gateway } from '@/lib/types/gateway'
import { gatewaysNeedingAttention } from './attention-model'
import { capabilityAttentionItem, gatewayAttentionItem, notificationAttentionItem } from './attention-page'

function gateway(name: string, status: Partial<Gateway['status']>, enabled = true): Gateway {
  return {
    id: name, name, transport: 'stdio', enabled, config: { command: '/bin/true' },
    discovery: { tools: [], resources: [], prompts: [] }, warnings: [],
    status: { connected: true, healthy: true, discovered_tool_count: 0, exposed_tool_count: 0, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0, ...status },
  }
}

test('needs attention lists offline and stale servers and honors acknowledgements', () => {
  const gateways = [
    gateway('ok', {}),
    gateway('down', { connected: false, healthy: false }),
    gateway('stale', { likely_stale_count: 2 }),
    gateway('off', { connected: false, healthy: false }, false),
  ]
  assert.deepEqual(gatewaysNeedingAttention(gateways, () => false).map((row) => row.gateway.name), ['down', 'stale'])
  assert.deepEqual(gatewaysNeedingAttention(gateways, (key) => key === 'gateway:down:disconnected').map((row) => row.gateway.name), ['stale'])
  const [down, stale] = gatewaysNeedingAttention(gateways, () => false).map(gatewayAttentionItem)
  assert.equal(down.severity.label, 'Offline')
  assert.equal(down.href, '/gateway?id=down')
  assert.equal(stale.severity.chip, 'degraded')
  assert.equal(down.since, undefined, 'servers report no incident start, so Since stays empty')
})

test('capability findings and recorded events become attention rows', () => {
  const failing = capabilityAttentionItem({ check: 'stash', severity: 'fail', message: 'Disabled on this host.' }, 0)
  assert.equal(failing.title, 'stash is failing')
  assert.equal(failing.href, '/settings/doctor/')
  const event = notificationAttentionItem({ id: 'n1', createdAtUnixMs: 1_800_000_000_000, level: 'error', title: 'Reload failed', body: 'server x', source: 'gateway', dedupeKey: 'k' })
  assert.equal(event.severity.chip, 'review')
  assert.equal(event.since, 1_800_000_000_000)
  assert.equal(event.space, 'gateway')
})
