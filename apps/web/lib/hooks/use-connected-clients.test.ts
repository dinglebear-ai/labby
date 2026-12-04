import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

process.env.NEXT_PUBLIC_MOCK_DATA = 'true'

test('the Overview runtime and the maps share one connected-clients request key', () => {
  const panels = readFileSync(new URL('../../components/dashboard/runtime-panels.tsx', import.meta.url), 'utf8')
  assert.match(panels, /const clients = useConnectedClients\(\)/)
  assert.doesNotMatch(panels, /gateway\.clients\.list/)
})

test('mock clients carry network origins from the mock agents', async () => {
  const { fetchConnectedClients } = await import('../api/metrics-client.ts')
  const clients = await fetchConnectedClients()
  assert.ok(clients.length > 0)
  const claude = clients.filter((client) => client.client_name === 'Claude Code')
  assert.deepEqual(claude.map((client) => client.network_origin).sort(), ['100.64.0.10', '100.64.0.30'])
  assert.ok(clients.every((client) => client.subject?.startsWith('sub:')))
})
