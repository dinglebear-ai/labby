import test from 'node:test'
import assert from 'node:assert/strict'

import { mockGateways } from '../api/mock-data.ts'
import {
  buildGatewaySettingsSnapshot,
} from './admin-insights.ts'

test('buildGatewaySettingsSnapshot summarizes gateway fleet posture and auth mode', () => {
  const snapshot = buildGatewaySettingsSnapshot(mockGateways, {
    hasStandaloneBearerAuth: true,
    hasMockData: true,
  })

  assert.equal(snapshot.authModeLabel, 'API token')
  assert.equal(snapshot.runtimeLabel, 'Mock preview')
  assert.equal(snapshot.totalGateways, 5)
  assert.equal(snapshot.connectedGateways, 4)
  assert.equal(snapshot.disconnectedGateways, 1)
  assert.equal(snapshot.warningCount, 3)
  assert.equal(snapshot.proxyResourceGateways, 4)
  assert.equal(snapshot.bearerTokenGateways, 2)
})

test('buildGatewaySettingsSnapshot reports browser session mode when a token exists but standalone bearer mode is off', () => {
  const snapshot = buildGatewaySettingsSnapshot(mockGateways, {
    hasStandaloneBearerAuth: false,
    hasMockData: false,
  })

  assert.equal(snapshot.authModeLabel, 'Browser session')
  assert.equal(snapshot.runtimeLabel, 'Live control plane')
})
