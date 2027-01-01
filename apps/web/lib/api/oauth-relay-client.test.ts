import test from 'node:test'
import assert from 'node:assert/strict'

import { __setBrowserSessionStateForTests } from '../auth/session-store.ts'

process.env.NEXT_PUBLIC_MOCK_DATA = 'false'

test('relay actions post to /v1/oauth_relay with only what they change', async () => {
  __setBrowserSessionStateForTests({
    status: 'authenticated',
    user: { sub: 'admin' },
    expiresAt: Date.now() + 60_000,
    csrfToken: 'csrf',
    isAdmin: true,
  })
  const requests: Array<{ url: string; body: { action: string; params: Record<string, unknown> } }> = []
  const previousFetch = globalThis.fetch
  globalThis.fetch = async (input, init) => {
    requests.push({ url: String(input), body: JSON.parse(String(init?.body)) })
    return Response.json({ machines: [] })
  }

  try {
    const { addRelay, checkRelay, listRelays, removeRelay, turnRelay, updateRelay } = await import('./oauth-relay-client.ts')
    assert.deepEqual(await listRelays(), { machines: [] })
    await checkRelay({ machine_id: 'laptop', source: 'config' })
    await addRelay('devhost', '100.99.0.1', '')
    await updateRelay('devhost', { description: '' })
    await turnRelay('devhost', true)
    await turnRelay('devhost', false)
    await removeRelay('devhost')

    assert.ok(requests.every((request) => request.url.endsWith('/v1/oauth_relay')))
    assert.deepEqual(requests.map((request) => [request.body.action, request.body.params]), [
      ['oauth_relay.list', {}],
      ['oauth_relay.check', { machine_id: 'laptop', source: 'config' }],
      ['oauth_relay.add', { machine_id: 'devhost', target: '100.99.0.1' }],
      ['oauth_relay.update', { machine_id: 'devhost', description: '' }],
      ['oauth_relay.enable', { machine_id: 'devhost' }],
      ['oauth_relay.disable', { machine_id: 'devhost' }],
      ['oauth_relay.remove', { machine_id: 'devhost' }],
    ])
  } finally {
    globalThis.fetch = previousFetch
  }
})

test('a refusal keeps its kind and the field it is about', async () => {
  const previousFetch = globalThis.fetch
  globalThis.fetch = async () => Response.json({ kind: 'invalid_param', message: 'that is not a Tailscale IP', param: 'target' }, { status: 422 })
  try {
    const { OauthRelayApiError, addRelay } = await import('./oauth-relay-client.ts')
    await assert.rejects(addRelay('devhost', '10.0.0.5'), (error: unknown) => error instanceof OauthRelayApiError && error.status === 422 && error.code === 'invalid_param' && error.param === 'target')
  } finally {
    globalThis.fetch = previousFetch
  }
})
