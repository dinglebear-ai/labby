import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import React, { act } from 'react'

import { installTestDom } from '@/lib/testing/dom-install.ts'
import { __setBrowserSessionStateForTests } from '@/lib/auth/session-store'

installTestDom()
Object.defineProperty(globalThis, 'self', { configurable: true, value: window })
__setBrowserSessionStateForTests({ status: 'authenticated', user: { sub: 'home-map' }, expiresAt: 100, csrfToken: 'csrf', isAdmin: true })

const TRANSPORT = 'labby_gateway::upstream::pool::connect::OrderedRelayNotificationTransport<rmcp::transport::worker::WorkerTransport<rmcp::transport::streamable_http_client::StreamableHttpClientWorker<labby_gateway::upstream::http_client::BodyCappedHttpClient>>>'

/** One offline server as `gateway.list` reports it. */
function offline(name: string, message: string) {
  return {
    id: name, name, source: 'custom_gateway', configured: true, enabled: true, connected: false,
    discovered_tool_count: 0, exposed_tool_count: 0, discovered_resource_count: 0, exposed_resource_count: 0, discovered_prompt_count: 0, exposed_prompt_count: 0,
    surfaces: { mcp: { enabled: true, connected: false } },
    warnings: [{ code: 'upstream_error', message }],
    config_summary: { transport: 'http', target: `http://127.0.0.1:22550/${name}` },
  }
}

async function homeNotes(servers: ReturnType<typeof offline>[]) {
  const [{ default: MapHost }, { ConsoleShellProvider }, { renderClient }, { ShellRoute }, { SWRConfig }] = await Promise.all([
    import('./home-map.tsx'),
    import('@/components/console/console-shell-context.tsx'),
    import('@/lib/testing/dom-test-utils.tsx'),
    import('@/components/console/orbit-shell.test-helpers.tsx'),
    import('swr'),
  ])
  const previousFetch = globalThis.fetch
  globalThis.fetch = async (_input, init) => {
    const action = init?.body ? (JSON.parse(String(init.body)) as { action?: string }).action : undefined
    if (action === 'gateway.list') return Response.json(servers)
    if (action === 'gateway.mcp.list' || action === 'gateway.import_pending.list') return Response.json([])
    return Response.json({ kind: 'internal_error', message: 'not part of this test' }, { status: 500 })
  }
  const view = await renderClient(
    <SWRConfig value={{ provider: () => new Map(), dedupingInterval: 0, shouldRetryOnError: false }}>
      <ShellRoute pathname="/"><ConsoleShellProvider><MapHost kind="gateway" activity={false} /></ConsoleShellProvider></ShellRoute>
    </SWRConfig>,
  )
  try {
    for (let turn = 0; turn < 100 && !view.container.querySelector('[data-map-note]'); turn += 1) {
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 5)) })
    }
    return [...view.container.querySelectorAll('[data-map-note]')].map((note) => ({
      title: note.querySelector('b')?.textContent,
      reason: note.querySelector('b + span')?.textContent ?? '',
    }))
  } finally {
    await view.unmount()
    globalThis.fetch = previousFetch
  }
}

test('Home says in plain words that an unreachable server could not be reached, and where', async () => {
  const [note] = await homeNotes([offline('deadhttp', `lazy upstream connect failed: Send message error Transport [${TRANSPORT}] error: Client error: error sending request, when send discover request`)])
  assert.equal(note?.title, 'deadhttp is offline')
  assert.match(note.reason, /^Could not connect to http:\/\/127\.0\.0\.1:22550\/deadhttp\./)
  assert.doesNotMatch(note.reason, /::|Transport|Client error/)
})

test('Home keeps the cause of any other transport failure and drops the internal type name', async () => {
  const [refused, slow] = await homeNotes([
    offline('refused', `lazy upstream connect failed: Send message error Transport [${TRANSPORT}] error: unexpected server response: HTTP 502 Bad Gateway, when send discover request`),
    offline('slow', 'lazy upstream connect timed out after 10s waiting for its http MCP list_tools response'),
  ])
  assert.match(refused?.reason ?? '', /HTTP 502 Bad Gateway/)
  assert.doesNotMatch(refused.reason, /::|Transport \[/)
  assert.equal(slow?.reason, 'The gateway timed out while waiting for http://127.0.0.1:22550/slow to respond during MCP initialization.')
})

test('text without spaces wraps inside the Home cards', () => {
  const css = readFileSync(new URL('../../app/globals.css', import.meta.url), 'utf8')
  assert.match(css, /\.orbit-map-note-text \{[^}]*min-width: 0;[^}]*overflow-wrap: anywhere;/)
})

test('a long reason cannot stretch a Home card past eight lines', () => {
  const css = readFileSync(new URL('../../app/globals.css', import.meta.url), 'utf8')
  assert.match(css, /\.orbit-map-note-text span \{[^}]*display: -webkit-box;[^}]*-webkit-line-clamp: 8; overflow: hidden;/)
})
