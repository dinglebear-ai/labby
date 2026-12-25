import test from 'node:test'
import assert from 'node:assert/strict'

import {
  describeGatewayOperationalState,
  gatewayNeedsAttention,
} from './gateway-operational-state'

const base = {
  enabled: true,
  status: {
    connected: true,
    healthy: true,
    discovered_tool_count: 1,
    exposed_tool_count: 1,
    discovered_resource_count: 0,
    exposed_resource_count: 0,
    discovered_prompt_count: 0,
    exposed_prompt_count: 0,
  },
  warnings: [],
}

test('connected warning state stays connected while requiring attention', () => {
  const state = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, healthy: false },
    warnings: [{ code: 'prompts_unavailable', message: 'Prompts timed out' }],
  })

  assert.equal(state.kind, 'degraded')
  assert.equal(state.connectionLabel, 'Connected')
  assert.equal(state.label, 'Needs attention')
  assert.equal(state.needsAttention, true)
  assert.equal(state.reason, 'Prompts timed out')
})

test('connected last error remains degraded even if a stale healthy flag is true', () => {
  const state = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, healthy: true, last_error: 'Runtime probe failed' },
    warnings: [],
  })

  assert.equal(state.kind, 'degraded')
  assert.equal(state.connectionLabel, 'Connected')
  assert.equal(state.label, 'Needs attention')
  assert.equal(state.reason, 'Runtime probe failed')
})

test('catalog warming is connected discovery work, not operator attention', () => {
  const state = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, healthy: false, catalog_warming: true },
  })

  assert.equal(state.kind, 'discovering')
  assert.equal(state.connectionLabel, 'Connected')
  assert.equal(state.label, 'Discovering')
  assert.equal(state.needsAttention, false)
})

test('stale runtime state is consistently treated as attention', () => {
  const gateway = {
    ...base,
    status: { ...base.status, likely_stale_count: 2 },
  }

  const state = describeGatewayOperationalState(gateway)
  assert.equal(state.kind, 'degraded')
  assert.equal(state.connectionLabel, 'Connected')
  assert.equal(state.needsAttention, true)
  assert.match(state.reason, /2 likely stale runtime processes/)
  assert.equal(gatewayNeedsAttention(gateway), true)
})

test('disconnected and disabled remain distinct from degraded connectivity', () => {
  const disconnected = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, connected: false, healthy: false, last_error: 'SSH unavailable' },
  })
  assert.equal(disconnected.kind, 'disconnected')
  assert.equal(disconnected.connectionLabel, 'Disconnected')
  assert.equal(disconnected.needsAttention, true)
  assert.equal(disconnected.reason, 'SSH unavailable')

  const disabled = describeGatewayOperationalState({
    ...base,
    enabled: false,
    status: { ...base.status, connected: false, healthy: false },
  })
  assert.equal(disabled.kind, 'disabled')
  assert.equal(disabled.connectionLabel, 'Disabled')
  assert.equal(disabled.needsAttention, false)
})

test('healthy connected state remains clean', () => {
  const state = describeGatewayOperationalState(base)
  assert.equal(state.kind, 'healthy')
  assert.equal(state.connectionLabel, 'Connected')
  assert.equal(state.label, 'Healthy')
  assert.equal(state.needsAttention, false)
})

const credentialObservation = (state: 'unknown' | 'stale' | 'failed') => ({
  scope: 'credential' as const,
  tools: { state }, resources: { state }, prompts: { state }, skills: { state },
})

test('unobserved credential connections are not failed server incidents', () => {
  const state = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, connected: false, healthy: false, capability_observation: credentialObservation('unknown') },
  })
  assert.equal(state.kind, 'idle')
  assert.equal(state.connectionLabel, 'Not checked')
  assert.equal(state.needsAttention, false)
})

test('idle credential snapshots remain distinct from failed acquisition', () => {
  const idle = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, connected: false, healthy: false, capability_observation: credentialObservation('stale') },
  })
  assert.equal(idle.kind, 'idle')
  assert.equal(idle.connectionLabel, 'Idle')
  const failed = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, connected: false, healthy: false, capability_observation: credentialObservation('failed') },
  })
  assert.equal(failed.kind, 'disconnected')
  assert.equal(failed.needsAttention, true)
})

test('credential observation never suppresses recorded errors or runtime incidents', () => {
  for (const status of [{ last_error: 'Authorization failed' }, { likely_stale_count: 1 }]) {
    assert.equal(describeGatewayOperationalState({
      ...base,
      status: { ...base.status, connected: false, healthy: false, capability_observation: credentialObservation('unknown'), ...status },
    }).needsAttention, true)
  }
})

test('connected peers with failed capability observations still need attention', () => {
  for (const family of ['tools', 'resources', 'prompts', 'skills'] as const) {
    const observation = credentialObservation('unknown')
    const state = describeGatewayOperationalState({
      status: { connected: true, healthy: true, capability_observation: {
        ...observation, [family]: { state: 'failed', error: `${family} refresh failed` },
      } },
    })
    assert.equal(state.kind, 'degraded')
    assert.equal(state.connectionLabel, 'Connected')
    assert.equal(state.needsAttention, true)
    assert.equal(state.reason, `${family} refresh failed`)
  }
})

test('failed observations without an error string explain the failing capability', () => {
  const state = describeGatewayOperationalState({
    status: { connected: true, healthy: true, capability_observation: {
      scope: 'credential', skills: { state: 'failed' },
    } },
  })
  assert.equal(state.kind, 'degraded')
  assert.match(state.reason, /Skills capability discovery failed/)
})


test('recovery summary explains authentication without exposing transport internals', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  const state = describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error: 'Transport<WorkerTransport<Client>> unexpected HTTP 401 Unauthorized' } })
  assert.match(gatewayRecoverySummary(state), /authentication failed/)
  assert.doesNotMatch(gatewayRecoverySummary(state), /Transport|WorkerTransport/)
  assert.match(state.reason, /WorkerTransport/)
})

test('recovery summary goes by the cause, not by words or numbers in the address', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  const summary = (last_error: string) => gatewayRecoverySummary(describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error } }))
  for (const url of ['http://nas:401/mcp', 'http://nas:403/mcp', 'https://timeout.example/forbidden', 'http://[::1]:403/unauthorized']) {
    assert.match(summary(`Could not connect to ${url}. The upstream did not complete the MCP initialize request.`), /^The server needs attention/)
    assert.match(summary(`The gateway timed out while waiting for ${url} to respond during MCP initialization.`), /did not respond in time/)
    assert.match(summary(`Authentication is required by ${url}. Configure a valid upstream token.`), /authentication failed/)
  }
  assert.match(summary('unexpected server response: HTTP 403 Forbidden'), /access was denied/)
  assert.match(summary('HTTP status client error (401 Unauthorized) for url (http://nas:403/mcp)'), /authentication failed/)
  assert.match(summary('a.'.repeat(50_000)), /^The server needs attention/)
})
