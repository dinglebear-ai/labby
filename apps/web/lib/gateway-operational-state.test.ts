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

test('connected last error remains degraded even if a stale connected flag is true', () => {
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
  assert.equal(state.label, 'Connected')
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
  assert.match(state.reason, /2 leftover processes/)
  assert.equal(gatewayNeedsAttention(gateway), true)
})

test('disconnected and disabled remain distinct from degraded connectivity', () => {
  const disconnected = describeGatewayOperationalState({
    ...base,
    status: { ...base.status, connected: false, healthy: false, last_error: 'SSH unavailable' },
  })
  assert.equal(disconnected.kind, 'disconnected')
  assert.equal(disconnected.connectionLabel, 'Offline')
  assert.equal(disconnected.needsAttention, true)
  assert.equal(disconnected.reason, 'SSH unavailable')

  const disabled = describeGatewayOperationalState({
    ...base,
    enabled: false,
    status: { ...base.status, connected: false, healthy: false },
  })
  assert.equal(disabled.kind, 'disabled')
  assert.equal(disabled.connectionLabel, 'Off')
  assert.equal(disabled.needsAttention, false)
})

test('healthy connected state remains clean', () => {
  const state = describeGatewayOperationalState(base)
  assert.equal(state.kind, 'healthy')
  assert.equal(state.connectionLabel, 'Connected')
  assert.equal(state.label, 'Connected')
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
  assert.equal(idle.connectionLabel, 'Not checked')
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
  assert.match(state.reason, /Skills could not be read/)
})


test('recovery summary explains authentication without exposing transport internals', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  const state = describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error: 'Transport<WorkerTransport<Client>> unexpected HTTP 401 Unauthorized' } })
  assert.match(gatewayRecoverySummary(state), /did not accept the sign-in/)
  assert.doesNotMatch(gatewayRecoverySummary(state), /Transport|WorkerTransport/)
  assert.match(state.reason, /WorkerTransport/)
})

test('recovery summary goes by the cause, not by words or numbers in the address', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  const summary = (last_error: string) => gatewayRecoverySummary(describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error } }))
  for (const url of ['http://nas:401/mcp', 'http://nas:403/mcp', 'https://timeout.example/forbidden', 'http://[::1]:403/unauthorized']) {
    assert.match(summary(`Could not connect to ${url}. The upstream did not complete the MCP initialize request.`), /^Something is wrong with this server/)
    assert.match(summary(`The gateway timed out while waiting for ${url} to respond during MCP initialization.`), /took too long to answer/)
    assert.match(summary(`Authentication is required by ${url}. Configure a valid upstream token.`), /did not accept the sign-in/)
  }
  assert.match(summary('unexpected server response: HTTP 403 Forbidden'), /not allowed to use the server/)
  assert.match(summary('HTTP status client error (401 Unauthorized) for url (http://nas:403/mcp)'), /did not accept the sign-in/)
  assert.match(summary('a.'.repeat(50_000)), /^Something is wrong with this server/)
})

test('recovery summary goes by the cause, not by the name, command or paths of the server', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  const summary = (last_error: string, server: { name?: string; config?: { command?: string; args?: string[] } } = {}) =>
    gatewayRecoverySummary(describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error } }), server)
  const attention = /^Something is wrong with this server/

  for (const word of ['401', '403', 'timeout', 'forbidden', 'unauthorized']) {
    const command = `/opt/srv-${word}/bin/${word}`
    assert.match(summary(`resolve sandboxed stdio executable ${command}: No such file or directory (os error 2)`), attention)
    assert.match(summary(`resolve sandboxed stdio executable /opt/my ${word} tools/run: No such file or directory (os error 2)`, { config: { command: `/opt/my ${word} tools/run` } }), attention)
    for (const name of [word, `srv-${word}`, `${word}_srv`]) {
      const server = { name, config: { command: name, args: ['-y', `@scope/${name}`] } }
      assert.match(summary(`upstream ${name} stdio transport has no command`, server), attention)
      assert.match(summary(`sandboxed stdio executable ${name} was not found on PATH`, server), attention)
      assert.match(summary(`lazy upstream connect failed: npm error 404 '@scope/${name}' is not in this registry`, server), attention)
      assert.match(summary(`upstream \`${name}\` connection is cooling down after failures`, server), attention)
      // The cause still counts when the server is named after it.
      assert.match(summary(`upstream ${name} replied HTTP 401 Unauthorized`, server), /did not accept the sign-in/)
      assert.match(summary(`upstream \`${name}\` replied HTTP 403 Forbidden`, server), /not allowed to use the server/)
      assert.match(summary(`upstream \`${name}\` relay connection timed out`, server), /took too long to answer/)
      assert.match(summary('connection timeout', server), /took too long to answer/)
    }
  }
  assert.match(summary('C:\\srv-403\\run.exe: The system cannot find the file specified'), attention)
  assert.match(summary('httpx.ConnectTimeout'), /took too long to answer/)
  assert.match(summary('POST /mcp: 403/Forbidden'), /not allowed to use the server/)
  assert.match(summary('<title>Error</title><h1>Forbidden</h1>'), /not allowed to use the server/)
  assert.match(summary('GET /mcp 401'), /did not accept the sign-in/)
  assert.match(summary('odd', { name: ' ', config: { command: '403 (.*[', args: ['', '403 (.*['] } }), attention)
  assert.match(summary('/'.repeat(100_000), { config: { args: ['403'.repeat(1_000)] } }), attention)
})

