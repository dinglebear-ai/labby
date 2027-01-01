import test from 'node:test'
import assert from 'node:assert/strict'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { SWRConfig } from 'swr'

import { isHostWithOptionalPort, ProtectedMcpRoutesPanel } from './protected-mcp-routes-panel'

test('public addresses with sign-in panel renders management controls', () => {
  const markup = renderToStaticMarkup(
    <SWRConfig value={{ provider: () => new Map() }}>
      <ProtectedMcpRoutesPanel />
    </SWRConfig>,
  )

  assert.match(markup, /Protected addresses/)
  assert.match(markup, /Add address/)
  assert.match(markup, /Public name/)
  assert.match(markup, /Loadout/)
  assert.match(markup, /Private address/)
  assert.match(markup, /Test/)
  assert.match(markup, /Live test/)
})


test('upstream route view keeps the editor closed until Add route is used', () => {
  const markup = renderToStaticMarkup(<SWRConfig value={{ provider: () => new Map() }}><ProtectedMcpRoutesPanel upstreamNames={['cortex']} /></SWRConfig>)
  assert.match(markup, /Add address/)
  assert.doesNotMatch(markup, /id="protected-route-public-host"/)
  assert.doesNotMatch(markup, /<table/)
})

test('public host accepts an optional port but not a scheme, path or user info', () => {
  for (const host of ['mcp.example.com', 'mac.example.ts.net:5300', '10.0.0.1:8443', '[::1]:8443']) {
    assert.equal(isHostWithOptionalPort(host), true, host)
  }
  for (const host of ['https://mcp.example.com', 'mcp.example.com/mcp', 'user@mcp.example.com', 'mcp.example.com:', 'mcp.example.com:0', 'mcp.example.com:70000', 'mcp.example.com:http']) {
    assert.equal(isHostWithOptionalPort(host), false, host)
  }
})
