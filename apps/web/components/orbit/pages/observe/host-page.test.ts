import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { processState } from './host-page.tsx'
import type { Gateway } from '../../../../lib/types/gateway.ts'

const source = readFileSync(new URL('./host-page.tsx', import.meta.url), 'utf8')

function stdio(status: Partial<Gateway['status']>, enabled = true): Gateway {
  return {
    id: 'yt', name: 'yt', transport: 'stdio', enabled, config: { command: '/usr/bin/yt-mcp', args: ['--stdio'] }, warnings: [],
    status: { healthy: true, connected: true, discovered_tool_count: 1, exposed_tool_count: 1, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0, ...status },
  } as unknown as Gateway
}

test('process state prefers stale over health and maps disabled to stopped', () => {
  const leftover = processState(stdio({ likely_stale_count: 2 }))
  assert.deepEqual([leftover.label, leftover.tone], ['Needs attention', 'warn'])
  assert.equal(processState(stdio({}, false)).label, 'Off')
})

test('Host follows the prototype head, gauges and process columns with real data sources', () => {
  assert.match(source, /eyebrow="Observe"\s+title="This machine"\s+sub="The machine that runs Labby and every server process on it. Clean up leftovers here."/)
  assert.match(source, />Troubleshooting details<\/OrbitButton>/)
  assert.match(source, />Clean up leftovers<\/OrbitButton>/)
  for (const label of ['CPU', 'Memory', 'Disk', 'Processes']) assert.match(source, new RegExp(`label: '${label}'`))
  for (const label of ['Process', 'Number', 'Running for', 'Leftovers', 'State']) assert.match(source, new RegExp(`label: '${label}'`))
  assert.match(source, /useOverviewRuntime\(\)/)
  // Cleanup kills processes: it is confirmed first and only offered for servers reporting stale processes.
  assert.match(source, /<AlertDialog open=\{confirmCleanup\}/)
  assert.match(source, /cleanupGateway\(gateway\.id, false, false\)/)
  assert.match(source, /disabled=\{staleGateways\.length === 0 \|\| cleaning\}/)
})