test('recovery summary skips ports, credential names and package versions, and keeps a quoted cause', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  const summary = (last_error: string, server: { name?: string; config?: { command?: string; args?: string[] } } = {}) =>
    gatewayRecoverySummary(describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error } }), server)
  const attention = /^Something is wrong with this server/

  for (const address of ['127.0.0.1:403', 'localhost:401', '[::1]:403', ':::401']) {
    assert.match(summary(`connect ECONNREFUSED ${address}`), attention, address)
    assert.match(summary(`${address} replied 403`), /not allowed to use the server/, address)
  }
  assert.match(summary('request failed status:403'), /not allowed to use the server/)
  assert.match(summary('HTTPError:401'), /did not accept the sign-in/)
  assert.match(summary('{"url":"http://nas/mcp","status":401}'), /did not accept the sign-in/)

  assert.match(summary('Required upstream credential `TIMEOUT_API_TOKEN` is missing or empty.'), attention)
  assert.match(summary('Secret env var `REQUEST_TIMEOUT` for upstream `files` has no value in credential `srv-403`.'), attention)

  for (const version of ['', '@latest', '@1.2.0', '==1.2']) {
    const server = { name: 'files', config: { command: 'npx', args: ['-y', `srv-403${version}`] } }
    assert.match(summary(`srv-403 was not found in the package registry and you require srv-403${version}`, server), attention, version)
  }

  const timeout = { name: 'files', config: { command: 'timeout', args: ['30', 'node'] } }
  for (const error of ['{"error":"timeout after 5s"}', '{"error":"timeout"}', '{"error": "timeout"}', 'upstream timeout', 'upstream timeout: no reply']) {
    assert.match(summary(error, timeout), /took too long to answer/, error)
  }
  assert.match(summary("'timeout' is not recognized as a command", timeout), attention)
  assert.match(summary('sandboxed stdio executable timeout was not found on PATH', timeout), attention)
  for (const name of ['401', 'forbidden', 'timeout', 'srv-403']) {
    assert.match(summary(`The command for ${name} could not start because a file it needs does not exist.`, { name }), attention, name)
    assert.match(summary(`Prompts discovery is unavailable for ${name}: request failed. Everything else still works.`, { name }), attention, name)
    assert.match(summary(`Prompts discovery is unavailable for ${name}: request timed out.`, { name }), /took too long to answer/, name)
  }
  assert.match(summary('[::'.repeat(50_000) + 'a@'.repeat(50_000)), attention)
})

test('recovery summary skips the host and the options of a server, and keeps a timeout of a server named after it', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  type Server = { name?: string; config?: { url?: string; command?: string; args?: string[] } }
  const summary = (last_error: string, server: Server = {}) =>
    gatewayRecoverySummary(describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error } }), server)
  const attention = /^Something is wrong with this server/

  for (const server of [{ name: 'timeout' }, { name: 'files', config: { command: 'timeout', args: ['30', 'node'] } }]) {
    for (const error of ['upstream timeout after 30s', 'upstream timeout exceeded']) assert.match(summary(error, server), /took too long to answer/, error)
  }
  for (const verb of ['is not connected', 'has neither url nor command', 'does not advertise the MCP prompts capability']) {
    assert.match(summary(`upstream timeout ${verb}`, { name: 'timeout' }), attention, verb)
  }

  const remote = (url: string): Server => ({ name: 'files', config: { url } })
  for (const error of ['invalid peer certificate: certificate not valid for name "srv-403.lan"', 'failed to look up srv-403.lan: Name or service not known', 'could not connect to srv-403.lan:8080']) {
    assert.match(summary(error, remote('https://srv-403.lan:8080/mcp')), attention, error)
  }
  assert.match(summary('could not connect to nas:403', remote('http://nas:403/mcp')), attention)
  assert.match(summary('srv-403.lan replied 401', remote('https://srv-403.lan/mcp')), /did not accept the sign-in/)
  assert.match(summary('replied 403', remote('not a url')), /not allowed to use the server/)

  const run = (...args: string[]): Server => ({ name: 'files', config: { command: 'run', args } })
  assert.match(summary("error: unexpected argument '--timeout' found", run('--timeout=30')), attention)
  assert.match(summary('unknown setting MCP_TIMEOUT', run('-e', 'MCP_TIMEOUT=30')), attention)
  assert.match(summary('request timed out', run('--timeout=30')), /took too long to answer/)
  assert.match(summary("client_secret_env 'TIMEOUT_SECRET' is configured but env var 'TIMEOUT_SECRET' is not set or is empty"), attention)
})

test('recovery summary reads an error next to an argument that holds a whole script', async () => {
  const { gatewayRecoverySummary } = await import('./gateway-operational-state')
  const script = 'setTimeout(run)\n'.repeat(20_000)
  const summary = (last_error: string) =>
    gatewayRecoverySummary(describeGatewayOperationalState({ status: { connected: false, healthy: false, last_error } }), { name: 'files', config: { command: 'node', args: ['-e', script] } })
  assert.match(summary('HTTP 401'), /did not accept the sign-in/)
  assert.match(summary(`syntax error in ${script.trim()}`), /^Something is wrong with this server/)
})
