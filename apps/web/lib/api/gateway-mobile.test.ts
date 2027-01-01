import test from 'node:test'
import assert from 'node:assert/strict'

import { mockGateways } from './mock-data.ts'
import {
  buildGatewayEndpointPreview,
} from './gateway-mobile.ts'

test('buildGatewayEndpointPreview returns http url for http gateways', () => {
  const gateway = mockGateways.find((item) => item.transport === 'http')

  assert.ok(gateway)
  assert.equal(buildGatewayEndpointPreview(gateway), gateway.config.url)
})

test('buildGatewayEndpointPreview joins stdio command and args for stdio gateways', () => {
  const gateway = mockGateways.find((item) => item.transport === 'stdio')

  assert.ok(gateway)
  assert.equal(
    buildGatewayEndpointPreview(gateway),
    [gateway.config.command, ...(gateway.config.args ?? [])].join(' '),
  )
})
