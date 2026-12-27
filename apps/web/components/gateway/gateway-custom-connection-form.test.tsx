import assert from 'node:assert/strict'
import test from 'node:test'
import React from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { GatewayCustomConnectionForm } from './gateway-custom-connection-form'

test('the Environment textarea has an accessible name without changing its value', () => {
  // Static render does not invoke effects or any gateway requests.
  const noop = () => {}
  const markup = renderToStaticMarkup(<GatewayCustomConnectionForm
    adapterKind={null} allowAdapters={false} saving={false} transport="stdio"
    onConnectionChange={noop} name="example" onNameChange={noop}
    displayName="" onDisplayNameChange={noop} url="" onUrlChange={noop}
    command="example" onCommandChange={noop} envText="EXAMPLE=value" onEnvTextChange={noop}
    envCount={1} errors={{}} isProbing={false} oauthDiscovered={false}
  />)
  assert.match(markup, /<textarea[^>]*aria-label="Environment variables"[^>]*>EXAMPLE=value<\/textarea>/u)
})
