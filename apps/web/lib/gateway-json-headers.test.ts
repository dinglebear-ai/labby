import assert from 'node:assert/strict'
import test from 'node:test'

import { readJsonHeaders } from './gateway-json-headers.ts'

const url = 'https://example.invalid/mcp'
const none = { bearer: null, authorization: null, unsupported: [] }

test('a bearer token or the variable that holds it is read from a pasted Authorization header', () => {
  assert.deepEqual(readJsonHeaders({ url }), none)
  assert.deepEqual(readJsonHeaders({ url, headers: {} }), none)
  assert.deepEqual(readJsonHeaders({ url, headers: { Authorization: 'Bearer made-up' } }),
    { bearer: { source: 'paste', value: 'made-up' }, authorization: 'Bearer made-up', unsupported: [] })
  for (const authorization of ['Bearer ${MADE_UP_TOKEN}', 'bearer ${env:MADE_UP_TOKEN}']) {
    assert.deepEqual(readJsonHeaders({ url, headers: { authorization } }),
      { bearer: { source: 'env', value: 'MADE_UP_TOKEN' }, authorization, unsupported: [] })
  }
})

test('every header the server form has no field for is named', () => {
  const names = (config: Record<string, unknown>) => readJsonHeaders(config).unsupported
  assert.deepEqual(names({ url, headers: { 'X-One': 'a', Authorization: 'Bearer made-up', 'X-Two': 'b' } }), ['X-One', 'X-Two'])
  for (const Authorization of ['Basic bWFkZTp1cA==', 'Bearer', 'Bearer two words', 'Bearer ${input:token}', 'Bearer a${B}', 7, null]) {
    assert.deepEqual(names({ url, headers: { Authorization } }), ['Authorization'], String(Authorization))
  }
  assert.deepEqual(names({ url, headers: { Authorization: 'Bearer one', authorization: 'Bearer two' } }), ['authorization'])
  assert.deepEqual(names({ command: 'server', headers: { Authorization: 'Bearer made-up' } }), ['Authorization'])
  assert.deepEqual(names({ url, headers: ['X-One: a'] }), ['headers'])
  assert.deepEqual(names({ url, headers_env: { 'X-Env': 'MADE_UP' } }), ['X-Env'])
})
